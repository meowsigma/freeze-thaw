use chrono::{Duration, Local, TimeZone};
use freeze_thaw_core::{matching::*, model::*, planner::*, status::*, store::*};
use serde_json::json;
fn win(class: &str, title: &str, addr: &str, at: [i32; 2], size: [i32; 2]) -> Window {
    Window {
        class: class.into(),
        title: title.into(),
        address: addr.into(),
        at,
        size,
        workspace: 7,
        pid: 123,
        ..Default::default()
    }
}
#[test]
fn shared_pid_does_not_claim_unrelated_browser_and_alias_matches() {
    let a = win("chromium-browser", "Saved tab", "0x1", [1, 1], [30, 30]);
    let b = win("chromium", "Different tab", "0x2", [1, 1], [30, 30]);
    let c = win("chromium", "Saved tab", "0x3", [40, 40], [30, 30]);
    assert_eq!(
        pair(std::slice::from_ref(&a), std::slice::from_ref(&b)),
        vec![None]
    );
    assert_eq!(pair(&[a], &[b, c]), vec![Some(1)]);
}
#[test]
fn elsewhere_not_relaunched_and_out_of_scope_not_placed() {
    let a = win("foot", "A", "0x1", [0, 0], [50, 100]);
    let mut b = a.clone();
    b.workspace = 1;
    let mut c = win("foot", "C", "0x3", [0, 0], [50, 100]);
    c.workspace = 5;
    assert_eq!(plan(&[a, c], &[b], &[7]), vec![Action::Elsewhere(0)]);
}
#[test]
fn builds_right_then_down() {
    let a = win("foot", "A", "0x1", [0, 0], [50, 100]);
    let b = win("foot", "B", "0x2", [50, 0], [50, 50]);
    let c = win("foot", "C", "0x3", [50, 50], [50, 50]);
    assert_eq!(
        tile(&[(0, &a), (1, &b), (2, &c)]),
        vec![
            Dock::Root(0),
            Dock::Split(1, 0, Direction::Right),
            Dock::Split(2, 1, Direction::Down)
        ]
    );
}
#[test]
fn thinning_keeps_young_hourly_daily_and_expired_selection() {
    let now = Local
        .with_ymd_and_hms(2026, 2, 15, 12, 0, 0)
        .single()
        .unwrap();
    let ages = [2, 22, 62, 67, 122, 1500, 1501, 11000, 12000];
    let times: Vec<_> = ages
        .into_iter()
        .map(|m| now - Duration::minutes(m))
        .collect();
    assert_eq!(thin(now, &times, Some(8)), vec![0, 1, 2, 4, 5, 8]);
}
#[test]
fn widget_contract_from_sanitized_real_freeze() {
    let d: Snapshot = serde_json::from_str(include_str!("fixtures/freeze.json")).unwrap();
    assert!(d.windows.iter().any(|e| e.class == "foot"));
    let st = build_status(Some(("freeze.json", "freeze", &d)), &[], &[], true);
    assert_eq!(
        st.as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "autosaves",
            "freezes",
            "last_thaw",
            "missing",
            "missing_list",
            "monitors",
            "open",
            "pending",
            "source",
            "undo",
            "workspaces"
        ]
    );
    assert_eq!(
        st["source"],
        json!({"file":"freeze.json","kind":"freeze","when":d.saved,"name":d.name.as_deref().unwrap_or(""),"count":d.windows.len()})
    );
    assert_eq!(
        st["missing_list"][0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["name", "ws"]
    );
}
#[test]
fn browser_aliases_distinguish_profiles_even_with_shared_pids() {
    let mut a = win(
        "Google-Chrome-Stable",
        "First - Google Chrome",
        "0x1",
        [1, 1],
        [30, 30],
    );
    let b = win("chrome", "Other - Google Chrome", "0x2", [1, 1], [30, 30]);
    let mut c = win("google-chrome", "First - Chromium", "0x3", [5, 5], [30, 30]);
    let mut d = c.clone();
    d.address = "0x4".into();
    for w in [&mut a, &mut c] {
        w.extra.insert("browser_root".into(), json!("/root/a"));
    }
    d.extra.insert("browser_root".into(), json!("/root/b"));
    assert_eq!(pair(&[a], &[b, d, c]), [Some(2)]);
    assert_eq!(class_key("brave-browser-stable"), class_key("brave"));
    assert_ne!(class_key("brave-origin-bin"), class_key("brave"));
}
#[test]
fn stray_workspace_protects_home_workspaces_and_falls_back_on_unsafe_overrides() {
    let (o, r) = ([1, 3, 8, -98], [2, 4, 7]);
    assert_eq!(stray_workspace(&o, &r, None), Some(5));
    assert_eq!(stray_workspace(&o, &r, Some(6)), Some(6));
    assert_eq!(stray_workspace(&[], &[], None), Some(4));
    for id in [-1, 3, 7, 8] {
        assert_eq!(stray_workspace(&o, &r, Some(id)), Some(5));
    }
}
#[test]
fn geometry_retry_is_bounded_and_respects_unrelated_tiles() {
    let a = win("foot", "One", "0x1", [1, 1], [30, 30]);
    let mut b = a.clone();
    b.at = [2, 1];
    let want = [("0x1", &a)];
    let diff = verify_layout(7, &want, std::slice::from_ref(&b));
    assert_eq!(diff.different, [0]);
    assert_eq!(diff.retry(true, true, false), Retry::Rebuild);
    assert_eq!(diff.retry(true, false, false), Retry::Adjust);
    assert_eq!(diff.retry(true, true, true), Retry::None);
    assert_eq!(diff.retry(false, true, false), Retry::None);
    let other = win("foot", "Other", "0x2", [1, 1], [30, 30]);
    let diff = verify_layout(7, &want, &[b.clone(), other]);
    assert_eq!(diff.extra_tiled, 1);
    assert_eq!(diff.retry(true, true, false), Retry::None);
    b.workspace = 8;
    assert_eq!(verify_layout(7, &want, &[b]).different, [0]);
    assert_eq!(
        verify_layout(7, &want, std::slice::from_ref(&a)).retry(true, true, false),
        Retry::None
    );
}
