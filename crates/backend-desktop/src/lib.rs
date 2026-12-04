pub use freeze_thaw_core::browser_capture::capture_browser_tabs;
use freeze_thaw_core::model::Window;

pub fn browser_args(w: &Window) -> Option<Vec<String>> {
    let root = w.extra.get("browser_root")?.as_str()?;
    let tabs = w
        .extra
        .get("tabs")
        .or_else(|| w.extra.get("browser_tabs"))?
        .as_array()?;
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
    use serde_json::json;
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
