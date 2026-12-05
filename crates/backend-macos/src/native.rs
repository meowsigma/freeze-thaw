use super::{browser_root, bundle_path, identity, launch};
use anyhow::{Context, Result, bail, ensure};
use core_foundation_sys::{
    array::{CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef},
    base::{CFGetTypeID, CFRelease, CFTypeRef},
    dictionary::{CFDictionaryCreate, CFDictionaryGetValue, CFDictionaryRef},
    number::{
        CFBooleanGetTypeID, CFBooleanGetValue, CFNumberGetTypeID, CFNumberGetValue, kCFBooleanTrue,
        kCFNumberSInt32Type,
    },
    string::{
        CFStringCreateWithBytes, CFStringGetCString, CFStringGetTypeID, CFStringRef,
        kCFStringEncodingUTF8,
    },
};
use freeze_thaw_core::{
    backend::{Backend, Placement},
    model::{Monitor, Window, Workspace},
    thaw::{Decision, DesktopPlan},
};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    env,
    ffi::CStr,
    path::{Path, PathBuf},
    ptr::null,
    thread,
    time::{Duration, Instant},
};

pub struct MacOs;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Size {
    width: f64,
    height: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect {
    origin: Point,
    size: Size,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(options: u32, relative_to: u32) -> CFArrayRef;
    fn CGRectMakeWithDictionaryRepresentation(dict: CFDictionaryRef, rect: *mut Rect) -> bool;
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayBounds(display: u32) -> Rect;
    fn CGMainDisplayID() -> u32;
    static kCGWindowLayer: CFStringRef;
    static kCGWindowOwnerPID: CFStringRef;
    static kCGWindowNumber: CFStringRef;
    static kCGWindowBounds: CFStringRef;
    static kCGWindowName: CFStringRef;
}
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    fn AXValueGetValue(value: CFTypeRef, kind: u32, result: *mut std::ffi::c_void) -> bool;
    fn AXValueGetTypeID() -> usize;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        attr: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementIsAttributeSettable(
        element: CFTypeRef,
        attr: CFStringRef,
        settable: *mut u8,
    ) -> i32;
    fn AXUIElementSetAttributeValue(element: CFTypeRef, attr: CFStringRef, value: CFTypeRef)
    -> i32;
    fn AXValueCreate(kind: u32, value: CFTypeRef) -> CFTypeRef;
}
unsafe extern "C" {
    fn proc_pidpath(pid: i32, buffer: *mut std::ffi::c_void, size: u32) -> i32;
}

// Retain owned CF Create/Copy results and release exactly once; dictionary and
// array entries are borrowed from their live owners and never released here.
pub(super) struct Owned(pub(super) CFTypeRef);
impl Owned {
    pub(super) fn new(ptr: CFTypeRef) -> Option<Self> {
        (!ptr.is_null()).then(|| Self(ptr))
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}
pub(super) fn cf_string(name: &str) -> Option<Owned> {
    Owned::new(
        unsafe {
            CFStringCreateWithBytes(
                null(),
                name.as_ptr(),
                name.len() as isize,
                kCFStringEncodingUTF8,
                0,
            )
        }
        .cast(),
    )
}
fn as_string(value: CFTypeRef) -> Option<String> {
    if value.is_null() || unsafe { CFGetTypeID(value) != CFStringGetTypeID() } {
        return None;
    }
    let mut buf = [0i8; 16384];
    if unsafe {
        CFStringGetCString(
            value.cast(),
            buf.as_mut_ptr(),
            buf.len() as isize,
            kCFStringEncodingUTF8,
        )
    } == 0
    {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
    )
}
fn as_i32(value: CFTypeRef) -> Option<i32> {
    if value.is_null() || unsafe { CFGetTypeID(value) != CFNumberGetTypeID() } {
        return None;
    }
    let mut number = 0i32;
    (unsafe {
        CFNumberGetValue(
            value.cast(),
            kCFNumberSInt32Type,
            (&mut number as *mut i32).cast(),
        )
    })
    .then_some(number)
}
fn array_values(array: &Owned) -> impl Iterator<Item = CFTypeRef> + '_ {
    let count = if unsafe { CFGetTypeID(array.0) == CFArrayGetTypeID() } {
        unsafe { CFArrayGetCount(array.0.cast()) }
    } else {
        0
    };
    (0..count).map(|i| unsafe { CFArrayGetValueAtIndex(array.0.cast(), i) })
}
fn ax_attr(element: CFTypeRef, attr: &str) -> Option<Owned> {
    let attr = cf_string(attr)?;
    let mut value = null();
    let result = unsafe { AXUIElementCopyAttributeValue(element, attr.0.cast(), &mut value) };
    Owned::new(value).filter(|_| result == 0)
}
fn ax_bool(element: CFTypeRef, attr: &str) -> bool {
    ax_attr(element, attr).is_some_and(|v| unsafe {
        CFGetTypeID(v.0) == CFBooleanGetTypeID() && CFBooleanGetValue(v.0.cast())
    })
}
trait AxGeometry: Default {
    const KIND: u32;
}
impl AxGeometry for Point {
    const KIND: u32 = 1;
}
impl AxGeometry for Size {
    const KIND: u32 = 2;
}

fn ax_set<T: AxGeometry>(element: CFTypeRef, attr: &str, value: &T) -> Result<()> {
    let attr_cf = cf_string(attr).context("creating Accessibility attribute name")?;
    let val = Owned::new(unsafe { AXValueCreate(T::KIND, (value as *const T).cast()) })
        .context("creating Accessibility value")?;
    let code = unsafe { AXUIElementSetAttributeValue(element, attr_cf.0.cast(), val.0) };
    ensure!(
        code == 0,
        "{attr} rejected by the app (Accessibility error {code})"
    );
    Ok(())
}
fn ax_value<T: AxGeometry>(element: CFTypeRef, name: &str) -> Option<T> {
    let value = ax_attr(element, name)?;
    let mut result = T::default();
    (unsafe {
        CFGetTypeID(value.0) == AXValueGetTypeID()
            && AXValueGetValue(value.0, T::KIND, (&mut result as *mut T).cast())
    })
    .then_some(result)
}

fn ax_text(element: CFTypeRef, attr: &str) -> Option<String> {
    as_string(ax_attr(element, attr)?.0)
}

fn ax_matches_rect(ax: CFTypeRef, rect: Rect) -> bool {
    let (Some(p), Some(s)) = (
        ax_value::<Point>(ax, "AXPosition"),
        ax_value::<Size>(ax, "AXSize"),
    ) else {
        return false;
    };
    let close = |a: f64, b: f64| (a - b).abs() <= 1.0;
    close(p.x, rect.origin.x)
        && close(p.y, rect.origin.y)
        && close(s.width, rect.size.width)
        && close(s.height, rect.size.height)
}

fn ax_standard(ax: CFTypeRef) -> bool {
    ax_text(ax, "AXRole").as_deref() == Some("AXWindow")
        && ax_text(ax, "AXSubrole").as_deref() == Some("AXStandardWindow")
}

fn ax_title_for_rect(pid: i32, rect: Rect) -> Option<String> {
    let app = Owned::new(unsafe { AXUIElementCreateApplication(pid) })?;
    let list = ax_attr(app.0, "AXWindows")?;
    let mut matches = array_values(&list).filter(|&ax| ax_matches_rect(ax, rect));
    let first = matches.next()?;
    if matches.next().is_some() || !ax_standard(first) {
        return None;
    }
    ax_text(first, "AXTitle")
}

fn rect_for(w: &Window) -> Rect {
    Rect {
        origin: Point {
            x: w.at[0].into(),
            y: w.at[1].into(),
        },
        size: Size {
            width: w.size[0].into(),
            height: w.size[1].into(),
        },
    }
}

fn require_settable(element: CFTypeRef, attr: &str) -> Result<()> {
    let name = cf_string(attr).context("creating Accessibility attribute name")?;
    let mut settable = 0;
    let result = unsafe { AXUIElementIsAttributeSettable(element, name.0.cast(), &mut settable) };
    ensure!(
        result == 0 && settable != 0,
        "{attr} is not settable (Accessibility error {result})"
    );
    Ok(())
}

fn proc_path(pid: i32) -> Option<String> {
    let mut path = [0i8; 4096];
    let size = unsafe { proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    if size <= 0 {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(path.as_ptr()) }
            .to_string_lossy()
            .into_owned(),
    )
}
fn displays() -> Result<Vec<(u32, Rect)>> {
    let mut count = 0;
    ensure!(
        unsafe { CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count) } == 0,
        "could not enumerate macOS displays"
    );
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut ids = vec![0; count as usize];
    ensure!(
        unsafe { CGGetActiveDisplayList(count, ids.as_mut_ptr(), &mut count) } == 0,
        "could not read macOS displays"
    );
    ids.truncate(count as usize);
    Ok(ids
        .into_iter()
        .map(|id| (id, unsafe { CGDisplayBounds(id) }))
        .collect())
}
fn overlap(a: Rect, b: Rect) -> f64 {
    let span = |p: f64, len: f64, q: f64, qlen: f64| ((p + len).min(q + qlen) - p.max(q)).max(0.0);
    span(a.origin.x, a.size.width, b.origin.x, b.size.width)
        * span(a.origin.y, a.size.height, b.origin.y, b.size.height)
}
fn monitor_name(id: u32) -> String {
    format!("CGDisplay-{id}")
}

impl MacOs {
    fn launch_argv(w: &Window) -> Result<Vec<String>> {
        let (exe, args) = w
            .cmd
            .as_deref()
            .and_then(<[_]>::split_first)
            .context("no saved executable")?;
        let bundle = bundle_path(exe).context("not a macOS app bundle executable")?;
        ensure!(
            Path::new(bundle).is_absolute() && Path::new(bundle).is_dir(),
            "app bundle not found"
        );
        // The first item is the app bundle handed to Launch Services; the rest
        // are passed through as application arguments, not to /usr/bin/open.
        let mut argv = vec![bundle.into()];
        let browser = freeze_thaw_desktop::browser_args(w);
        argv.extend_from_slice(browser.as_deref().unwrap_or(args));
        Ok(argv)
    }
    fn launch_planned(&self, w: &Window, argv: &[String]) -> Result<Option<Window>> {
        let prior_windows = self.windows()?;
        let prior = prior_windows
            .iter()
            .map(|w| w.address.clone())
            .collect::<HashSet<_>>();
        let (bundle, args) = argv.split_first().context("missing saved app bundle")?;
        let pid = launch::application(bundle, args)?;
        ensure!(
            prior_windows.iter().all(|w| w.pid != pid),
            "launch reused an existing process"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut stable = None;
        while Instant::now() < deadline {
            let candidate =
                identity::launch_candidate(w, self.windows()?, pid, &prior, str::to_owned)
                    .map_err(anyhow::Error::msg)?;
            if let Some(candidate) = candidate.filter(|w| {
                ax_title_for_rect(pid as i32, rect_for(w)).as_deref() == Some(w.title.as_str())
            }) {
                let (address, since) =
                    stable.get_or_insert_with(|| (candidate.address.clone(), Instant::now()));
                if *address != candidate.address {
                    stable = Some((candidate.address.clone(), Instant::now()));
                } else if since.elapsed() >= Duration::from_millis(300) {
                    return Ok(Some(candidate));
                }
            } else {
                stable = None;
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(None)
    }

    pub fn prepare_restore(&self) -> Result<()> {
        let key = unsafe { kAXTrustedCheckOptionPrompt }.cast();
        let val = unsafe { kCFBooleanTrue }.cast();
        // Both key and value are static; the dictionary need not retain them.
        let opts =
            Owned::new(unsafe { CFDictionaryCreate(null(), &key, &val, 1, null(), null()) }.cast());
        let trusted =
            unsafe { AXIsProcessTrustedWithOptions(opts.as_ref().map_or(null(), |v| v.0.cast())) };
        ensure!(
            trusted,
            "Enable the terminal or app running freeze-thaw in System Settings > Privacy & Security > Accessibility, then retry."
        );
        Ok(())
    }

    pub fn build_thaw_plan(&self, saved: &[Window]) -> Result<DesktopPlan> {
        let live = self.windows()?;
        Ok(identity::plan(saved, live, str::to_owned, |w| {
            Self::launch_argv(w).map_err(|e| e.to_string())
        }))
    }
    pub fn execute_thaw(&self, plan: DesktopPlan) -> Result<(usize, usize, Vec<String>)> {
        let DesktopPlan {
            saved,
            baseline: live,
            decisions,
        } = plan;
        let mut used = live
            .iter()
            .map(|w| w.address.clone())
            .collect::<HashSet<_>>();
        let (mut open, mut launched, mut failures) = (0, 0, Vec::new());
        for (target, decision) in saved.iter().zip(decisions) {
            let result = (|| -> Result<()> {
                let matched = match decision {
                    Decision::Skip(reason) => bail!("{reason}"),
                    Decision::Retain(i) => {
                        open += 1;
                        live[i].clone()
                    }
                    Decision::Launch(argv) => {
                        let launched_window = self.launch_planned(target, &argv)?.context(
                            "could not identify a newly launched window in the current Space",
                        )?;
                        ensure!(
                            used.insert(launched_window.address.clone()),
                            "window already known before launch"
                        );
                        launched += 1;
                        launched_window
                    }
                };
                self.place_window(&matched, Some(target.at), target.size)
            })();
            if let Err(error) = result {
                failures.push(format!("{}: {error:#}", target.class));
            }
        }
        Ok((open, launched, failures))
    }

    fn place_window(&self, w: &Window, pos: Option<[i32; 2]>, size: [i32; 2]) -> Result<()> {
        ensure!(
            !w.title.trim().is_empty(),
            "skipped window without a readable title"
        );
        let pid = i32::try_from(w.pid)?;
        ensure!(
            proc_path(pid).as_deref()
                == w.cmd
                    .as_ref()
                    .and_then(|args| args.first().map(String::as_str)),
            "app is no longer running"
        );
        let app = Owned::new(unsafe { AXUIElementCreateApplication(pid) })
            .context("could not open Accessibility application")?;
        let list =
            ax_attr(app.0, "AXWindows").context("could not inspect Accessibility windows")?;
        let mut matched =
            array_values(&list).filter(|&ax| ax_text(ax, "AXTitle").as_deref() == Some(&w.title));
        let element = matched
            .next()
            .context("no Accessibility window with the saved title")?;
        ensure!(
            matched.next().is_none(),
            "skipped ambiguous Accessibility window title"
        );
        ensure!(
            ax_standard(element) && ax_matches_rect(element, rect_for(w)),
            "skipped nonstandard window or geometry changed before placement"
        );
        ensure!(
            !ax_bool(element, "AXMinimized") && !ax_bool(element, "AXFullScreen"),
            "skipped minimized or fullscreen window"
        );
        ensure!(size.into_iter().all(|side| side > 0), "invalid window size");
        require_settable(element, "AXSize")?;
        if let Some([x, y]) = pos {
            require_settable(element, "AXPosition")?;
            ax_set(
                element,
                "AXPosition",
                &Point {
                    x: x.into(),
                    y: y.into(),
                },
            )?;
        }
        let resize = ax_set(
            element,
            "AXSize",
            &Size {
                width: size[0].into(),
                height: size[1].into(),
            },
        );
        if pos.is_some() {
            resize.context("position changed, but resize failed")
        } else {
            resize
        }
    }
}

impl Backend for MacOs {
    fn windows(&self) -> Result<Vec<Window>> {
        // On-screen only (current Space); exclude the desktop background.
        let list = Owned::new(unsafe { CGWindowListCopyWindowInfo(1 | 16, 0) }.cast())
            .context("macOS window enumeration unavailable; run in a graphical login session")?;
        let displays = displays()?;
        let mut apps = HashMap::new();
        let trusted = unsafe { AXIsProcessTrusted() };
        Ok(array_values(&list)
            .filter_map(|row| {
                let get =
                    |key: CFStringRef| unsafe { CFDictionaryGetValue(row.cast(), key.cast()) };
                if as_i32(get(unsafe { kCGWindowLayer }))? != 0 {
                    return None;
                }
                let pid = as_i32(get(unsafe { kCGWindowOwnerPID }))?;
                let id = as_i32(get(unsafe { kCGWindowNumber }))?;
                let path = apps.entry(pid).or_insert_with(|| proc_path(pid));
                let exe = path.as_deref()?;
                let bundle = bundle_path(exe)?;
                let bounds = get(unsafe { kCGWindowBounds });
                let mut rect = Rect::default();
                if bounds.is_null()
                    || !unsafe { CGRectMakeWithDictionaryRepresentation(bounds.cast(), &mut rect) }
                    || rect.size.width <= 0.0
                    || rect.size.height <= 0.0
                {
                    return None;
                }
                let title = if trusted {
                    ax_title_for_rect(pid, rect)
                } else {
                    as_string(get(unsafe { kCGWindowName }))
                }
                .unwrap_or_default();
                let monitor = displays
                    .iter()
                    .enumerate()
                    .max_by(|(_, (_, a)), (_, (_, b))| {
                        overlap(rect, *a).total_cmp(&overlap(rect, *b))
                    });
                let mut extra = std::collections::BTreeMap::new();
                if let Some(root) = browser_root(bundle).and_then(|v| {
                    env::var_os("HOME").map(|home| {
                        PathBuf::from(home)
                            .join("Library/Application Support")
                            .join(v)
                    })
                }) {
                    extra.insert("browser_root".into(), json!(root));
                }
                Some(Window {
                    class: exe.to_owned(),
                    title,
                    floating: true,
                    pid: pid as u32,
                    address: (id as u32).to_string(),
                    workspace: 1,
                    at: [rect.origin.x.round() as i32, rect.origin.y.round() as i32],
                    size: [
                        rect.size.width.round() as i32,
                        rect.size.height.round() as i32,
                    ],
                    monitor: monitor.map_or(-1, |(i, _)| i as i32),
                    monitor_name: monitor
                        .map_or_else(String::new, |(_, (id, _))| monitor_name(*id)),
                    cmd: Some(vec![exe.to_owned()]),
                    extra,
                    ..Window::default()
                })
            })
            .collect())
    }

    fn monitors(&self) -> Result<Vec<Monitor>> {
        Ok(displays()?
            .into_iter()
            .enumerate()
            .map(|(id, (display, rect))| {
                let name = monitor_name(display);
                Monitor {
                    id: id as i32,
                    x: rect.origin.x as i32,
                    y: rect.origin.y as i32,
                    focused: display == unsafe { CGMainDisplayID() },
                    active: Workspace {
                        windows: 0,
                        id: 1,
                        monitor: name.clone(),
                    },
                    name,
                }
            })
            .collect())
    }

    fn workspaces(&self) -> Result<Vec<Workspace>> {
        bail!("macOS Spaces are not supported")
    }

    fn capture(&self, _: &Path, scope: &[i32]) -> Result<Vec<Window>> {
        ensure!(scope.is_empty(), "macOS Spaces are not supported (--ws)");
        let mut windows = self.windows()?;
        freeze_thaw_desktop::capture_browser_tabs(&mut windows);
        Ok(windows)
    }

    fn launch(&self, w: &Window) -> Result<Option<Window>> {
        self.launch_planned(w, &Self::launch_argv(w)?)
    }

    fn place(&self, address: &str, placement: Placement<'_>) -> Result<()> {
        self.prepare_restore()?;
        let w = self
            .windows()?
            .into_iter()
            .find(|w| w.address == address)
            .context("window is not visible in the current Space")?;
        match placement {
            Placement::Geometry { at, size } => self.place_window(&w, Some(at), size),
            Placement::Resize(size) => self.place_window(&w, None, size),
            _ => bail!("macOS does not support tiling, docking, or Spaces placement"),
        }
    }
}
