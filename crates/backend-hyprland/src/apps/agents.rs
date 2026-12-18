use super::*;
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Agent {
    Hermes,
    Agy,
    AgyApi,
    Maki,
    Pi,
}
impl Agent {
    fn named(s: &str) -> Option<Self> {
        Some(match s {
            "hermes" => Self::Hermes,
            "agy" => Self::Agy,
            "agyapi" => Self::AgyApi,
            "maki" => Self::Maki,
            "pi" => Self::Pi,
            _ => return None,
        })
    }
}
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Session {
    agent: Agent,
    id: String,
    store: PathBuf,
    profile: Option<String>,
    file: Option<PathBuf>,
}
#[derive(Serialize, Deserialize)]
struct Slot {
    terminal: String,
    process: String,
    tty: i64,
    cwd: PathBuf,
    agent: Agent,
    session: Option<Session>,
    confidence: String,
}

pub(super) fn token(s: &str) -> bool {
    s.len() <= 128
        && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}
fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}
// Maki 0.7 uses Bitcoin Base58 for a 16-byte identifier. Each leading
// '1' encodes a zero byte; reject noncanonical lengths and overflow.
fn maki_id(s: &str) -> bool {
    if uuid(s) {
        return true;
    }
    const ALPHABET: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    if !(16..=22).contains(&s.len()) {
        return false;
    }
    let Some(value) = s.bytes().try_fold(0u128, |n, c| {
        let digit = ALPHABET.iter().position(|b| *b == c)? as u128;
        n.checked_mul(58)?.checked_add(digit)
    }) else {
        return false;
    };
    s.bytes().take_while(|b| *b == b'1').count() == (value.leading_zeros() / 8) as usize
}
fn maki_store() -> PathBuf {
    env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(".local/state"))
        .join("maki")
}
impl Session {
    fn valid(&self) -> bool {
        if !token(&self.id) || !self.store.is_absolute() {
            return false;
        }
        if self.agent != Agent::Hermes && self.profile.is_some() {
            return false;
        }
        match self.agent {
            Agent::Hermes => {
                self.file.is_none()
                    && self.profile.as_deref().is_some_and(|p| {
                        token(p)
                            && self.store
                                == if p == "default" {
                                    home().join(".hermes")
                                } else {
                                    home().join(".hermes/profiles").join(p)
                                }
                    })
            }
            Agent::Agy | Agent::AgyApi => {
                self.file.is_none()
                    && uuid(&self.id)
                    && self.store == home().join(".gemini/antigravity-cli")
            }
            Agent::Maki => {
                maki_id(&self.id)
                    && self.store == maki_store()
                    && self.file.as_ref()
                        == Some(
                            &self
                                .store
                                .join("sessions")
                                .join(format!("{}.jsonl", self.id)),
                        )
            }
            Agent::Pi => {
                self.store == home().join(".pi/agent/sessions")
                    && self.file.as_ref().is_some_and(|p| {
                        p.starts_with(&self.store)
                            && !p
                                .components()
                                .any(|c| matches!(c, std::path::Component::ParentDir))
                            && (self.agent != Agent::Pi
                                || (uuid(&self.id)
                                    && p.file_name().and_then(OsStr::to_str).is_some_and(|n| {
                                        n.ends_with(&format!("_{}.jsonl", self.id))
                                    })))
                    })
            }
        }
    }
    fn durable(&self) -> bool {
        if !self.valid() {
            return false;
        }
        match self.agent {
            Agent::Hermes => {
                readonly_sqlite(
                    &self.store.join("state.db"),
                    &format!("SELECT 1 FROM sessions WHERE id = '{}' LIMIT 1", self.id),
                )
                .ok()
                .flatten()
                .as_deref()
                    == Some("1")
            }
            Agent::Agy | Agent::AgyApi => self
                .store
                .join(format!("conversations/{}.db", self.id))
                .is_file(),
            Agent::Maki => self.file.as_ref().is_some_and(|p| maki_header(p, &self.id)),
            _ => self
                .file
                .as_ref()
                .is_some_and(|p| p.is_file() && p.canonicalize().is_ok_and(|actual| actual == *p)),
        }
    }
    fn command(&self) -> Option<String> {
        if !self.valid() {
            return None;
        }
        let args = match self.agent {
            Agent::Hermes => vec![
                "hermes",
                "--profile",
                self.profile.as_deref()?,
                "--resume",
                &self.id,
            ],
            Agent::Maki => vec!["maki", "--resume", &self.id],
            Agent::Pi => vec!["pi", "--session", self.file.as_ref()?.to_str()?],
            Agent::Agy => vec!["agy", "--resume", &self.id],
            Agent::AgyApi => vec!["agyapi", "--resume", &self.id],
        };
        let cmd = shlex::try_join(args).ok()?;
        let cmd = match self.agent {
            Agent::Agy => format!("FT_AGY_MODE=agy {cmd}"),
            Agent::AgyApi => format!("FT_AGY_MODE=agyapi {cmd}"),
            _ => cmd,
        };
        Some(format!("{cmd} || export FT_RESUME_FAILED=1"))
    }
}
// plan.rs only passes shell_cmd to restart_command. Keep the selection typed
// across this boundary; never evaluate the marker or accept historical guesses.
const PREFIX: &str = "ft-session-v1:";
fn decode(cmd: &str) -> Option<Session> {
    serde_json::from_str(cmd.strip_prefix(PREFIX)?).ok()
}
pub(super) fn restart(cmd: &str) -> Option<String> {
    let session = decode(cmd)?;
    if !session.durable() {
        return None;
    }
    session.command()
}
pub(super) fn info(cmd: &str) -> Option<Value> {
    let s = decode(cmd)?;
    Some(json!({"agent":s.agent,"found":s.durable()}))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Process {
    pid: u32,
    parent: u32,
    group: u32,
    tty: i64,
    foreground: u32,
    start: u64,
}
fn parse(pid: u32, stat: &str) -> Option<Process> {
    let f: Vec<_> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    Some(Process {
        pid,
        parent: f.get(1)?.parse().ok()?,
        group: f.get(2)?.parse().ok()?,
        tty: f.get(4)?.parse().ok()?,
        foreground: f.get(5)?.parse().unwrap_or(0),
        start: f.get(19)?.parse().ok()?,
    })
}
fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}
fn process(pid: u32) -> Option<Process> {
    if fs::metadata(proc(pid, ".")).ok()?.uid() != uid() {
        return None;
    }
    parse(pid, &text(&proc(pid, "stat")))
}
fn foreground(root: u32) -> Option<Vec<Process>> {
    let mut tasks_left = 4096usize;
    let mut children_left = 512usize;
    collect_foreground(root, process, |pid| {
        let mut out = Vec::new();
        for task in fs::read_dir(proc(pid, "task")).ok()? {
            tasks_left = tasks_left.checked_sub(1)?;
            let children = match fs::read_to_string(task.ok()?.path().join("children")) {
                Ok(s) => s,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return None,
            };
            for child in children.split_whitespace() {
                children_left = children_left.checked_sub(1)?;
                out.push(child.parse().ok()?);
            }
        }
        Some(out)
    })
}
fn collect_foreground(
    root: u32,
    mut read_proc: impl FnMut(u32) -> Option<Process>,
    mut read_children: impl FnMut(u32) -> Option<Vec<u32>>,
) -> Option<Vec<Process>> {
    let terminal = read_proc(root)?;
    // Never seed terminal_tty from root.tty: a terminal launched from another
    // shell can inherit the launcher's TTY while creating a fresh PTY for its
    // own window.
    let mut queue = vec![(terminal.clone(), false)];
    let mut active = vec![];
    let mut terminal_tty = None;
    let mut fg_group = None;
    while let Some((parent, reached_tty)) = queue.pop() {
        for child_pid in read_children(parent.pid)? {
            let Some(p) = read_proc(child_pid) else {
                continue;
            };
            if p.parent != parent.pid || p.start < parent.start {
                continue;
            }
            if !reached_tty {
                if p.tty != 0 {
                    if terminal_tty.replace(p.tty).is_some_and(|t| t != p.tty) {
                        return None;
                    }
                    if fg_group
                        .replace(p.foreground)
                        .is_some_and(|g| g != p.foreground)
                    {
                        return None;
                    }
                    if p.group == p.foreground && p.group != 0 {
                        active.push(p.clone());
                    }
                    queue.push((p, true));
                } else {
                    queue.push((p, false));
                }
            } else if Some(p.tty) == terminal_tty {
                if fg_group
                    .replace(p.foreground)
                    .is_some_and(|g| g != p.foreground)
                {
                    return None;
                }
                if p.group == p.foreground && p.group != 0 {
                    active.push(p.clone());
                }
                queue.push((p, true));
            }
            // Once on the terminal's PTY, children with another TTY (nested
            // sub-PTYs like ssh/expect) or tty == 0 (detached helpers) cannot
            // belong to this terminal's foreground process group.
        }
        if read_proc(parent.pid)? != parent {
            return None;
        }
    }
    active.sort_by_key(|p| p.pid);
    (read_proc(root)? == terminal).then_some(active)
}
fn identify(name: &str, args: &[String]) -> Option<Agent> {
    let base = |i: usize| Path::new(args.get(i)?).file_name()?.to_str();
    let app = match base(0)? {
        "node" | "bun" | "python" | "python3" => base(1)?,
        a => a,
    };
    Agent::named(app).or_else(|| Agent::named(name))
}
fn mode(pid: u32, key: &str) -> Option<String> {
    environment_field(pid, key).filter(|v| token(v))
}
fn environment_field(pid: u32, key: &str) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(proc(pid, "environ"))
        .ok()?
        .take(131073)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 131072 {
        return None;
    }
    let mut values = bytes
        .split(|b| *b == 0)
        .filter_map(|v| v.strip_prefix(key.as_bytes()));
    let value = std::str::from_utf8(values.next()?).ok()?;
    values.next().is_none().then(|| value.to_owned())
}
// Stock Maki holds sessions/locks/<id> and persists sessions/<id>.jsonl.
// Require a unique write lock AND an independently matching durable header.
fn maki_header(path: &Path, id: &str) -> bool {
    use std::io::{BufRead, BufReader};
    let Ok(f) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    else {
        return false;
    };
    if !f.metadata().is_ok_and(|m| m.uid() == uid() && m.is_file())
        || !path.canonicalize().is_ok_and(|p| p == path)
    {
        return false;
    }
    let mut line = Vec::new();
    if BufReader::new(f.take(16384))
        .read_until(b'\n', &mut line)
        .is_err()
        || !line.ends_with(b"\n")
    {
        return false;
    }
    serde_json::from_slice::<Value>(&line)
        .is_ok_and(|v| v["t"] == "header" && v["id"] == id && v["v"].is_u64())
}
fn maki_session(pid: u32) -> Option<Session> {
    let store = maki_store();
    let dir = store.join("sessions");
    let locks = dir.join("locks");
    let mut id = None;
    for (i, entry) in fs::read_dir(proc(pid, "fd")).ok()?.enumerate() {
        if i >= 1024 {
            return None;
        }
        let entry = entry.ok()?;
        let path = fs::read_link(entry.path()).ok()?;
        if path.parent() != Some(locks.as_path()) {
            continue;
        }
        let name = path.file_name()?.to_str()?;
        let info = text(&proc(pid, "fdinfo").join(entry.file_name()));
        if !maki_id(name)
            || id.is_some()
            || !info
                .lines()
                .any(|l| l.starts_with("lock:") && l.split_whitespace().any(|s| s == "WRITE"))
        {
            return None;
        }
        id = Some(name.to_owned());
    }
    let id = id?;
    let file = dir.join(format!("{id}.jsonl"));
    Some(Session {
        agent: Agent::Maki,
        id,
        store,
        profile: None,
        file: Some(file),
    })
}
fn presence_id<T>(
    store: &Path,
    entries: impl IntoIterator<Item = std::io::Result<(PathBuf, T)>>,
    mut fdinfo: impl FnMut(T, &Path) -> Option<String>,
) -> Option<String> {
    let presence = store.join("presence");
    let mut id = None;
    for (i, entry) in entries.into_iter().enumerate() {
        if i >= 1024 {
            return None;
        }
        let (path, fd) = match entry {
            Ok(entry) => entry,
            // /proc lists descriptor numbers before readlink runs. A closed
            // descriptor no longer holds a claim; keep looking for a live one.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        if path.parent() != Some(presence.as_path()) {
            continue;
        }
        let value = path.file_name()?.to_str()?.strip_suffix(".lock")?;
        if !uuid(value) || id.is_some() {
            return None;
        }
        let data = fdinfo(fd, &path)?;
        if !data
            .lines()
            .any(|l| l.starts_with("lock:") && l.split_whitespace().any(|s| s == "WRITE"))
        {
            return None;
        }
        id = Some(value.to_owned());
    }
    id
}
fn presence(pid: u32, agent: Agent) -> Option<Session> {
    let store = home().join(".gemini/antigravity-cli");
    let entries = fs::read_dir(proc(pid, "fd")).ok()?.map(|entry| {
        let entry = entry?;
        Ok((fs::read_link(entry.path())?, entry.file_name()))
    });
    Some(Session {
        agent,
        id: presence_id(&store, entries, |fd, path| {
            let data = fs::read_to_string(proc(pid, "fdinfo").join(&fd)).ok()?;
            // Do not associate fdinfo from a reused descriptor with the old path.
            (fs::read_link(proc(pid, "fd").join(fd)).ok()? == path).then_some(data)
        })?,
        store,
        profile: None,
        file: None,
    })
}
// Opt-in trusted publisher: atomically publish a 0600 Session JSON only
// after attachment and persistence; unlink BEFORE changing session or store.
// No titles, terminal output, newest files or inherited resume argv are proof.
fn receipt(key: &str, agent: Agent) -> Option<Session> {
    let dir = PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?).join("freeze-thaw");
    if !dir.is_absolute() {
        return None;
    }
    let path = dir.join(format!("{key}.json"));
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let m = file.metadata().ok()?;
    if m.uid() != uid() || !m.is_file() || m.mode() & 0o077 != 0 || m.len() > 4096 {
        return None;
    }
    let s: Session = serde_json::from_reader(file.take(4097)).ok()?;
    (s.agent == agent).then_some(s)
}

// Read only session ownership fields, never copy the registry or its lease secrets.
#[derive(Deserialize)]
struct Registry {
    entries: Vec<Lease>,
}
#[derive(Deserialize)]
struct Lease {
    pid: u32,
    process_start_time: Option<f64>,
    session_id: String,
    surface: String,
}
fn unique_lease(entries: &[Lease], active: &[Process], clock: &ProcessClock) -> Option<String> {
    let mut matches = entries.iter().filter(|e| {
        matches!(e.surface.as_str(), "tui" | "cli")
            && active.iter().any(|p| {
                p.pid == e.pid
                    && e.process_start_time.is_some_and(|t| {
                        (t - (clock.boot as f64 + p.start as f64 / clock.ticks_per_second as f64))
                            .abs()
                            < 0.001
                    })
            })
    });
    let id = &matches.next()?.session_id;
    (matches.next().is_none() && token(id)).then(|| id.clone())
}
// The Node TUI switches conversations without changing its launch arguments.
// Use only its process-specific current-session publication, never --resume.
fn tui_file_id(path: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Current {
        session_id: String,
    }
    let name = path.file_name()?.to_str()?;
    if !path.is_absolute()
        || !name.starts_with("hermes-tui-active-session-")
        || !name.ends_with(".json")
    {
        return None;
    }
    let f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let m = f.metadata().ok()?;
    if m.uid() != uid() || !m.is_file() || m.mode() & 0o077 != 0 || m.nlink() != 1 || m.len() > 4096
    {
        return None;
    }
    let current: Current = serde_json::from_reader(f.take(4097)).ok()?;
    token(&current.session_id).then_some(current.session_id)
}
fn tui_publisher(
    active: &[Process],
    name: impl Fn(u32) -> String,
    launcher: impl Fn(u32, &str) -> bool,
    field: impl Fn(u32, &str) -> Option<String>,
) -> Result<Option<(&Process, PathBuf)>, ()> {
    let mut publishers = active
        .iter()
        .filter(|p| matches!(name(p.pid).as_str(), "node" | "node-MainThread"))
        .filter(|p| {
            // The publisher may be launched through a shell shim. Walk only
            // foreground ancestors and stop at non-launcher processes, so a
            // Node tool further down the TUI's tree cannot claim its receipt.
            let mut child = *p;
            for _ in 0..active.len() {
                let Some(parent) = active.iter().find(|parent| {
                    parent.pid == child.parent
                        && parent.tty == child.tty
                        && parent.group == child.group
                        && parent.start <= child.start
                }) else {
                    return false;
                };
                let parent_name = name(parent.pid);
                if launcher(parent.pid, &parent_name) {
                    return true;
                }
                if !matches!(parent_name.as_str(), "bash" | "sh" | "fish" | "zsh") {
                    return false;
                }
                child = parent;
            }
            false
        })
        .filter_map(|p| {
            field(p.pid, "HERMES_TUI_ACTIVE_SESSION_FILE=").map(|path| (p, PathBuf::from(path)))
        });
    let claimant = publishers.next();
    if publishers.next().is_some() {
        return Err(());
    }
    Ok(claimant)
}
fn hermes_profile(base: &Path, store: &Path) -> Option<String> {
    if store == base {
        return Some("default".to_owned());
    }
    if store.parent() != Some(base.join("profiles").as_path()) {
        return None;
    }
    let name = store.file_name()?.to_str()?;
    (name != "default" && token(name)).then(|| name.to_owned())
}
fn hermes_binding(
    base: &Path,
    active: &[Process],
    name: impl Fn(u32) -> String,
    launcher: impl Fn(u32, &str) -> bool,
    field: impl Fn(u32, &str) -> Option<String>,
    read_tui: impl FnOnce(&Path) -> Option<String>,
    read_registry: impl FnOnce(&Path, &[Process]) -> Option<String>,
) -> Option<Session> {
    if let Some((p, path)) = tui_publisher(active, name, launcher, &field).ok()? {
        // The publisher's explicit store is authoritative for its receipt,
        // not an inherited setting from another process on the terminal.
        let store = PathBuf::from(field(p.pid, "HERMES_HOME=")?);
        let profile = hermes_profile(base, &store)?;
        let parent = path.parent()?;
        let tmpdir = field(p.pid, "TMPDIR=").filter(|v| !v.is_empty());
        let is_default_tmp = parent == Path::new("/tmp")
            && tmpdir.is_none()
            && ["TMP=", "TEMP="]
                .iter()
                .all(|key| field(p.pid, key).is_none_or(|v| v.is_empty()));
        if parent != store.join("cache/scratch")
            && parent != base.join("cache/scratch")
            && tmpdir.as_deref().map(Path::new) != Some(parent)
            && !is_default_tmp
        {
            return None;
        }
        return Some(Session {
            agent: Agent::Hermes,
            id: read_tui(&path)?,
            store,
            profile: Some(profile),
            file: None,
        });
    }
    let mut stores = std::collections::BTreeSet::new();
    for p in active {
        if let Some(dir) = field(p.pid, "HERMES_HOME=") {
            stores.insert(PathBuf::from(dir));
        }
    }
    if stores.len() > 1 {
        return None;
    }
    let store = stores.pop_first().unwrap_or_else(|| base.to_owned());
    let profile = hermes_profile(base, &store)?;
    let id = read_registry(&store, active)?;
    Some(Session {
        agent: Agent::Hermes,
        id,
        store,
        profile: Some(profile),
        file: None,
    })
}
fn hermes_registry(store: &Path, active: &[Process]) -> Option<String> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(store.join("runtime/active_sessions.json"))
        .ok()?;
    let meta = file.metadata().ok()?;
    if meta.uid() != uid() || !meta.is_file() || meta.mode() & 0o007 != 0 || meta.len() > 1048576 {
        return None;
    }
    let registry: Registry = serde_json::from_reader(file.take(1048577)).ok()?;
    unique_lease(&registry.entries, active, &ProcessClock::load()?)
}
fn hermes_lease(active: &[Process]) -> Option<Session> {
    hermes_binding(
        &home().join(".hermes"),
        active,
        comm,
        |pid, name| name == "hermes" || identify(name, &argv(pid)) == Some(Agent::Hermes),
        environment_field,
        tui_file_id,
        hermes_registry,
    )
}
// Only the exact forms emitted by old captures. Never replay the raw text.
fn legacy(cmd: &str) -> Option<Session> {
    let (program, id) = cmd.split_once(" --resume ")?;
    let agent = Agent::named(program)?;
    let (store, profile) = match agent {
        Agent::Hermes => (home().join(".hermes"), Some("default".into())),
        Agent::Agy | Agent::AgyApi => (home().join(".gemini/antigravity-cli"), None),
        _ => return None,
    };
    let s = Session {
        agent,
        id: id.into(),
        store,
        profile,
        file: None,
    };
    s.valid().then_some(s)
}
pub(crate) fn upgrade_legacy(w: &mut Window, live: &[Window]) {
    if w.class != "foot"
        || w.extra.contains_key("agent_slot")
        || w.extra.contains_key("foreground_unknown")
    {
        return;
    }
    let Some(mut s) = w
        .shell_cmd
        .as_deref()
        .and_then(legacy)
        .filter(Session::durable)
    else {
        return;
    };
    // Disk existence alone cannot confirm an old title/cache-derived ID.
    // Accept a unique live binding or an explicit per-session selection.
    let mut bound = live.iter().filter_map(|v| {
        let slot = v.extra.get("agent_slot")?;
        if slot["confidence"] != "verified" {
            return None;
        }
        let current: Session = serde_json::from_value(slot.get("session")?.clone()).ok()?;
        (current == s
            || (s.agent == Agent::Agy
                && current.agent == Agent::AgyApi
                && current.id == s.id
                && current.store == s.store
                && current.valid()))
        .then_some(current.agent)
    });
    if let Some(agent) = bound.next() {
        if bound.next().is_some() {
            return;
        }
        s.agent = agent;
    } else {
        let selections = env::var("FT_LEGACY_RESUME").unwrap_or_default();
        let mut chosen = selections.split(',').filter_map(|item| {
            let (name, id) = item.split_once(':')?;
            let a = Agent::named(name)?;
            (s.id == id && (a == s.agent || (s.agent == Agent::Agy && a == Agent::AgyApi)))
                .then_some(a)
        });
        let Some(agent) = chosen.next() else { return };
        if chosen.next().is_some() {
            return;
        }
        s.agent = agent;
    }
    w.shell_cmd = Some(format!("{PREFIX}{}", json!(s)));
    w.extra.insert(
        "agent_slot".into(),
        json!({"agent":s.agent,"session":s,"confidence":"legacy"}),
    );
}
// Opt in only for installations where the agyapi wrapper sets this key.
// Examine the key's presence, never serialize its value or use it for launch.
fn agy_mode(bytes: &[u8], wrapper: bool) -> Option<Agent> {
    if bytes.len() > 131072 || !bytes.ends_with(&[0]) {
        return None;
    }
    let fields = |key: &'static [u8]| {
        bytes
            .split(|b| *b == 0)
            .filter_map(move |v| v.strip_prefix(key))
    };
    let mut markers = fields(b"FT_AGY_MODE=");
    match (markers.next(), markers.next()) {
        (Some(b"agy"), None) => Some(Agent::Agy),
        (Some(b"agyapi"), None) => Some(Agent::AgyApi),
        (None, None) if wrapper => {
            let mut keys = fields(b"GEMINI_API_KEY=");
            match (keys.next(), keys.next()) {
                (None, None) => Some(Agent::Agy),
                (Some(v), None) if !v.is_empty() => Some(Agent::AgyApi),
                _ => None,
            }
        }
        _ => None,
    }
}
fn agy_binding(pid: u32) -> Option<Agent> {
    let mut bytes = Vec::new();
    fs::File::open(proc(pid, "environ"))
        .ok()?
        .take(131073)
        .read_to_end(&mut bytes)
        .ok()?;
    let wrapper = fs::read_to_string(home().join(".config/freeze-thaw/agy-mode"))
        .is_ok_and(|v| v.trim() == "gemini-key-wrapper");
    agy_mode(&bytes, wrapper)
}
fn observe(w: &mut Window) -> Option<()> {
    let terminal = valid_proc_key(w.pid)?;
    let active = foreground(w.pid)?;
    // Preserve the foreground directory even when a pipeline or nested
    // agent prevents identifying a unique command.
    if let Some(leader) = active.iter().find(|p| p.pid == p.group)
        && let Ok(path) = fs::read_link(proc(leader.pid, "cwd"))
        && let Some(path) = path.to_str()
    {
        w.cwd = Some(path.into());
    }
    if let Some(session) = hermes_lease(&active).filter(Session::durable)
        && hermes_lease(&active).as_ref() == Some(&session)
        && foreground(w.pid)? == active
        && valid_proc_key(w.pid)? == terminal
    {
        let p = active.first()?;
        w.shell_cmd = Some(format!("{PREFIX}{}", serde_json::to_string(&session).ok()?));
        let slot = Slot {
            terminal,
            process: valid_proc_key(p.pid)?,
            tty: p.tty,
            cwd: PathBuf::from(w.cwd.as_deref().unwrap_or_default()),
            agent: Agent::Hermes,
            session: Some(session),
            confidence: "verified".into(),
        };
        w.extra.insert("agent_slot".into(), json!(slot));
        return Some(());
    }
    let mut agents = active
        .iter()
        .filter_map(|p| identify(&comm(p.pid), &argv(p.pid)).map(|a| (p, a)));
    let Some((p, mut agent)) = agents.next() else {
        let [p] = active.as_slice() else { return None };
        w.cwd = fs::read_link(proc(p.pid, "cwd"))
            .ok()?
            .into_os_string()
            .into_string()
            .ok();
        if matches!(comm(p.pid).as_str(), "bash" | "sh" | "fish" | "zsh") {
            if mode(p.pid, "FT_RESUME_FAILED=").as_deref() == Some("1") {
                w.extra.insert("agent_failed".into(), json!(true));
            }
        } else {
            let cmd = shlex::try_join(argv(p.pid).iter().map(String::as_str)).ok()?;
            w.shell_cmd = restart_command(&cmd);
        }
        return Some(());
    };
    if agents.next().is_some() {
        return None;
    }
    let process = valid_proc_key(p.pid)?;
    let cwd = fs::read_link(proc(p.pid, "cwd")).ok()?;
    let mut session = match agent {
        Agent::Agy | Agent::AgyApi => match agy_binding(p.pid) {
            Some(Agent::Agy) if agent == Agent::Agy => presence(p.pid, agent),
            Some(Agent::AgyApi) => {
                agent = Agent::AgyApi;
                presence(p.pid, agent)
            }
            _ => None,
        },
        Agent::Maki => maki_session(p.pid),
        _ => receipt(&process, agent),
    }
    .filter(Session::durable);
    // A session can switch without exec or a PID change while the backing
    // store is being checked. Require the same binding on both sides.
    if session.is_some() {
        let current = match agent {
            Agent::Agy | Agent::AgyApi => agy_binding(p.pid)
                .filter(|a| *a == agent)
                .and_then(|a| presence(p.pid, a)),
            Agent::Maki => maki_session(p.pid),
            _ => receipt(&process, agent),
        };
        if current != session {
            session = None;
        }
    }
    if foreground(w.pid)? != active
        || valid_proc_key(w.pid)? != terminal
        || valid_proc_key(p.pid)? != process
    {
        return None;
    }
    w.cwd = Some(cwd.to_str()?.into());
    let confidence = if let Some(s) = &session {
        w.shell_cmd = Some(format!("{PREFIX}{}", serde_json::to_string(s).ok()?));
        "verified"
    } else {
        w.shell_cmd = Some(serde_json::to_value(agent).ok()?.as_str()?.into());
        "directory_only"
    };
    let slot = Slot {
        terminal,
        process,
        tty: p.tty,
        cwd,
        agent,
        session,
        confidence: confidence.into(),
    };
    w.extra.insert("agent_slot".into(), json!(slot));
    Some(())
}
pub(super) fn capture(w: &mut Window) {
    for key in [
        "agent_slot",
        "agent_failed",
        "foreground_unknown",
        "proc_identity",
    ] {
        w.extra.remove(key);
    }
    w.shell_cmd = None;
    w.cwd = Some(home().display().to_string());
    if let Some(key) = valid_proc_key(w.pid) {
        w.extra.insert("proc_identity".into(), json!(key));
    }
    if observe(w).is_none() {
        w.extra.insert("foreground_unknown".into(), json!(true));
    }
}
fn outcome(expected: &Session, actual: Option<&Slot>, failed: bool) -> &'static str {
    match actual {
        Some(s) if s.session.as_ref() == Some(expected) && s.agent == expected.agent => "verified",
        Some(s) if s.session.is_some() || s.agent != expected.agent => "failed",
        None if failed => "failed",
        _ => "unverified",
    }
}
pub(super) fn check(saved: &Window, live: &Window) -> Option<String> {
    if saved.class != "foot" {
        return None;
    }
    if saved.extra.contains_key("foreground_unknown") {
        return Some("unverified".into());
    }
    let cmd = saved.shell_cmd.as_deref().unwrap_or_default();
    let Some(expected) = decode(cmd).filter(Session::valid) else {
        let legacy = shlex::split(cmd).and_then(|a| identify("", &a)).is_some();
        return (legacy || cmd.starts_with(PREFIX) || saved.extra.contains_key("agent_slot"))
            .then(|| "directory_only".into());
    };
    if live.class != "foot" {
        return Some("failed".into());
    }
    if live
        .extra
        .get("proc_identity")
        .and_then(Value::as_str)
        .is_some_and(|key| valid_proc_key(live.pid).as_deref() != Some(key))
    {
        return Some("failed".into());
    }
    let mut observed = Window {
        pid: live.pid,
        ..Window::default()
    };
    observe(&mut observed);
    let actual: Option<Slot> = observed
        .extra
        .remove("agent_slot")
        .and_then(|v| serde_json::from_value(v).ok());
    if actual.is_none() && !observed.extra.contains_key("agent_failed") && !expected.durable() {
        return Some("directory_only".into());
    }
    Some(
        outcome(
            &expected,
            actual.as_ref(),
            observed.extra.contains_key("agent_failed"),
        )
        .into(),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    fn agy() -> Session {
        Session {
            agent: Agent::Agy,
            id: "12345678-abcd-abcd-abcd-123456789012".into(),
            store: home().join(".gemini/antigravity-cli"),
            profile: None,
            file: None,
        }
    }
    #[test]
    fn agy_presence_survives_an_unrelated_closed_descriptor() {
        let s = agy();
        let lock = s.store.join("presence").join(format!("{}.lock", s.id));
        let entries = [Err(std::io::ErrorKind::NotFound.into()), Ok((lock, 8))];
        assert_eq!(
            presence_id(&s.store, entries, |fd, _| {
                assert_eq!(fd, 8);
                Some("lock:\t1: FLOCK ADVISORY WRITE 42 00:00:123 0 EOF".into())
            }),
            Some(s.id)
        );
    }
    #[test]
    fn agy_presence_requires_one_unambiguous_held_write_lock() {
        let s = agy();
        let dir = s.store.join("presence");
        let lock = dir.join(format!("{}.lock", s.id));
        let read = |_, _: &Path| Some("lock:\t1: FLOCK ADVISORY READ 42 00:00:123 0 EOF".into());
        let write = |_, _: &Path| Some("lock:\t1: FLOCK ADVISORY WRITE 42 00:00:123 0 EOF".into());
        assert!(presence_id(&s.store, [Ok((lock.clone(), 8))], read).is_none());
        assert!(presence_id(&s.store, [Ok((lock.clone(), 8))], |_, _| None).is_none());
        assert!(presence_id(&s.store, [Ok((dir.join("recent.lock"), 8))], write).is_none());
        let another = dir.join("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.lock");
        assert!(presence_id(&s.store, [Ok((lock, 8)), Ok((another, 9))], write).is_none());
        let denied = Err(std::io::ErrorKind::PermissionDenied.into());
        assert!(presence_id(&s.store, [denied], write).is_none());
    }
    fn fixture_process(pid: u32, parent: u32) -> Process {
        Process {
            pid,
            parent,
            group: 20,
            tty: 2,
            foreground: 20,
            start: u64::from(pid),
        }
    }
    #[test]
    fn hermes_tui_publisher_is_bound_to_the_launcher_across_a_wrapper() {
        let p = fixture_process;
        let active = [p(20, 1), p(21, 20), p(22, 21), p(23, 22), p(24, 20)];
        let names = |pid| {
            match pid {
                20 => "hermes",
                21 => "bash",
                22..=24 => "node-MainThread",
                _ => "",
            }
            .to_owned()
        };
        let receipt = "/fixture/hermes-tui-active-session-test.json";
        let launcher = |_, name: &str| name == "hermes";
        let env = |pid, key: &str| {
            (pid >= 22 && key == "HERMES_TUI_ACTIVE_SESSION_FILE=").then(|| receipt.to_owned())
        };
        assert_eq!(
            tui_publisher(&active[..4], names, launcher, env).unwrap(),
            Some((&active[2], PathBuf::from(receipt)))
        );
        assert_eq!(tui_publisher(&active[1..], names, launcher, env), Ok(None));
        assert_eq!(tui_publisher(&active, names, launcher, env), Err(()));
    }
    #[test]
    fn hermes_tui_uses_the_publishers_store_not_an_unrelated_process_store() {
        let base = PathBuf::from("/fixture/home/.hermes");
        let profile_store = base.join("profiles/test");
        let path = base.join("cache/scratch/hermes-tui-active-session-test.json");
        let p = fixture_process;
        let active = [p(20, 1), p(21, 20), p(22, 20)];
        let names = |pid| {
            match pid {
                20 => "hermes",
                21 => "node",
                22 => "unrelated",
                _ => "",
            }
            .to_owned()
        };
        let field = |pid, key: &str| match (pid, key) {
            (21, "HERMES_TUI_ACTIVE_SESSION_FILE=") => path.to_str().map(str::to_owned),
            (21, "HERMES_HOME=") => profile_store.to_str().map(str::to_owned),
            (22, "HERMES_HOME=") => base.to_str().map(str::to_owned),
            _ => None,
        };
        let session = hermes_binding(
            &base,
            &active,
            names,
            |_, name| name == "hermes",
            field,
            |file| {
                assert_eq!(file, path);
                Some("local-current".to_owned())
            },
            |_, _| panic!("the CLI registry is not evidence for this publisher"),
        )
        .unwrap();
        assert_eq!(session.store, profile_store);
        assert_eq!(session.profile.as_deref(), Some("test"));
        assert_eq!(session.id, "local-current");
    }
    #[test]
    fn hermes_tui_accepts_the_linux_temp_default_only_without_an_override() {
        let active = [fixture_process(20, 1), fixture_process(21, 20)];
        let binding = |tmp: Option<&str>| {
            hermes_binding(
                Path::new("/fixture/home/.hermes"),
                &active,
                |pid| if pid == 21 { "node" } else { "hermes" }.to_owned(),
                |_, name| name == "hermes",
                |pid, key| match (pid, key) {
                    (21, "HERMES_TUI_ACTIVE_SESSION_FILE=") => {
                        Some("/tmp/hermes-tui-active-session-test.json".into())
                    }
                    (21, "HERMES_HOME=") => Some("/fixture/home/.hermes".into()),
                    (21, "TMPDIR=") => tmp.map(str::to_owned),
                    _ => None,
                },
                |_| Some("local-current".into()),
                |_, _| panic!("never fall back when a publisher claims this slot"),
            )
        };
        assert_eq!(binding(None).unwrap().id, "local-current");
        assert!(binding(Some("/fixture/elsewhere")).is_none());
    }
    #[test]
    fn maki_ids_match_16_byte_session_names() {
        for valid in [
            "ChyFP4C1Ei3KxByDKpcyG",
            "9D8g1dHAsMjgAHXWbvMfty",
            "1111111111111111",
        ] {
            assert!(maki_id(valid));
        }
        for bad in [
            "ChyFP4C1Ei3KxByDKpcy0",
            "zzzzzzzzzzzzzzzzzzzzzz",
            "11111111111111111",
            "../ChyFP4C1Ei3KxByDKpcyG",
        ] {
            assert!(!maki_id(bad));
        }
    }
    #[test]
    fn maki_checks_header_without_replaying_messages() {
        let root = env::temp_dir().join(format!("ft-header-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.canonicalize().unwrap().join("session.jsonl");
        let id = agy().id;
        fs::write(
            &path,
            format!("{}\nnot a header\n", json!({"t":"header","id":id,"v":2})),
        )
        .unwrap();
        assert!(maki_header(&path, &id));
        assert!(!maki_header(&path, "wrong"));
        fs::write(&path, "{bad header").unwrap();
        assert!(!maki_header(&path, &id));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn lease_is_unique_and_resists_pid_reuse() {
        let active = [Process {
            pid: 7,
            parent: 1,
            group: 7,
            tty: 2,
            foreground: 7,
            start: 125,
        }];
        let clock = ProcessClock {
            boot: 100,
            ticks_per_second: 100,
        };
        let lease = |time| Lease {
            pid: 7,
            process_start_time: Some(time),
            session_id: "saved-7".into(),
            surface: "tui".into(),
        };
        assert_eq!(
            unique_lease(&[lease(101.25)], &active, &clock).as_deref(),
            Some("saved-7")
        );
        assert!(unique_lease(&[lease(101.0)], &active, &clock).is_none());
        assert!(unique_lease(&[lease(101.25), lease(101.25)], &active, &clock).is_none());
    }
    #[test]
    fn stat_uses_foreground_group_not_parent() {
        let p = parse(
            42,
            "42 (a ) b) S 11 42 11 34816 99 0 0 0 0 0 0 0 0 0 0 0 0 0 567",
        )
        .unwrap();
        assert_eq!(
            (p.parent, p.group, p.tty, p.foreground, p.start),
            (11, 42, 34816, 99, 567)
        );
        assert_eq!(
            identify("node", &["node".into(), "/bin/pi".into()]),
            Some(Agent::Pi)
        );
        assert_eq!(
            identify("bash", &["bash".into(), "-c".into(), "maki".into()]),
            None
        );
    }
    #[test]
    fn tui_follows_switches_and_rejects_unsafe_receipts() {
        use std::os::unix::fs::{OpenOptionsExt, symlink};
        let root = env::temp_dir().join(format!("ft-tui-test-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let file = root.join("hermes-tui-active-session-test.json");
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&file)
            .unwrap();
        for id in ["local-first", "local-second"] {
            fs::write(&file, json!({"session_id":id}).to_string()).unwrap();
            assert_eq!(tui_file_id(&file).as_deref(), Some(id));
        }
        let link = root.join("hermes-tui-active-session-link.json");
        symlink(&file, &link).unwrap();
        assert!(tui_file_id(&link).is_none());
        fs::write(&file, r#"{"session_id":"bad;id"}"#).unwrap();
        assert!(tui_file_id(&file).is_none());
        fs::write(&file, r#"{"session_id":"local-valid"}"#).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(tui_file_id(&file).is_none());
        fs::remove_file(link).unwrap();
        fs::remove_file(file).unwrap();
        fs::remove_dir(root).unwrap();
    }
    #[test]
    fn legacy_requires_exact_commands_and_wrapper_opt_in() {
        let id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        for name in ["agy", "agyapi", "hermes"] {
            let cmd = format!("{name} --resume {id}");
            assert_eq!(legacy(&cmd).unwrap().id, id);
            for suffix in [";true", " chat", " --profile other", "\n", "/x"] {
                assert!(legacy(&(cmd.clone() + suffix)).is_none());
            }
        }
        assert!(legacy("agy --resume bad").is_none());
        assert!(legacy("hermes --resume -x").is_none());
        let key = b"GEMINI_API_KEY=fixture\0";
        assert_eq!(agy_mode(key, false), None);
        assert_eq!(agy_mode(key, true), Some(Agent::AgyApi));
        assert_eq!(agy_mode(b"PATH=/bin\0", true), Some(Agent::Agy));
        assert_eq!(
            agy_mode(b"FT_AGY_MODE=agy\0GEMINI_API_KEY=fixture\0", true),
            Some(Agent::Agy)
        );
        assert_eq!(agy_mode(b"FT_AGY_MODE=bad\0", true), None);
        assert_eq!(
            agy_mode(b"FT_AGY_MODE=agy\0FT_AGY_MODE=agyapi\0", true),
            None
        );
    }
    #[test]
    fn legacy_sessions_never_select_latest_or_guess_mode() {
        for cmd in [
            "maki",
            "maki -c",
            "pi --continue",
            "hermes --resume guessed",
            "agy --resume legacy",
            "agyapi",
        ] {
            let saved = Window {
                class: "foot".into(),
                shell_cmd: Some(cmd.into()),
                ..Window::default()
            };
            assert_eq!(
                check(&saved, &Window::default()).as_deref(),
                Some("directory_only")
            );
            assert!(restart_command(cmd).is_none());
        }
        assert!(check(&Window::default(), &Window::default()).is_none());
    }
    #[test]
    fn mode_is_part_of_attachment() {
        let mut slot = Slot {
            terminal: "t".into(),
            process: "p".into(),
            tty: 1,
            cwd: home(),
            agent: Agent::Agy,
            session: Some(agy()),
            confidence: "verified".into(),
        };
        assert_eq!(outcome(&agy(), Some(&slot), false), "verified");
        slot.agent = Agent::AgyApi;
        assert_eq!(outcome(&agy(), Some(&slot), false), "failed");
        assert_eq!(outcome(&agy(), None, false), "unverified");
        assert_eq!(outcome(&agy(), None, true), "failed");
    }
    #[test]
    fn reject_injection_and_cross_store() {
        let mut s = agy();
        assert!(
            s.command()
                .unwrap()
                .starts_with("FT_AGY_MODE=agy agy --resume ")
        );
        s.agent = Agent::AgyApi;
        assert!(
            s.command()
                .unwrap()
                .starts_with("FT_AGY_MODE=agyapi agyapi --resume ")
        );
        s.id = "--continue".into();
        assert!(s.command().is_none());
        s.agent = Agent::Hermes;
        s.profile = Some("../x".into());
        s.id = "s1".into();
        assert!(s.command().is_none());
        s.profile = Some("default".into());
        s.store = home().join(".hermes");
        assert!(s.command().is_some());
        s.agent = Agent::Maki;
        s.profile = None;
        s.store = maki_store();
        s.file = Some(maki_store().join("../escape"));
        assert!(s.command().is_none());
        s.id = agy().id;
        s.file = Some(maki_store().join(format!("sessions/{}.jsonl", s.id)));
        assert!(s.command().is_some());
        s.agent = Agent::Pi;
        s.store = home().join(".pi/agent/sessions");
        s.id = agy().id;
        s.file = Some(s.store.join(format!("dir/time_{}.jsonl", s.id)));
        assert!(s.command().is_some());
    }
    fn run_foreground(root: u32, procs: &[Process]) -> Option<Vec<u32>> {
        let by_pid: std::collections::HashMap<u32, Process> =
            procs.iter().cloned().map(|p| (p.pid, p)).collect();
        collect_foreground(
            root,
            |pid| by_pid.get(&pid).cloned(),
            |pid| {
                Some(
                    procs
                        .iter()
                        .filter(|p| p.parent == pid)
                        .map(|p| p.pid)
                        .collect(),
                )
            },
        )
        .map(|v| v.into_iter().map(|p| p.pid).collect())
    }
    #[test]
    fn foreground_ignores_nested_sub_pty_and_launcher_tty() {
        let proc = |pid, parent, group, tty, foreground| Process {
            pid,
            parent,
            group,
            tty,
            foreground,
            start: u64::from(pid),
        };
        // Normal foot -> bash -> agy -> ssh on nested sub-PTY (pts/4 vs pts/0).
        let tree = [
            proc(10, 1, 10, 0, 0),
            proc(11, 10, 11, 34816, 12),
            proc(12, 11, 12, 34816, 12),
            proc(13, 12, 13, 34820, 13),
        ];
        assert_eq!(run_foreground(10, &tree), Some(vec![12]));

        // Terminal root launched from another shell inherits launcher TTY 34816
        // while its own window runs on TTY 34820.
        let launched = [
            proc(10, 1, 10, 34816, 10),
            proc(11, 10, 11, 34820, 12),
            proc(12, 11, 12, 34820, 12),
            proc(13, 12, 13, 34821, 13),
        ];
        assert_eq!(run_foreground(10, &launched), Some(vec![12]));

        // Detached tty=0 helper spawned by agent cannot interfere via its own sub-PTY.
        let detached = [
            proc(10, 1, 10, 0, 0),
            proc(11, 10, 11, 34816, 12),
            proc(12, 11, 12, 34816, 12),
            proc(13, 12, 13, 0, 0),
            proc(14, 13, 14, 34825, 14),
        ];
        assert_eq!(run_foreground(10, &detached), Some(vec![12]));
    }
    #[test]
    fn foreground_rejects_multi_tty_server_and_contradictory_tpgid() {
        let proc = |pid, parent, group, tty, foreground| Process {
            pid,
            parent,
            group,
            tty,
            foreground,
            start: u64::from(pid),
        };
        // Multi-window terminal server hosting two separate PTYs fails closed.
        let server = [
            proc(10, 1, 10, 0, 0),
            proc(11, 10, 11, 34816, 11),
            proc(12, 10, 12, 34817, 12),
        ];
        assert_eq!(run_foreground(10, &server), None);

        // Background shell and child disagree on foreground pgrp on the same TTY.
        let race = [
            proc(10, 1, 10, 0, 0),
            proc(11, 10, 11, 34816, 11),
            proc(12, 11, 12, 34816, 12),
        ];
        assert_eq!(run_foreground(10, &race), None);
    }
}
