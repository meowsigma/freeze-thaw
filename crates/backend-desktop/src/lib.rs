use freeze_thaw_core::{
    matching::{browser_title, distinguishable},
    model::Window,
};
use serde_json::json;
use std::{collections::HashMap, path::Path};

// One parser implementation until it can move to core with the Hyprland owner.
#[path = "../../backend-hyprland/src/snss.rs"]
mod snss;

pub fn capture_browser_tabs(windows: &mut [Window]) {
    let mut journals = HashMap::new();
    let mut matched = Vec::new();
    for w in windows.iter() {
        let found = (|| {
            let root = w.extra.get("browser_root")?.as_str()?;
            let title = browser_title(&w.title);
            if !distinguishable(&title) {
                return None;
            }
            let entries = journals
                .entry(root)
                .or_insert_with(|| snss::session_windows(Path::new(root), None));
            let mut candidates = entries.iter().enumerate().filter(|(_, (_, session))| {
                session
                    .tabs
                    .get(session.active)
                    .is_some_and(|tab| browser_title(&tab.title) == title)
            });
            let (i, entry) = candidates.next()?;
            if candidates.next().is_some() {
                return None;
            }
            Some(((root.to_owned(), i), entry.clone()))
        })();
        matched.push(found);
    }
    let mut counts = HashMap::new();
    for (key, _) in matched.iter().flatten() {
        *counts.entry(key.clone()).or_insert(0) += 1;
    }
    for (w, found) in windows.iter_mut().zip(matched) {
        if let Some((key, (profile, session))) = found
            && counts[&key] == 1
        {
            w.extra.insert("browser_profile".into(), json!(profile));
            w.extra.insert(
                "browser_tabs".into(),
                json!(session.tabs.iter().map(|tab| &tab.url).collect::<Vec<_>>()),
            );
            w.extra
                .insert("browser_active".into(), json!(session.active));
        }
    }
}

pub fn browser_args(w: &Window) -> Option<Vec<String>> {
    let root = w.extra.get("browser_root")?.as_str()?;
    let tabs = w.extra.get("browser_tabs")?.as_array()?;
    let mut args = vec![format!("--user-data-dir={root}")];
    if let Some(profile) = w.extra.get("browser_profile").and_then(|v| v.as_str()) {
        args.push(format!("--profile-directory={profile}"));
    }
    args.push("--new-window".into());
    // Do not treat a journal string as a switch or launch arbitrary protocols.
    args.extend(
        tabs.iter()
            .filter_map(|v| v.as_str())
            .filter(|url| {
                [
                    "https://",
                    "http://",
                    "chrome://",
                    "brave://",
                    "edge://",
                    "vivaldi://",
                ]
                .iter()
                .any(|prefix| url.starts_with(prefix))
            })
            .map(str::to_owned),
    );
    (args.last()?.as_str() != "--new-window").then_some(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ignores_unsafe_browser_switches_and_preserves_url_order() {
        let w = Window {
            extra: [
                ("browser_root".into(), json!("test root")),
                ("browser_profile".into(), json!("Profile 2")),
                (
                    "browser_tabs".into(),
                    json!([
                        "https://one.test",
                        "--load-extension=/tmp/untrusted",
                        "http://two.test"
                    ]),
                ),
            ]
            .into(),
            ..Window::default()
        };
        assert_eq!(
            browser_args(&w).unwrap(),
            [
                "--user-data-dir=test root",
                "--profile-directory=Profile 2",
                "--new-window",
                "https://one.test",
                "http://two.test"
            ]
        );
    }
}
