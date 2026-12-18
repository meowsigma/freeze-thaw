use crate::browsers;
use freeze_thaw_core::{browser_capture::tab_title, snss};
fn ints(xs: &[i32]) -> Vec<u8> {
    xs.iter().flat_map(|x| x.to_le_bytes()).collect()
}
fn record(out: &mut Vec<u8>, id: u8, data: &[u8]) {
    out.extend(u16::try_from(data.len() + 1).unwrap().to_le_bytes());
    out.push(id);
    out.extend(data);
}
fn nav(out: &mut Vec<u8>, tab: i32, index: i32, url: &str, title: &str) {
    let mut b = ints(&[tab, index, url.len() as i32]);
    b.extend(url.as_bytes());
    b.resize((b.len() + 3) & !3, 0);
    let t: Vec<_> = title.encode_utf16().collect();
    b.extend(ints(&[t.len() as i32]));
    for ch in t {
        b.extend(ch.to_le_bytes());
    }
    let mut pickle = ints(&[b.len() as i32]);
    pickle.extend(b);
    record(out, 6, &pickle);
}
#[test]
fn parses_ordered_utf16_tabs_prunes_navigation_and_tolerates_partial_tail() {
    let mut x = b"SNSS\x03\0\0\0".to_vec();
    for (id, a) in [
        (0, [5, 101]),
        (0, [5, 103]),
        (0, [6, 107]),
        (0, [5, 110]),
        (2, [101, 1]),
        (2, [103, 0]),
        (8, [5, 1]),
    ] {
        record(&mut x, id, &ints(&a));
    }
    nav(&mut x, 101, 0, "data:text/html,old", "Old");
    nav(&mut x, 101, 1, "file:///example.htm", "Title Δ");
    nav(&mut x, 103, 0, "data:text/html,new", "New");
    record(&mut x, 7, &ints(&[101, 1]));
    record(&mut x, 24, &ints(&[101, 0, 1]));
    record(&mut x, 17, &ints(&[6]));
    record(&mut x, 16, &ints(&[110]));
    x.extend([20, 0, 6, 1]);
    let r = snss::parse(&x).unwrap();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].active, 1);
    assert_eq!(
        r[0].tabs
            .iter()
            .map(|t| (t.url.as_str(), t.title.as_str()))
            .collect::<Vec<_>>(),
        [
            ("data:text/html,new", "New"),
            ("file:///example.htm", "Title Δ")
        ]
    );
}
#[test]
fn rejects_corrupt_header_and_complete_malformed_navigation() {
    assert!(snss::parse(b"SNSS\x99\0\0\0").is_none());
    let mut x = b"SNSS\x01\0\0\0".to_vec();
    record(&mut x, 6, &ints(&[100, 0, 0]));
    assert!(snss::parse(&x).is_none());
}

struct TestJournal(std::path::PathBuf);

impl TestJournal {
    fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ft-snss-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(dir.join("Default/Sessions")).unwrap();
        Self(dir)
    }

    fn write(&self, file: &str, data: &[u8]) {
        std::fs::write(self.0.join("Default").join(file), data).unwrap();
    }
}

impl Drop for TestJournal {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn journal() -> Vec<u8> {
    let mut x = b"SNSS\x03\0\0\0".to_vec();
    record(&mut x, 0, &ints(&[5, 101]));
    record(&mut x, 2, &ints(&[101, 0]));
    record(&mut x, 8, &ints(&[5, 0]));
    nav(&mut x, 101, 0, "https://a.invalid/", "Synthetic A");
    x
}

#[test]
fn live_file_with_partial_command_is_not_complete_evidence() {
    let dir = TestJournal::new();
    let mut x = journal();
    record(&mut x, 0, &ints(&[5, 102]));
    x.truncate(x.len() - 3);
    dir.write("Sessions/Session_1", &x);
    assert!(snss::session_windows(&dir.0, Some("Default")).is_empty());
}

#[test]
fn unknown_profile_cannot_reuse_row_already_matched_to_a_known_profile() {
    use freeze_thaw_core::{browser_capture::capture_browser_tabs, model::Window};
    use serde_json::json;
    let dir = TestJournal::new();
    dir.write("Sessions/Session_1", &journal());
    let mut window = Window {
        title: "Synthetic A - Chromium".into(),
        ..Default::default()
    };
    window.extra.insert("browser_root".into(), json!(dir.0));
    let mut known = window.clone();
    known
        .extra
        .insert("browser_profile".into(), json!("Default"));
    let mut windows = [known, window];
    capture_browser_tabs(&mut windows);
    assert_eq!(
        windows[0].extra.get("tabs"),
        Some(&json!(["https://a.invalid/"]))
    );
    assert!(!windows[1].extra.contains_key("tabs"));
}

#[test]
fn singleton_startup_flag_does_not_hide_a_different_live_profile() {
    use freeze_thaw_core::model::Window;
    use serde_json::json;
    let dir = TestJournal::new();
    let secondary = dir.0.join("Profile 1/Sessions");
    std::fs::create_dir_all(&secondary).unwrap();
    std::fs::write(secondary.join("Session_1"), journal()).unwrap();
    let mut windows = [Window {
        class: "chromium".into(),
        title: "Synthetic A - Chromium".into(),
        cmd: Some(vec![
            "chromium".into(),
            format!("--user-data-dir={}", dir.0.display()),
            "--profile-directory=Default".into(),
        ]),
        ..Default::default()
    }];
    browsers::capture_browser_tabs(&mut windows);
    assert_eq!(
        windows[0].extra.get("browser_profile"),
        Some(&json!("Profile 1"))
    );
    assert_eq!(
        windows[0].extra.get("tab_evidence"),
        Some(&json!("journal"))
    );
}

#[test]
fn explicit_restore_waits_for_a_new_complete_matching_row() {
    use browsers::{ExplicitJournal, Profile};
    use freeze_thaw_core::model::Window;
    use serde_json::json;

    let dir = TestJournal::new();
    let stale = journal();
    dir.write("Sessions/Session_1", &stale);
    let profile = Profile {
        root: dir.0.clone(),
        name: Some("Default".into()),
    };
    let baseline =
        ExplicitJournal::before_launch(&profile, |_| panic!("unexpected retry")).unwrap();
    let mut wrong = Window {
        title: "Synthetic A - Chromium".into(),
        address: "wrong".into(),
        ..Default::default()
    };
    wrong.extra.insert("browser_root".into(), json!(dir.0));
    let mut wanted = wrong.clone();
    wanted
        .extra
        .insert("tabs".into(), json!(["https://a.invalid/"]));
    let mut correct = wrong.clone();
    correct.address = "correct".into();
    correct.title = "Synthetic B - Chromium".into();
    assert!(
        baseline
            .find(&wanted, &profile, vec![wrong.clone()], |_| true)
            .is_none()
    );

    let mut flushed = stale;
    record(&mut flushed, 0, &ints(&[6, 102]));
    record(&mut flushed, 2, &ints(&[102, 0]));
    record(&mut flushed, 8, &ints(&[6, 0]));
    nav(&mut flushed, 102, 0, "https://a.invalid/", "Synthetic B");
    dir.write("Sessions/Session_1", &flushed[..flushed.len() - 1]);
    assert!(
        baseline
            .find(
                &wanted,
                &profile,
                vec![wrong.clone(), correct.clone()],
                |_| true
            )
            .is_none()
    );
    dir.write("Sessions/Session_1", &flushed);
    assert_eq!(
        baseline
            .find(&wanted, &profile, vec![wrong, correct], |_| true)
            .unwrap()
            .address,
        "correct"
    );
}
#[test]
#[ignore = "requires approved local profiles; reads only session journals"]
fn owner_snss_counts_only() {
    let all: Vec<_> = browsers::profile_roots()
        .into_iter()
        .flat_map(|r| snss::session_windows(&r, None))
        .collect();
    let tabs: usize = all.iter().map(|(_, w)| w.tabs.len()).sum();
    println!("SNSS windows: {}; tabs: {tabs}", all.len());
    assert!(!all.is_empty());
}
#[test]
fn brave_is_relaunchable_and_replaces_old_urls_and_modes() {
    let mut w = freeze_thaw_core::model::Window {
        class: "Brave".into(),
        cmd: Some(
            [
                "brave",
                "--user-data-dir=/wrong-default",
                "--user-data-dir=/previous",
                "--profile-directory",
                "Profile 1",
                "--restore-last-session",
                "--ozone-platform=wayland",
                "https://old.invalid/",
            ]
            .map(str::to_owned)
            .to_vec(),
        ),
        ..Default::default()
    };
    w.extra.insert(
        "tabs".into(),
        serde_json::json!(["data:text/html,new", "file:///example.htm"]),
    );
    assert_eq!(
        browsers::launch_args(
            &w,
            &browsers::profile(&w, false).unwrap(),
            browsers::Mode::Window
        )
        .unwrap(),
        [
            "brave",
            "--class=Brave",
            "--user-data-dir=/previous",
            "--profile-directory=Profile 1",
            "--ozone-platform=wayland",
            "--new-window",
            "data:text/html,new",
            "file:///example.htm"
        ]
    );
}
#[test]
fn untitled_local_and_data_navigations_have_capture_keys() {
    use snss::Tab;
    assert_eq!(
        tab_title(&Tab {
            inferred: false,
            title: String::new(),
            url: "file:///path/File%20Proof.html".into()
        }),
        "File Proof"
    );
    assert_eq!(
        tab_title(&Tab {
            inferred: false,
            title: String::new(),
            url: "data:text/html,%3CTITLE%3EData%20Proof%3C/TITLE%3E".into()
        }),
        "Data Proof"
    );
}
#[test]
fn legacy_bootstrap_keeps_positionals_and_session_switches() {
    let w = freeze_thaw_core::model::Window {
        class: "chromium".into(),
        cmd: Some(
            [
                "chromium",
                "--restore-last-session",
                "--app=https://a.invalid",
                "https://b.invalid",
                "--",
                "literal",
            ]
            .map(str::to_owned)
            .to_vec(),
        ),
        ..Default::default()
    };
    let p = browsers::profile(&w, false).unwrap();
    let args = browsers::launch_args(&w, &p, browsers::Mode::Legacy).unwrap();
    assert_eq!(
        &args[3..],
        [
            "--restore-last-session",
            "--app=https://a.invalid",
            "https://b.invalid",
            "--",
            "literal"
        ]
    );
}

/// Incident 2026-12-08: something took focus during login-time staging and the
/// whole thaw aborted. Losing the stage must refocus, then carry on, never fail.
#[test]
fn staging_focus_loss_stops_placement() {
    assert!(browsers::stage_guard(Ok(4), 4).is_ok());
    assert!(browsers::stage_guard(Ok(2), 4).is_err());
    assert!(browsers::stage_guard(Err(anyhow::anyhow!("disconnected")), 4).is_err());
}
#[test]
fn extension_pages_do_not_break_window_identity() {
    use browsers::same_pages;
    let want = ["https://claude.ai/duet", "https://railway.com/dashboard"];
    let live = vec![
        "chrome-extension://hbdgbgagpkpjffpklnamcljpakneikee/welcome.html",
        "https://claude.ai/duet",
        "https://railway.com/dashboard",
    ];
    assert!(same_pages(Some(live), &want));
    assert!(!same_pages(Some(vec!["https://claude.ai/duet"]), &want));
    assert!(!same_pages(None, &want));
    let only_ext = ["chrome-extension://x/welcome.html"];
    assert!(!same_pages(
        Some(vec!["chrome-extension://x/welcome.html"]),
        &only_ext
    ));
}

#[test]
fn tab_keys_select_any_index() {
    use browsers::tab_keys;
    assert_eq!(tab_keys(0, 12), ["1"]);
    assert_eq!(tab_keys(7, 12), ["8"]);
    assert_eq!(tab_keys(11, 12), ["9"]);
    assert_eq!(tab_keys(9, 12), ["8", "Page_Down", "Page_Down"]);
}

/// Incident 2026-12-10: apps the login thaw started were killed with the login
/// service. They must run in their own systemd scope, keeping the app's PID.
#[test]
fn launches_run_in_their_own_scope() {
    use std::ffi::OsStr;
    let v = crate::apps::scope_argv(OsStr::new("/usr/bin/foot"), &[OsStr::new("--app-id=x")]);
    assert_eq!(
        v,
        [
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "--",
            "/usr/bin/foot",
            "--app-id=x"
        ]
    );
}

#[test]
fn only_confirmed_blank_tabs_are_restorable_and_order_matters() {
    use freeze_thaw_core::model::Window;
    use serde_json::json;
    let mut w = Window {
        class: "chromium".into(),
        ..Window::default()
    };
    for (k, v) in [
        ("browser_root", json!("/test")),
        ("browser_profile", json!("Default")),
        ("active", json!(0)),
        ("tabs", json!(["chrome://newtab/"])),
    ] {
        w.extra.insert(k.into(), v);
    }
    assert!(!super::browsers::restorable(&w));
    w.title = "New Tab - Chromium".into();
    w.extra.insert("tab_titles".into(), json!(["New Tab"]));
    assert!(!super::browsers::restorable(&w));
    w.extra.insert("tab_evidence".into(), json!("inferred"));
    assert!(!super::browsers::restorable(&w));
    w.extra.insert("tab_evidence".into(), json!("journal"));
    assert!(super::browsers::restorable(&w));
    w.extra.insert(
        "tabs".into(),
        json!(["https://a.test/", "https://b.test/", "https://a.test/"]),
    );
    let mut other = w.clone();
    assert_eq!(
        super::browsers::outcome(&w, &other).as_deref(),
        Some("verified")
    );
    other.extra.insert("active".into(), json!(2));
    assert_eq!(
        super::browsers::outcome(&w, &other).as_deref(),
        Some("unverified")
    );
    other.extra.insert(
        "tabs".into(),
        json!(["https://a.test/", "https://a.test/", "https://b.test/"]),
    );
    assert_eq!(
        super::browsers::outcome(&w, &other).as_deref(),
        Some("failed")
    );
}

#[test]
fn missing_navigation_or_selection_is_not_a_confirmed_browser_page() {
    let mut x = b"SNSS\x03\0\0\0".to_vec();
    record(&mut x, 0, &ints(&[5, 101]));
    nav(&mut x, 101, 0, "chrome://newtab/", "New Tab");
    assert!(snss::parse(&x).unwrap()[0].tabs[0].inferred);
    record(&mut x, 8, &ints(&[5, 0]));
    assert!(!snss::parse(&x).unwrap()[0].tabs[0].inferred);
    record(&mut x, 7, &ints(&[101, 3]));
    assert!(snss::parse(&x).unwrap()[0].tabs[0].inferred);
}

#[test]
fn browser_launch_strips_restart_flag() {
    use crate::browsers::{Mode, Profile};
    use freeze_thaw_core::model::Window;
    use serde_json::json;
    use std::path::PathBuf;

    let mut w = Window {
        class: "brave-origin".into(),
        title: "Synthetic A - Brave Origin".into(),
        workspace: 3,
        pid: 10,
        address: "a".into(),
        cmd: Some(vec![
            "/opt/brave-origin-bin/brave".into(),
            "--user-data-dir=/tmp/brave".into(),
            "--profile-directory=Default".into(),
            "--restart".into(),
        ]),
        ..Default::default()
    };
    w.extra.insert(
        "tabs".into(),
        json!(["https://a.invalid/", "https://b.invalid/"]),
    );
    let profile = Profile {
        root: PathBuf::from("/tmp/brave"),
        name: Some("Default".into()),
    };
    let idle = browsers::launch_args(&w, &profile, Mode::Idle).unwrap();
    let window = browsers::launch_args(&w, &profile, Mode::Window).unwrap();
    assert!(!idle.iter().any(|a| a == "--restart"));
    assert!(!window.iter().any(|a| a == "--restart"));
}

#[test]
fn normalize_argv_preserves_and_recovers_executable_paths_with_spaces() {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("ft-argv-test-{}", std::process::id()));
    let game_dir = dir.join("Liftoff Micro Drones");
    fs::create_dir_all(&game_dir).unwrap();
    let exe = game_dir.join("Liftoff Micro Drones.x86_64");
    fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&exe, Permissions::from_mode(0o755)).unwrap();
    let path_str = exe.to_string_lossy().into_owned();

    assert_eq!(
        crate::apps::normalize_argv(vec![path_str.clone()]),
        vec![path_str.clone()]
    );
    let broken_split: Vec<String> = path_str.split_whitespace().map(str::to_owned).collect();
    assert!(broken_split.len() > 1);
    assert_eq!(crate::apps::normalize_argv(broken_split), vec![path_str]);
    assert_eq!(
        crate::apps::normalize_argv(vec!["foot -e htop".into()]),
        vec!["foot", "-e", "htop"]
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn same_url_alias_recovers_stale_spa_title_and_refreshes_tab_title() {
    use freeze_thaw_core::{
        browser_capture::{capture_browser_tabs, capture_matching_journal},
        model::Window,
    };
    use serde_json::json;

    let mut data = b"SNSS\x03\x00\x00\x00".to_vec();
    record(&mut data, 0, &ints(&[1, 10]));
    record(&mut data, 2, &ints(&[10, 0]));
    record(&mut data, 8, &ints(&[1, 0]));
    // Earlier nav on the same URL has the real title; latest selected nav has stale SPA title.
    nav(
        &mut data,
        10,
        0,
        "https://gemini.invalid/app/1",
        "Agent HUD Pet - Google Gemini",
    );
    nav(
        &mut data,
        10,
        1,
        "https://gemini.invalid/app/2",
        "Different URL Page - Google Gemini",
    );
    nav(
        &mut data,
        10,
        2,
        "https://gemini.invalid/app/1",
        "Other Chat - Google Gemini",
    );
    record(&mut data, 7, &ints(&[10, 2]));

    let dir = TestJournal::new();
    dir.write("Sessions/Session_1", &data);

    let mut w = Window {
        title: "Agent HUD Pet - Google Gemini - Brave Origin".into(),
        ..Default::default()
    };
    w.extra.insert("browser_root".into(), json!(dir.0));

    // Thaw verification (`capture_matching_journal`) stays strictly exact-only.
    let mut thaw_probe = [w.clone()];
    assert!(!capture_matching_journal(&mut thaw_probe, |_, _, _| true));
    assert!(!thaw_probe[0].extra.contains_key("tabs"));

    // Snapshot capture recovers via same-URL alias and stores the live page title for select_tab.
    let mut cap = [w];
    capture_browser_tabs(&mut cap);
    assert_eq!(cap[0].extra.get("tab_evidence"), Some(&json!("journal")));
    assert_eq!(
        cap[0].extra.get("tabs"),
        Some(&json!(["https://gemini.invalid/app/1"]))
    );
    assert_eq!(
        cap[0].extra.get("tab_titles"),
        Some(&json!(["Agent HUD Pet - Google Gemini"]))
    );

    // Different-URL history entry must NOT alias the active tab.
    let mut wrong_url = Window {
        title: "Different URL Page - Google Gemini - Brave Origin".into(),
        ..Default::default()
    };
    wrong_url.extra.insert("browser_root".into(), json!(dir.0));
    let mut bad = [wrong_url];
    capture_browser_tabs(&mut bad);
    assert!(!bad[0].extra.contains_key("tabs"));
}

#[test]
fn unread_badge_change_recovers_tabs_and_swapped_aliases_fail_closed() {
    use freeze_thaw_core::{browser_capture::capture_browser_tabs, model::Window};
    use serde_json::json;

    // 1. Live unread count ticked from (6) to (7): recovers cleanly and updates active title.
    let mut badge_data = b"SNSS\x03\x00\x00\x00".to_vec();
    record(&mut badge_data, 0, &ints(&[1, 10]));
    record(&mut badge_data, 2, &ints(&[10, 0]));
    record(&mut badge_data, 8, &ints(&[1, 0]));
    nav(
        &mut badge_data,
        10,
        0,
        "https://chat.invalid/",
        "(6) Goonbot",
    );
    record(&mut badge_data, 7, &ints(&[10, 0]));
    let dir = TestJournal::new();
    dir.write("Sessions/Session_1", &badge_data);
    let mut w = Window {
        title: "(7) Goonbot - Brave Origin".into(),
        ..Default::default()
    };
    w.extra.insert("browser_root".into(), json!(dir.0));
    let mut wins = [w];
    capture_browser_tabs(&mut wins);
    assert_eq!(wins[0].extra.get("tab_evidence"), Some(&json!("journal")));
    assert_eq!(
        wins[0].extra.get("tab_titles"),
        Some(&json!(["(7) Goonbot"]))
    );

    // 2. Cross-window swapped aliases must fail closed instead of swapping assignments:
    // row 1 has selected "A" + same-URL alias "(1) B";
    // row 2 has selected "(2) B" + same-URL alias "A";
    // live windows are "A" and "(1) B".
    let mut swap = b"SNSS\x03\x00\x00\x00".to_vec();
    record(&mut swap, 0, &ints(&[1, 10]));
    record(&mut swap, 2, &ints(&[10, 0]));
    record(&mut swap, 8, &ints(&[1, 0]));
    nav(&mut swap, 10, 0, "https://one.invalid/", "(1) B");
    nav(&mut swap, 10, 1, "https://one.invalid/", "A");
    record(&mut swap, 7, &ints(&[10, 1]));

    record(&mut swap, 0, &ints(&[2, 20]));
    record(&mut swap, 2, &ints(&[20, 0]));
    record(&mut swap, 8, &ints(&[2, 0]));
    nav(&mut swap, 20, 0, "https://two.invalid/", "A");
    nav(&mut swap, 20, 1, "https://two.invalid/", "(2) B");
    record(&mut swap, 7, &ints(&[20, 1]));

    let dir2 = TestJournal::new();
    dir2.write("Sessions/Session_1", &swap);
    let mut w1 = Window {
        title: "A - Chromium".into(),
        ..Default::default()
    };
    w1.extra.insert("browser_root".into(), json!(dir2.0));
    let mut w2 = Window {
        title: "(1) B - Chromium".into(),
        ..Default::default()
    };
    w2.extra.insert("browser_root".into(), json!(dir2.0));
    let mut both = [w1, w2];
    capture_browser_tabs(&mut both);
    assert!(!both[0].extra.contains_key("tabs"));
    assert!(!both[1].extra.contains_key("tabs"));
}

fn nav_with_original(
    out: &mut Vec<u8>,
    tab: i32,
    index: i32,
    url: &str,
    title: &str,
    original_request_url: &str,
) {
    let mut b = ints(&[tab, index, url.len() as i32]);
    b.extend(url.as_bytes());
    b.resize((b.len() + 3) & !3, 0);
    let t: Vec<_> = title.encode_utf16().collect();
    b.extend(ints(&[t.len() as i32]));
    for ch in t {
        b.extend(ch.to_le_bytes());
    }
    b.resize((b.len() + 3) & !3, 0);
    // encoded_page_state (empty), transition_type, type_mask, referrer_url (empty), referrer_policy
    b.extend(ints(&[0, 0, 0, 0, 0]));
    b.extend(ints(&[original_request_url.len() as i32]));
    b.extend(original_request_url.as_bytes());
    b.resize((b.len() + 3) & !3, 0);
    let mut pickle = ints(&[b.len() as i32]);
    pickle.extend(b);
    record(out, 6, &pickle);
}

#[test]
fn explicit_restore_confirms_redirected_tabs_even_with_preexisting_same_title_window() {
    use browsers::{ExplicitJournal, Profile};
    use freeze_thaw_core::{browser_capture::capture_browser_tabs_with_requests, model::Window};
    use serde_json::json;

    // Pre-existing window 5 has the same active title ("Goonbot") and an older SSO redirect nonce.
    let mut data = b"SNSS\x03\x00\x00\x00".to_vec();
    for (id, a) in [
        (0, [5, 10]),
        (0, [5, 11]),
        (0, [5, 12]),
        (2, [10, 0]),
        (2, [11, 1]),
        (2, [12, 2]),
        (8, [5, 0]),
    ] {
        record(&mut data, id, &ints(&a));
    }
    nav(&mut data, 10, 0, "https://chat.invalid/", "Goonbot");
    nav_with_original(
        &mut data,
        11,
        0,
        "https://sso.invalid/login?nonce=old",
        "Sign In",
        "https://lms.invalid/dashboard",
    );
    nav_with_original(
        &mut data,
        12,
        0,
        "https://hop.invalid/saml",
        "Redirecting",
        "https://lms.invalid/grades",
    );
    nav_with_original(
        &mut data,
        12,
        1,
        "https://sso.invalid/saml?nonce=old2",
        "Sign In",
        "https://hop.invalid/saml",
    );
    record(&mut data, 7, &ints(&[12, 1]));

    let dir = TestJournal::new();
    dir.write("Sessions/Session_1", &data);
    let profile = Profile {
        root: dir.0.clone(),
        name: Some("Default".into()),
    };
    let baseline =
        ExplicitJournal::before_launch(&profile, |_| panic!("unexpected retry")).unwrap();

    let mut existing = Window {
        title: "Goonbot - Brave Origin".into(),
        address: "0xold".into(),
        ..Default::default()
    };
    existing.extra.insert("browser_root".into(), json!(dir.0));
    existing
        .extra
        .insert("browser_profile".into(), json!("Default"));

    let mut fresh = existing.clone();
    fresh.address = "0xnew".into();

    let mut saved = existing.clone();
    saved.extra.insert(
        "tabs".into(),
        json!([
            "https://chat.invalid/",
            "https://lms.invalid/dashboard",
            "https://lms.invalid/grades"
        ]),
    );
    saved.extra.insert("active".into(), json!(0));
    saved.extra.insert("tab_evidence".into(), json!("journal"));

    // Before the new window flushes to SNSS, fail closed.
    assert!(
        baseline
            .find(
                &saved,
                &profile,
                vec![existing.clone(), fresh.clone()],
                |c| c.address == "0xnew"
            )
            .is_none()
    );

    // New window 6 flushes with different SSO redirect nonces but matching original_request_url:
    // tab 21 is a 1-hop HTTP 302 redirect; tab 22 is a 2-hop JS/SAML redirect.
    for (id, a) in [
        (0, [6, 20]),
        (0, [6, 21]),
        (0, [6, 22]),
        (2, [20, 0]),
        (2, [21, 1]),
        (2, [22, 2]),
        (8, [6, 0]),
    ] {
        record(&mut data, id, &ints(&a));
    }
    nav(&mut data, 20, 0, "https://chat.invalid/", "Goonbot");
    nav_with_original(
        &mut data,
        21,
        0,
        "https://sso.invalid/login?nonce=new",
        "Sign In",
        "https://lms.invalid/dashboard",
    );
    nav_with_original(
        &mut data,
        22,
        0,
        "https://hop.invalid/saml",
        "Redirecting",
        "https://lms.invalid/grades",
    );
    nav_with_original(
        &mut data,
        22,
        1,
        "https://sso.invalid/saml?nonce=new2",
        "Sign In",
        "https://hop.invalid/saml",
    );
    record(&mut data, 7, &ints(&[22, 1]));
    dir.write("Sessions/Session_1", &data);

    // Confirmed despite both redirected URLs AND pre-existing same-title window on another workspace.
    let found = baseline
        .find(
            &saved,
            &profile,
            vec![existing.clone(), fresh.clone()],
            |c| c.address == "0xnew",
        )
        .expect("redirected new browser window must confirm via original_request_url");
    assert_eq!(found.address, "0xnew");
    // Freeze/capture keeps the real live URLs and never leaks request URLs into Window.extra.
    assert!(!found.extra.contains_key("tab_request_urls"));

    // Wrong expected URL must still fail closed.
    let mut wrong_want = saved.clone();
    wrong_want.extra.insert(
        "tabs".into(),
        json!([
            "https://chat.invalid/",
            "https://lms.invalid/wrong",
            "https://lms.invalid/grades"
        ]),
    );
    assert!(
        baseline
            .find(&wrong_want, &profile, vec![existing, fresh.clone()], |c| c
                .address
                == "0xnew")
            .is_none()
    );

    // Post-thaw outcome verifies a single redirected window using in-memory request URLs.
    let mut single_dir_data = b"SNSS\x03\x00\x00\x00".to_vec();
    for (id, a) in [
        (0, [6, 20]),
        (0, [6, 21]),
        (0, [6, 22]),
        (2, [20, 0]),
        (2, [21, 1]),
        (2, [22, 2]),
        (8, [6, 0]),
    ] {
        record(&mut single_dir_data, id, &ints(&a));
    }
    nav(
        &mut single_dir_data,
        20,
        0,
        "https://chat.invalid/",
        "Goonbot",
    );
    nav_with_original(
        &mut single_dir_data,
        21,
        0,
        "https://sso.invalid/login?nonce=new",
        "Sign In",
        "https://lms.invalid/dashboard",
    );
    nav_with_original(
        &mut single_dir_data,
        22,
        0,
        "https://hop.invalid/saml",
        "Redirecting",
        "https://lms.invalid/grades",
    );
    nav_with_original(
        &mut single_dir_data,
        22,
        1,
        "https://sso.invalid/saml?nonce=new2",
        "Sign In",
        "https://hop.invalid/saml",
    );
    record(&mut single_dir_data, 7, &ints(&[22, 1]));
    let dir2 = TestJournal::new();
    dir2.write("Sessions/Session_1", &single_dir_data);
    let mut live_win = fresh;
    live_win.extra.insert("browser_root".into(), json!(dir2.0));
    saved.extra.insert("browser_root".into(), json!(dir2.0));
    let mut wins = [live_win];
    let reqs = capture_browser_tabs_with_requests(&mut wins);
    assert_eq!(
        browsers::outcome_with_requests(&saved, &wins[0], reqs.get(&0).map(Vec::as_slice))
            .as_deref(),
        Some("verified")
    );
    assert_eq!(
        browsers::outcome_with_requests(&wrong_want, &wins[0], reqs.get(&0).map(Vec::as_slice))
            .as_deref(),
        Some("failed")
    );
}
