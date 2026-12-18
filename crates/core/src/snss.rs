//! Chromium session-service command journal (SNSS v1/v3). No browser state is modified.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
};

const MAX: u64 = 16 * 1024 * 1024;
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Tab {
    pub inferred: bool,
    pub url: String,
    pub title: String,
}
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Session {
    pub tabs: Vec<Tab>,
    pub active: usize,
}
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct WindowRow {
    pub id: i32,
    pub session: Session,
    pub active_aliases: Vec<String>,
    pub tab_request_urls: Vec<Vec<String>>,
}
#[derive(Clone)]
struct NavEntry {
    tab: Tab,
    original_request_url: Option<String>,
}
#[derive(Default)]
struct History {
    window: Option<i32>,
    position: i32,
    selected: i32,
    nav: BTreeMap<i32, NavEntry>,
}
fn i32_at(b: &[u8], i: usize) -> Option<i32> {
    Some(i32::from_le_bytes(
        b.get(i..i.checked_add(4)?)?.try_into().ok()?,
    ))
}
fn skip_pickle_bytes(d: &[u8], pos: usize) -> Option<usize> {
    let len = usize::try_from(i32_at(d, pos)?).ok()?;
    let start = pos.checked_add(4)?;
    d.get(start..start.checked_add(len)?)?;
    start.checked_add(len.checked_add(3)? & !3)
}
fn pickle_str(d: &[u8], pos: usize) -> Option<(String, usize)> {
    let len = usize::try_from(i32_at(d, pos)?).ok()?;
    let start = pos.checked_add(4)?;
    let bytes = d.get(start..start.checked_add(len)?)?;
    let next = start.checked_add(len.checked_add(3)? & !3)?;
    Some((String::from_utf8_lossy(bytes).into_owned(), next))
}
/// Optional `original_request_url` from Chromium's `SerializedNavigationEntry` pickle.
fn original_request_url(d: &[u8], after_title: usize) -> Option<String> {
    let pos = skip_pickle_bytes(d, after_title)?; // encoded_page_state
    let pos = pos.checked_add(8)?; // transition_type + type_mask
    let pos = skip_pickle_bytes(d, pos)?; // referrer_url
    let pos = pos.checked_add(4)?; // referrer_policy
    let (url, _) = pickle_str(d, pos)?;
    (!url.is_empty()).then_some(url)
}
fn navigation(d: &[u8]) -> Option<(i32, i32, NavEntry)> {
    if usize::try_from(i32_at(d, 0)?).ok()? != d.len().checked_sub(4)? {
        return None;
    }
    let tab = i32_at(d, 4)?;
    if tab < 0 {
        return None;
    }
    let index = i32_at(d, 8)?;
    let (url, start) = pickle_str(d, 12)?;
    let chars = usize::try_from(i32_at(d, start)?).ok()?;
    let title_bytes = chars.checked_mul(2)?;
    let title = d.get(start + 4..(start + 4).checked_add(title_bytes)?)?;
    let title = String::from_utf16_lossy(
        &title
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&b| u16::from_le_bytes(b))
            .collect::<Vec<_>>(),
    );
    let after_title = (start + 4)
        .checked_add(title_bytes.checked_add(3)? & !3)
        .unwrap_or(d.len());
    let original_request_url = original_request_url(d, after_title);
    Some((
        tab,
        index,
        NavEntry {
            tab: Tab {
                url,
                title,
                inferred: false,
            },
            original_request_url,
        },
    ))
}
pub fn parse(d: &[u8]) -> Option<Vec<Session>> {
    Some(
        parse_rows(d, false)?
            .into_iter()
            .map(|row| row.session)
            .collect(),
    )
}

fn parse_rows(mut d: &[u8], complete: bool) -> Option<Vec<WindowRow>> {
    if d.get(..4)? != b"SNSS" || !matches!(i32_at(d, 4)?, 1 | 3) {
        return None;
    }
    d = &d[8..];
    let mut tabs = BTreeMap::<i32, History>::new();
    let mut active = BTreeMap::new();
    let mut closed = BTreeSet::new();
    while d.len() >= 3 {
        let n = usize::from(u16::from_le_bytes([d[0], d[1]]));
        if n == 0 || n + 2 > d.len() {
            break;
        } // partial tail left by the live writer
        let id = d[2];
        let data = &d[3..n + 2];
        d = &d[n + 2..];
        match id {
            6 => {
                let (tab, index, row) = navigation(data)?;
                tabs.entry(tab).or_default().nav.insert(index, row);
            }
            16 => {
                tabs.remove(&i32_at(data, 0)?);
            }
            17 => {
                closed.insert(i32_at(data, 0)?);
            }
            0 | 2 | 5 | 7 | 8 | 11 | 24 => {
                let a = i32_at(data, 0)?;
                let b = i32_at(data, 4)?;
                if id == 8 {
                    active.insert(a, b);
                    continue;
                }
                let t = tabs.entry(if id == 0 { b } else { a }).or_default();
                match id {
                    0 => t.window = Some(a),
                    2 => t.position = b,
                    7 => t.selected = b,
                    5 => t.nav.retain(|k, _| *k < b),
                    _ => {
                        let (start, count) = if id == 11 {
                            (0, b)
                        } else {
                            (b, i32_at(data, 8)?)
                        };
                        if start < 0 || count <= 0 {
                            return None;
                        }
                        let end = start.checked_add(count)?;
                        t.nav = std::mem::take(&mut t.nav)
                            .into_iter()
                            .filter_map(|(i, v)| {
                                if i < start {
                                    Some((i, v))
                                } else if i >= end {
                                    Some((i - count, v))
                                } else {
                                    None
                                }
                            })
                            .collect();
                        if t.selected >= end {
                            t.selected -= count;
                        } else if t.selected >= start {
                            t.selected = start - 1;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if complete && !d.is_empty() {
        return None;
    }
    let mut rows = BTreeMap::<_, Vec<_>>::new();
    for (tab, h) in tabs {
        let Some(win) = h.window.filter(|w| !closed.contains(w)) else {
            continue;
        };
        let selected_entry = h
            .nav
            .range(h.selected..)
            .next()
            .or_else(|| h.nav.last_key_value())
            .map(|(_, v)| v);
        let mut nav = selected_entry
            .map(|v| v.tab.clone())
            .unwrap_or_else(|| Tab {
                inferred: true,
                url: "chrome://newtab/".into(),
                title: "New Tab".into(),
            });
        if !h.nav.contains_key(&h.selected) {
            nav.inferred = true;
        }
        let mut request_urls = vec![nav.url.clone()];
        let mut push_url = |u: &str| {
            if !u.is_empty() && !request_urls.iter().any(|existing| existing == u) {
                request_urls.push(u.to_owned());
            }
        };
        if let Some(orig) = selected_entry.and_then(|e| e.original_request_url.as_deref()) {
            push_url(orig);
        }
        if let Some((_, first)) = h.nav.first_key_value() {
            push_url(&first.tab.url);
            if let Some(orig) = first.original_request_url.as_deref() {
                push_url(orig);
            }
        }
        let mut aliases = Vec::new();
        for entry in h.nav.values() {
            if !entry.tab.title.is_empty()
                && entry.tab.url == nav.url
                && entry.tab.title != nav.title
                && !aliases.contains(&entry.tab.title)
            {
                aliases.push(entry.tab.title.clone());
            }
        }
        rows.entry(win)
            .or_default()
            .push((h.position, tab, nav, aliases, request_urls));
    }
    Some(
        rows.into_iter()
            .map(|(win, mut rows)| {
                rows.sort_by_key(|(position, tab, _, _, _)| (*position, *tab));
                let selection = active
                    .get(&win)
                    .and_then(|wanted| rows.iter().position(|(p, _, _, _, _)| p == wanted));
                if selection.is_none() {
                    rows[0].2.inferred = true;
                }
                let active = selection.unwrap_or(0);
                let active_aliases = rows[active].3.clone();
                let mut tabs = Vec::with_capacity(rows.len());
                let mut tab_request_urls = Vec::with_capacity(rows.len());
                for (_, _, t, _, reqs) in rows {
                    tabs.push(t);
                    tab_request_urls.push(reqs);
                }
                WindowRow {
                    id: win,
                    session: Session { tabs, active },
                    active_aliases,
                    tab_request_urls,
                }
            })
            .collect(),
    )
}

pub fn session_windows(root: &Path, profile: Option<&str>) -> Vec<(String, Session)> {
    let profiles = profile.map_or_else(|| profile_names(root), |p| vec![p.to_owned()]);
    profiles
        .into_iter()
        .flat_map(|name| {
            profile_windows(root, &name)
                .unwrap_or_default()
                .into_iter()
                .map(move |(_, row)| (name.clone(), row))
        })
        .collect()
}

pub(crate) fn profile_names(root: &Path) -> Vec<String> {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect()
}

/// `None` means the current journal could not be read reliably, not that it was empty.
pub fn profile_window_rows(root: &Path, profile: &str) -> Option<Vec<WindowRow>> {
    newest_session(&root.join(profile).join("Sessions"))
        .ok()?
        .map_or_else(
            || Some(vec![]),
            |(path, len, modified)| {
                if len > MAX {
                    return None;
                }
                let mut f = fs::File::open(path).ok()?;
                let mut buf = Vec::new();
                (&mut f).take(len + 1).read_to_end(&mut buf).ok()?;
                let end = f.metadata().ok()?;
                if buf.len() as u64 != len || end.len() != len || end.modified().ok()? != modified {
                    return None;
                }
                parse_rows(&buf, true)
            },
        )
}

/// `None` means the current journal could not be read reliably, not that it was empty.
pub fn profile_windows(root: &Path, profile: &str) -> Option<Vec<(i32, Session)>> {
    Some(
        profile_window_rows(root, profile)?
            .into_iter()
            .map(|r| (r.id, r.session))
            .collect(),
    )
}

fn newest_session(
    dir: &Path,
) -> std::io::Result<Option<(std::path::PathBuf, u64, std::time::SystemTime)>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut newest = None;
    for e in entries {
        let e = e?;
        let name = e.file_name();
        let Some(suffix) = name.to_str().and_then(|n| n.strip_prefix("Session_")) else {
            continue;
        };
        if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let metadata = e.metadata()?;
        if metadata.is_file() {
            let row = (metadata.modified()?, e.path(), metadata.len());
            newest = Some(newest.map_or(row.clone(), |old| row.max(old)));
        }
    }
    Ok(newest.map(|(modified, path, len)| (path, len, modified)))
}
