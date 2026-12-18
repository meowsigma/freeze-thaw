use crate::{browser_capture::valid_url, matching::browser_family, model::Snapshot};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Local, NaiveDateTime, TimeZone};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const STAMP: &str = "%Y%m%d-%H%M%S";
const SAVED: &str = "%F %T";
static SEQ: AtomicU64 = AtomicU64::new(0);
#[derive(Clone)]
pub struct Store {
    pub root: PathBuf,
}
/// How long undo returns to, and thinning protects, the layout a freeze replaced.
const REPLACED_FOR_SECS: i64 = 24 * 3600;
impl Store {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
    pub fn text(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap_or_default()
    }
    pub fn get<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        load(&self.path(name))
    }
    pub fn clear(&self, name: &str) -> Result<()> {
        remove(&self.path(name))
    }
    pub fn set(&self, name: &str, text: &str) -> Result<()> {
        write(&self.path(name), text.as_bytes())
    }
    pub fn put(&self, name: &str, value: &impl Serialize) -> Result<()> {
        save(&self.path(name), value)
    }
    pub fn list(&self, folder: &str) -> Vec<PathBuf> {
        let mut files: Vec<_> = fs::read_dir(self.path(folder))
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_type().is_ok_and(|k| k.is_file())
                    && e.path().extension().is_some_and(|x| x == "json")
            })
            .map(|e| e.path())
            .collect();
        files.sort();
        files
    }
    pub fn source(&self) -> Option<PathBuf> {
        self.resolve_source(None, &mut vec![])
            .ok()
            .flatten()
            .map(|(p, _)| p)
    }
    pub fn resolve_source(
        &self,
        explicit: Option<&Path>,
        warnings: &mut Vec<String>,
    ) -> Result<Option<(PathBuf, Snapshot)>> {
        if let Some(p) = self.selected_path(explicit)? {
            let snap = read_snapshot(&p)?;
            return Ok(Some((p, snap)));
        }
        let mut autos: Vec<_> = self
            .list("autosaves")
            .into_iter()
            .filter_map(|p| Some((p.file_name()?.to_owned(), true, p)))
            .collect();
        if !self.path("freezes").is_dir() {
            for p in self.legacy_paths() {
                match read_snapshot(&p) {
                    Ok(v) => {
                        let key = NaiveDateTime::parse_from_str(&v.saved, SAVED)
                            .map(|dt| format!("{}.json", dt.format(STAMP)))
                            .unwrap_or_else(|_| v.saved);
                        autos.push((key.into(), false, p));
                    }
                    Err(e) => warnings.push(format!("Skipping {e:#}")),
                }
            }
        }
        autos.sort();
        for p in self
            .list("freezes")
            .into_iter()
            .rev()
            .chain(autos.into_iter().rev().map(|(_, _, p)| p))
        {
            match read_snapshot(&p) {
                Ok(v) => return Ok(Some((p, v))),
                Err(e) => warnings.push(format!("Skipping {e:#}")),
            }
        }
        Ok(None)
    }
    /// Resolve an automatic login offer, without changing the manual selection.
    /// Compare capture time, not just the filename: an autosave may have been
    /// refreshed in a slot whose name predates a manual freeze.
    pub fn resolve_login_source(
        &self,
        explicit: Option<&Path>,
        warnings: &mut Vec<String>,
    ) -> Result<Option<(PathBuf, Snapshot)>> {
        if let Some(p) = self.selected_path(explicit)? {
            let snap = read_snapshot(&p)?;
            return Ok(Some((p, snap)));
        }
        let freezes = self.list("freezes");
        // Older versions encoded `use` on the latest freeze as empty current.
        if self
            .get::<Value>("undo.json")
            .is_some_and(|v| v["action"] == "use" && v.get("file").is_none())
            && let Some(p) = freezes.last()
        {
            return Ok(Some((p.clone(), read_snapshot(p)?)));
        }
        let legacy = if self.path("freezes").is_dir() {
            vec![]
        } else {
            self.legacy_paths()
        };
        let mut best = None;
        for (freeze, p) in self
            .list("autosaves")
            .into_iter()
            .chain(legacy)
            .map(|p| (false, p))
            .chain(freezes.into_iter().map(|p| (true, p)))
        {
            match read_snapshot(&p) {
                Ok(s) if !recovery_complete(&s) => {
                    warnings.push(format!("Skipping incomplete snapshot {}", p.display()));
                }
                Ok(s) => {
                    let at = match saved_at(&s).map_or_else(|| stamp(&p), Ok) {
                        Ok(at) => at,
                        Err(e) => {
                            warnings.push(format!("Skipping snapshot {}: {e:#}", p.display()));
                            continue;
                        }
                    };
                    let key = (at, freeze, &p);
                    if best
                        .as_ref()
                        .is_none_or(|(time, manual, path, _)| key > (*time, *manual, path))
                    {
                        best = Some((at, freeze, p, s));
                    }
                }
                Err(e) => warnings.push(format!("Skipping {e:#}")),
            }
        }
        Ok(best.map(|(_, _, p, s)| (p, s)))
    }
    fn selected_path(&self, explicit: Option<&Path>) -> Result<Option<PathBuf>> {
        if let Some(p) = explicit {
            return Ok(Some(p.to_owned()));
        }
        match fs::read_to_string(self.path("current")) {
            Ok(p) => Ok((!p.is_empty()).then(|| p.into())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).context("reading current snapshot selection"),
        }
    }
    fn legacy_paths(&self) -> Vec<PathBuf> {
        let mut paths: Vec<_> = self
            .list("")
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("history-"))
            })
            .collect();
        paths.extend(
            ["layout.prev.json", "layout.undo.json", "layout.json"]
                .map(|n| self.path(n))
                .into_iter()
                .filter(|p| p.is_file()),
        );
        paths
    }
    pub fn safe(&self, path: &Path) -> Result<PathBuf> {
        let canonical = path
            .canonicalize()
            .with_context(|| format!("resolving snapshot {}", path.display()))?;
        for folder in ["freezes", "autosaves"] {
            if let Ok(dir) = self.path(folder).canonicalize()
                && canonical.parent() == Some(&dir)
                && canonical.is_file()
                && canonical.extension().is_some_and(|x| x == "json")
            {
                return Ok(canonical);
            }
        }
        bail!(
            "snapshot {} is not in freezes/ or autosaves/",
            path.display()
        )
    }
    pub fn initialize(&self) -> Result<()> {
        if self.path("freezes").is_dir() {
            return Ok(());
        }
        fs::create_dir_all(self.path("autosaves"))?;
        let legacy = self.legacy_paths();
        let mut seen = HashSet::new();
        for path in legacy {
            fs::create_dir_all(self.path("legacy"))?;
            let bytes = fs::read(&path)?;
            write(&self.path("legacy").join(path.file_name().unwrap()), &bytes)?;
            if let Some(v) = load::<Value>(&path)
                && let Some(saved) = v["saved"].as_str()
                && seen.insert(v["windows"].to_string())
                && let Ok(dt) = NaiveDateTime::parse_from_str(saved, SAVED)
            {
                let dest = self
                    .path("autosaves")
                    .join(format!("{}.json", dt.format(STAMP)));
                if !dest.exists() {
                    write(&dest, &bytes)?;
                }
            }
            remove(&path)?;
        }
        fs::create_dir_all(self.path("freezes"))?;
        let current = self.text("current");
        self.prune_autos(Local::now(), Some(Path::new(&current)))
    }
    pub fn snapshot(
        &self,
        folder: &str,
        d: &Snapshot,
        now: DateTime<Local>,
        replace: Option<&Path>,
    ) -> Result<PathBuf> {
        let p = if let Some(p) = replace {
            p.to_owned()
        } else {
            let mut stamp = now;
            let mut p = self
                .path(folder)
                .join(format!("{}.json", stamp.format(STAMP)));
            while p.exists() {
                stamp += Duration::seconds(1);
                p = self
                    .path(folder)
                    .join(format!("{}.json", stamp.format(STAMP)));
            }
            p
        };
        save(&p, d)?;
        Ok(p)
    }
    pub fn freeze(&self, d: &Snapshot, now: DateTime<Local>) -> Result<()> {
        // The layout this freeze replaces, resolved even when `current` is "newest".
        // It is protected from autosave thinning while undo can return to it.
        let replaced = self.source();
        let p = self.snapshot("freezes", d, now, None)?;
        self.put("undo.json",&json!({"action":"freeze","file":p,"prev":self.text("current"),"replaced":replaced,"at":now.timestamp(),"when":now.format("%H:%M").to_string()}))?;
        self.set("current", "")?;
        let unnamed: Vec<_> = self
            .list("freezes")
            .into_iter()
            .filter(|p| load::<Snapshot>(p).is_some_and(|s| s.name.unwrap_or_default().is_empty()))
            .collect();
        for p in unnamed.iter().take(unnamed.len().saturating_sub(15)) {
            remove(p)?;
        }
        self.clear("pending-thaw")
    }
    pub fn autosave(&self, mut d: Snapshot, now: DateTime<Local>) -> Result<bool> {
        let paths = self.list("autosaves");
        let current = self.text("current");
        let selected = (!current.is_empty()).then(|| PathBuf::from(current));
        let mut replace = None;
        // Check all recent generations, not just the most recent sample. A lower
        // sample may coalesce with other lower samples, never with the high-water mark.
        let mut recent = paths
            .iter()
            .rev()
            .filter_map(|p| {
                let modified: DateTime<Local> = fs::metadata(p).ok()?.modified().ok()?.into();
                (now - modified < Duration::minutes(15)).then_some(p)
            })
            .peekable();
        let m = d.windows.len();
        let complete = recovery_complete(&d);
        let prior_high = if let Some(last) = paths.last() {
            let recent_last = recent.next_if_eq(&last).is_some();
            let prior_high = recent
                .filter_map(|p| load::<Snapshot>(p).map(|s| s.windows.len()))
                .max()
                .unwrap_or_default();
            if let Some(prev) = load::<Snapshot>(last) {
                let n = prev.windows.len();
                if now - stamp(last)? < Duration::minutes(10)
                    && selected.as_ref() != Some(last)
                    && (complete || !recovery_complete(&prev))
                    && (!recent_last || m >= n || prior_high >= n)
                {
                    d.name = prev.name;
                    replace = Some(last.as_path());
                }
                prior_high.max(if recent_last { n } else { 0 })
            } else {
                prior_high
            }
        } else {
            0
        };
        if m.saturating_mul(5) < prior_high.saturating_mul(3) && prior_high.saturating_sub(m) >= 2 {
            return Ok(false);
        }
        self.snapshot("autosaves", &d, now, replace)?;
        self.prune_autos(now, selected.as_deref())?;
        Ok(true)
    }
    pub fn prune_autos(&self, now: DateTime<Local>, selected: Option<&Path>) -> Result<()> {
        let all = self.list("autosaves");
        let times = all.iter().map(|p| stamp(p)).collect::<Result<Vec<_>>>()?;
        let mut keep: HashSet<_> = thin(
            now,
            &times,
            all.iter().position(|p| Some(p.as_path()) == selected),
        )
        .into_iter()
        .collect();
        // Incomplete or unreadable samples must not take the only slot in a
        // complete recovery bucket. Always retain the newest complete layout,
        // even after the normal age limit, until a complete successor exists.
        let mut complete = vec![];
        let mut newest = None;
        for (i, p) in all.iter().enumerate() {
            if let Some(s) = load::<Snapshot>(p).filter(recovery_complete) {
                complete.push(i);
                let at = saved_at(&s).unwrap_or(times[i]);
                newest = Some(newest.map_or((at, i), |prior| std::cmp::max(prior, (at, i))));
            }
        }
        let complete_times: Vec<_> = complete.iter().map(|&i| times[i]).collect();
        keep.extend(
            thin(now, &complete_times, None)
                .into_iter()
                .map(|i| complete[i]),
        );
        keep.extend(newest.map(|(_, i)| i));
        // Never thin away the layout the last freeze replaced while undo can restore it.
        if let Some(replaced) = self
            .get::<Value>("undo.json")
            .and_then(|u| Self::replaced_layout(&u, now))
            && let Some(i) = all.iter().position(|p| *p == replaced)
        {
            keep.insert(i);
        }
        for (i, p) in all.iter().enumerate() {
            if !keep.contains(&i) {
                remove(p)?;
            }
        }
        Ok(())
    }
    pub fn select(&self, file: &Path) -> Result<()> {
        let file = self.safe(file)?;
        read_snapshot(&file)?;
        self.put(
            "undo.json",
            &json!({"action":"use","file":file,"prev":self.text("current")}),
        )?;
        self.set("current", &file.to_string_lossy())
    }
    pub fn undo(&self) -> Result<String> {
        self.undo_at(Local::now())
    }
    /// The layout a recent freeze replaced (`undo.json` `replaced`). Only honoured
    /// for a day: after that, newer autosaves are a better "previous" layout.
    fn replaced_layout(v: &Value, now: DateTime<Local>) -> Option<PathBuf> {
        let at = v["at"].as_i64()?;
        if !(0..REPLACED_FOR_SECS).contains(&(now.timestamp() - at)) {
            return None;
        }
        v["replaced"].as_str().map(PathBuf::from)
    }
    pub fn undo_at(&self, now: DateTime<Local>) -> Result<String> {
        let Some(v) = self.get::<Value>("undo.json") else {
            return Ok("nothing to undo".into());
        };
        let message = match v["action"].as_str() {
            Some("freeze") => {
                if let Some(file) = v["file"]
                    .as_str()
                    .and_then(|p| self.safe(Path::new(p)).ok())
                    && file.parent() == Some(self.path("freezes").as_path())
                {
                    remove(&file)?;
                }
                format!("removed the {} freeze", v["when"].as_str().unwrap_or(""))
            }
            Some("use") => "switched back".into(),
            _ => return Ok("nothing to undo".into()),
        };
        // Go back to the layout the freeze replaced, even when it was only the
        // implicit "newest" choice: newer autosaves may have captured a broken
        // state since then (e.g. after a failed thaw at login).
        let replaced =
            Self::replaced_layout(&v, now).filter(|p| p.is_file() && self.safe(p).is_ok());
        let prev = v["prev"].as_str().unwrap_or("");
        let current = match replaced {
            Some(p) if prev.is_empty() && self.list("freezes").last() == Some(&p) => String::new(),
            Some(p) => p.to_string_lossy().into_owned(),
            None => prev.to_owned(),
        };
        self.set("current", &current)?;
        self.clear("undo.json")?;
        Ok(message)
    }
}
/// Whether the snapshot has no known capture gap. Older files may report that
/// gap only in the saved window metadata; lack of a top-level flag is not proof
/// of completeness.
pub fn recovery_complete(s: &Snapshot) -> bool {
    !s.windows.is_empty()
        && s.extra.get("recovery_incomplete").and_then(Value::as_bool) != Some(true)
        && s.windows.iter().all(|w| {
            let meta = &w.extra;
            let cmd = w.shell_cmd.as_deref().unwrap_or_default();
            let unbound_legacy_agent = w.class == "foot"
                && !meta.contains_key("agent_slot")
                && matches!(
                    cmd.split_whitespace().next(),
                    Some("hermes" | "agy" | "agyapi" | "maki" | "pi")
                );
            if meta.get("foreground_unknown").and_then(Value::as_bool) == Some(true)
                || meta.get("agent_failed").and_then(Value::as_bool) == Some(true)
                || unbound_legacy_agent
                || meta.get("agent_slot").is_some_and(|slot| {
                    slot["confidence"] != "verified"
                        || !slot["session"].is_object()
                        || !cmd.starts_with("ft-session-v1:")
                })
            {
                return false;
            }
            let evidence = meta.get("tab_evidence").and_then(Value::as_str);
            if evidence == Some("inferred") {
                return false;
            }
            if meta.contains_key("browser_root") || browser_family(w).is_some() {
                let Some(tabs) = meta.get("tabs").and_then(Value::as_array) else {
                    return false;
                };
                let active = meta.get("active").and_then(Value::as_u64);
                let valid = |t: &Value| t.as_str().is_some_and(valid_url);
                if !active.is_some_and(|i| i < tabs.len() as u64) || !tabs.iter().all(valid) {
                    return false;
                }
                // Legacy captures could infer a placeholder tab from a title.
                return tabs.iter().filter_map(Value::as_str).any(|url| {
                    !["chrome-extension:", "moz-extension:", "extension:"]
                        .iter()
                        .any(|prefix| url.starts_with(prefix))
                        && (evidence == Some("journal")
                            || !matches!(
                                url,
                                "chrome://newtab/" | "brave://newtab/" | "about:blank"
                            ))
                });
            }
            true
        })
}
fn saved_at(s: &Snapshot) -> Option<DateTime<Local>> {
    let dt = NaiveDateTime::parse_from_str(&s.saved, SAVED).ok()?;
    Local.from_local_datetime(&dt).latest()
}
fn stamp(p: &Path) -> Result<DateTime<Local>> {
    if let Some(s) = p.file_stem().and_then(|s| s.to_str())
        && let Ok(dt) = NaiveDateTime::parse_from_str(s, STAMP)
        && let Some(dt) = Local.from_local_datetime(&dt).latest()
    {
        return Ok(dt);
    }
    Ok(fs::metadata(p)?.modified()?.into())
}
pub fn thin(now: DateTime<Local>, times: &[DateTime<Local>], chosen: Option<usize>) -> Vec<usize> {
    let mut indices: Vec<_> = (0..times.len()).collect();
    indices.sort_by_key(|&i| std::cmp::Reverse(times[i]));
    let mut hours = HashSet::new();
    let mut days = HashSet::new();
    let mut keep = vec![];
    for i in indices {
        let age = now - times[i];
        let bucket = if age < Duration::hours(1) {
            true
        } else if age < Duration::hours(7) {
            hours.insert(age.num_hours())
        } else if age < Duration::days(6) {
            days.insert(times[i].date_naive())
        } else {
            false
        };
        if bucket || chosen == Some(i) {
            keep.push(i);
        }
    }
    keep.sort_unstable();
    keep
}
pub fn read_snapshot(p: &Path) -> Result<Snapshot> {
    let bytes = fs::read(p).with_context(|| format!("reading snapshot {}", p.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("invalid snapshot {}", p.display()))
}
pub fn load<T: DeserializeOwned>(p: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(p).ok()?).ok()
}
pub fn save(p: &Path, v: &impl Serialize) -> Result<()> {
    write(p, &serde_json::to_vec_pretty(v)?)
}
fn write(p: &Path, bytes: &[u8]) -> Result<()> {
    fs::create_dir_all(p.parent().context("no parent directory")?)?;
    let tmp = p.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = {
        let mut file = opts
            .open(&tmp)
            .with_context(|| format!("creating temporary file for {}", p.display()))?;
        // Flush the data before the rename makes it visible, so a crash or
        // power loss can't leave an empty or partial snapshot under the real name.
        file.write_all(bytes).and_then(|()| file.sync_all())
    }
    .and_then(|()| fs::rename(&tmp, p));
    if result.is_err() {
        let _ = remove(&tmp);
    }
    result.with_context(|| format!("writing {}", p.display()))?;
    // Persist the rename itself. Best effort: the data is already safe.
    sync_dir(p.parent().context("no parent directory")?);
    Ok(())
}
/// Flush a directory entry change (Unix). Other platforms can't open a
/// directory for syncing, so this is a no-op there.
fn sync_dir(dir: &Path) -> bool {
    #[cfg(unix)]
    {
        fs::File::open(dir).and_then(|d| d.sync_all()).is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        true
    }
}
fn remove(p: &Path) -> Result<()> {
    match fs::remove_file(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
#[cfg(test)]
mod durable_write_tests {
    use super::*;
    #[test]
    fn write_replaces_contents_syncs_and_leaves_no_temp_files() {
        let root = std::env::temp_dir().join(format!(
            "freeze-thaw-durable-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let p = root.join("autosaves/a.json");
        write(&p, b"first").unwrap();
        write(&p, b"second").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"second");
        let names: Vec<_> = fs::read_dir(p.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["a.json"]);
        #[cfg(unix)]
        {
            assert!(sync_dir(p.parent().unwrap()));
            assert!(!sync_dir(&root.join("missing")));
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
