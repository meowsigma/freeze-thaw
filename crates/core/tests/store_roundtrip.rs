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
/// Incident 2026-12-08: after a failed login thaw the owner froze the broken
/// state; later autosaves captured it too. The pre-restart autosave must survive
/// thinning, and undo must return to it rather than to the newest broken one.
#[test]
fn freeze_after_failed_thaw_keeps_replaced_layout_recoverable() {
    let temp = Temp::new();
    let s = &temp.0;
    let at = |h, m| {
        Local
            .with_ymd_and_hms(2026, 12, 8, h, m, 0)
            .single()
            .unwrap()
    };
    let before = s
        .snapshot("autosaves", &counted(9), at(0, 1), None)
        .unwrap();
    assert_eq!(s.source().unwrap(), before);
    s.freeze(&counted(3), at(1, 52)).unwrap();
    for m in [59, 9, 19] {
        let h = if m == 59 { 1 } else { 2 };
        s.snapshot("autosaves", &counted(6), at(h, m), None)
            .unwrap();
    }
    // 9 h later the pre-restart autosave shares a day bucket with newer ones.
    s.prune_autos(at(10, 0), None).unwrap();
    assert!(before.is_file(), "replaced layout was thinned away");
    assert_eq!(s.undo_at(at(10, 0)).unwrap(), "removed the 01:52 freeze");
    assert_eq!(s.source().unwrap(), before);
}
/// A day later, undoing an old freeze goes back to "newest", not a stale autosave.
#[test]
fn stale_or_missing_replaced_layout_falls_back_to_newest() {
    let temp = Temp::new();
    let s = &temp.0;
    let day = |d| {
        Local
            .with_ymd_and_hms(2026, 12, d, 9, 0, 0)
            .single()
            .unwrap()
    };
    let old = s.snapshot("autosaves", &counted(9), day(1), None).unwrap();
    s.freeze(&counted(3), day(1)).unwrap();
    let newer = s.snapshot("autosaves", &counted(8), day(3), None).unwrap();
    s.undo_at(day(3)).unwrap();
    assert_eq!(s.source().unwrap(), newer);
    // Recent freeze whose replaced autosave was deleted: fall back to `prev`.
    s.freeze(&counted(3), day(3)).unwrap();
    std::fs::remove_file(&newer).unwrap();
    s.undo_at(day(3)).unwrap();
    assert_eq!(s.source().unwrap(), old);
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
fn counted(n: usize) -> Snapshot {
    let mut d = example();
    d.windows.resize(n, d.windows[0].clone());
    d
}

fn captured(at: chrono::DateTime<Local>) -> Snapshot {
    Snapshot {
        saved: at.format("%F %T").to_string(),
        ..counted(2)
    }
}

#[test]
fn login_prefers_newer_complete_autosave_but_manual_resolution_keeps_freeze() {
    let temp = Temp::new();
    let s = &temp.0;
    let now = Local::now();
    let old = now - chrono::Duration::minutes(2);
    // This autosave slot started before the freeze and was refreshed after it.
    let auto = s.snapshot("autosaves", &captured(now), old, None).unwrap();
    let freeze = s
        .snapshot(
            "freezes",
            &captured(old),
            old + chrono::Duration::minutes(1),
            None,
        )
        .unwrap();
    let mut warnings = vec![];
    assert_eq!(
        s.resolve_login_source(None, &mut warnings)
            .unwrap()
            .unwrap()
            .0,
        auto
    );
    assert_eq!(s.source().unwrap(), freeze);
}

#[test]
fn login_respects_explicit_use_of_the_latest_freeze() {
    let temp = Temp::new();
    let s = &temp.0;
    let now = Local::now();
    let old = now - chrono::Duration::minutes(2);
    s.freeze(&captured(old), old).unwrap();
    let freeze = s.source().unwrap();
    let auto = s.snapshot("autosaves", &captured(now), now, None).unwrap();
    s.select(&freeze).unwrap();
    assert_eq!(
        s.resolve_login_source(None, &mut vec![])
            .unwrap()
            .unwrap()
            .0,
        freeze
    );
    assert_eq!(
        s.resolve_login_source(Some(&auto), &mut vec![])
            .unwrap()
            .unwrap()
            .0,
        auto
    );
    s.freeze(&captured(now), now).unwrap();
    s.undo_at(now).unwrap();
    assert_eq!(
        s.resolve_login_source(None, &mut vec![])
            .unwrap()
            .unwrap()
            .0,
        freeze
    );
}

#[test]
fn login_respects_legacy_use_of_the_latest_freeze() {
    let temp = Temp::new();
    let s = &temp.0;
    let now = Local::now();
    let old = now - chrono::Duration::minutes(2);
    s.freeze(&captured(old), old).unwrap();
    let freeze = s.source().unwrap();
    let auto = s.snapshot("autosaves", &captured(now), now, None).unwrap();
    // Older releases represented `use` on the latest freeze as an empty
    // current with a matching undo action. The file itself wasn't recorded.
    s.put("undo.json", &json!({"action":"use","prev":""}))
        .unwrap();
    assert_eq!(
        s.resolve_login_source(None, &mut vec![])
            .unwrap()
            .unwrap()
            .0,
        freeze
    );
    s.undo_at(now).unwrap();
    assert_eq!(
        s.resolve_login_source(None, &mut vec![])
            .unwrap()
            .unwrap()
            .0,
        auto
    );
}

#[test]
fn login_skips_newer_incomplete_and_corrupt_candidates() {
    let temp = Temp::new();
    let s = &temp.0;
    let now = Local::now();
    let old = now - chrono::Duration::minutes(10);
    let auto = s.snapshot("autosaves", &captured(old), old, None).unwrap();
    for (minutes, metadata) in [
        (1, json!({"foreground_unknown": true})),
        (2, json!({"agent_failed": true})),
        (3, json!({"agent_slot": {"confidence": "directory_only"}})),
        (4, json!({"tab_evidence": "inferred"})),
        (5, json!({"browser_root": "/synthetic"})),
        (
            6,
            json!({"browser_root": "/synthetic", "tabs": ["brave://newtab/"], "active": 0}),
        ),
    ] {
        let at = old + chrono::Duration::minutes(minutes);
        let mut d = captured(at);
        d.windows[0].extra = serde_json::from_value(metadata).unwrap();
        s.snapshot("autosaves", &d, at, None).unwrap();
    }
    let mut partial = captured(now);
    partial
        .extra
        .insert("recovery_incomplete".into(), json!(true));
    let partial = s.snapshot("freezes", &partial, now, None).unwrap();
    s.set("autosaves/corrupt.json", "not json").unwrap();
    let mut warnings = vec![];
    assert_eq!(
        s.resolve_login_source(None, &mut warnings)
            .unwrap()
            .unwrap()
            .0,
        auto
    );
    assert_eq!(
        warnings
            .iter()
            .filter(|w| w.contains("incomplete snapshot"))
            .count(),
        7
    );
    assert!(warnings.iter().any(|w| w.contains("invalid snapshot")));
    assert_eq!(
        s.resolve_login_source(Some(&partial), &mut vec![])
            .unwrap()
            .unwrap()
            .0,
        partial
    );
    assert_eq!(s.source().unwrap(), partial);
}

#[test]
fn newest_complete_manual_capture_is_eligible_at_login() {
    let temp = Temp::new();
    let s = &temp.0;
    let now = Local::now();
    let auto = s.snapshot("autosaves", &captured(now), now, None).unwrap();
    let mut manual = captured(now);
    manual
        .extra
        .insert("recovery_incomplete".into(), json!(false));
    manual.windows[0].extra = serde_json::from_value(json!({
        "browser_root": "/synthetic", "tabs": ["https://example.test"], "active": 0
    }))
    .unwrap();
    let freeze = s.snapshot("freezes", &manual, now, None).unwrap();
    assert_eq!(
        s.resolve_login_source(None, &mut vec![])
            .unwrap()
            .unwrap()
            .0,
        freeze
    );
    fs::remove_file(auto).unwrap();
    assert_eq!(
        s.resolve_login_source(None, &mut vec![])
            .unwrap()
            .unwrap()
            .0,
        freeze
    );
}

#[test]
fn login_does_not_assume_a_legacy_agent_command_proves_the_saved_session() {
    let temp = Temp::new();
    let s = &temp.0;
    let now = Local::now();
    let mut legacy = captured(now);
    legacy.windows[0].shell_cmd = Some("hermes --resume 20000101_000000_deadbeef".into());
    let legacy = s.snapshot("autosaves", &legacy, now, None).unwrap();
    assert!(s.resolve_login_source(None, &mut vec![]).unwrap().is_none());
    s.select(&legacy).unwrap();
    assert_eq!(
        s.resolve_login_source(None, &mut vec![])
            .unwrap()
            .unwrap()
            .0,
        legacy
    );
}

#[test]
fn equal_window_count_incomplete_autosave_cannot_overwrite_complete_generation() {
    let temp = Temp::new();
    let s = &temp.0;
    let now = Local::now();
    let good = s.snapshot("autosaves", &captured(now), now, None).unwrap();
    let bytes = fs::read(&good).unwrap();
    for minute in [2, 4] {
        let at = now + chrono::Duration::minutes(minute);
        let mut partial = captured(at);
        partial
            .extra
            .insert("recovery_incomplete".into(), json!(true));
        assert!(s.autosave(partial, at).unwrap());
    }
    assert_eq!(fs::read(&good).unwrap(), bytes);
    assert_eq!(s.list("autosaves").len(), 2);
    assert_eq!(
        s.resolve_login_source(None, &mut vec![])
            .unwrap()
            .unwrap()
            .0,
        good
    );
}

#[test]
fn incomplete_generations_cannot_displace_complete_autosaves_during_thinning() {
    let temp = Temp::new();
    let s = &temp.0;
    let now = Local
        .with_ymd_and_hms(2026, 12, 15, 12, 0, 0)
        .single()
        .unwrap();
    let mut good = vec![];
    for hours in [4, 3] {
        let at = now - chrono::Duration::hours(hours) - chrono::Duration::minutes(20);
        good.push(s.snapshot("autosaves", &captured(at), at, None).unwrap());
        let at = at + chrono::Duration::minutes(10);
        let mut partial = captured(at);
        partial.windows[0]
            .extra
            .insert("agent_failed".into(), json!(true));
        s.snapshot("autosaves", &partial, at, None).unwrap();
    }
    s.prune_autos(now, None).unwrap();
    assert!(good.iter().all(|p| p.is_file()));
    s.prune_autos(now + chrono::Duration::days(10), None)
        .unwrap();
    assert_eq!(s.list("autosaves"), [good.pop().unwrap()]);
}
#[test]
fn selected_autosave_is_content_pinned() {
    let temp = Temp::new();
    let s = &temp.0;
    let now = Local::now();
    let a = s.snapshot("autosaves", &counted(10), now, None).unwrap();
    let bytes = fs::read(&a).unwrap();
    s.select(&a).unwrap();
    assert!(
        s.autosave(counted(11), now + chrono::Duration::minutes(2))
            .unwrap()
    );
    assert_eq!(s.source().unwrap(), a);
    assert_eq!(fs::read(a).unwrap(), bytes);
}
#[test]
fn recent_high_water_survives_gradual_drop_and_provisional_saves_coalesce() {
    let temp = Temp::new();
    let s = &temp.0;
    let now = Local::now();
    let a = s.snapshot("autosaves", &counted(10), now, None).unwrap();
    let bytes = fs::read(&a).unwrap();
    let sample = |minute, n| {
        s.autosave(counted(n), now + chrono::Duration::minutes(minute))
            .unwrap()
    };
    assert!(sample(2, 7));
    assert!(sample(4, 6)); // Exactly 60 percent remains eligible.
    assert!(!sample(6, 5));
    assert!(!sample(8, 3));
    assert_eq!(s.list("autosaves").len(), 2);
    assert_eq!(fs::read(a).unwrap(), bytes);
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
fn migration_preserves_bytes_without_republishing_public_modes() {
    use std::os::unix::fs::PermissionsExt;
    let temp = Temp::new();
    let s = &temp.0;
    fs::remove_dir(s.path("freezes")).unwrap();
    let input = s.path("layout.json");
    let bytes = serde_json::to_vec(&Snapshot {
        saved: Local::now().format("%F %T").to_string(),
        ..example()
    })
    .unwrap();
    fs::write(&input, &bytes).unwrap();
    fs::set_permissions(&input, fs::Permissions::from_mode(0o644)).unwrap();
    s.initialize().unwrap();
    for migrated in [
        s.path("legacy/layout.json"),
        s.list("autosaves").pop().unwrap(),
    ] {
        assert_eq!(fs::read(&migrated).unwrap(), bytes);
        assert_eq!(
            fs::metadata(migrated).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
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
