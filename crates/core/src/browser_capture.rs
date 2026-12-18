use crate::{matching::browser_title, model::Window, snss};
use serde_json::json;
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
    time::Duration,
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
    capture_with_retry(wins, std::thread::sleep);
}

fn capture_with_retry(wins: &mut [Window], mut wait: impl FnMut(Duration)) {
    // A single shared budget, regardless of the number of windows or profiles.
    for delay in [0, 100, 250, 550] {
        if delay != 0 {
            wait(Duration::from_millis(delay));
        }
        // Match against the original profile hints on every attempt. Do not
        // promote a profile inferred on an earlier pass to a new input hint.
        let mut attempt = wins.to_vec();
        let complete = capture_matching_journal(&mut attempt, |_, _, _| true);
        if complete || delay == 550 {
            wins.clone_from_slice(&attempt);
            break;
        }
    }
}

/// A one-shot read for callers that already poll. The predicate is applied
/// only after correlation, so excluded rows still count toward ambiguity.
pub fn capture_matching_journal(
    wins: &mut [Window],
    allow: impl Fn(&Path, &str, i32) -> bool,
) -> bool {
    let mut roots = HashMap::<PathBuf, Vec<usize>>::new();
    for (i, w) in wins.iter().enumerate() {
        if let Some(root) = w.extra.get("browser_root").and_then(|v| v.as_str()) {
            roots.entry(PathBuf::from(root)).or_default().push(i);
        }
    }
    let mut complete = true;
    for (root, indices) in roots {
        let mut known = HashMap::<(String, String), Vec<usize>>::new();
        let mut unknown = HashMap::<String, Vec<usize>>::new();
        let mut profiles = BTreeSet::new();
        for i in indices {
            let w = &mut wins[i];
            for key in ["tabs", "tab_titles", "active", "tab_evidence"] {
                w.extra.remove(key);
            }
            let title = browser_title(&w.title);
            if let Some(name) = w.extra.get("browser_profile").and_then(|v| v.as_str()) {
                profiles.insert(name.to_owned());
                known.entry((name.into(), title)).or_default().push(i);
            } else {
                unknown.entry(title).or_default().push(i);
            }
        }
        if !unknown.is_empty() {
            profiles.extend(snss::profile_names(&root));
        }
        let mut journals = HashMap::<(String, String), Vec<_>>::new();
        let mut readable = true;
        for name in profiles {
            if let Some(rows) = snss::profile_windows(&root, &name) {
                for (id, row) in rows {
                    let title = browser_title(&tab_title(&row.tabs[row.active]));
                    journals.entry((name.clone(), title)).or_default().push((
                        name.clone(),
                        id,
                        row,
                    ));
                }
            } else {
                readable = false;
            }
        }
        let mut assign =
            |title: &str, indices: Vec<usize>, rows: Vec<(String, i32, snss::Session)>| {
                if title.is_empty() || rows.len() != indices.len() {
                    complete = false;
                    return;
                }
                let (name, _, row) = &rows[0];
                if !row.tabs.iter().all(|t| valid_url(&t.url))
                    || !rows
                        .iter()
                        .all(|(n, id, other)| n == name && other == row && allow(&root, n, *id))
                {
                    complete = false;
                    return;
                }
                let inferred = row.tabs.iter().any(|t| t.inferred);
                complete &= !inferred;
                for i in indices {
                    let w = &mut wins[i];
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
                        json!(if inferred { "inferred" } else { "journal" }),
                    );
                }
            };
        for (key, indices) in known {
            // Reserve this profile/title even if its live and disk counts do
            // not match; an unknown-profile window cannot borrow those rows.
            let rows = journals.remove(&key).unwrap_or_default();
            assign(&key.1, indices, rows);
        }
        for (title, indices) in unknown {
            let rows = if readable {
                journals
                    .iter_mut()
                    .filter(|((_, t), _)| t == &title)
                    .flat_map(|(_, rows)| std::mem::take(rows))
                    .collect()
            } else {
                vec![]
            };
            assign(&title, indices, rows);
        }
    }
    complete
}
