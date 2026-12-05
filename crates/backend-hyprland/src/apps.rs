use crate::{
    Hyprland,
    browsers::{self, Launches},
};
use anyhow::{Context, Result};
use freeze_thaw_core::{
    backend::Backend,
    matching::class_key,
    model::{Window, tracked},
    store::{load, save},
};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(crate) fn home() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}
pub(crate) fn proc(pid: u32, name: &str) -> PathBuf {
    PathBuf::from(format!("/proc/{pid}/{name}"))
}
fn text(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_default()
}
fn children(pid: u32) -> Vec<u32> {
    text(&proc(pid, &format!("task/{pid}/children")))
        .split_whitespace()
        .filter_map(|s| s.parse().ok())
        .collect()
}
fn comm(pid: u32) -> String {
    text(&proc(pid, "comm")).trim().into()
}
pub(crate) fn argv(pid: u32) -> Vec<String> {
    let s = text(&proc(pid, "cmdline"));
    let args: Vec<_> = s
        .trim_end_matches('\0')
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    normalize_argv(args)
}
pub(crate) fn normalize_argv(args: Vec<String>) -> Vec<String> {
    if args.len() == 1 && args[0].contains(' ') {
        shlex::split(&args[0]).unwrap_or(args)
    } else {
        args
    }
}
fn agy(pid: u32) -> Option<String> {
    fs::read_dir(proc(pid, "fd"))
        .ok()?
        .flatten()
        .filter_map(|e| fs::read_link(e.path()).ok())
        .find_map(|p| {
            let s = p
                .to_str()?
                .rsplit_once("/antigravity-cli/presence/")?
                .1
                .strip_suffix(".lock")?;
            (s.len() == 36 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
                .then(|| s.to_owned())
        })
}
fn hermes(title: &str, databases: &mut DatabaseCopies) -> Option<String> {
    let (_, title) = title.split_once(char::is_whitespace)?;
    let (title, _) = title.split_once(" ·")?;
    let title = title.trim().trim_end_matches('…');
    let title = title.replace('\'', "''");
    let prefix = title.replace(['%', '_'], "");
    let sql = format!(
        "SELECT id FROM (SELECT id, 0 AS priority, started_at AS stamp FROM sessions WHERE title = '{title}' UNION ALL SELECT id, 1, started_at FROM sessions WHERE title LIKE '{prefix}%' UNION ALL SELECT s.id, 2, s.started_at FROM sessions s WHERE (SELECT m.content FROM messages m WHERE m.session_id=s.id AND m.role='user' ORDER BY m.id LIMIT 1) LIKE '{prefix}%') ORDER BY priority, stamp DESC LIMIT 1;"
    );
    databases
        .query(&home().join(".hermes/state.db"), &sql)
        .ok()
        .flatten()
        .filter(|sid| {
            sid.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
}
pub(crate) fn parent_pid(pid: u32) -> Option<u32> {
    text(&proc(pid, "stat"))
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}
pub(crate) fn valid_proc_key(pid: u32) -> Option<String> {
    let key = proc_key(pid);
    (!key.starts_with(':') && !key.ends_with(":?")).then_some(key)
}
pub(crate) struct ProcessClock {
    boot: u64,
    ticks_per_second: u64,
}
impl ProcessClock {
    pub(crate) fn load() -> Option<Self> {
        let stat = fs::read_to_string("/proc/stat").ok()?;
        let boot = stat
            .lines()
            .find_map(|line| line.strip_prefix("btime "))?
            .trim()
            .parse()
            .ok()?;
        // /proc stat starttime uses userspace clock ticks, not the kernel internal HZ.
        let output = Command::new("getconf").arg("CLK_TCK").output().ok()?;
        let ticks_per_second = output.status.success().then(|| {
            std::str::from_utf8(&output.stdout)
                .ok()?
                .trim()
                .parse()
                .ok()
        })??;
        (ticks_per_second != 0).then_some(Self {
            boot,
            ticks_per_second,
        })
    }
    pub(crate) fn predates(&self, key: &str, saved: i64) -> bool {
        let Ok(saved) = u64::try_from(saved) else {
            return false;
        };
        let Some(ticks) = key.rsplit(':').next().and_then(|x| x.parse::<u64>().ok()) else {
            return false;
        };
        // The legacy stamp only has second precision. Reject ambiguous ties.
        self.boot
            .saturating_add(ticks.div_ceil(self.ticks_per_second))
            < saved
    }
}
pub(crate) fn proc_key(pid: u32) -> String {
    let s = text(&proc(pid, "stat"));
    let start = s
        .rsplit_once(')')
        .and_then(|(_, s)| s.split_whitespace().nth(19))
        .unwrap_or("?");
    let boot = text(Path::new("/proc/sys/kernel/random/boot_id"));
    format!("{}:{pid}:{start}", boot.trim())
}
pub(crate) fn capture(h: &Hyprland, state: &Path, scope: &[i32]) -> Result<Vec<Window>> {
    let monitors = h.monitors()?;
    let mut wins: Vec<_> = h
        .windows()?
        .into_iter()
        .filter(|w| tracked(w) && (scope.is_empty() || scope.contains(&w.workspace)))
        .collect();
    let cache_path = state.join("sessions-cache.json");
    let mut cache: HashMap<String, String> = load(&cache_path).unwrap_or_default();
    let mut seen = HashSet::new();
    let mut databases = DatabaseCopies::default();
    for w in &mut wins {
        w.monitor_name = monitors
            .iter()
            .find(|m| m.id == w.monitor)
            .map(|m| m.name.clone())
            .unwrap_or_default();
        if w.class != "foot" {
            if let Some(key) = valid_proc_key(w.pid) {
                w.extra.insert("proc_identity".into(), json!(key));
            }
            w.cmd = Some(argv(w.pid));
            continue;
        }
        let shell = children(w.pid)
            .into_iter()
            .find(|&p| matches!(comm(p).as_str(), "bash" | "sh" | "zsh" | "fish"));
        let mut cwd = home();
        if let Some(pid) = shell {
            cwd = fs::read_link(proc(pid, "cwd")).unwrap_or(cwd);
            let k = proc_key(pid)
                .split_once(':')
                .map_or_else(|| pid.to_string(), |(_, key)| key.into());
            seen.insert(k.clone());
            if let Some(child) = children(pid).first().copied() {
                let kind = comm(child);
                if matches!(kind.as_str(), "agy" | "hermes") {
                    let args = argv(child);
                    let known = shlex::try_join(args.iter().map(String::as_str))
                        .ok()
                        .filter(|cmd| {
                            resume_fields(cmd).is_some_and(|(agent, _, _)| agent == kind)
                        });
                    w.shell_cmd = Some(if let Some(cmd) = known {
                        cache.insert(k, cmd.clone());
                        cmd
                    } else if let Some(id) = if kind == "agy" {
                        agy(child)
                    } else {
                        hermes(&w.title, &mut databases)
                    } {
                        let cmd = format!("{kind} --resume {id}");
                        cache.insert(k, cmd.clone());
                        cmd
                    } else {
                        cache
                            .get(&k)
                            .cloned()
                            .filter(|c| c.starts_with(&format!("{kind} ")))
                            .unwrap_or(kind)
                    });
                } else {
                    let a = argv(child);
                    if !a.is_empty() {
                        w.shell_cmd = Some(a.join(" "));
                    }
                }
            }
        }
        w.cwd = Some(cwd.to_string_lossy().into_owned());
    }
    if scope.is_empty() {
        cache.retain(|k, _| seen.contains(k));
    }
    if !cache.is_empty() || cache_path.exists() {
        save(&cache_path, &cache)?;
    }
    browsers::capture_browser_tabs(&mut wins);
    Ok(wins)
}
pub(crate) fn spawn(mut command: Command) -> Result<u32> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("spawning saved command")?;
    let pid = child.id();
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}
pub(crate) fn launch(h: &Hyprland, w: &Window, owned: &mut Launches) -> Result<Option<Window>> {
    let args = normalize_argv(w.cmd.clone().unwrap_or_default());
    if args.is_empty() {
        return Ok(None);
    }
    launch_planned(h, w, &args, owned)
}
pub(crate) fn spawn_argv(args: &[String]) -> Result<u32> {
    let mut command = Command::new(&args[0]);
    command.args(&args[1..]);
    spawn(command)
}
pub(crate) fn launch_planned(
    h: &Hyprland,
    w: &Window,
    args: &[String],
    owned: &mut Launches,
) -> Result<Option<Window>> {
    let known: HashSet<_> = h.windows()?.into_iter().map(|c| c.address).collect();
    let pid = spawn_argv(args)?;
    owned.track(pid);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if let Some(w) = h.windows()?.into_iter().find(|c| {
            !known.contains(&c.address)
                && owned.belongs_to(c, pid)
                && class_key(&c.class) == class_key(&w.class)
        }) {
            return Ok(Some(w));
        }
        thread::sleep(Duration::from_millis(250));
    }
    Ok(None)
}
pub(crate) fn executable(s: &str) -> bool {
    let test = |p: PathBuf| {
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if s.is_empty() {
        return false;
    }
    if s.contains('/') {
        return test(PathBuf::from(s));
    }
    env::split_paths(&env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into()))
        .any(|dir| test(dir.join(s)))
}
fn resume_fields(cmd: &str) -> Option<(String, String, Option<String>)> {
    let args = shlex::split(cmd)?;
    let agent = Path::new(args.first()?).file_name()?.to_str()?;
    let flag = |key: &str| {
        args.iter()
            .enumerate()
            .skip(1)
            .find_map(|(i, arg)| {
                if arg == key {
                    args.get(i + 1).map(String::as_str)
                } else {
                    arg.strip_prefix(key)?.strip_prefix('=')
                }
            })
            .filter(|s| !s.is_empty())
    };
    let id = match agent {
        "hermes" => flag("--resume"),
        "agy" => flag("--resume")
            .or_else(|| flag("--conversation"))
            .or_else(|| flag("-r")),
        _ => None,
    }?;
    Some((
        agent.into(),
        id.into(),
        flag("--profile").or_else(|| flag("-p")).map(str::to_owned),
    ))
}
#[derive(Default)]
pub(crate) struct DatabaseCopies {
    dbs: HashMap<PathBuf, std::result::Result<Option<PrivateDb>, String>>,
}
impl DatabaseCopies {
    fn query(&mut self, db: &Path, sql: &str) -> Result<Option<String>> {
        let copy = self
            .dbs
            .entry(db.to_owned())
            .or_insert_with(|| copy_database(db).map_err(|e| format!("{e:#}")));
        match copy {
            Ok(Some(copy)) => readonly_sqlite(&copy.0.join("state.db"), sql),
            Ok(None) => Ok(None),
            Err(e) => Err(anyhow::anyhow!("{e}")),
        }
    }
}
struct PrivateDb(PathBuf);
impl Drop for PrivateDb {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn copy_database(db: &Path) -> Result<Option<PrivateDb>> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    fn sidecar(path: &Path, suffix: &str) -> PathBuf {
        let mut s = path.as_os_str().to_owned();
        s.push(suffix);
        s.into()
    }
    fn metadata(path: &Path) -> Result<Option<[i128; 7]>> {
        match fs::metadata(path) {
            Ok(m) => Ok(Some([
                m.dev().into(),
                m.ino().into(),
                m.len().into(),
                m.mtime().into(),
                m.mtime_nsec().into(),
                m.ctime().into(),
                m.ctime_nsec().into(),
            ])),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).context("checking SQLite database files"),
        }
    }
    if metadata(db)?.is_none() {
        return Ok(None);
    }
    let wal = sidecar(db, "-wal");
    let shm = sidecar(db, "-shm");
    let copy = loop {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("freeze-thaw-sqlite-{}-{seq}", std::process::id()));
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => break PrivateDb(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).context("creating private SQLite staging directory"),
        }
    };
    let mut staged_main = None;
    for _ in 0..3 {
        let before = (metadata(db)?, metadata(&wal)?);
        if before.0.is_none() {
            return Ok(None);
        }
        let copy_one = |src: &Path, name: &str, present: bool| -> Result<bool> {
            let dst = copy.0.join(name);
            if !present {
                match fs::remove_file(dst) {
                    Ok(()) => (),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e).context("removing stale staged SQLite file"),
                }
                return Ok(true);
            }
            // Large databases are common. A same-filesystem reflink snapshots
            // the bytes without a multi-GiB read; fall back on other filesystems.
            const LARGE_FILE: u64 = 64 * 1024 * 1024;
            if fs::metadata(src).is_ok_and(|m| m.len() >= LARGE_FILE)
                && Command::new("cp")
                    .args(["--reflink=always", "--"])
                    .arg(src)
                    .arg(&dst)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
            {
                return Ok(true);
            }
            match fs::copy(src, &dst) {
                Ok(_) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e).context("copying SQLite database files"),
            }
        };
        if staged_main != before.0 {
            if !copy_one(db, "state.db", true)? || metadata(db)? != before.0 {
                staged_main = None;
                continue;
            }
            staged_main = before.0;
        }
        if !copy_one(&wal, "state.db-wal", before.1.is_some())? {
            continue;
        }
        if !copy_one(&shm, "state.db-shm", metadata(&shm)?.is_some())? {
            copy_one(&shm, "state.db-shm", false)?;
        }
        // Never query a mixture of generations across a writer checkpoint.
        // The private SQLite connection can build its own WAL index if needed.
        if before == (metadata(db)?, metadata(&wal)?) {
            return Ok(Some(copy));
        }
    }
    anyhow::bail!("SQLite database or WAL changed while being copied")
}
fn readonly_sqlite(db: &Path, sql: &str) -> Result<Option<String>> {
    let mut uri = String::from("file:");
    for &b in db.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            uri.push(char::from(b));
        } else {
            use std::fmt::Write;
            let _ = write!(uri, "%{b:02X}");
        }
    }
    // All SQLite opens are on a staged copy. Any SHM changes stay in scratch.
    uri.push_str("?mode=ro");
    let result = Command::new("sqlite3")
        .args(["-readonly", "-batch", "-init", "/dev/null", "--", &uri, sql])
        .output()
        .context("running sqlite3")?;
    anyhow::ensure!(
        result.status.success(),
        "sqlite3 query failed ({})",
        result.status
    );
    let output = String::from_utf8_lossy(&result.stdout).trim().to_owned();
    Ok((!output.is_empty()).then_some(output))
}
pub(crate) fn resume_info(cmd: &str, databases: &mut DatabaseCopies) -> Option<Value> {
    let (agent, id, profile) = resume_fields(cmd)?;
    let found = if agent == "hermes" {
        let base = match profile.as_deref() {
            Some(p) if p != "default" => home().join(".hermes/profiles").join(p),
            _ => env::var_os("HERMES_HOME")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home().join(".hermes")),
        };
        databases
            .query(
                &base.join("state.db"),
                &format!(
                    "SELECT 1 FROM sessions WHERE id = '{}' LIMIT 1",
                    id.replace('\'', "''")
                ),
            )
            .map(|row| row.is_some())
    } else {
        Ok(id.len() == 36
            && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
            && home()
                .join(".gemini/antigravity-cli/conversations")
                .join(format!("{id}.db"))
                .is_file())
    };
    Some(match found {
        Ok(found) => json!({"agent":agent,"id":id,"found":found}),
        Err(e) => json!({"agent":agent,"id":id,"found":null,"warning":format!("{e:#}")}),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resume_probe_uses_a_read_only_database_uri() {
        let root = std::env::temp_dir().join(format!("freeze-thaw-db-{}", std::process::id()));
        let db = root.join("state with a #.db");
        std::fs::create_dir(&root).unwrap();
        let _cleanup = DbCleanup(root);
        let created = Command::new("sqlite3")
            .arg(&db)
            .arg("create table sessions (id text); insert into sessions values ('s1')")
            .output();
        if matches!(&created, Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
            return;
        }
        assert!(created.unwrap().status.success());
        let before = fs::read(&db).unwrap();
        assert_eq!(
            readonly_sqlite(&db, "select id from sessions").unwrap(),
            Some("s1".into())
        );
        assert!(readonly_sqlite(&db, "delete from sessions returning id").is_err());
        assert_eq!(before, fs::read(&db).unwrap());
        assert_eq!(fs::read_dir(db.parent().unwrap()).unwrap().count(), 1);
    }
    struct DbCleanup(PathBuf);
    impl Drop for DbCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn resume_fields_accept_profiles_and_legacy_agy_flags() {
        assert_eq!(
            resume_fields("/usr/bin/hermes -p sandbox --resume='session 1'"),
            Some(("hermes".into(), "session 1".into(), Some("sandbox".into())))
        );
        assert_eq!(resume_fields("agy --conversation x").unwrap().1, "x");
        assert!(resume_fields("bash -c 'hermes --resume x'").is_none());
    }
}
