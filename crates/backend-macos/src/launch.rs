//! Launch Services returns the application's actual PID while preserving the
//! normal single-instance behavior of macOS apps.
use super::native::{Owned, cf_string};
use anyhow::{Context, Result, ensure};
use core_foundation_sys::{
    array::CFArrayCreate, base::CFTypeRef, dictionary::CFDictionaryCreate,
    url::CFURLCreateFromFileSystemRepresentation,
};
use std::{
    ffi::{CStr, c_char, c_void},
    path::Path,
    process::{Command, Stdio},
    ptr::null,
};

type Obj = *const c_void;
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    static NSWorkspaceLaunchConfigurationArguments: CFTypeRef;
}
#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Obj;
    fn sel_registerName(name: *const c_char) -> Obj;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
}
struct Pool(*mut c_void);
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

pub(super) fn application(bundle: &str, args: &[String]) -> Result<u32> {
    let _pool = Pool(unsafe { objc_autoreleasePoolPush() });
    let url = Owned::new(unsafe {
        CFURLCreateFromFileSystemRepresentation(null(), bundle.as_ptr(), bundle.len() as isize, 1)
            .cast()
    })
    .context("could not construct application bundle URL")?;
    let strings = args
        .iter()
        .map(|s| cf_string(s).context("could not encode application argument"))
        .collect::<Result<Vec<_>>>()?;
    let pointers = strings.iter().map(|s| s.0).collect::<Vec<_>>();
    // The strings live through the synchronous launch call.
    let array = Owned::new(unsafe {
        CFArrayCreate(null(), pointers.as_ptr(), pointers.len() as isize, null()).cast()
    })
    .context("could not create application arguments")?;
    let key = unsafe { NSWorkspaceLaunchConfigurationArguments };
    let options =
        Owned::new(unsafe { CFDictionaryCreate(null(), &key, &array.0, 1, null(), null()).cast() })
            .context("could not create application launch options")?;
    // Each objc_msgSend cast uses the ABI for its exact AppKit selector:
    // id sharedWorkspace, id launchApplicationAtURL:... and pid_t processIdentifier.
    let pid = unsafe {
        let class = objc_getClass(c"NSWorkspace".as_ptr());
        let shared: unsafe extern "C" fn(Obj, Obj) -> Obj =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let launch: unsafe extern "C" fn(Obj, Obj, Obj, usize, Obj, *mut Obj) -> Obj =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let process_id: unsafe extern "C" fn(Obj, Obj) -> i32 =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let workspace = shared(class, sel_registerName(c"sharedWorkspace".as_ptr()));
        ensure!(!workspace.is_null(), "NSWorkspace is unavailable");
        // Default options activate an existing app instead of creating a second
        // process. Any arguments below were explicitly captured for this app.
        let mut error = null();
        let app = launch(
            workspace,
            sel_registerName(c"launchApplicationAtURL:options:configuration:error:".as_ptr()),
            url.0,
            0,
            options.0,
            &mut error,
        );
        ensure!(!app.is_null(), "could not launch application {bundle}");
        process_id(app, sel_registerName(c"processIdentifier".as_ptr()))
    };
    ensure!(pid > 0, "no process ID returned for {bundle}");
    Ok(pid as u32)
}

/// Ask Launch Services to open saved local documents in this application.
/// `open -a` reuses an existing app instance and launches one if absent, so a
/// document restore never depends on the app's window-restoration preference.
pub(super) fn documents(bundle: &str, documents: &[&str]) -> Result<()> {
    ensure!(!documents.is_empty(), "no saved documents to open");
    ensure!(
        documents
            .iter()
            .all(|document| Path::new(document).is_absolute()),
        "saved document path is not absolute"
    );
    Command::new("/usr/bin/open")
        .arg("-a")
        .arg(bundle)
        .args(documents)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("could not ask macOS to open saved document")?;
    Ok(())
}

/// Send one Chromium `--new-window` request.
/// When the browser is not yet running, `/usr/bin/open -a` starts it through
/// Launch Services. Once it is already running, `/usr/bin/open -a --args`
/// ignores `--args` on macOS and merely activates the app, so we invoke the
/// verified bundle executable directly and let Chromium route `--new-window`
/// to its running profile process.
pub(super) fn browser_window(bundle: &str, exe: &str, args: &[String]) -> Result<()> {
    ensure!(
        args.iter().any(|argument| argument == "--new-window"),
        "browser launch is missing --new-window"
    );
    if is_running(bundle)? {
        Command::new(exe)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("could not send --new-window request to running browser")?;
    } else {
        Command::new("/usr/bin/open")
            .arg("-a")
            .arg(bundle)
            .arg("--args")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("could not ask macOS to open saved browser window")?;
    }
    Ok(())
}

/// Return whether Launch Services already has a process for this bundle.
///
/// This is deliberately based on NSWorkspace rather than visible windows: a
/// running app can have no window in the current Space.
pub(super) fn is_running(bundle: &str) -> Result<bool> {
    let _pool = Pool(unsafe { objc_autoreleasePoolPush() });
    unsafe {
        let class = objc_getClass(c"NSWorkspace".as_ptr());
        let shared: unsafe extern "C" fn(Obj, Obj) -> Obj =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let running: unsafe extern "C" fn(Obj, Obj) -> Obj =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let count: unsafe extern "C" fn(Obj, Obj) -> usize =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let at: unsafe extern "C" fn(Obj, Obj, usize) -> Obj =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let bundle_url: unsafe extern "C" fn(Obj, Obj) -> Obj =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let path: unsafe extern "C" fn(Obj, Obj) -> Obj =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let utf8: unsafe extern "C" fn(Obj, Obj) -> *const c_char =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let workspace = shared(class, sel_registerName(c"sharedWorkspace".as_ptr()));
        ensure!(!workspace.is_null(), "NSWorkspace is unavailable");
        let applications = running(workspace, sel_registerName(c"runningApplications".as_ptr()));
        if applications.is_null() {
            return Ok(false);
        }
        for index in 0..count(applications, sel_registerName(c"count".as_ptr())) {
            let app = at(
                applications,
                sel_registerName(c"objectAtIndex:".as_ptr()),
                index,
            );
            let url = bundle_url(app, sel_registerName(c"bundleURL".as_ptr()));
            let name = path(url, sel_registerName(c"path".as_ptr()));
            let text = utf8(name, sel_registerName(c"UTF8String".as_ptr()));
            if !text.is_null() && CStr::from_ptr(text).to_bytes() == bundle.as_bytes() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
