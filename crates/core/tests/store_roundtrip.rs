use chrono::{Local, TimeZone};
use freeze_thaw_core::{model::Snapshot, status::write_status, store::Store};
use serde_json::json;
use std::{
    fs,
    sync::atomic::{AtomicU32, Ordering},
};

static SEQ: AtomicU32 = AtomicU32::new(0);
struct Temp(Store);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "freeze-thaw-tests-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let store = Store::new(path.canonicalize().unwrap());
        store.initialize().unwrap();
        Self(store)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0.root).unwrap();
    }
}
fn example() -> Snapshot {
    serde_json::from_str(include_str!("fixtures/freeze.json")).unwrap()
}

#[test]
fn undoing_freeze_restores_previous_selection() {
    let temp = Temp::new();
    let s = &temp.0;
    let now = Local
        .with_ymd_and_hms(2026, 2, 15, 12, 0, 0)
        .single()
        .unwrap();
    let a = s.snapshot("autosaves", &example(), now, None).unwrap();
    s.select(&a).unwrap();
    s.freeze(&example(), now).unwrap();
    assert_ne!(s.source().unwrap(), a);
    assert_eq!(s.undo().unwrap(), "removed the 12:00 freeze");
    assert!(s.list("freezes").is_empty());
    assert_eq!(s.source().unwrap(), a);
}
#[test]
fn shutdown_drop_does_not_overwrite_recent_autosave() {
    let temp = Temp::new();
    let s = &temp.0;
    let now = Local::now();
    let d = example();
    assert!(d.windows.len() >= 3);
    let a = s.snapshot("autosaves", &d, now, None).unwrap();
    let mut reduced = example();
    reduced.windows.truncate(1);
    assert!(!s.autosave(reduced, now).unwrap());
    assert_eq!(s.list("autosaves"), [a]);
}
#[test]
fn status_reuses_inode_and_includes_undo_and_thaw_history() {
    let temp = Temp::new();
    let s = &temp.0;
    let now = Local::now();
    s.freeze(&example(), now).unwrap();
    s.set("pending-thaw", "").unwrap();
    let items = vec![json!({"name":"Example","ws":7,"state":"reopened"})];
    s.put("last-thaw.json", &json!({"at":200.0,"items":items}))
        .unwrap();
    let status = write_status(s, &[], &[], 300.0).unwrap();
    assert_eq!(status["last_thaw"], json!(items));
    assert_eq!(status["pending"], true);
    assert_eq!(status["freezes"][0]["current"], true);
    assert!(status["undo"].as_str().unwrap().starts_with("remove the "));
    #[cfg(unix)]
    let original =
        std::os::unix::fs::MetadataExt::ino(&fs::metadata(s.path("status.json")).unwrap());
    let status = write_status(s, &[], &[], 1200.0).unwrap();
    assert!(status["last_thaw"].is_null());
    #[cfg(unix)]
    assert_eq!(
        original,
        std::os::unix::fs::MetadataExt::ino(&fs::metadata(s.path("status.json")).unwrap())
    );
}
#[cfg(unix)]
#[test]
fn snapshots_with_tab_urls_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let temp = Temp::new();
    let s = &temp.0;
    let mut d = example();
    d.windows[0]
        .extra
        .insert("tabs".into(), json!(["file:///private-example"]));
    let path = s.snapshot("freezes", &d, Local::now(), None).unwrap();
    assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
}
