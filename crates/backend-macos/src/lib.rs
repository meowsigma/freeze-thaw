#[cfg(target_os = "macos")]
mod native;
#[cfg(target_os = "macos")]
pub use native::MacOs;

#[cfg(any(target_os = "macos", test))]
fn bundle_path(exe: &str) -> Option<&str> {
    let (bundle, _) = exe.rsplit_once("/Contents/MacOS/")?;
    bundle.ends_with(".app").then_some(bundle)
}

#[cfg(any(target_os = "macos", test))]
fn browser_root(bundle: &str) -> Option<&'static str> {
    Some(match bundle.rsplit('/').next()? {
        "Google Chrome.app" => "Google/Chrome",
        "Google Chrome Beta.app" => "Google/Chrome Beta",
        "Google Chrome Dev.app" => "Google/Chrome Dev",
        "Google Chrome Canary.app" => "Google/Chrome Canary",
        "Brave Browser.app" => "BraveSoftware/Brave-Browser",
        "Brave Browser Beta.app" => "BraveSoftware/Brave-Browser-Beta",
        "Brave Browser Nightly.app" => "BraveSoftware/Brave-Browser-Nightly",
        "Chromium.app" => "Chromium",
        "Microsoft Edge.app" => "Microsoft Edge",
        "Microsoft Edge Beta.app" => "Microsoft Edge Beta",
        "Microsoft Edge Dev.app" => "Microsoft Edge Dev",
        "Microsoft Edge Canary.app" => "Microsoft Edge Canary",
        "Vivaldi.app" => "Vivaldi",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identifies_bundle_and_browser_from_running_image() {
        let bundle =
            bundle_path("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome").unwrap();
        assert_eq!(bundle, "/Applications/Google Chrome.app");
        assert_eq!(browser_root(bundle), Some("Google/Chrome"));
        assert_eq!(bundle_path("/usr/bin/zsh"), None);
    }
}
// Share the conservative native matching policy without using the tiler matcher.
#[cfg(target_os = "macos")]
#[path = "../../backend-windows/src/identity.rs"]
mod identity;
#[cfg(target_os = "macos")]
mod launch;
