use super::{
    browser_root, bundle_path,
    geometry::{self, Display, Frame, RemapReason},
    launch, planning,
};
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
    url::{CFURLGetString, CFURLGetTypeID},
};
use freeze_thaw_core::{
    backend::{Backend, Placement},
    model::{Monitor, Window, Workspace},
    thaw::{Decision, DesktopPlan},
};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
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

struct AxWindow {
    title: String,
    document_path: Option<String>,
}

fn ax_document_path(element: CFTypeRef) -> Option<String> {
    ["AXDocument", "AXURL"].into_iter().find_map(|attribute| {
        let value = ax_attr(element, attribute)?;
        let text = if unsafe { CFGetTypeID(value.0) == CFStringGetTypeID() } {
            as_string(value.0)
        } else if unsafe { CFGetTypeID(value.0) == CFURLGetTypeID() } {
            as_string(unsafe { CFURLGetString(value.0.cast()) }.cast())
        } else {
            None
        }?;
        super::document_path_from_file_url(&text)
    })
}

fn ax_window_for_rect(pid: i32, rect: Rect) -> Option<AxWindow> {
    let app = Owned::new(unsafe { AXUIElementCreateApplication(pid) })?;
    let list = ax_attr(app.0, "AXWindows")?;
    let mut matches = array_values(&list).filter(|&ax| ax_matches_rect(ax, rect));
    let first = matches.next()?;
    if matches.next().is_some() || !ax_standard(first) {
        return None;
    }
    Some(AxWindow {
        title: ax_text(first, "AXTitle")?,
        document_path: ax_document_path(first),
    })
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

const DISPLAY_FRAME: &str = "macos_display_frame";
/// Longest wait for one launched group's windows to appear.
const GROUP_WAIT: Duration = Duration::from_secs(5);
/// Upper bound on all browser-window launches in one thaw.
const BROWSER_RESTORE_BUDGET: Duration = Duration::from_secs(15);
const ACCESSIBILITY_GUIDANCE: &str = "Enable the terminal or app running freeze-thaw in System Settings > Privacy & Security > Accessibility, then retry.";

fn frame_for(rect: Rect) -> Frame {
    Frame {
        x: rect.origin.x.round() as i32,
        y: rect.origin.y.round() as i32,
        width: rect.size.width.round() as i32,
        height: rect.size.height.round() as i32,
    }
}

fn saved_display_frame(window: &Window) -> Option<Frame> {
    let frame = window.extra.get(DISPLAY_FRAME)?.as_object()?;
    let value = |key| i32::try_from(frame.get(key)?.as_i64()?).ok();
    Some(Frame {
        x: value("x")?,
        y: value("y")?,
        width: value("width")?,
        height: value("height")?,
    })
    .filter(|frame| frame.valid())
}

fn display_frame_value(frame: Frame) -> serde_json::Value {
    json!({
        "x": frame.x,
        "y": frame.y,
        "width": frame.width,
        "height": frame.height,
    })
}

fn remap_reason(reason: RemapReason) -> &'static str {
    match reason {
        RemapReason::DisplayChanged => "saved display moved or resized",
        RemapReason::DisplayMissing => "saved display is unavailable",
        RemapReason::SavedDisplayFrameMissing => "saved display geometry is unavailable",
        RemapReason::ClampedIntoView => "title bar was clamped into view",
    }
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
        // are captured application arguments, not arguments for /usr/bin/open.
        let mut argv = vec![bundle.into()];
        if browser_root(exe).is_some() {
            let browser = freeze_thaw_desktop::browser_args(w)
                .context("skipped browser window without saved tab evidence")?;
            argv.extend(browser);
        } else {
            argv.extend_from_slice(args);
        }
        Ok(argv)
    }

    fn launch_group_key(w: &Window, argv: &[String]) -> String {
        let bundle = argv.first().map(String::as_str).unwrap_or_default();
        let Some(root) = w.extra.get("browser_root").and_then(|value| value.as_str()) else {
            return bundle.to_owned();
        };
        let profile = w
            .extra
            .get("browser_profile")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        format!("{bundle}\u{1f}{root}\u{1f}{profile}")
    }

    fn unique_group_matches(
        targets: &[&Window],
        live: &[Window],
        used: &HashSet<String>,
    ) -> Vec<Option<Window>> {
        // Assign each freshly-visible CoreGraphics window once. This preserves
        // multiplicity for two restored windows that legitimately share a
        // title, while an already known window is never reused.
        let mut claimed = used.clone();
        targets
            .iter()
            .map(|target| {
                let candidate = live
                    .iter()
                    .find(|candidate| {
                        !claimed.contains(&candidate.address) && planning::same(target, candidate)
                    })
                    .cloned();
                if let Some(candidate) = &candidate {
                    claimed.insert(candidate.address.clone());
                }
                candidate
            })
            .collect()
    }

    fn wait_for_group(
        &self,
        targets: &[&Window],
        used: &HashSet<String>,
    ) -> Result<Vec<Option<Window>>> {
        self.wait_for_group_until(targets, used, Instant::now() + GROUP_WAIT)
    }

    fn wait_for_group_until(
        &self,
        targets: &[&Window],
        used: &HashSet<String>,
        deadline: Instant,
    ) -> Result<Vec<Option<Window>>> {
        let mut latest = vec![None; targets.len()];
        let mut stable: Option<(Vec<Option<String>>, Instant)> = None;
        loop {
            let matches = Self::unique_group_matches(targets, &self.windows()?, used);
            if matches.iter().all(Option::is_some) {
                let addresses = matches
                    .iter()
                    .map(|candidate| candidate.as_ref().map(|window| window.address.clone()))
                    .collect::<Vec<_>>();
                match &stable {
                    Some((previous, since)) if *previous == addresses => {
                        if since.elapsed() >= Duration::from_millis(300) {
                            return Ok(matches);
                        }
                    }
                    _ => stable = Some((addresses, Instant::now())),
                }
            } else {
                stable = None;
            }
            latest = matches;
            if Instant::now() >= deadline {
                return Ok(latest);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn launch_browser_windows(
        &self,
        launches: &[(usize, Vec<String>)],
        saved: &[Window],
        used: &HashSet<String>,
    ) -> Result<Vec<Option<Window>>> {
        let mut claimed = used.clone();
        let mut matches = Vec::with_capacity(launches.len());
        // Each window gets up to GROUP_WAIT, but the whole browser restore is
        // bounded so one unresponsive browser cannot stall thaw for 5 s × N.
        let overall = Instant::now() + BROWSER_RESTORE_BUDGET;
        for (index, argv) in launches {
            if Instant::now() >= overall {
                // Budget spent: don't launch windows we can no longer place;
                // they are reported as not restored instead.
                matches.push(None);
                continue;
            }
            let target = saved.get(*index).context("missing saved browser window")?;
            let (bundle, args) = argv.split_first().context("missing saved browser bundle")?;
            let exe = target
                .cmd
                .as_deref()
                .and_then(|cmd| cmd.first())
                .map(String::as_str)
                .context("missing saved browser executable")?;
            ensure!(
                bundle_path(exe) == Some(bundle.as_str()) && Path::new(exe).is_file(),
                "saved browser executable does not match bundle"
            );
            // Each saved window remains an independent `--new-window` request.
            launch::browser_window(bundle, exe, args)?;
            let deadline = (Instant::now() + GROUP_WAIT).min(overall);
            let matched = self
                .wait_for_group_until(&[target], &claimed, deadline)?
                .into_iter()
                .next()
                .unwrap_or(None);
            if let Some(window) = &matched {
                claimed.insert(window.address.clone());
            }
            matches.push(matched);
        }
        Ok(matches)
    }

    fn launch_group(
        &self,
        argv: &[String],
        targets: &[&Window],
        used: &HashSet<String>,
    ) -> Result<Vec<Option<Window>>> {
        let (bundle, args) = argv.split_first().context("missing saved app bundle")?;
        let document_paths = targets
            .iter()
            .filter_map(|target| target.document_path.as_deref())
            .collect::<std::collections::BTreeSet<_>>();
        if !document_paths.is_empty() {
            // Opening named documents works whether the app is running or not.
            // Launch Services reuses an existing instance, avoiding duplicates,
            // while a fresh instance receives the documents rather than relying
            // on its optional state-restoration preference.
            let was_running = launch::is_running(bundle)?;
            launch::documents(bundle, &document_paths.into_iter().collect::<Vec<_>>())?;
            if !was_running && targets.iter().any(|target| target.document_path.is_none()) {
                // Keep the legacy bare-app launch for other windows in a mixed
                // group. It is not used for document-backed-only restores.
                let _pid = launch::application(bundle, args)?;
            }
            return self.wait_for_group(targets, used);
        }
        if launch::is_running(bundle)? {
            // Do not ask a running non-browser app to open a replacement window:
            // its absence is reported below rather than producing a duplicate.
            return self.wait_for_group(targets, used);
        }
        // Default Launch Services semantics reuse an existing app. That lets the
        // app restore its own saved windows instead of manufacturing a second
        // process for every missing window.
        let _pid = launch::application(bundle, args)?;
        self.wait_for_group(targets, used)
    }

    fn require_accessibility(&self, prompt: bool) -> Result<()> {
        let trusted = if prompt {
            let key = unsafe { kAXTrustedCheckOptionPrompt }.cast();
            let val = unsafe { kCFBooleanTrue }.cast();
            // Both key and value are static; the dictionary need not retain them.
            let opts = Owned::new(
                unsafe { CFDictionaryCreate(null(), &key, &val, 1, null(), null()) }.cast(),
            );
            unsafe { AXIsProcessTrustedWithOptions(opts.as_ref().map_or(null(), |v| v.0.cast())) }
        } else {
            unsafe { AXIsProcessTrusted() }
        };
        ensure!(trusted, ACCESSIBILITY_GUIDANCE);
        Ok(())
    }

    pub fn prepare_capture(&self, prompt: bool) -> Result<()> {
        self.require_accessibility(prompt)
    }

    pub fn prepare_restore(&self) -> Result<()> {
        self.require_accessibility(true)
    }

    fn remapped_placement<'a>(
        &self,
        target: &Window,
        displays: &[Display<'a>],
    ) -> Result<geometry::Remapped<'a>> {
        geometry::remap(
            &target.monitor_name,
            saved_display_frame(target),
            target.at,
            target.size,
            displays,
        )
        .context("could not map placement to a visible macOS display")
    }

    fn place_target(&self, target: &Window, live: &Window, displays: &[Display<'_>]) -> Result<()> {
        let placement = self.remapped_placement(target, displays)?;
        if !placement.reasons.is_empty() {
            let reasons = placement
                .reasons
                .iter()
                .map(|reason| remap_reason(*reason))
                .collect::<Vec<_>>()
                .join(", ");
            eprintln!(
                "{}: adjusted placement on {} ({reasons})",
                target.class, placement.display
            );
        }
        self.place_window(target, live, Some(placement.at), placement.size)
    }

    pub fn build_thaw_plan(&self, saved: &[Window]) -> Result<DesktopPlan> {
        let live = self.windows()?;
        Ok(planning::plan(saved, live, |w| {
            Self::launch_argv(w).map_err(|e| e.to_string())
        }))
    }

    pub fn execute_thaw(&self, plan: DesktopPlan) -> Result<(usize, usize, Vec<String>)> {
        let DesktopPlan {
            saved,
            baseline: live,
            decisions,
        } = plan;
        let main = unsafe { CGMainDisplayID() };
        let display_frames = displays()?
            .into_iter()
            .map(|(id, rect)| (monitor_name(id), frame_for(rect), id == main))
            .collect::<Vec<_>>();
        let visible_displays = display_frames
            .iter()
            .map(|(name, frame, primary)| Display {
                name,
                frame: *frame,
                primary: *primary,
            })
            .collect::<Vec<_>>();
        let mut used = live
            .iter()
            .map(|window| window.address.clone())
            .collect::<HashSet<_>>();
        let (mut open, mut launched, mut failures) = (0, 0, Vec::new());
        let mut launches = BTreeMap::<String, Vec<(usize, Vec<String>)>>::new();

        for (index, decision) in decisions.into_iter().enumerate() {
            let target = &saved[index];
            match decision {
                Decision::Skip(reason) => failures.push(format!("{}: {reason}", target.class)),
                Decision::Retain(index) => {
                    match self.place_target(target, &live[index], &visible_displays) {
                        Ok(()) => open += 1,
                        Err(error) => failures.push(format!("{}: {error:#}", target.class)),
                    }
                }
                Decision::Launch(argv) => {
                    let key = Self::launch_group_key(target, &argv);
                    launches.entry(key).or_default().push((index, argv));
                }
            }
        }

        for (_, entries) in launches {
            let indexes = entries.iter().map(|(index, _)| *index).collect::<Vec<_>>();
            let targets = indexes
                .iter()
                .map(|index| &saved[*index])
                .collect::<Vec<_>>();
            let browser_profile = entries.iter().all(|(index, argv)| {
                saved[*index].extra.contains_key("browser_root")
                    && argv.iter().any(|argument| argument == "--new-window")
            });
            let launch_result = if browser_profile {
                planning::browser_window_launches(entries.clone())
                    .map_err(anyhow::Error::msg)
                    .and_then(|browser| self.launch_browser_windows(&browser, &saved, &used))
            } else {
                let argv = entries
                    .iter()
                    .max_by_key(|(_, argv)| argv.len())
                    .map(|(_, argv)| argv)
                    .expect("nonempty launch group");
                self.launch_group(argv, &targets, &used)
            };
            match launch_result {
                Ok(matches) => {
                    for (index, matched) in indexes.into_iter().zip(matches) {
                        let target = &saved[index];
                        let Some(matched) = matched else {
                            failures.push(format!(
                                "{}: not restored: app did not reopen this window in time",
                                target.class
                            ));
                            continue;
                        };
                        if !used.insert(matched.address.clone()) {
                            failures.push(format!(
                                "{}: window already known before restore",
                                target.class
                            ));
                            continue;
                        }
                        match self.place_target(target, &matched, &visible_displays) {
                            Ok(()) => launched += 1,
                            Err(error) => failures.push(format!("{}: {error:#}", target.class)),
                        }
                    }
                }
                Err(error) => {
                    for index in indexes {
                        failures.push(format!("{}: {error:#}", saved[index].class));
                    }
                }
            }
        }
        Ok((open, launched, failures))
    }

    fn place_window(
        &self,
        target: &Window,
        live: &Window,
        pos: Option<[i32; 2]>,
        size: [i32; 2],
    ) -> Result<()> {
        ensure!(
            !live.title.trim().is_empty(),
            "skipped window without a readable title"
        );
        let pid = i32::try_from(live.pid)?;
        ensure!(
            proc_path(pid).as_deref()
                == live
                    .cmd
                    .as_ref()
                    .and_then(|args| args.first().map(String::as_str)),
            "app is no longer running"
        );
        let app = Owned::new(unsafe { AXUIElementCreateApplication(pid) })
            .context("could not open Accessibility application")?;
        let list =
            ax_attr(app.0, "AXWindows").context("could not inspect Accessibility windows")?;
        // Geometry identifies a particular instance when an app owns multiple
        // windows with the same title. A captured document path is also part of
        // the identity, so swapped CoreGraphics enumeration cannot move the
        // wrong same-title document.
        let mut matched = array_values(&list).filter(|&ax| {
            ax_text(ax, "AXTitle").as_deref() == Some(&live.title)
                && ax_standard(ax)
                && ax_matches_rect(ax, rect_for(live))
                && planning::placement_document_matches(
                    target,
                    live,
                    ax_document_path(ax).as_deref(),
                )
        });
        let element = matched
            .next()
            .context("no Accessibility window with the saved identity and geometry")?;
        ensure!(
            matched.next().is_none(),
            "skipped ambiguous Accessibility window identity and geometry"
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
                let ax_window = trusted.then(|| ax_window_for_rect(pid, rect)).flatten();
                let title = ax_window
                    .as_ref()
                    .map(|window| window.title.clone())
                    .or_else(|| as_string(get(unsafe { kCGWindowName })))
                    .unwrap_or_default();
                let monitor = displays
                    .iter()
                    .enumerate()
                    .max_by(|(_, (_, a)), (_, (_, b))| {
                        overlap(rect, *a).total_cmp(&overlap(rect, *b))
                    });
                let window_frame = frame_for(rect);
                let mut extra = std::collections::BTreeMap::new();
                if let Some((_, (_, display))) = monitor {
                    extra.insert(
                        DISPLAY_FRAME.into(),
                        display_frame_value(frame_for(*display)),
                    );
                }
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
                    at: [window_frame.x, window_frame.y],
                    size: [window_frame.width, window_frame.height],
                    monitor: monitor.map_or(-1, |(i, _)| i as i32),
                    monitor_name: monitor
                        .map_or_else(String::new, |(_, (id, _))| monitor_name(*id)),
                    cmd: Some(vec![exe.to_owned()]),
                    document_path: ax_window.and_then(|window| window.document_path),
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
        // The CLI prompts before an interactive freeze; this non-prompt check
        // also protects direct Backend callers and autosave.
        self.prepare_capture(false)?;
        let mut windows = self.windows()?;
        let skipped = windows
            .iter()
            .filter(|window| window.title.trim().is_empty())
            .count();
        windows.retain(|window| !window.title.trim().is_empty());
        if skipped != 0 {
            eprintln!("macOS capture: skipped {skipped} window(s) without a readable title");
        }
        ensure!(
            !windows.is_empty() || skipped == 0,
            "no macOS windows with readable titles"
        );
        freeze_thaw_desktop::capture_browser_tabs(&mut windows);
        Ok(windows)
    }

    fn launch(&self, w: &Window) -> Result<Option<Window>> {
        let argv = Self::launch_argv(w)?;
        Ok(self
            .launch_group(&argv, &[w], &HashSet::new())?
            .into_iter()
            .next()
            .flatten())
    }

    fn place(&self, address: &str, placement: Placement<'_>) -> Result<()> {
        self.prepare_restore()?;
        let w = self
            .windows()?
            .into_iter()
            .find(|w| w.address == address)
            .context("window is not visible in the current Space")?;
        match placement {
            Placement::Geometry { at, size } => self.place_window(&w, &w, Some(at), size),
            Placement::Resize(size) => self.place_window(&w, &w, None, size),
            _ => bail!("macOS does not support tiling, docking, or Spaces placement"),
        }
    }
}
