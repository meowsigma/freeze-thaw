//! Launch Services gives us the actual application's PID; `open` only gives
//! us the exit status of its launcher. Never fall back to an existing app.
use super::native::{Owned, cf_string};
use anyhow::{Context, Result, ensure};
use core_foundation_sys::{
    array::CFArrayCreate, base::CFTypeRef, dictionary::CFDictionaryCreate,
    url::CFURLCreateFromFileSystemRepresentation,
};
use std::{
    ffi::{c_char, c_void},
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
        // NSWorkspaceLaunchNewInstance; this synchronous API also works without
        // a GUI application's event loop in the calling CLI.
        let mut error = null();
        let app = launch(
            workspace,
            sel_registerName(c"launchApplicationAtURL:options:configuration:error:".as_ptr()),
            url.0,
            0x0008_0000,
            options.0,
            &mut error,
        );
        ensure!(
            !app.is_null(),
            "could not start a new application instance for {bundle}"
        );
        process_id(app, sel_registerName(c"processIdentifier".as_ptr()))
    };
    ensure!(pid > 0, "no process ID returned for {bundle}");
    Ok(pid as u32)
}
