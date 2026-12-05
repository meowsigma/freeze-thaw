use super::{browser_root, exe_key, identity};
use anyhow::{Context, Result, bail};
use freeze_thaw_core::{
    backend::{Backend, Placement},
    model::{Monitor, Window, Workspace},
    thaw::{Decision, DesktopPlan},
};
use serde_json::json;
use std::{
    collections::HashSet,
    env, io,
    mem::size_of,
    path::Path,
    process::Command,
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Wdk::System::Threading::NtQueryInformationProcess,
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LocalFree, RECT, UNICODE_STRING},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::{
                EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST,
                MONITORINFOEXW, MonitorFromRect, MonitorFromWindow,
            },
        },
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                SetThreadDpiAwarenessContext,
            },
            Shell::CommandLineToArgvW,
            WindowsAndMessaging::*,
        },
    },
};

pub struct Windows;

// Thread-local DPI context: all geometry is physical screen pixels. Restore the
// caller's context even when enumeration/placement fails.
struct Dpi(DPI_AWARENESS_CONTEXT);
impl Dpi {
    fn enter() -> Result<Self> {
        let old =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if old.is_null() {
            return Err(io::Error::last_os_error()).context("setting per-monitor DPI awareness");
        }
        Ok(Self(old))
    }
}
impl Drop for Dpi {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}
struct Process(HANDLE);
impl Drop for Process {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

struct LocalArgs(*mut *mut u16);
impl Drop for LocalArgs {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0.cast()) };
    }
}

fn monitor_info(handle: HMONITOR) -> Option<MONITORINFOEXW> {
    if handle.is_null() {
        return None;
    }
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    (unsafe { GetMonitorInfoW(handle, &mut info.monitorInfo) } != 0).then_some(info)
}

fn wide_text(slice: &[u16]) -> String {
    String::from_utf16_lossy(slice.split(|&ch| ch == 0).next().unwrap_or_default())
}

fn command_line(process: &Process) -> Option<Vec<String>> {
    // ProcessCommandLineInformation. Unlike reading another process's PEB,
    // the kernel copies a local UNICODE_STRING + text into this buffer.
    const PROCESS_COMMAND_LINE_INFORMATION: i32 = 60;
    let mut bytes = 0;
    unsafe {
        NtQueryInformationProcess(
            process.0,
            PROCESS_COMMAND_LINE_INFORMATION,
            null_mut(),
            0,
            &mut bytes,
        )
    };
    if !(size_of::<UNICODE_STRING>() as u32..=1024 * 1024).contains(&bytes) {
        return None;
    }
    // Keep the UNICODE_STRING naturally aligned.
    let mut buffer = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
    let capacity = bytes;
    let status = unsafe {
        NtQueryInformationProcess(
            process.0,
            PROCESS_COMMAND_LINE_INFORMATION,
            buffer.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        )
    };
    if status < 0 || bytes < size_of::<UNICODE_STRING>() as u32 || bytes > capacity {
        return None;
    }
    let command = unsafe { &*buffer.as_ptr().cast::<UNICODE_STRING>() };
    let offset = (command.Buffer as usize).checked_sub(buffer.as_ptr() as usize)?;
    let length = command.Length as usize;
    if !offset.is_multiple_of(2)
        || !length.is_multiple_of(2)
        || offset < size_of::<UNICODE_STRING>()
        || offset.checked_add(length)? > bytes as usize
    {
        return None;
    }
    let mut text = unsafe {
        std::slice::from_raw_parts(buffer.as_ptr().cast::<u16>().add(offset / 2), length / 2)
    }
    .to_vec();
    if text.is_empty() {
        return None;
    }
    text.push(0);
    let mut count = 0;
    let args = unsafe { CommandLineToArgvW(text.as_ptr(), &mut count) };
    if args.is_null() {
        return None;
    }
    let args = LocalArgs(args);
    if count <= 0 || count as usize > text.len() {
        return None;
    }
    let result = (0..count as usize)
        .map(|i| unsafe {
            // CommandLineToArgvW owns this NUL-terminated table until LocalFree.
            let arg = *args.0.add(i);
            let len = (0..).take_while(|&n| *arg.add(n) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(arg, len))
        })
        .collect();
    Some(result)
}

fn window_placement(hwnd: HWND) -> Option<WINDOWPLACEMENT> {
    let mut place = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    (unsafe { GetWindowPlacement(hwnd, &mut place) } != 0).then_some(place)
}

fn read_window(hwnd: HWND) -> Option<Window> {
    let style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    if unsafe { hwnd == GetShellWindow() || IsWindowVisible(hwnd) == 0 }
        || style & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) != 0
        || (style & WS_EX_APPWINDOW == 0 && !unsafe { GetWindow(hwnd, GW_OWNER) }.is_null())
    {
        return None;
    }
    let mut cloaked = 0u32;
    if unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        )
    } < 0
        || cloaked != 0
    {
        return None;
    }
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    if length == 0 {
        return None;
    }
    let mut title = vec![0u16; length as usize + 1];
    let read = unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), length + 1) };
    if read == 0 {
        return None;
    }
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let process = Process(handle);
    let mut exe = vec![0u16; 32768];
    let mut capacity = exe.len() as u32;
    if unsafe { QueryFullProcessImageNameW(process.0, 0, exe.as_mut_ptr(), &mut capacity) } == 0 {
        return None;
    }
    let exe = String::from_utf16_lossy(exe.get(..capacity as usize)?);
    if exe
        .rsplit(['/', '\\'])
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
    {
        return None;
    }
    let mut args = command_line(&process).unwrap_or_default();
    // argv[0] is process-controlled. Use the verified image path instead.
    if !args.is_empty() {
        args.remove(0);
    }
    let minimized = unsafe { IsIconic(hwnd) } != 0;
    let maximized = unsafe { IsZoomed(hwnd) } != 0;
    let monitor = monitor_info(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) });
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    let mut extra = std::collections::BTreeMap::from([
        ("win32_minimized".into(), json!(minimized)),
        ("win32_maximized".into(), json!(maximized)),
        (
            "win32_rect".into(),
            json!([rect.left, rect.top, rect.right, rect.bottom]),
        ),
    ]);
    if (minimized || maximized)
        && let Some(p) = window_placement(hwnd)
    {
        rect = p.rcNormalPosition;
        if let Some(info) = &monitor {
            let [x, y] = work_offset(info);
            rect.left += x;
            rect.right += x;
            rect.top += y;
            rect.bottom += y;
        }
    }
    if let Some(root) = browser_root(&exe) {
        let custom = args
            .iter()
            .enumerate()
            .find_map(|(i, a)| match a.as_str() {
                "--user-data-dir" => args.get(i + 1).map(String::as_str),
                _ => a.strip_prefix("--user-data-dir="),
            })
            .filter(|p| Path::new(p).is_absolute());
        let root = custom
            .map(std::path::PathBuf::from)
            .or_else(|| env::var_os("LOCALAPPDATA").map(|p| Path::new(&p).join(root)));
        if let Some(root) = root {
            extra.insert("browser_root".into(), json!(root));
        }
    }
    args.insert(0, exe.clone());
    Some(Window {
        class: exe_key(&exe),
        title: wide_text(&title),
        floating: true,
        at: [rect.left, rect.top],
        size: [rect.right - rect.left, rect.bottom - rect.top],
        address: (hwnd as usize).to_string(),
        workspace: 1,
        pid,
        monitor_name: monitor
            .as_ref()
            .map_or_else(String::new, |i| wide_text(&i.szDevice)),
        cmd: Some(args),
        extra,
        ..Window::default()
    })
}

fn work_offset(info: &MONITORINFOEXW) -> [i32; 2] {
    let m = &info.monitorInfo;
    [
        m.rcWork.left - m.rcMonitor.left,
        m.rcWork.top - m.rcMonitor.top,
    ]
}

unsafe extern "system" fn enum_window(hwnd: HWND, data: LPARAM) -> i32 {
    // EnumWindows invokes this synchronously with our live Vec pointer.
    unsafe { &mut *(data as *mut Vec<HWND>) }.push(hwnd);
    1
}

unsafe extern "system" fn enum_monitor(
    handle: HMONITOR,
    _: HDC,
    _: *mut RECT,
    data: LPARAM,
) -> i32 {
    unsafe { &mut *(data as *mut Vec<HMONITOR>) }.push(handle);
    1
}

fn handle(address: &str) -> Result<HWND> {
    let address = address.parse::<usize>().context("invalid HWND")?;
    let hwnd = address as HWND;
    anyhow::ensure!(unsafe { IsWindow(hwnd) } != 0, "window no longer exists");
    Ok(hwnd)
}

fn standard_launch_window(w: &Window) -> bool {
    let Ok(hwnd) = handle(&w.address) else {
        return false;
    };
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    style & (WS_CAPTION | WS_SYSMENU) == (WS_CAPTION | WS_SYSMENU)
        && unsafe { GetWindow(hwnd, GW_OWNER) }.is_null()
}

fn verify_identity(hwnd: HWND, entry: &Window) -> Result<()> {
    let current = read_window(hwnd).context("window is no longer eligible")?;
    anyhow::ensure!(
        current.pid == entry.pid && identity::same(entry, &current, exe_key),
        "window identity changed before placement"
    );
    Ok(())
}

fn set_position(hwnd: HWND, at: [i32; 2], size: [i32; 2]) -> Result<()> {
    anyhow::ensure!(size.into_iter().all(|side| side > 0), "invalid window size");
    if unsafe {
        SetWindowPos(
            hwnd,
            null_mut(),
            at[0],
            at[1],
            size[0],
            size[1],
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    } == 0
    {
        return Err(io::Error::last_os_error()).context("SetWindowPos");
    }
    Ok(())
}

impl Windows {
    fn launch_argv(w: &Window) -> Result<Vec<String>> {
        let (exe, args) = w
            .cmd
            .as_deref()
            .and_then(<[_]>::split_first)
            .context("no saved executable")?;
        let path = Path::new(exe);
        anyhow::ensure!(
            path.is_absolute()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe")),
            "expected an absolute .exe path"
        );
        anyhow::ensure!(path.is_file(), "saved executable not found");
        let mut argv = vec![exe.clone()];
        argv.extend(freeze_thaw_desktop::browser_args(w).unwrap_or_else(|| args.to_vec()));
        Ok(argv)
    }
    fn launch_planned(&self, w: &Window, argv: &[String]) -> Result<Option<Window>> {
        let exe = &argv[0];
        let prior = self
            .windows()?
            .into_iter()
            .map(|w| w.address)
            .collect::<HashSet<_>>();
        let mut child = Command::new(exe)
            .args(&argv[1..])
            .spawn()
            .with_context(|| format!("launching {exe}"))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut stable = None;
        while Instant::now() < deadline {
            if child.try_wait()?.is_some() {
                return Ok(None);
            }
            let windows = self.windows()?;
            let candidate = identity::launch_candidate(w, windows, child.id(), &prior, exe_key)
                .map_err(anyhow::Error::msg)?;
            if let Some(candidate) = candidate.filter(standard_launch_window) {
                let (address, since) =
                    stable.get_or_insert_with(|| (candidate.address.clone(), Instant::now()));
                if *address != candidate.address {
                    stable = Some((candidate.address.clone(), Instant::now()));
                } else if since.elapsed() >= Duration::from_millis(300)
                    && child.try_wait()?.is_none()
                {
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
        Ok(())
    }
    pub fn build_thaw_plan(&self, saved: &[Window]) -> Result<DesktopPlan> {
        let live = self.windows()?;
        Ok(identity::plan(saved, live, exe_key, |w| {
            Self::launch_argv(w).map_err(|e| e.to_string())
        }))
    }
    pub fn execute_thaw(&self, plan: DesktopPlan) -> Result<(usize, usize, Vec<String>)> {
        let DesktopPlan {
            saved,
            baseline: live,
            decisions,
        } = plan;
        let mut open = 0;
        let mut reopened = 0;
        let mut failures = Vec::new();
        let mut used = live
            .iter()
            .map(|w| w.address.clone())
            .collect::<HashSet<_>>();
        for (w, decision) in saved.iter().zip(decisions) {
            let result = (|| -> Result<()> {
                let entry = match decision {
                    Decision::Skip(reason) => bail!("{reason}"),
                    Decision::Retain(i) => {
                        open += 1;
                        live[i].clone()
                    }
                    Decision::Launch(argv) => {
                        let fresh = self
                            .launch_planned(w, &argv)?
                            .context("could not identify a newly launched window")?;
                        anyhow::ensure!(
                            used.insert(fresh.address.clone()),
                            "window already known before launch"
                        );
                        reopened += 1;
                        fresh
                    }
                };
                self.restore_placement(w, &entry)
            })();
            if let Err(error) = result {
                failures.push(format!("{}: {error:#}", w.class));
            }
        }
        Ok((open, reopened, failures))
    }

    fn restore_placement(&self, target: &Window, entry: &Window) -> Result<()> {
        let _dpi = Dpi::enter()?;
        let hwnd = handle(&entry.address)?;
        let [x, y] = target.at;
        let [width, height] = target.size;
        anyhow::ensure!(width > 0 && height > 0, "invalid window size");
        let mut rect = RECT {
            left: x,
            top: y,
            right: x.saturating_add(width),
            bottom: y.saturating_add(height),
        };
        let info = monitor_info(unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) })
            .context("no display monitor")?;
        let work = &info.monitorInfo.rcWork;
        // If that display/geometry disappeared, keep at least the top-left
        // usable instead of positioning the app outside the current desktop.
        if x < work.left || x >= work.right || y < work.top || y >= work.bottom {
            rect.left = work.left;
            rect.top = work.top;
            rect.right = rect.left.saturating_add(width);
            rect.bottom = rect.top.saturating_add(height);
        }
        let [dx, dy] = work_offset(&info);
        let minimized = target
            .extra
            .get("win32_minimized")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let maximized = target
            .extra
            .get("win32_maximized")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut placement = window_placement(hwnd).context("GetWindowPlacement")?;
        placement.flags = 0;
        placement.showCmd = if minimized {
            SW_SHOWMINNOACTIVE
        } else if maximized {
            SW_SHOWMAXIMIZED
        } else {
            SW_SHOWNOACTIVATE
        } as u32;
        placement.rcNormalPosition = RECT {
            left: rect.left - dx,
            top: rect.top - dy,
            right: rect.right - dx,
            bottom: rect.bottom - dy,
        };
        verify_identity(hwnd, entry)?;
        if unsafe { SetWindowPlacement(hwnd, &placement) } == 0 {
            return Err(io::Error::last_os_error()).context("SetWindowPlacement");
        }
        if !minimized && !maximized {
            verify_identity(hwnd, entry)?;
            set_position(hwnd, [rect.left, rect.top], target.size)?;
        }
        Ok(())
    }
}

impl Backend for Windows {
    fn windows(&self) -> Result<Vec<Window>> {
        let _dpi = Dpi::enter()?;
        let mut handles = Vec::<HWND>::new();
        if unsafe {
            EnumWindows(
                Some(enum_window),
                (&mut handles as *mut Vec<HWND>) as LPARAM,
            )
        } == 0
        {
            return Err(io::Error::last_os_error()).context("EnumWindows");
        }
        let monitors = self.monitors()?;
        Ok(handles
            .into_iter()
            .filter_map(read_window)
            .map(|mut w| {
                w.monitor = monitors
                    .iter()
                    .find(|m| m.name == w.monitor_name)
                    .map_or(-1, |m| m.id);
                w
            })
            .collect())
    }

    fn monitors(&self) -> Result<Vec<Monitor>> {
        let _dpi = Dpi::enter()?;
        let focus = unsafe { MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST) };
        let mut handles = Vec::<HMONITOR>::new();
        if unsafe {
            EnumDisplayMonitors(
                null_mut(),
                null(),
                Some(enum_monitor),
                (&mut handles as *mut Vec<HMONITOR>) as LPARAM,
            )
        } == 0
        {
            return Err(io::Error::last_os_error()).context("EnumDisplayMonitors");
        }
        let mut list = handles
            .into_iter()
            .filter_map(|m| Some((monitor_info(m)?, m == focus)))
            .collect::<Vec<_>>();
        list.sort_by_key(|(info, _)| wide_text(&info.szDevice));
        Ok(list
            .into_iter()
            .enumerate()
            .map(|(id, (info, focused))| {
                let name = wide_text(&info.szDevice);
                Monitor {
                    id: id as i32,
                    x: info.monitorInfo.rcMonitor.left,
                    y: info.monitorInfo.rcMonitor.top,
                    focused,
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
        bail!("Windows virtual desktops are not supported")
    }

    fn capture(&self, _: &Path, scope: &[i32]) -> Result<Vec<Window>> {
        anyhow::ensure!(
            scope.is_empty(),
            "Windows virtual desktops are not supported (--ws)"
        );
        let mut windows = self.windows()?;
        freeze_thaw_desktop::capture_browser_tabs(&mut windows);
        Ok(windows)
    }

    fn launch(&self, w: &Window) -> Result<Option<Window>> {
        self.launch_planned(w, &Self::launch_argv(w)?)
    }

    fn place(&self, address: &str, placement: Placement<'_>) -> Result<()> {
        let _dpi = Dpi::enter()?;
        let hwnd = handle(address)?;
        match placement {
            Placement::Geometry { at, size } => set_position(hwnd, at, size),
            Placement::Resize(size) => {
                let mut rect = RECT::default();
                if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
                    return Err(io::Error::last_os_error()).context("GetWindowRect");
                }
                set_position(hwnd, [rect.left, rect.top], size)
            }
            _ => bail!("Windows does not support tiling, docking, or virtual desktop placement"),
        }
    }
}
