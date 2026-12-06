#[cfg(any(target_os = "macos", test))]
mod geometry;
#[cfg(target_os = "macos")]
mod native;
#[cfg(any(target_os = "macos", test))]
mod planning;
#[cfg(target_os = "macos")]
pub use native::MacOs;

#[cfg(any(target_os = "macos", test))]
fn bundle_path(exe: &str) -> Option<&str> {
    let (bundle, _) = exe.rsplit_once("/Contents/MacOS/")?;
    bundle.ends_with(".app").then_some(bundle)
}

/// Convert the file URL reported by Accessibility into an absolute local path.
/// AXDocument normally returns this form, while AXURL sometimes does. Network
/// hosts and malformed percent escapes are intentionally not launchable.
#[cfg(any(target_os = "macos", test))]
fn document_path_from_file_url(value: &str) -> Option<String> {
    let remainder = value.strip_prefix("file://")?;
    let (host, encoded_path) = if remainder.starts_with('/') {
        ("", remainder)
    } else {
        let (host, _) = remainder.split_once('/')?;
        (host, &remainder[host.len()..])
    };
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    if encoded_path.starts_with("//") || encoded_path.contains(['?', '#']) {
        return None;
    }

    let bytes = encoded_path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            decoded.push(bytes[index]);
            index += 1;
            continue;
        }
        let high = hex(bytes.get(index + 1).copied()?)?;
        let low = hex(bytes.get(index + 2).copied()?)?;
        decoded.push(high << 4 | low);
        index += 3;
    }
    let path = String::from_utf8(decoded).ok()?;
    (path.starts_with('/') && !path.contains('\0')).then_some(path)
}

#[cfg(any(target_os = "macos", test))]
fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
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

    #[test]
    fn parses_local_document_urls_without_accepting_remote_urls() {
        assert_eq!(
            document_path_from_file_url("file:///Users/example/Plan%20%CE%A9.txt"),
            Some("/Users/example/Plan Ω.txt".into())
        );
        assert_eq!(
            document_path_from_file_url("file://localhost/Users/example/Plan.txt"),
            Some("/Users/example/Plan.txt".into())
        );
        for invalid in [
            "https://example.test/Plan.txt",
            "file://server/Users/example/Plan.txt",
            "file:///Users/example/bad%ZZ.txt",
            "file:///Users/example/Plan.txt?copy=1",
            "file:////server/Plan.txt",
        ] {
            assert_eq!(document_path_from_file_url(invalid), None, "{invalid}");
        }
    }
}
#[cfg(target_os = "macos")]
mod launch;
