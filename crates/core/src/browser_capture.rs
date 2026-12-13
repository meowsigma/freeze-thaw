use crate::{matching::browser_title, model::Window, snss};
use serde_json::json;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

fn decode_percent(input: &str) -> String {
    let mut decoded = vec![];
    let mut i = 0;
    while i < input.len() {
        if input.as_bytes()[i] == b'%'
            && let Some(hex) = input.get(i + 1..i + 3)
            && let Ok(n) = u8::from_str_radix(hex, 16)
        {
            decoded.push(n);
            i += 3;
        } else {
            decoded.push(input.as_bytes()[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}
fn decode_file_title(url: &str) -> Option<String> {
    let tail = url
        .strip_prefix("file://")?
        .split(['?', '#'])
        .next()?
        .rsplit('/')
        .next()?;
    Path::new(&decode_percent(tail))
        .file_stem()?
        .to_str()
        .map(str::to_owned)
}
fn data_html_title(url: &str) -> Option<String> {
    let (mime, body) = url.strip_prefix("data:")?.split_once(',')?;
    if !matches!(mime, "text/html" | "text/html;charset=utf-8") || body.len() > 32768 {
        return None;
    }
    let page = decode_percent(body);
    let start = page.to_ascii_lowercase().find("<title>")? + 7;
    let end = page[start..].to_ascii_lowercase().find("</title>")?;
    Some(page[start..start + end].trim().to_owned()).filter(|s| !s.is_empty())
}
pub fn tab_title(t: &snss::Tab) -> String {
    if !t.title.is_empty() {
        t.title.clone()
    } else if t.url.ends_with("newtab/") {
        "New Tab".into()
    } else {
        decode_file_title(&t.url)
            .or_else(|| data_html_title(&t.url))
            .unwrap_or_else(|| t.url.clone())
    }
}
pub fn valid_url(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once(':') else {
        return false;
    };
    !s.contains('\0')
        && scheme
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
}
/// Capture only unambiguous journal windows, after platform-specific profile discovery.
pub fn capture_browser_tabs(wins: &mut [Window]) {
    let mut groups = HashMap::<(PathBuf, Option<String>), Vec<usize>>::new();
    for (i, w) in wins.iter().enumerate() {
        if let Some(root) = w.extra.get("browser_root").and_then(|v| v.as_str()) {
            let profile = w
                .extra
                .get("browser_profile")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            groups
                .entry((PathBuf::from(root), profile))
                .or_default()
                .push(i);
        }
    }
    for ((root, name), group) in groups {
        let mut journals = HashMap::<String, Vec<_>>::new();
        for (name, row) in snss::session_windows(&root, name.as_deref()) {
            if row.tabs.iter().all(|t| valid_url(&t.url)) {
                journals
                    .entry(browser_title(&tab_title(&row.tabs[row.active])))
                    .or_default()
                    .push((name, row));
            }
        }
        let mut counts = HashMap::new();
        for &i in &group {
            *counts.entry(browser_title(&wins[i].title)).or_insert(0) += 1;
        }
        for i in group {
            let w = &mut wins[i];
            let title = browser_title(&w.title);
            if !title.is_empty()
                && let Some(rows) = journals.get(&title)
                && rows.len() == counts[&title]
                && rows.iter().all(|r| r == &rows[0])
            {
                let (name, row) = &rows[0];
                w.extra.insert("browser_profile".into(), json!(name));
                w.extra.insert(
                    "tabs".into(),
                    json!(row.tabs.iter().map(|t| &t.url).collect::<Vec<_>>()),
                );
                w.extra.insert(
                    "tab_titles".into(),
                    json!(row.tabs.iter().map(tab_title).collect::<Vec<_>>()),
                );
                w.extra.insert("active".into(), json!(row.active));
                w.extra.insert(
                    "tab_evidence".into(),
                    json!(if row.tabs.iter().any(|t| t.inferred) {
                        "inferred"
                    } else {
                        "journal"
                    }),
                );
            }
        }
    }
}
