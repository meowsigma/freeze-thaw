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
