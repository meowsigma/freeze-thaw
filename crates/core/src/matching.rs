use crate::model::Window;
use std::{cmp::Reverse, collections::HashSet};

pub const BROWSER_ROOTS: &[(&str, &str)] = &[
    ("chromium", "chromium"),
    ("google-chrome", "google-chrome"),
    ("google-chrome-beta", "google-chrome-beta"),
    ("google-chrome-unstable", "google-chrome-unstable"),
    ("brave-browser", "BraveSoftware/Brave-Browser"),
    ("brave-origin", "BraveSoftware/Brave-Origin"),
    ("brave-browser-beta", "BraveSoftware/Brave-Browser-Beta"),
    (
        "brave-browser-nightly",
        "BraveSoftware/Brave-Browser-Nightly",
    ),
    ("microsoft-edge", "microsoft-edge"),
    ("vivaldi", "vivaldi"),
    ("opera", "opera"),
];
pub fn class_key(s: &str) -> &str {
    match s.to_ascii_lowercase().as_str() {
        "chromium-browser" => "chromium",
        "chrome" | "google-chrome-stable" => "google-chrome",
        "brave" | "brave-browser-stable" => "brave-browser",
        "brave-origin-bin" | "brave-origin-browser" => "brave-origin",
        "microsoft-edge-stable" | "msedge" => "microsoft-edge",
        "vivaldi-stable" => "vivaldi",
        _ => s,
    }
}
pub fn browser_family(w: &Window) -> Option<&'static str> {
    let exe = w
        .cmd
        .as_ref()
        .and_then(|a| a.first())
        .map(String::as_str)
        .unwrap_or("");
    if exe.to_ascii_lowercase().contains("brave-origin") {
        return Some("brave-origin");
    }
    [w.class.as_str(), exe.rsplit('/').next().unwrap_or("")]
        .into_iter()
        .find_map(|s| {
            let lower = s.to_ascii_lowercase();
            BROWSER_ROOTS
                .iter()
                .find(|(k, _)| *k == class_key(&lower))
                .map(|(k, _)| *k)
        })
}
pub fn browser_page_title(s: &str) -> &str {
    let s = s.trim();
    let split = [" - ", " – ", " — "]
        .into_iter()
        .filter_map(|p| s.rsplit_once(p))
        .max_by_key(|(l, _)| l.len());
    if let Some((l, r)) = split {
        let r = r
            .trim_end_matches(')')
            .split(" (")
            .next()
            .unwrap_or(r)
            .to_ascii_lowercase();
        if matches!(
            r.as_str(),
            "chromium"
                | "chrome"
                | "google chrome"
                | "brave"
                | "brave origin"
                | "microsoft edge"
                | "microsoftedge"
                | "vivaldi"
                | "opera"
        ) {
            return l.trim();
        }
    }
    s
}
pub fn browser_title(s: &str) -> String {
    browser_page_title(s).to_lowercase()
}
/// Titles too generic to identify a window: empty, a bare terminal name, a blank browser tab,
/// or a shell's default `user@host:path` prompt title.
pub fn generic_title(t: &str) -> bool {
    let t = t.trim().to_lowercase();
    if matches!(t.as_str(), "" | "foot" | "new tab") {
        return true;
    }
    match t.split_once('@') {
        Some((user, rest)) => {
            !user.is_empty()
                && !user.contains(char::is_whitespace)
                && rest.split_once(':').is_some_and(|(host, _)| {
                    !host.is_empty() && !host.contains(char::is_whitespace)
                })
        }
        None => false,
    }
}
pub fn distinguishable(t: &str) -> bool {
    !generic_title(t)
}
fn profiles_conflict(a: &Window, b: &Window) -> bool {
    ["browser_root", "browser_profile"].iter().any(|k| {
        a.extra
            .get(*k)
            .and_then(|v| v.as_str())
            .zip(b.extra.get(*k).and_then(|v| v.as_str()))
            .is_some_and(|(x, y)| x != y)
    })
}
pub fn norm_title(t: &str) -> &str {
    let t = t.trim();
    match t.chars().next() {
        Some(c) if !c.is_alphanumeric() => t[c.len_utf8()..].trim_start(),
        _ => t,
    }
}
pub fn same_title(a: &Window, b: &Window) -> bool {
    let a = norm_title(&a.title);
    !generic_title(a) && a == norm_title(&b.title)
}
pub fn pair(saved: &[Window], live: &[Window]) -> Vec<Option<usize>> {
    let mut scores = vec![];
    for (i, a) in saved.iter().enumerate() {
        for (j, b) in live.iter().enumerate() {
            if class_key(&a.class) != class_key(&b.class) {
                continue;
            }
            let browser = browser_family(a).is_some() || a.extra.contains_key("browser_root");
            let session = a
                .extra
                .get("hyprland_instance")
                .zip(b.extra.get("hyprland_instance"));
            if let Some(binding) = a.extra.get("restore_binding")
                && binding["address"] == b.address
                && binding["pid"] == b.pid
                && binding["class"] == b.class
                && b.extra
                    .get("proc_identity")
                    .is_some_and(|v| v.is_string() && binding["process"] == *v)
            {
                scores.push((
                    true,
                    true,
                    true,
                    true,
                    Reverse(0u64),
                    i,
                    b.address.as_str(),
                    j,
                ));
                continue;
            }
            let comparable = session.is_none_or(|(a, b)| a == b);
            let address = comparable && !a.address.is_empty() && a.address == b.address;
            let pid = comparable && a.pid != 0 && a.pid == b.pid;
            if browser {
                let title_a = browser_title(&a.title);
                let title_b = browser_title(&b.title);
                let same_process = address
                    && pid
                    && (session.is_some()
                        || a.extra
                            .get("proc_identity")
                            .is_some_and(|v| b.extra.get("proc_identity") == Some(v)));
                let equal = |k| a.extra.get(k).is_some_and(|v| b.extra.get(k) == Some(v));
                let exact_tabs = equal("browser_root")
                    && equal("browser_profile")
                    && equal("tabs")
                    && equal("active");
                if !same_process
                    && (a.extra.get("tab_evidence").is_some_and(|v| v == "inferred")
                        || b.extra.get("tab_evidence").is_some_and(|v| v == "inferred")
                        || profiles_conflict(a, b)
                        || (a.extra.contains_key("tabs")
                            && b.extra.contains_key("tabs")
                            && !equal("tabs"))
                        || (title_a != title_b && !exact_tabs)
                        || (generic_title(&title_a) && !exact_tabs))
                {
                    continue;
                }
            }
            if a.class == "foot" && a.extra.contains_key("agent_slot") {
                let identity = pid
                    && address
                    && a.extra
                        .get("proc_identity")
                        .is_some_and(|v| v.is_string() && b.extra.get("proc_identity") == Some(v));
                let session = a.extra["agent_slot"]
                    .get("session")
                    .filter(|v| v.is_object());
                let same_session = session.is_some_and(|v| {
                    b.extra
                        .get("agent_slot")
                        .and_then(|slot| slot.get("session"))
                        == Some(v)
                });
                if !identity && !same_session {
                    continue;
                }
            } else if a.class == "foot" && !(pid || same_title(a, b)) {
                continue;
            }
            let title = a.title == b.title;
            let workspace = a.workspace == b.workspace;
            let distance =
                a.at.into_iter()
                    .chain(a.size)
                    .zip(b.at.into_iter().chain(b.size))
                    .map(|(a, b)| u64::from(a.abs_diff(b)))
                    .sum::<u64>();
            scores.push((
                address,
                pid,
                workspace,
                title,
                Reverse(distance),
                i,
                b.address.as_str(),
                j,
            ));
        }
    }
    scores.sort_unstable_by(|a, b| b.cmp(a));
    let mut used = HashSet::new();
    let mut out = vec![None; saved.len()];
    for (_, _, _, _, _, i, _, j) in scores {
        if out[i].is_none() && used.insert(j) {
            out[i] = Some(j);
        }
    }
    out
}

#[cfg(test)]
mod generic_title_tests {
    use super::{generic_title, pair};
    use crate::model::Window;
    use serde_json::json;
    #[test]
    fn generic_browser_titles_need_identity_or_exact_tabs() {
        let mut saved = Window {
            class: "brave-browser".into(),
            title: "New Tab - Brave".into(),
            pid: 42,
            address: "0x123".into(),
            ..Default::default()
        };
        let mut live = Window {
            class: "brave".into(),
            ..saved.clone()
        };
        saved
            .extra
            .insert("proc_identity".into(), json!("boot-a:42:123"));
        live.extra
            .insert("proc_identity".into(), json!("boot-b:42:123"));
        assert_eq!(pair(&[saved.clone()], &[live.clone()]), [None]);
        for w in [&mut saved, &mut live] {
            w.extra.insert("browser_root".into(), json!("/synthetic"));
            w.extra.insert("browser_profile".into(), json!("Default"));
            w.extra.insert(
                "tabs".into(),
                json!(["chrome://newtab/", "https://example.test/one"]),
            );
            w.extra.insert("active".into(), json!(0));
        }
        assert_eq!(pair(&[saved.clone()], &[live.clone()]), [Some(0)]);
        live.extra.insert(
            "tabs".into(),
            json!(["chrome://newtab/", "https://example.test/two"]),
        );
        assert_eq!(pair(&[saved.clone()], &[live.clone()]), [None]);
        live.extra
            .insert("proc_identity".into(), json!("boot-a:42:123"));
        assert_eq!(pair(&[saved], &[live]), [Some(0)]);
    }
    #[test]
    fn prompt_titles_are_generic() {
        assert!(generic_title("alice@laptop:~"));
        assert!(generic_title("bob@box:/srv/app"));
        assert!(generic_title("New Tab"));
        assert!(!generic_title("Supply Counts | Example Dashboard"));
        assert!(!generic_title("mail me @ home: soon"));
    }
}

/// Python difflib.SequenceMatcher(None, a, b), including its default autojunk rule.
pub fn sequence_ratio(a: &str, b: &str) -> f64 {
    use std::collections::HashMap;
    let (a, b): (Vec<_>, Vec<_>) = (a.chars().collect(), b.chars().collect());
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let mut by_char = HashMap::<_, Vec<_>>::new();
    for (i, c) in b.iter().enumerate() {
        by_char.entry(c).or_default().push(i);
    }
    if b.len() >= 200 {
        by_char.retain(|_, v| v.len() <= b.len() / 100 + 1);
    }
    let mut todo = vec![(0, a.len(), 0, b.len())];
    let mut matched = 0;
    while let Some((alo, ahi, blo, bhi)) = todo.pop() {
        let (mut i, mut j, mut best) = (alo, blo, 0);
        let mut preceding = HashMap::new();
        for (ai, c) in a.iter().enumerate().take(ahi).skip(alo) {
            let mut current = HashMap::new();
            if let Some(indices) = by_char.get(c) {
                for &bj in indices
                    .iter()
                    .skip_while(|&&x| x < blo)
                    .take_while(|&&x| x < bhi)
                {
                    let count = preceding.get(&bj).copied().unwrap_or(0) + 1;
                    current.insert(bj + 1, count);
                    if count > best {
                        (i, j, best) = (ai + 1 - count, bj + 1 - count, count);
                    }
                }
            }
            preceding = current;
        }
        // Popular characters are omitted as seeds but still extend a match.
        while i > alo && j > blo && a[i - 1] == b[j - 1] {
            i -= 1;
            j -= 1;
            best += 1;
        }
        while i + best < ahi && j + best < bhi && a[i + best] == b[j + best] {
            best += 1;
        }
        if best != 0 {
            matched += best;
            if alo < i && blo < j {
                todo.push((alo, i, blo, j));
            }
            if i + best < ahi && j + best < bhi {
                todo.push((i + best, ahi, j + best, bhi));
            }
        }
    }
    2.0 * matched as f64 / (a.len() + b.len()) as f64
}

/// Pair startup windows by fuzzy title, saved order, then descending address (Python ties).
pub fn pair_startup_titles(saved: &[&str], live: &[(&str, &str)]) -> Vec<Option<usize>> {
    let saved: Vec<_> = saved
        .iter()
        .map(|t| norm_title(t).trim().to_lowercase())
        .collect();
    let titles: Vec<_> = live
        .iter()
        .map(|(_, t)| norm_title(t).trim().to_lowercase())
        .collect();
    let mut pairs = Vec::new();
    for (i, a) in saved.iter().enumerate() {
        for (j, b) in titles.iter().enumerate() {
            pairs.push((sequence_ratio(a, b), i, live[j].0, j));
        }
    }
    pairs.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| b.2.cmp(a.2))
    });
    let mut out = vec![None; saved.len()];
    let mut used = HashSet::new();
    for (_, i, _, j) in pairs {
        if out[i].is_none() && used.insert(j) {
            out[i] = Some(j);
        }
    }
    out
}

#[cfg(test)]
mod startup_tests {
    use super::*;
    #[derive(serde::Deserialize)]
    struct Case<'a> {
        #[serde(borrow)]
        saved: Vec<&'a str>,
        #[serde(borrow)]
        live: Vec<(&'a str, &'a str)>,
        expected: Vec<Option<usize>>,
    }
    #[test]
    fn matches_python_cold_start_fixture() {
        let cases: Vec<Case<'_>> =
            serde_json::from_str(include_str!("../../../tests/e2e/title-pairs.json")).unwrap();
        for c in cases {
            assert_eq!(pair_startup_titles(&c.saved, &c.live), c.expected);
        }
    }
    #[test]
    fn sequence_matcher_order_and_popular_character_rules() {
        assert_eq!(sequence_ratio("tide", "diet"), 0.25);
        assert_eq!(sequence_ratio("diet", "tide"), 0.5);
        assert_eq!(sequence_ratio("", ""), 1.0);
        assert_eq!(sequence_ratio("xaaa", &"a".repeat(200)), 0.0);
        assert_eq!(sequence_ratio("aaaa", &"a".repeat(200)), 8.0 / 204.0);
    }
}
