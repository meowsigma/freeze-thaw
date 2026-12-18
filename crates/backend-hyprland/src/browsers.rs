use crate::{
    Hyprland,
    apps::{ProcessClock, argv, home, normalize_argv, parent_pid, proc, spawn, valid_proc_key},
};
use anyhow::Result;
use freeze_thaw_core::{
    backend::{Backend, Placement},
    browser_capture::{
        capture_browser_tabs_with_requests as core_capture_browser_tabs_with_requests,
        capture_matching_journal_requests, valid_url,
    },
    matching::{BROWSER_ROOTS, browser_family, browser_title, class_key, distinguishable},
    model::{Window, Workspace},
    snss,
    store::load,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Profile {
    pub(crate) root: PathBuf,
    pub(crate) name: Option<String>,
}
fn config() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"))
}
#[cfg(test)]
pub(crate) fn profile_roots() -> Vec<PathBuf> {
    BROWSER_ROOTS
        .iter()
        .map(|(_, r)| config().join(r))
        .collect()
}
fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .enumerate()
        .skip(1)
        .take_while(|(_, a)| a.as_str() != "--")
        .filter_map(|(i, a)| {
            if a == name {
                args.get(i + 1)
                    .filter(|s| !s.starts_with("--"))
                    .map(String::as_str)
            } else {
                a.strip_prefix(name)?.strip_prefix('=')
            }
        })
        .last()
}
fn meta<'a>(w: &'a Window, k: &str) -> Option<&'a str> {
    w.extra.get(k)?.as_str().filter(|s| !s.is_empty())
}
pub(crate) fn profile(w: &Window, live: bool) -> Option<Profile> {
    let args = normalize_argv(w.cmd.clone().unwrap_or_default());
    let family = browser_family(w).or_else(|| {
        let copy = Window {
            class: w.class.clone(),
            cmd: Some(args.clone()),
            ..Default::default()
        };
        browser_family(&copy)
    })?;
    let relative = BROWSER_ROOTS.iter().find(|(k, _)| *k == family)?.1;
    let fields = if live {
        fs::read(proc(w.pid, "environ")).ok().unwrap_or_default()
    } else {
        vec![]
    };
    let fields = String::from_utf8_lossy(&fields);
    let get = |k: &str| {
        fields
            .split('\0')
            .filter_map(|e| e.split_once('='))
            .find_map(|(key, v)| (key == k && !v.is_empty()).then_some(v))
    };
    let mut root = meta(w, "browser_root")
        .or_else(|| flag(&args, "--user-data-dir"))
        .or_else(|| get("CHROME_USER_DATA_DIR"))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            get("CHROME_CONFIG_HOME")
                .or_else(|| get("XDG_CONFIG_HOME"))
                .map(PathBuf::from)
                .unwrap_or_else(config)
                .join(relative)
        });
    if let Ok(path) = root.strip_prefix("~") {
        root = home().join(path);
    }
    if !root.is_absolute() && live {
        root = fs::read_link(proc(w.pid, "cwd")).ok()?.join(root);
    }
    root = fs::canonicalize(&root)
        .or_else(|_| std::path::absolute(&root))
        .ok()?;
    // The singleton's startup argv identifies its first profile, not each
    // compositor window it subsequently opens for other profiles.
    let name = meta(w, "browser_profile").or_else(|| {
        if live {
            None
        } else {
            flag(&args, "--profile-directory")
        }
    });
    if name.is_some_and(|s| {
        s == "." || s == ".." || s.contains('/') || s.contains('\0') || s.is_empty()
    }) {
        return None;
    }
    Some(Profile {
        root,
        name: name.map(str::to_owned),
    })
}
fn attach_profile(w: &mut Window, p: &Profile) {
    w.extra.insert("browser_root".into(), json!(p.root));
    if let Some(name) = &p.name {
        w.extra.insert("browser_profile".into(), json!(name));
    }
}
pub(crate) fn matching_inputs(
    saved: &mut [Window],
    live: &mut [Window],
    saved_at: &str,
    saved_instance: Option<&Value>,
    live_instance: &str,
) {
    use chrono::{Local, NaiveDateTime, TimeZone};
    const INSTANCE: &str = "hyprland_instance";
    add_saved_identities(saved);
    add_identities(live);
    if saved.iter().any(|w| {
        w.extra.contains_key("agent_slot")
            || (w.class == "foot"
                && w.shell_cmd
                    .as_deref()
                    .is_some_and(|c| c.contains(" --resume ")))
    }) {
        for w in live.iter_mut().filter(|w| w.class == "foot") {
            crate::apps::identify_agent(w);
        }
    }
    if saved.iter().any(|w| w.extra.contains_key("tabs")) {
        capture_browser_tabs(live);
    }
    for w in live.iter_mut() {
        if let Some(key) = valid_proc_key(w.pid) {
            w.extra.insert("proc_identity".into(), json!(key));
        }
    }
    let live_instance = json!(live_instance);
    for w in live.iter_mut() {
        w.extra.insert(INSTANCE.into(), live_instance.clone());
    }
    let saved_instance = saved_instance.filter(|v| v.as_str().is_some_and(|s| !s.is_empty()));
    let saved_epoch = NaiveDateTime::parse_from_str(saved_at, "%F %T")
        .ok()
        .and_then(|stamp| Local.from_local_datetime(&stamp).earliest())
        .map(|t| t.timestamp());
    let clock = std::cell::OnceCell::new();
    for w in saved {
        w.extra.remove(INSTANCE);
        if let Some(instance) = saved_instance {
            w.extra.insert(INSTANCE.into(), instance.clone());
        } else if w.extra.contains_key("browser_root")
            && w.pid != 0
            && !w.address.is_empty()
            && let Some(key) = live
                .iter()
                .find(|c| c.pid == w.pid && c.address == w.address)
                .and_then(|c| c.extra.get("proc_identity"))
                .and_then(Value::as_str)
            && let Some(epoch) = saved_epoch
        {
            if w.extra
                .get("proc_identity")
                .and_then(Value::as_str)
                .is_none_or(|saved| saved == key)
                && clock
                    .get_or_init(ProcessClock::load)
                    .as_ref()
                    .is_some_and(|c| c.predates(key, epoch))
            {
                w.extra.insert(INSTANCE.into(), live_instance.clone());
            } else {
                // Do not fall through to matching by the boot/PID key if the
                // legacy timestamp says this process did not yet exist.
                w.extra.remove("proc_identity");
            }
        } else {
            w.extra.remove("proc_identity");
        }
    }
}
fn add_saved_identities(wins: &mut [Window]) {
    for w in wins {
        if let Some(p) = profile(w, false) {
            attach_profile(w, &p);
        }
    }
}
pub(crate) fn add_identities(wins: &mut [Window]) {
    let mut args = HashMap::new();
    for w in wins {
        // Ignore most /proc records; executable lookup also supports custom Chromium classes.
        let values = args.entry(w.pid).or_insert_with(|| argv(w.pid));
        let original = w.cmd.replace(values.clone());
        if let Some(p) = profile(w, true) {
            attach_profile(w, &p);
            if let Some(key) = valid_proc_key(w.pid) {
                w.extra.insert("proc_identity".into(), json!(key));
            }
        } else {
            w.cmd = original;
        }
    }
}
pub(crate) fn capture_browser_tabs(wins: &mut [Window]) {
    let _ = capture_browser_tabs_with_requests(wins);
}
pub(crate) fn capture_browser_tabs_with_requests(
    wins: &mut [Window],
) -> HashMap<usize, Vec<Vec<String>>> {
    for w in wins.iter_mut() {
        if let Some(p) = profile(w, true) {
            attach_profile(w, &p);
        }
    }
    core_capture_browser_tabs_with_requests(wins)
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Idle,
    Startup,
    Legacy,
    Window,
}
/// Browser-internal pages that extensions open on their own (an unpacked
/// `--load-extension` extension can add a welcome tab on every start).
fn extension_page(url: &str) -> bool {
    ["chrome-extension:", "moz-extension:", "extension:"]
        .iter()
        .any(|scheme| url.starts_with(scheme))
}
/// Compare tab lists by real pages only, ignoring extension-opened pages.
/// When `requested` is supplied from SNSS initial/`original_request_url` records,
/// a tab that immediately redirected (e.g. HTTP 302 or SSO login) still matches
/// when its recorded request URL equals the expected URL at the same position.
pub(crate) fn same_pages_or_requested(
    live: Option<Vec<&str>>,
    requested: Option<&[Vec<String>]>,
    want: &[&str],
) -> bool {
    let want: Vec<&str> = want
        .iter()
        .copied()
        .filter(|u| !extension_page(u))
        .collect();
    if want.is_empty() {
        return false;
    }
    let Some(live) = live else {
        return false;
    };
    let aligned_req = requested.filter(|r| r.len() == live.len());
    let live_pages: Vec<(usize, &str)> = live
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, u)| !extension_page(u))
        .collect();
    if live_pages.len() != want.len() {
        return false;
    }
    live_pages
        .iter()
        .zip(want.iter())
        .all(|((idx, u), expected)| {
            u == expected
                || aligned_req
                    .and_then(|r| r.get(*idx))
                    .is_some_and(|urls| urls.iter().any(|cand| cand == expected))
        })
}
/// Compare tab lists by real pages only, ignoring extension-opened pages.
#[cfg(test)]
pub(crate) fn same_pages(live: Option<Vec<&str>>, want: &[&str]) -> bool {
    same_pages_or_requested(live, None, want)
}
// v0.1 stored the selected title and URL, but not the evidence tag.
fn legacy_new_tab(w: &Window, pages: &[&str]) -> bool {
    !w.extra.contains_key("tab_evidence")
        && matches!(pages, ["chrome://newtab/" | "brave://newtab/"])
        && meta(w, "browser_root").is_some()
        && meta(w, "browser_profile").is_some()
        && browser_title(&w.title) == "new tab"
        && w.extra.get("active") == Some(&json!(0))
        && w.extra.get("tab_titles") == Some(&json!(["New Tab"]))
}
pub(crate) fn startup_only(w: &Window) -> bool {
    env::var("FT_RECOVER_BROWSER_SESSION").as_deref() == Ok("1") && recovery_candidate(w)
}
fn recovery_candidate(w: &Window) -> bool {
    (!w.extra.contains_key("tabs") && distinguishable(&browser_title(&w.title))
        || tabs(w).is_some_and(|pages| legacy_new_tab(w, &pages)))
        && !w.extra.contains_key("tab_evidence")
        && meta(w, "browser_root").is_some()
        && meta(w, "browser_profile").is_some()
        && w.cmd.as_ref().is_some_and(|args| {
            !args.iter().any(|a| {
                matches!(
                    a.split('=').next(),
                    Some("--incognito" | "--guest" | "--app" | "--app-id")
                )
            })
        })
}
pub(crate) fn restorable(w: &Window) -> bool {
    tabs(w).is_some_and(|pages| {
        meta(w, "tab_evidence") != Some("inferred")
            && pages.iter().any(|u| !extension_page(u))
            && (meta(w, "tab_evidence") == Some("journal")
                || !pages
                    .iter()
                    .all(|u| matches!(*u, "chrome://newtab/" | "brave://newtab/" | "about:blank")))
    })
}
fn selected_page(w: &Window) -> Option<usize> {
    let pages = tabs(w)?;
    let index = usize::try_from(w.extra.get("active")?.as_u64()?).ok()?;
    if extension_page(pages.get(index)?) {
        return None;
    }
    Some(pages[..index].iter().filter(|u| !extension_page(u)).count())
}
#[cfg(test)]
pub(crate) fn outcome(w: &Window, c: &Window) -> Option<String> {
    outcome_with_requests(w, c, None)
}
pub(crate) fn outcome_with_requests(
    w: &Window,
    c: &Window,
    requested: Option<&[Vec<String>]>,
) -> Option<String> {
    if !w.extra.contains_key("tabs") && browser_family(w).is_none() {
        return None;
    }
    let status = if !restorable(w)
        || tabs(c).is_none()
        || meta(c, "tab_evidence") == Some("inferred")
        || meta(w, "browser_profile").is_none()
        || meta(w, "browser_root").is_none()
    {
        "unverified"
    } else if meta(w, "browser_root") != meta(c, "browser_root")
        || !profile_matches(w, c)
        || !same_pages_or_requested(tabs(c), requested, &tabs(w)?)
    {
        "failed"
    } else if selected_page(w).is_some() && selected_page(w) == selected_page(c) {
        "verified"
    } else {
        "unverified"
    };
    Some(status.into())
}
fn tabs(w: &Window) -> Option<Vec<&str>> {
    w.extra
        .get("tabs")?
        .as_array()?
        .iter()
        .map(|v| v.as_str().filter(|s| valid_url(s)))
        .collect::<Option<Vec<_>>>()
        .filter(|w| !w.is_empty())
}
pub(crate) fn launch_args(w: &Window, p: &Profile, mode: Mode) -> Option<Vec<String>> {
    let argv = normalize_argv(w.cmd.clone()?);
    let mut args = vec![
        argv.first()?.clone(),
        format!("--class={}", w.class),
        format!("--user-data-dir={}", p.root.to_str()?),
    ];
    if let Some(n) = &p.name {
        args.push(format!("--profile-directory={n}"));
    }
    let drop = [
        "--restore-last-session",
        "--restart",
        "--new-window",
        "--no-startup-window",
        "--incognito",
        "--guest",
        "--start-maximized",
        "--start-fullscreen",
        "--kiosk",
        "--same-tab",
    ];
    let mut it = argv.iter().skip(1).peekable();
    while let Some(arg) = it.next() {
        if arg == "--" {
            if mode == Mode::Legacy {
                args.push(arg.clone());
                args.extend(it.cloned());
            }
            break;
        }
        let key = arg.split('=').next()?;
        if ["--user-data-dir", "--profile-directory", "--class"].contains(&key)
            || (mode != Mode::Legacy && ["--app", "--app-id"].contains(&key))
        {
            if key == arg && it.peek().is_some_and(|v| !v.starts_with("--")) {
                it.next();
            }
        } else if mode == Mode::Legacy || (key.starts_with("--") && !drop.contains(&key)) {
            args.push(arg.clone());
        }
    }
    if mode == Mode::Idle {
        args.push("--no-startup-window".into());
    }
    if mode == Mode::Window {
        args.push("--new-window".into());
        if let Some(value) = w.extra.get("tabs").filter(|v| !v.is_null()) {
            for tab in value.as_array()? {
                args.push(tab.as_str().filter(|s| valid_url(s))?.into());
            }
        }
    }
    Some(args)
}
fn browser_launch(w: &Window, args: &[String]) -> Result<u32> {
    let mut cmd = Command::new(&args[0]);
    cmd.args(&args[1..])
        .env("CHROME_DESKTOP", format!("{}.desktop", w.class));
    spawn(cmd)
}
pub(crate) struct BrowserGroup {
    pub(crate) profile: Profile,
    pub(crate) members: Vec<usize>,
    pub(crate) pid: Option<u32>,
    pub(crate) bootstrap: Option<(Mode, Vec<String>)>,
}
impl BrowserGroup {
    pub(crate) fn new(saved: &[Window], profile: Profile, members: Vec<usize>) -> Self {
        let pid = lock_pid(&profile);
        let bootstrap = if pid.is_some() {
            None
        } else {
            let prefs = load::<Value>(
                &profile
                    .root
                    .join(profile.name.as_deref().unwrap_or("Default"))
                    .join("Preferences"),
            );
            let startup = prefs
                .as_ref()
                .and_then(|v| v["session"]["restore_on_startup"].as_i64());
            let recover = members.iter().any(|i| startup_only(&saved[*i]));
            let mode = if recover || matches!(startup, Some(1 | 6)) {
                Mode::Startup
            } else {
                Mode::Idle
            };
            launch_args(&saved[members[0]], &profile, mode).map(|mut a| {
                if recover {
                    a.push("--restore-last-session".into());
                }
                (mode, a)
            })
        };
        Self {
            profile,
            members,
            pid,
            bootstrap,
        }
    }
}
impl Mode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Startup => "startup",
            Self::Legacy => "legacy",
            Self::Window => "window",
        }
    }
}
fn lock_pid(p: &Profile) -> Option<u32> {
    let host = fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
    let link = fs::read_link(p.root.join("SingletonLock")).ok()?;
    let (owner, pid) = link.to_str()?.rsplit_once('-')?;
    if owner != host.trim() {
        return None;
    }
    let pid = pid.parse().ok().filter(|p| *p > 0)?;
    let w = Window {
        pid,
        cmd: Some(argv(pid)),
        ..Default::default()
    };
    (profile(&w, true)?.root == p.root).then_some(pid)
}

/// Only clients created after the baseline by positively known launch processes are eligible.
pub(crate) struct Launches {
    baseline: HashSet<String>,
    processes: HashMap<u32, String>,
    picked: HashSet<String>,
    pub(crate) parked: HashSet<String>,
}
impl Launches {
    pub(crate) fn new(before: &[Window]) -> Self {
        Self {
            baseline: before.iter().map(|w| w.address.clone()).collect(),
            processes: HashMap::new(),
            picked: HashSet::new(),
            parked: HashSet::new(),
        }
    }
    fn browser_process(&mut self, pid: u32) {
        self.track(pid);
    }
    pub(crate) fn track(&mut self, pid: u32) {
        if let Some(key) = valid_proc_key(pid) {
            self.processes.insert(pid, key);
        }
    }
    pub(crate) fn pick(&mut self, addr: &str) {
        self.picked.insert(addr.into());
    }
    pub(crate) fn owns(&self, c: &Window) -> bool {
        self.processes.keys().any(|&pid| self.belongs_to(c, pid))
    }
    fn unassigned(&self, c: &Window) -> bool {
        !self.baseline.contains(&c.address) && !self.picked.contains(&c.address)
    }
    pub(crate) fn belongs_to(&self, c: &Window, root: u32) -> bool {
        if !self.unassigned(c) || !self.processes.contains_key(&root) {
            return false;
        }
        let mut pid = c.pid;
        for _ in 0..64 {
            if pid == root {
                return self.processes.get(&pid) == valid_proc_key(pid).as_ref();
            }
            let Some(parent) = parent_pid(pid).filter(|&p| p > 1 && p != pid) else {
                break;
            };
            pid = parent;
        }
        false
    }
}
fn candidates(h: &Hyprland, p: &Profile, owned: &mut Launches) -> Result<Vec<Window>> {
    if let Some(pid) = lock_pid(p) {
        owned.browser_process(pid);
    }
    Ok(h.windows()?
        .into_iter()
        .filter(|c| owned.owns(c) && !owned.parked.contains(&c.address))
        .filter_map(|mut w| {
            w.cmd = Some(argv(w.pid));
            (profile(&w, true)?.root == p.root).then_some(w)
        })
        .collect())
}
fn wait_startup(h: &Hyprland, p: &Profile, owned: &mut Launches) -> Result<Vec<Window>> {
    let start = Instant::now();
    let mut changed = start;
    let mut previous = vec![];
    loop {
        let now = candidates(h, p, owned)?;
        let mut state: Vec<_> = now.iter().map(|w| (&w.address, &w.title)).collect();
        state.sort_unstable();
        let state: Vec<_> = state
            .into_iter()
            .map(|(a, t)| (a.clone(), t.clone()))
            .collect();
        if state != previous {
            previous = state;
            changed = Instant::now();
        }
        if start.elapsed() >= Duration::from_secs(11)
            || (start.elapsed() >= Duration::from_secs(4)
                && changed.elapsed() >= Duration::from_secs(2))
        {
            return Ok(now);
        }
        thread::sleep(Duration::from_millis(150));
    }
}
fn unique(mut it: impl Iterator<Item = Window>) -> Option<Window> {
    let w = it.next()?;
    it.next().is_none().then_some(w)
}
pub(crate) struct ExplicitJournal {
    profile: String,
    old_ids: HashSet<i32>,
}

impl ExplicitJournal {
    fn read(p: &Profile) -> Option<Self> {
        let name = p.name.as_ref()?;
        let old_ids = snss::profile_windows(&p.root, name)?
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        Some(Self {
            profile: name.clone(),
            old_ids,
        })
    }

    pub(crate) fn before_launch(p: &Profile, mut wait: impl FnMut(Duration)) -> Option<Self> {
        for delay in [0, 100, 250, 550] {
            if delay != 0 {
                wait(Duration::from_millis(delay));
            }
            if let Some(baseline) = Self::read(p) {
                return Some(baseline);
            }
            if p.name.is_none() {
                break;
            }
        }
        None
    }

    pub(crate) fn find(
        &self,
        w: &Window,
        p: &Profile,
        mut population: Vec<Window>,
        eligible: impl Fn(&Window) -> bool,
    ) -> Option<Window> {
        let want = tabs(w)?;
        let (_, requests) =
            capture_matching_journal_requests(&mut population, &eligible, |root, name, id| {
                root == p.root && name == self.profile && !self.old_ids.contains(&id)
            });
        unique(population.into_iter().enumerate().filter_map(|(idx, c)| {
            (eligible(&c)
                && meta(&c, "tab_evidence") == Some("journal")
                && same_pages_or_requested(tabs(&c), requests.get(&idx).map(Vec::as_slice), &want))
            .then_some(c)
        }))
    }
}
fn find_explicit(
    h: &Hyprland,
    w: &Window,
    p: &Profile,
    owned: &mut Launches,
    older: &HashSet<String>,
    stage: i32,
    baseline: &ExplicitJournal,
) -> Result<Option<Window>> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        keep_stage(h, stage)?;
        if let Some(pid) = lock_pid(p) {
            owned.browser_process(pid);
        }
        let mut population = h.windows()?;
        add_identities(&mut population);
        // Include pre-existing and off-stage windows for journal correlation,
        // but never claim one. A late flush is not evidence for a lone title.
        population.retain(|c| meta(c, "browser_root").is_some_and(|r| Path::new(r) == p.root));
        if let Some(found) = baseline.find(w, p, population, |c| {
            c.workspace == stage
                && !older.contains(&c.address)
                && !owned.parked.contains(&c.address)
                && owned.owns(c)
                && class_key(&w.class) == class_key(&c.class)
        }) {
            return Ok(Some(found));
        }
        thread::sleep(Duration::from_millis(150));
    }
    Ok(None)
}
fn profile_matches(a: &Window, b: &Window) -> bool {
    meta(a, "browser_profile").is_none_or(|p| meta(b, "browser_profile") == Some(p))
}
/// Keys that select tab `i` of `n` in Chromium-family browsers.
pub(crate) fn tab_keys(i: usize, n: usize) -> Vec<&'static str> {
    const DIGITS: [&str; 8] = ["1", "2", "3", "4", "5", "6", "7", "8"];
    if i < 8 {
        vec![DIGITS[i]]
    } else if i + 1 == n {
        vec!["9"]
    } else {
        let mut keys = vec!["8"];
        keys.extend((7..i).map(|_| "Page_Down"));
        keys
    }
}
fn title_of(h: &Hyprland, addr: &str) -> Result<Option<String>> {
    Ok(h.windows()?
        .into_iter()
        .find(|x| x.address == addr)
        .map(|x| browser_title(&x.title)))
}
/// Select the saved active tab and confirm it from the window title, since keys
/// sent right after a window maps can be dropped while the browser starts.
fn select_tab(
    h: &Hyprland,
    w: &Window,
    c: &Window,
    stage: i32,
    log: &mut Vec<String>,
) -> Result<()> {
    let Some(urls) = tabs(w) else { return Ok(()) };
    let Some(i) = w
        .extra
        .get("active")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|i| *i < urls.len())
    else {
        return Ok(());
    };
    let want = w
        .extra
        .get("tab_titles")
        .and_then(|v| v.get(i))
        .and_then(Value::as_str)
        .map(browser_title)
        .filter(|t| distinguishable(t));
    match &want {
        Some(t) if title_of(h, &c.address)?.as_ref() == Some(t) => return Ok(()),
        None if c.extra.get("active").and_then(Value::as_u64) == Some(i as u64) => {
            return Ok(());
        }
        _ => {}
    }
    for _ in 0..3 {
        // Focusing a window on the stage keeps the user's view. Re-read both,
        // so a workspace switch meanwhile is never pulled back.
        let on_stage = h
            .windows()?
            .iter()
            .any(|x| x.address == c.address && x.workspace == stage);
        if on_stage && h.query::<Workspace>("activeworkspace")?.id == stage {
            h.focus(&c.address)?;
        }
        for key in tab_keys(i, urls.len()) {
            h.shortcut(&c.address, key)?;
        }
        let Some(t) = &want else { return Ok(()) };
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1200) {
            if title_of(h, &c.address)?.as_ref() == Some(t) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(150));
        }
    }
    log.push(format!(
        "could not confirm tab {} is selected in browser window {}",
        i + 1,
        c.address
    ));
    Ok(())
}
/// Diagnose a browser that opened a window's URLs inside an existing window
/// (seen once after a crash): an older window switched to this window's first tab.
fn note_merged(h: &Hyprland, w: &Window, before: &[Window], log: &mut Vec<String>) {
    let Some(first) = w
        .extra
        .get("tab_titles")
        .and_then(|v| v.get(0))
        .and_then(Value::as_str)
        .map(browser_title)
        .filter(|t| distinguishable(t))
    else {
        return;
    };
    let Ok(now) = h.windows() else { return };
    for old in before
        .iter()
        .filter(|o| class_key(&o.class) == class_key(&w.class) && browser_title(&o.title) != first)
    {
        if now
            .iter()
            .any(|n| n.address == old.address && browser_title(&n.title) == first)
        {
            log.push(format!(
                "browser also opened {first:?} tabs inside existing window {} (check for duplicated tabs)",
                old.address
            ));
        }
    }
}

pub(crate) fn stage_guard(active: Result<i32>, stage: i32) -> Result<()> {
    anyhow::ensure!(
        active? == stage,
        "staging workspace changed; stopping restore"
    );
    Ok(())
}
fn keep_stage(h: &Hyprland, stage: i32) -> Result<()> {
    stage_guard(h.query::<Workspace>("activeworkspace").map(|w| w.id), stage)
}

/// Keep identified browser windows off target workspaces until placement, even
/// when focus loss made them map elsewhere.
fn to_stage(h: &Hyprland, c: &Window, stage: i32, log: &mut Vec<String>) {
    if c.workspace != stage
        && let Err(e) = h.place(&c.address, Placement::Workspace(stage))
    {
        log.push(format!(
            "browser staging: moving {} to ws{stage}: {e:#}",
            c.address
        ));
    }
}

/// Restore browser windows into `got`. Results found before an error are kept
/// in `got`, so the caller can still place them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn restore_browsers(
    h: &Hyprland,
    saved: &[Window],
    groups: &[BrowserGroup],
    launches: &BTreeMap<usize, crate::plan::Launch>,
    stage: i32,
    owned: &mut Launches,
    log: &mut Vec<String>,
    got: &mut BTreeMap<usize, Window>,
    dispatch: &mut dyn FnMut(&[usize]) -> Result<()>,
) -> Result<()> {
    if groups.is_empty() {
        return Ok(());
    }
    h.scope(stage, None, false)?;

    let mut bootstrapped = HashSet::new();
    let mut unconfirmed = HashSet::new();
    for group in groups {
        let p = &group.profile;
        let w = &saved[group.members[0]];
        if unconfirmed.contains(&p.root) {
            log.push("earlier browser launch unconfirmed; skipped this browser group".into());
            continue;
        }
        keep_stage(h, stage)?;
        if let Some(pid) = lock_pid(p) {
            owned.browser_process(pid);
        } else if !bootstrapped.insert(p.root.clone()) || group.pid.is_some() {
            log.push(
                "browser singleton changed or unavailable; suppressing second bootstrap".into(),
            );
            continue;
        } else if let Some((mode, args)) = &group.bootstrap {
            if *mode != Mode::Idle {
                dispatch(&group.members)?;
            }
            let pid = match browser_launch(w, args) {
                Ok(pid) => pid,
                Err(e) => {
                    log.push(format!("browser startup failed: {e:#}"));
                    continue;
                }
            };
            owned.browser_process(pid);
            if *mode == Mode::Idle {
                let start = Instant::now();
                while start.elapsed() < Duration::from_secs(5) {
                    if let Some(pid) = lock_pid(p) {
                        owned.browser_process(pid);
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            } else {
                let startup = wait_startup(h, p, owned)?;
                if startup.is_empty() {
                    log.push("startup unconfirmed; suppressed duplicate fallback".into());
                    continue;
                }
                let mapped: HashSet<_> = startup.into_iter().map(|c| c.address).collect();
                let mut windows = h.windows()?;
                add_identities(&mut windows);
                windows.retain(|c| meta(c, "browser_root").is_some_and(|r| Path::new(r) == p.root));
                let requests = capture_browser_tabs_with_requests(&mut windows);
                // Claim exact tab sets before weaker legacy title matches.
                let mut order = group.members.clone();
                order.sort_by_key(|i| startup_only(&saved[*i]));
                for i in order {
                    let want = &saved[i];
                    let title = browser_title(&want.title);
                    let subset = windows
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| {
                            c.workspace == stage
                                && mapped.contains(&c.address)
                                && owned.owns(c)
                                && class_key(&c.class) == class_key(&want.class)
                        })
                        // Tab lists identify a window; the title and active tab can be
                        // changed by an extension page, and select_tab fixes the active tab.
                        .filter(|(idx, c)| match tabs(want) {
                            Some(wanted) => {
                                meta(c, "tab_evidence") == Some("journal")
                                    && same_pages_or_requested(
                                        tabs(c),
                                        requests.get(idx).map(Vec::as_slice),
                                        &wanted,
                                    )
                                    && profile_matches(want, c)
                            }
                            None => {
                                startup_only(want)
                                    && browser_title(&c.title) == title
                                    && profile_matches(want, c)
                                    && meta(c, "browser_root")
                                        .is_some_and(|root| Path::new(root) == p.root)
                            }
                        })
                        .map(|(_, c)| c)
                        .cloned();
                    // Exact tab/profile/active matches are interchangeable. Legacy
                    // title-only candidates still need to be unique.
                    let candidate = if tabs(want).is_some() {
                        subset.min_by(|a, b| a.address.cmp(&b.address))
                    } else {
                        let count = group
                            .members
                            .iter()
                            .filter(|j| {
                                startup_only(&saved[**j])
                                    && class_key(&saved[**j].class) == class_key(&want.class)
                                    && browser_title(&saved[**j].title) == title
                            })
                            .count();
                        if count == 1 { unique(subset) } else { None }
                    };
                    if let Some(c) = candidate {
                        owned.pick(&c.address);
                        log.push(format!("reused browser startup window {}", c.address));
                        to_stage(h, &c, stage, log);
                        keep_stage(h, stage)?;
                        select_tab(h, want, &c, stage, log)?;
                        got.insert(i, c);
                    }
                }
            }
        }
        for &i in &group.members {
            if got.contains_key(&i) {
                continue;
            }
            let w = &saved[i];
            if startup_only(w) {
                log.push(format!(
                    "saved#{i}: no matching browser startup window; no blank fallback"
                ));
                continue;
            }
            keep_stage(h, stage)?;
            // Delayed startup can deliver another saved window while its sibling is being placed.
            let mut before = h.windows()?;
            add_identities(&mut before);
            let before_requests = capture_browser_tabs_with_requests(&mut before);
            if let Some(c) = before
                .iter()
                .enumerate()
                .filter(|(idx, c)| {
                    c.workspace == stage
                        && owned.owns(c)
                        && class_key(&w.class) == class_key(&c.class)
                        && meta(c, "browser_root").is_some_and(|v| Path::new(v) == p.root)
                        && profile_matches(w, c)
                        && meta(c, "tab_evidence") == Some("journal")
                        && tabs(w).is_some_and(|urls| {
                            same_pages_or_requested(
                                tabs(c),
                                before_requests.get(idx).map(Vec::as_slice),
                                &urls,
                            )
                        })
                })
                .map(|(_, c)| c)
                .min_by_key(|c| &c.address)
            {
                owned.pick(&c.address);
                to_stage(h, c, stage, log);
                keep_stage(h, stage)?;
                select_tab(h, w, c, stage, log)?;
                got.insert(i, c.clone());
                continue;
            }
            if before.iter().any(|c| {
                owned.owns(c)
                    && meta(c, "browser_root").is_some_and(|v| Path::new(v) == p.root)
                    && (tabs(c).is_none()
                        || meta(c, "tab_evidence") != Some("journal")
                        || c.workspace != stage)
            }) {
                log.push("unresolved startup window; suppressed duplicate launch".into());
                continue;
            }
            let Some(baseline) = ExplicitJournal::before_launch(p, thread::sleep) else {
                log.push(format!(
                    "saved#{i}: browser journal baseline unavailable; no launch"
                ));
                continue;
            };
            keep_stage(h, stage)?;
            let older = before
                .iter()
                .map(|w| w.address.clone())
                .chain(h.windows()?.into_iter().map(|w| w.address))
                .collect();
            dispatch(&[i])?;
            match browser_launch(w, &launches[&i].argv) {
                Ok(pid) => owned.browser_process(pid),
                Err(e) => {
                    log.push(format!("browser explicit launch failed: {e:#}"));
                    continue;
                }
            }
            if let Some(c) = find_explicit(h, w, p, owned, &older, stage, &baseline)? {
                keep_stage(h, stage)?;
                owned.pick(&c.address);
                log.push(format!("opened explicit browser window {}", c.address));
                to_stage(h, &c, stage, log);
                select_tab(h, w, &c, stage, log)?;
                got.insert(i, c);
            } else {
                log.push(format!(
                    "saved#{i}: no unique new browser window confirmed by the journal"
                ));
                // Do not let a delayed window for this request be mistaken for
                // the next request's window, even if the saved pages coincide.
                note_merged(h, w, &before, log);
                unconfirmed.insert(p.root.clone());
                break;
            }
            note_merged(h, w, &before, log);
        }
        // Keep the stage active through a quiet interval so late windows do not enter the target.
        keep_stage(h, stage)?;
        wait_startup(h, p, owned)?;
    }
    Ok(())
}
