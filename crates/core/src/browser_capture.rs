use crate::{
    matching::{browser_page_title, browser_title},
    model::Window,
    snss,
};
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
/// Strip a leading numeric unread/notification badge such as `(6) ` or `(99+) `.
fn strip_unread_badge(s: &str) -> Option<&str> {
    let rest = s.strip_prefix('(')?;
    let (badge, after) = rest.split_once(')')?;
    let digits = badge.strip_suffix('+').unwrap_or(badge);
    if !(1..=6).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let after = after.strip_prefix(char::is_whitespace)?.trim_start();
    (!after.is_empty()).then_some(after)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum MatchKind {
    Exact,
    Relaxed,
}

struct LiveEntry {
    win_idx: usize,
    profile: Option<String>,
    title: String,
}

struct JournalRow {
    profile: String,
    id: i32,
    session: snss::Session,
    title: String,
    aliases: Vec<(String, String)>,
}

fn match_row(live_title: &str, row: &JournalRow, relaxed: bool) -> Option<MatchKind> {
    if live_title.is_empty() {
        return None;
    }
    if live_title == row.title {
        return Some(MatchKind::Exact);
    }
    if !relaxed {
        return None;
    }
    if row.aliases.iter().any(|(_, norm)| norm == live_title) {
        return Some(MatchKind::Relaxed);
    }
    let live_stripped = strip_unread_badge(live_title);
    let row_stripped = strip_unread_badge(&row.title);
    if (live_stripped.is_some() || row_stripped.is_some())
        && live_stripped.unwrap_or(live_title) == row_stripped.unwrap_or(&row.title)
    {
        return Some(MatchKind::Relaxed);
    }
    None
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
        let complete = capture_journal(&mut attempt, |_, _, _| true, true);
        if complete || delay == 550 {
            wins.clone_from_slice(&attempt);
            break;
        }
    }
}

/// A one-shot exact-title read for callers that already poll (e.g. thaw verification).
/// The predicate is applied only after correlation, so excluded rows still count
/// toward ambiguity.
pub fn capture_matching_journal(
    wins: &mut [Window],
    allow: impl Fn(&Path, &str, i32) -> bool,
) -> bool {
    capture_journal(wins, allow, false)
}

fn components(
    w_indices: &[usize],
    r_indices: &[usize],
    edge: impl Fn(usize, usize) -> Option<MatchKind>,
) -> Vec<(Vec<usize>, Vec<usize>, bool)> {
    let mut w_seen = vec![false; w_indices.len()];
    let mut r_seen = vec![false; r_indices.len()];
    let mut out = Vec::new();
    for start in 0..w_indices.len() {
        if w_seen[start] {
            continue;
        }
        let mut comp_w = Vec::new();
        let mut comp_r = Vec::new();
        let mut has_relaxed = false;
        let mut queue_w = vec![start];
        let mut queue_r = Vec::new();
        w_seen[start] = true;
        while !queue_w.is_empty() || !queue_r.is_empty() {
            while let Some(wi) = queue_w.pop() {
                comp_w.push(w_indices[wi]);
                for (ri, &r_id) in r_indices.iter().enumerate() {
                    if let Some(kind) = edge(w_indices[wi], r_id) {
                        has_relaxed |= kind == MatchKind::Relaxed;
                        if !r_seen[ri] {
                            r_seen[ri] = true;
                            queue_r.push(ri);
                        }
                    }
                }
            }
            while let Some(ri) = queue_r.pop() {
                comp_r.push(r_indices[ri]);
                for (wi, &w_id) in w_indices.iter().enumerate() {
                    if let Some(kind) = edge(w_id, r_indices[ri]) {
                        has_relaxed |= kind == MatchKind::Relaxed;
                        if !w_seen[wi] {
                            w_seen[wi] = true;
                            queue_w.push(wi);
                        }
                    }
                }
            }
        }
        out.push((comp_w, comp_r, has_relaxed));
    }
    out
}

fn capture_journal(
    wins: &mut [Window],
    allow: impl Fn(&Path, &str, i32) -> bool,
    relaxed: bool,
) -> bool {
    let mut roots = HashMap::<PathBuf, Vec<usize>>::new();
    for (i, w) in wins.iter().enumerate() {
        if let Some(root) = w.extra.get("browser_root").and_then(|v| v.as_str()) {
            roots.entry(PathBuf::from(root)).or_default().push(i);
        }
    }
    let mut complete = true;
    for (root, indices) in roots {
        let mut live = Vec::with_capacity(indices.len());
        let mut profiles = BTreeSet::new();
        let mut has_unknown = false;
        for i in indices {
            let w = &mut wins[i];
            for key in ["tabs", "tab_titles", "active", "tab_evidence"] {
                w.extra.remove(key);
            }
            let title = browser_title(&w.title);
            let profile = w
                .extra
                .get("browser_profile")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            if let Some(name) = &profile {
                profiles.insert(name.clone());
            } else {
                has_unknown = true;
            }
            live.push(LiveEntry {
                win_idx: i,
                profile,
                title,
            });
        }
        if has_unknown {
            profiles.extend(snss::profile_names(&root));
        }
        let mut rows = Vec::new();
        let mut readable = true;
        for name in profiles {
            if let Some(found) = snss::profile_window_rows(&root, &name) {
                for r in found {
                    let title = browser_title(&tab_title(&r.session.tabs[r.session.active]));
                    let aliases = r
                        .active_aliases
                        .into_iter()
                        .map(|raw| {
                            let norm = browser_title(&raw);
                            (raw, norm)
                        })
                        .filter(|(_, norm)| !norm.is_empty())
                        .collect();
                    rows.push(JournalRow {
                        profile: name.clone(),
                        id: r.id,
                        session: r.session,
                        title,
                        aliases,
                    });
                }
            } else {
                readable = false;
            }
        }

        let mut assign_component = |comp_w: &[usize], comp_r: &[usize]| {
            if comp_w.is_empty() || comp_w.len() != comp_r.len() {
                complete = false;
                return;
            }
            if comp_w.iter().any(|&wi| live[wi].title.is_empty()) {
                complete = false;
                return;
            }
            let first = &rows[comp_r[0]];
            if !first.session.tabs.iter().all(|t| valid_url(&t.url))
                || !comp_r.iter().all(|&ri| {
                    let other = &rows[ri];
                    other.profile == first.profile
                        && other.session == first.session
                        && allow(&root, &other.profile, other.id)
                })
            {
                complete = false;
                return;
            }
            let inferred = first.session.tabs.iter().any(|t| t.inferred);
            complete &= !inferred;
            for &wi in comp_w {
                let w = &mut wins[live[wi].win_idx];
                let mut tab_titles: Vec<String> =
                    first.session.tabs.iter().map(tab_title).collect();
                if browser_title(&tab_titles[first.session.active]) != live[wi].title {
                    let updated = first
                        .aliases
                        .iter()
                        .find(|(_, norm)| norm == &live[wi].title)
                        .map(|(raw, _)| raw.as_str())
                        .unwrap_or_else(|| browser_page_title(&w.title));
                    if !updated.is_empty() {
                        tab_titles[first.session.active] = updated.to_owned();
                    }
                }
                w.extra
                    .insert("browser_profile".into(), json!(first.profile));
                w.extra.insert(
                    "tabs".into(),
                    json!(
                        first
                            .session
                            .tabs
                            .iter()
                            .map(|t| &t.url)
                            .collect::<Vec<_>>()
                    ),
                );
                w.extra.insert("tab_titles".into(), json!(tab_titles));
                w.extra.insert("active".into(), json!(first.session.active));
                w.extra.insert(
                    "tab_evidence".into(),
                    json!(if inferred { "inferred" } else { "journal" }),
                );
            }
        };

        let known_w: Vec<usize> = (0..live.len())
            .filter(|&i| live[i].profile.is_some())
            .collect();
        let unknown_w: Vec<usize> = (0..live.len())
            .filter(|&i| live[i].profile.is_none())
            .collect();
        let all_r: Vec<usize> = (0..rows.len()).collect();
        let mut reserved_r = vec![false; rows.len()];
        let mut deferred_w = Vec::new();

        // Resolve known-profile windows first so an unknown-profile window cannot
        // borrow rows from a known profile's exact bucket. If a known component
        // relies on relaxed matching and an unknown window also matches any of its
        // rows, defer it to the combined graph so both fail closed together.
        for (comp_w, comp_r, has_relaxed) in components(&known_w, &all_r, |wi, ri| {
            let p = live[wi].profile.as_deref()?;
            (rows[ri].profile == p)
                .then(|| match_row(&live[wi].title, &rows[ri], relaxed))
                .flatten()
        }) {
            let contested = has_relaxed
                && comp_r.iter().any(|&ri| {
                    unknown_w
                        .iter()
                        .any(|&ui| match_row(&live[ui].title, &rows[ri], relaxed).is_some())
                });
            if contested {
                deferred_w.extend(comp_w);
                continue;
            }
            for &ri in &comp_r {
                reserved_r[ri] = true;
            }
            assign_component(&comp_w, &comp_r);
        }

        let mut remaining_w = unknown_w;
        remaining_w.extend(deferred_w);
        if !remaining_w.is_empty() {
            if !readable {
                complete = false;
                continue;
            }
            let open_r: Vec<usize> = (0..rows.len()).filter(|&ri| !reserved_r[ri]).collect();
            for (comp_w, comp_r, _) in components(&remaining_w, &open_r, |wi, ri| {
                if let Some(p) = live[wi].profile.as_deref()
                    && rows[ri].profile != p
                {
                    return None;
                }
                match_row(&live[wi].title, &rows[ri], relaxed)
            }) {
                assign_component(&comp_w, &comp_r);
            }
        }
    }
    complete
}
