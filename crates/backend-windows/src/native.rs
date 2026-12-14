use super::{
    browser_root, exe_key,
    geometry::{self, MonitorGeometry, Rect as LayoutRect},
    identity,
};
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
    process::{Command, Stdio},
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Wdk::System::Threading::NtQueryInformationProcess,
    Win32::{
        Foundation::{
            CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, HWND, INVALID_HANDLE_VALUE, LPARAM,
            LocalFree, RECT, SetHandleInformation, UNICODE_STRING,
        },
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::{
                EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST,
                MONITORINFOEXW, MonitorFromWindow,
            },
        },
        System::{
            Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
            Threading::{
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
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

const WINDOW_MESSAGE_TIMEOUT_MS: u32 = 250;
const RESTORE_WINDOW_TIMEOUT: Duration = Duration::from_secs(10);
const PLACEMENT_CONFIRM_TIMEOUT: Duration = Duration::from_secs(2);

fn trace_restore(message: impl std::fmt::Display) {
    if env::var_os("FREEZE_THAW_TRACE_RESTORE").is_some() {
        eprintln!("freeze-thaw[win32]: {message}");
    }
}

fn ensure_deadline(deadline: Instant, step: &str) -> Result<()> {
    anyhow::ensure!(
        Instant::now() < deadline,
        "skipped: not responding (per-window deadline exceeded before {step})"
    );
    Ok(())
}

fn ensure_responsive(hwnd: HWND) -> Result<()> {
    anyhow::ensure!(
        unsafe { IsHungAppWindow(hwnd) } == 0,
        "skipped: not responding"
    );
    Ok(())
}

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

/// WM_GETTEXT is one of the cross-process window messages that can wait for an
/// application's UI thread. Never use GetWindowText* here: a wedged target
/// must turn into a skipped window rather than wedge capture or thaw.
fn title(hwnd: HWND) -> Result<Option<String>> {
    trace_restore(format_args!("read title for HWND {hwnd:?}"));
    ensure_responsive(hwnd)?;
    let flags = SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT;
    let mut result = 0usize;
    if unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_GETTEXTLENGTH,
            0,
            0,
            flags,
            WINDOW_MESSAGE_TIMEOUT_MS,
            &mut result,
        )
    } == 0
    {
        return Err(io::Error::last_os_error())
            .context("skipped: not responding while reading title");
    }
    let length = result;
    if length == 0 || length > 32_768 {
        return Ok(None);
    }
    let mut buffer = vec![0u16; length + 1];
    let mut copied = 0usize;
    if unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_GETTEXT,
            buffer.len(),
            buffer.as_mut_ptr() as LPARAM,
            flags,
            WINDOW_MESSAGE_TIMEOUT_MS,
            &mut copied,
        )
    } == 0
    {
        return Err(io::Error::last_os_error())
            .context("skipped: not responding while reading title");
    }
    let text = wide_text(&buffer);
    Ok((!text.trim().is_empty()).then_some(text))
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
    if unsafe { IsHungAppWindow(hwnd) } != 0 {
        trace_restore(format_args!(
            "skip HWND {hwnd:?}: not responding before GetWindowPlacement"
        ));
        return None;
    }
    let mut place = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    (unsafe { GetWindowPlacement(hwnd, &mut place) } != 0).then_some(place)
}

fn read_window(hwnd: HWND) -> Result<Option<Window>> {
    let style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    if unsafe { hwnd == GetShellWindow() || IsWindowVisible(hwnd) == 0 }
        || style & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) != 0
        || (style & WS_EX_APPWINDOW == 0 && !unsafe { GetWindow(hwnd, GW_OWNER) }.is_null())
    {
        return Ok(None);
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
        return Ok(None);
    }
    let Some(title) = title(hwnd)? else {
        return Ok(None);
    };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Ok(None);
    }
    let process = Process(handle);
    let mut exe = vec![0u16; 32768];
    let mut capacity = exe.len() as u32;
    if unsafe { QueryFullProcessImageNameW(process.0, 0, exe.as_mut_ptr(), &mut capacity) } == 0 {
        return Ok(None);
    }
    let Some(exe) = exe.get(..capacity as usize).map(String::from_utf16_lossy) else {
        return Ok(None);
    };
    if exe
        .rsplit(['/', '\\'])
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("ApplicationFrameHost.exe"))
    {
        return Ok(None);
    }
    let Some(args) = identity::capture_argv(&exe, command_line(&process).unwrap_or_default())
    else {
        trace_restore(format_args!(
            "skip HWND {hwnd:?} ({exe}): COM-server command line"
        ));
        return Ok(None);
    };
    let minimized = unsafe { IsIconic(hwnd) } != 0;
    let maximized = unsafe { IsZoomed(hwnd) } != 0;
    let monitor = monitor_info(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) });
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return Ok(None);
    }
    let mut extra = std::collections::BTreeMap::from([
        ("win32_minimized".into(), json!(minimized)),
        ("win32_maximized".into(), json!(maximized)),
        (
            "win32_rect".into(),
            json!([rect.left, rect.top, rect.right, rect.bottom]),
        ),
    ]);
    if let Some(info) = &monitor {
        let monitor = &info.monitorInfo.rcMonitor;
        extra.insert(
            "win32_monitor_rect".into(),
            json!([monitor.left, monitor.top, monitor.right, monitor.bottom]),
        );
    }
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
    Ok(Some(Window {
        class: exe_key(&exe),
        title,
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
    }))
}

fn work_offset(info: &MONITORINFOEXW) -> [i32; 2] {
    let m = &info.monitorInfo;
    [
        m.rcWork.left - m.rcMonitor.left,
        m.rcWork.top - m.rcMonitor.top,
    ]
}

fn layout_rect(rect: &RECT) -> LayoutRect {
    LayoutRect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

fn saved_monitor_rect(target: &Window) -> Option<LayoutRect> {
    let values = target.extra.get("win32_monitor_rect")?.as_array()?;
    if values.len() != 4 {
        return None;
    }
    let value = |index: usize| {
        values[index]
            .as_i64()
            .and_then(|value| i32::try_from(value).ok())
    };
    Some(LayoutRect {
        left: value(0)?,
        top: value(1)?,
        right: value(2)?,
        bottom: value(3)?,
    })
}

fn current_monitor_geometries() -> Result<Vec<MonitorGeometry>> {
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
    let monitors = handles
        .into_iter()
        .filter_map(monitor_info)
        .map(|info| MonitorGeometry {
            name: wide_text(&info.szDevice),
            bounds: layout_rect(&info.monitorInfo.rcMonitor),
            work: layout_rect(&info.monitorInfo.rcWork),
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(!monitors.is_empty(), "no display monitor");
    Ok(monitors)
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

fn executable_for_window(hwnd: HWND) -> Option<String> {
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
    exe.get(..capacity as usize).map(String::from_utf16_lossy)
}

fn standard_launch_window(w: &Window) -> bool {
    let Ok(hwnd) = handle(&w.address) else {
        return false;
    };
    if unsafe { IsHungAppWindow(hwnd) } != 0 {
        return false;
    }
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    style & (WS_CAPTION | WS_SYSMENU) == (WS_CAPTION | WS_SYSMENU)
        && unsafe { GetWindow(hwnd, GW_OWNER) }.is_null()
}

fn verify_identity(hwnd: HWND, entry: &Window) -> Result<()> {
    ensure_responsive(hwnd)?;
    let current = read_window(hwnd)?.context("window is no longer eligible")?;
    anyhow::ensure!(
        current.pid == entry.pid && identity::same(entry, &current, exe_key),
        "window identity changed before placement"
    );
    Ok(())
}

fn show_window_async(
    hwnd: HWND,
    command: SHOW_WINDOW_CMD,
    deadline: Instant,
    step: &str,
) -> Result<()> {
    ensure_deadline(deadline, step)?;
    ensure_responsive(hwnd)?;
    // This queues the state change to another application's UI thread instead
    // of synchronously waiting on it. Its return reports prior visibility, not
    // success, so final success is established by confirm_placement below.
    let was_visible = unsafe { ShowWindowAsync(hwnd, command) } != 0;
    trace_restore(format_args!(
        "{step} asynchronously for HWND {hwnd:?} (previously {})",
        if was_visible { "visible" } else { "hidden" }
    ));
    Ok(())
}

fn set_position(hwnd: HWND, at: [i32; 2], size: [i32; 2], deadline: Instant) -> Result<()> {
    ensure_deadline(deadline, "SetWindowPos")?;
    ensure_responsive(hwnd)?;
    anyhow::ensure!(size.into_iter().all(|side| side > 0), "invalid window size");
    trace_restore(format_args!(
        "SetWindowPos asynchronously for HWND {hwnd:?} at {at:?} size {size:?}"
    ));
    if unsafe {
        SetWindowPos(
            hwnd,
            null_mut(),
            at[0],
            at[1],
            size[0],
            size[1],
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSENDCHANGING | SWP_ASYNCWINDOWPOS,
        )
    } == 0
    {
        return Err(io::Error::last_os_error()).context("SetWindowPos");
    }
    Ok(())
}

fn normal_rect_on_screen(hwnd: HWND, placement: &WINDOWPLACEMENT) -> LayoutRect {
    let mut rect = layout_rect(&placement.rcNormalPosition);
    if let Some(info) = monitor_info(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }) {
        let [x, y] = work_offset(&info);
        rect.left = rect.left.saturating_add(x);
        rect.right = rect.right.saturating_add(x);
        rect.top = rect.top.saturating_add(y);
        rect.bottom = rect.bottom.saturating_add(y);
    }
    rect
}

fn observed_show_state(hwnd: HWND, placement: &WINDOWPLACEMENT) -> geometry::ShowState {
    if unsafe { IsIconic(hwnd) } != 0
        || placement.showCmd == SW_SHOWMINIMIZED as u32
        || placement.showCmd == SW_SHOWMINNOACTIVE as u32
    {
        geometry::ShowState::Minimized
    } else if unsafe { IsZoomed(hwnd) } != 0 || placement.showCmd == SW_SHOWMAXIMIZED as u32 {
        geometry::ShowState::Maximized
    } else {
        geometry::ShowState::Normal
    }
}

fn confirm_placement(
    hwnd: HWND,
    expected: LayoutRect,
    expected_state: geometry::ShowState,
    deadline: Instant,
) -> Result<()> {
    let cap = Instant::now() + PLACEMENT_CONFIRM_TIMEOUT;
    let confirmation_deadline = if cap < deadline { cap } else { deadline };
    loop {
        ensure_deadline(deadline, "confirming placement")?;
        if unsafe { IsHungAppWindow(hwnd) } != 0 {
            bail!("placement not applied: window is not responding");
        }
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
            return Err(io::Error::last_os_error()).context("placement not applied: GetWindowRect");
        }
        let placement =
            window_placement(hwnd).context("placement not applied: GetWindowPlacement")?;
        let observed = geometry::PlacementObservation {
            rect: layout_rect(&rect),
            normal_rect: normal_rect_on_screen(hwnd, &placement),
            show_state: observed_show_state(hwnd, &placement),
        };
        trace_restore(format_args!(
            "confirm placement for HWND {hwnd:?}: rect {:?}, normal {:?}, showCmd {}",
            observed.rect, observed.normal_rect, placement.showCmd
        ));
        if geometry::placement_applied(expected, expected_state, observed) {
            return Ok(());
        }
        if Instant::now() >= confirmation_deadline {
            bail!(
                "placement not applied within {} ms",
                PLACEMENT_CONFIRM_TIMEOUT.as_millis()
            );
        }
        thread::sleep(Duration::from_millis(50));
    }
}

impl Windows {
    /// Prevent GUI children from retaining redirected CLI pipes.
    ///
    /// Rust's Windows `Command` starts a process with inheritable handles, so
    /// assigning null child stdio does not block unrelated inheritable handles
    /// received by this CLI from its parent. Clear the inherit bit before any
    /// backend can spawn an app; this protects normal app and browser launches.
    pub fn prevent_stdio_handle_inheritance() -> Result<()> {
        for (name, standard_handle) in [
            ("stdin", STD_INPUT_HANDLE),
            ("stdout", STD_OUTPUT_HANDLE),
            ("stderr", STD_ERROR_HANDLE),
        ] {
            let handle = unsafe { GetStdHandle(standard_handle) };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                continue;
            }
            if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
                return Err(io::Error::last_os_error())
                    .with_context(|| format!("preventing {name} handle inheritance"));
            }
        }
        Ok(())
    }

    fn launch_argv(w: &Window) -> Result<Vec<String>> {
        let (exe, args) = w
            .cmd
            .as_deref()
            .and_then(<[_]>::split_first)
            .context("no saved executable")?;
        if let Some(server_switch) = identity::com_server_switch(args) {
            bail!("skipped COM-server launch argument {server_switch}");
        }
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
        if browser_root(exe).is_some() {
            let browser = freeze_thaw_desktop::browser_args(w)
                .context("skipped browser window without saved tab evidence")?;
            argv.extend(browser);
        } else {
            argv.extend(args.iter().cloned());
        }
        Ok(argv)
    }
    fn launch_planned(
        &self,
        w: &Window,
        argv: &[String],
        deadline: Instant,
    ) -> Result<Option<Window>> {
        // The CLI does this at startup. Repeat it for direct Backend callers;
        // clearing the bit is idempotent and protects both app and browser paths.
        Self::prevent_stdio_handle_inheritance()?;
        ensure_deadline(deadline, "launch")?;
        let exe = &argv[0];
        let is_browser =
            browser_root(exe).is_some() && argv[1..].iter().any(|arg| arg == "--new-window");
        let prior = self
            .windows_until(Some(deadline))?
            .into_iter()
            .map(|w| w.address)
            .collect::<HashSet<_>>();
        trace_restore(format_args!("launching {:?} for {:?}", exe, w.title));
        // Null stdio keeps the launched app detached from the CLI's standard
        // streams. The inheritable bit on the original parent streams was also
        // cleared before this call, so Rust's Windows process creation cannot
        // copy redirected PowerShell pipes through to GUI apps or browsers.
        let mut child = Command::new(exe)
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("launching {exe}"))?;
        let five_seconds = Instant::now() + Duration::from_secs(5);
        let launch_deadline = if five_seconds < deadline {
            five_seconds
        } else {
            deadline
        };
        let mut stable = None;
        let mut handoff_ok = false;
        while Instant::now() < launch_deadline {
            if !handoff_ok && let Some(status) = child.try_wait()? {
                if !is_browser || !status.success() {
                    return Ok(None);
                }
                // Chromium forwards `--new-window` to the running browser process
                // and exits 0 immediately; keep polling for the new HWND.
                handoff_ok = true;
            }
            let windows = self.windows_until(Some(launch_deadline))?;
            let candidate =
                identity::launch_candidate(w, windows, child.id(), &prior, is_browser, exe_key)
                    .map_err(anyhow::Error::msg)?;
            if let Some(candidate) = candidate.filter(standard_launch_window) {
                let (address, since) =
                    stable.get_or_insert_with(|| (candidate.address.clone(), Instant::now()));
                if *address != candidate.address {
                    stable = Some((candidate.address.clone(), Instant::now()));
                } else if since.elapsed() >= Duration::from_millis(300) {
                    if is_browser {
                        if !handoff_ok
                            && let Some(status) = child.try_wait()?
                            && !status.success()
                        {
                            return Ok(None);
                        }
                        return Ok(Some(candidate));
                    }
                    if child.try_wait()?.is_none() {
                        return Ok(Some(candidate));
                    }
                }
            } else {
                stable = None;
            }
            thread::sleep(Duration::from_millis(100));
        }
        ensure_deadline(deadline, "launch polling")?;
        Ok(None)
    }

    fn windows_until(&self, deadline: Option<Instant>) -> Result<Vec<Window>> {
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
        let mut windows = Vec::new();
        for hwnd in handles {
            if let Some(deadline) = deadline {
                ensure_deadline(deadline, "enumerating windows")?;
            }
            match read_window(hwnd) {
                Ok(Some(mut window)) => {
                    window.monitor = monitors
                        .iter()
                        .find(|monitor| monitor.name == window.monitor_name)
                        .map_or(-1, |monitor| monitor.id);
                    windows.push(window);
                }
                Ok(None) => {}
                Err(error) => trace_restore(format_args!(
                    "skip HWND {hwnd:?} during enumeration: {error:#}"
                )),
            }
        }
        Ok(windows)
    }

    fn hung_executable_keys(&self) -> Result<HashSet<String>> {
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
        Ok(handles
            .into_iter()
            .filter(|hwnd| unsafe { IsHungAppWindow(*hwnd) } != 0)
            .filter_map(|hwnd| {
                let exe = executable_for_window(hwnd)?;
                trace_restore(format_args!("hung HWND {hwnd:?}: skip executable {exe:?}"));
                Some(exe_key(&exe))
            })
            .collect())
    }

    pub fn prepare_restore(&self) -> Result<()> {
        Ok(())
    }
    pub fn build_thaw_plan(&self, saved: &[Window]) -> Result<DesktopPlan> {
        let live = self.windows()?;
        let hung_executables = self.hung_executable_keys()?;
        let mut plan = identity::plan(saved, live, exe_key, |w| {
            Self::launch_argv(w).map_err(|e| e.to_string())
        });
        for (target, decision) in plan.saved.iter().zip(&mut plan.decisions) {
            if matches!(&*decision, Decision::Launch(_))
                && hung_executables.contains(&exe_key(&target.class))
            {
                *decision = Decision::Skip(
                    "skipped: not responding (a hung window with this executable is present)"
                        .into(),
                );
                continue;
            }
            if let Some((_, args)) = target.cmd.as_deref().and_then(<[_]>::split_first)
                && let Some(server_switch) = identity::com_server_switch(args)
            {
                *decision = Decision::Skip(format!(
                    "skipped COM-server launch argument {server_switch}"
                ));
            }
        }
        Ok(plan)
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
            let deadline = Instant::now() + RESTORE_WINDOW_TIMEOUT;
            trace_restore(format_args!("restore start {:?}: {:?}", w.class, w.title));
            let result = (|| -> Result<()> {
                let (entry, was_launch) = match decision {
                    Decision::Skip(reason) => bail!("{reason}"),
                    Decision::Retain(i) => (live[i].clone(), false),
                    Decision::Launch(argv) => {
                        let fresh = self
                            .launch_planned(w, &argv, deadline)?
                            .context("could not identify a newly launched window")?;
                        anyhow::ensure!(
                            used.insert(fresh.address.clone()),
                            "window already known before launch"
                        );
                        (fresh, true)
                    }
                };
                self.restore_placement(w, &entry, deadline)?;
                if was_launch {
                    reopened += 1;
                } else {
                    open += 1;
                }
                Ok(())
            })();
            if let Err(error) = result {
                trace_restore(format_args!("restore skipped {:?}: {error:#}", w.title));
                failures.push(format!("{}: {error:#}", w.class));
            }
        }
        Ok((open, reopened, failures))
    }

    fn restore_placement(&self, target: &Window, entry: &Window, deadline: Instant) -> Result<()> {
        let _dpi = Dpi::enter()?;
        ensure_deadline(deadline, "restore setup")?;
        let hwnd = handle(&entry.address)?;
        ensure_responsive(hwnd)?;
        let [x, y] = target.at;
        let [width, height] = target.size;
        anyhow::ensure!(width > 0 && height > 0, "invalid window size");
        let target_rect = LayoutRect {
            left: x,
            top: y,
            right: x.saturating_add(width),
            bottom: y.saturating_add(height),
        };
        let monitors = current_monitor_geometries()?;
        ensure_deadline(deadline, "resolving current monitors")?;
        let resolved = geometry::resolve_rect(
            target_rect,
            &target.monitor_name,
            saved_monitor_rect(target),
            &monitors,
        )
        .context("no display monitor")?;
        let monitor = &monitors[resolved.monitor_index];
        if resolved.used_fallback {
            eprintln!(
                "{}: saved monitor {:?} is unavailable; using {:?}",
                target.class, target.monitor_name, monitor.name
            );
        }
        if resolved.clamped {
            eprintln!(
                "{}: clamped restored rectangle on {:?} so its title bar stays reachable",
                target.class, monitor.name
            );
        }
        trace_restore(format_args!(
            "restore {:?} on {:?} at {:?}",
            target.title, monitor.name, resolved.rect
        ));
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
        let expected_state = if minimized {
            geometry::ShowState::Minimized
        } else if maximized {
            geometry::ShowState::Maximized
        } else {
            geometry::ShowState::Normal
        };
        verify_identity(hwnd, entry)?;
        // ShowWindowAsync and SWP_ASYNCWINDOWPOS only queue cross-process UI
        // work. They avoid waiting indefinitely on an application's UI thread
        // while placement is requested; confirm_placement establishes success.
        show_window_async(hwnd, SW_SHOWNOACTIVATE, deadline, "showing window")?;
        set_position(
            hwnd,
            [resolved.rect.left, resolved.rect.top],
            [resolved.rect.width(), resolved.rect.height()],
            deadline,
        )?;
        if minimized {
            show_window_async(hwnd, SW_SHOWMINNOACTIVE, deadline, "minimizing window")?;
        } else if maximized {
            show_window_async(hwnd, SW_SHOWMAXIMIZED, deadline, "maximizing window")?;
        }
        confirm_placement(hwnd, resolved.rect, expected_state, deadline)
    }
}

impl Backend for Windows {
    fn windows(&self) -> Result<Vec<Window>> {
        self.windows_until(None)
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
        anyhow::ensure!(
            !self.hung_executable_keys()?.contains(&exe_key(&w.class)),
            "skipped: not responding (a hung window with this executable is present)"
        );
        self.launch_planned(
            w,
            &Self::launch_argv(w)?,
            Instant::now() + RESTORE_WINDOW_TIMEOUT,
        )
    }

    fn place(&self, address: &str, placement: Placement<'_>) -> Result<()> {
        let _dpi = Dpi::enter()?;
        let deadline = Instant::now() + RESTORE_WINDOW_TIMEOUT;
        let hwnd = handle(address)?;
        ensure_responsive(hwnd)?;
        match placement {
            Placement::Geometry { at, size } => {
                set_position(hwnd, at, size, deadline)?;
                confirm_placement(
                    hwnd,
                    LayoutRect {
                        left: at[0],
                        top: at[1],
                        right: at[0].saturating_add(size[0]),
                        bottom: at[1].saturating_add(size[1]),
                    },
                    geometry::ShowState::Normal,
                    deadline,
                )
            }
            Placement::Resize(size) => {
                let mut rect = RECT::default();
                if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
                    return Err(io::Error::last_os_error()).context("GetWindowRect");
                }
                set_position(hwnd, [rect.left, rect.top], size, deadline)?;
                confirm_placement(
                    hwnd,
                    LayoutRect {
                        left: rect.left,
                        top: rect.top,
                        right: rect.left.saturating_add(size[0]),
                        bottom: rect.top.saturating_add(size[1]),
                    },
                    geometry::ShowState::Normal,
                    deadline,
                )
            }
            _ => bail!("Windows does not support tiling, docking, or virtual desktop placement"),
        }
    }
}
