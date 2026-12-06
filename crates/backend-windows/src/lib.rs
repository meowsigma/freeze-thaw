#[cfg(any(windows, test))]
mod geometry;
#[cfg(windows)]
mod native;
#[cfg(windows)]
pub use native::Windows;

#[cfg(any(windows, test))]
fn exe_key(path: &str) -> String {
    path.replace('/', "\\").to_lowercase()
}

#[cfg(any(windows, test))]
fn browser_root(path: &str) -> Option<&'static str> {
    let exe = exe_key(path);
    Some(match exe.rsplit('\\').next()? {
        "chrome.exe" if exe.contains("\\chrome beta\\") => "Google/Chrome Beta/User Data",
        "chrome.exe" if exe.contains("\\chrome dev\\") => "Google/Chrome Dev/User Data",
        "chrome.exe" if exe.contains("\\chrome sxs\\") => "Google/Chrome SxS/User Data",
        "chrome.exe" if exe.contains("\\chromium\\") => "Chromium/User Data",
        "chrome.exe" => "Google/Chrome/User Data",
        "chromium.exe" => "Chromium/User Data",
        "brave.exe" if exe.contains("\\brave-browser-beta\\") => {
            "BraveSoftware/Brave-Browser-Beta/User Data"
        }
        "brave.exe" if exe.contains("\\brave-browser-nightly\\") => {
            "BraveSoftware/Brave-Browser-Nightly/User Data"
        }
        "brave.exe" => "BraveSoftware/Brave-Browser/User Data",
        "msedge.exe" if exe.contains("\\edge beta\\") => "Microsoft/Edge Beta/User Data",
        "msedge.exe" if exe.contains("\\edge dev\\") => "Microsoft/Edge Dev/User Data",
        "msedge.exe" if exe.contains("\\edge sxs\\") => "Microsoft/Edge SxS/User Data",
        "msedge.exe" => "Microsoft/Edge/User Data",
        "vivaldi.exe" => "Vivaldi/User Data",
        _ => return None,
    })
}

#[cfg(any(windows, test))]
mod identity;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::plan;
    use freeze_thaw_core::model::Window;
    use freeze_thaw_core::thaw::Decision;
    use serde_json::json;

    #[test]
    fn chrome_channels_and_edge_have_separate_session_roots() {
        assert_eq!(
            browser_root(r"C:\Program Files\Google\Chrome Beta\Application\chrome.exe"),
            Some("Google/Chrome Beta/User Data")
        );
        assert_eq!(
            browser_root(r"C:\msedge.exe"),
            Some("Microsoft/Edge/User Data")
        );
        assert_eq!(browser_root(r"C:\notepad.exe"), None);
    }

    #[test]
    fn restore_ignores_recycled_addresses_and_requires_executable_and_title() {
        let saved = Window {
            class: r"C:\Files\chrome.exe".into(),
            title: "Docs - Google Chrome".into(),
            address: "123".into(),
            extra: [("browser_root".into(), json!("path"))].into(),
            ..Window::default()
        };
        let wrong_title = Window {
            title: "Other - Google Chrome".into(),
            ..saved.clone()
        };
        let wrong_exe = Window {
            class: r"C:\Other\chrome.exe".into(),
            ..saved.clone()
        };
        let matching = Window {
            address: "456".into(),
            class: saved.class.to_lowercase(),
            ..saved.clone()
        };
        assert!(matches!(
            plan(
                &[saved],
                vec![wrong_title, wrong_exe, matching],
                exe_key,
                |_| unreachable!()
            )
            .decisions
            .as_slice(),
            [Decision::Retain(2)]
        ));
    }
    #[test]
    fn another_document_from_same_exe_stays_missing() {
        let saved = Window {
            class: r"C:\editor.exe".into(),
            title: "Draft A".into(),
            ..Window::default()
        };
        let different = Window {
            title: "Draft B".into(),
            ..saved.clone()
        };
        assert!(matches!(
            plan(&[saved], vec![different], exe_key, |_| Ok(vec![]))
                .decisions
                .as_slice(),
            [Decision::Launch(_)]
        ));
    }
}
