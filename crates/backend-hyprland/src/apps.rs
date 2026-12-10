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
    env,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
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
fn hermes(title: &str) -> Option<String> {
    let (_, title) = title.split_once(char::is_whitespace)?;
    let (title, _) = title.split_once(" ·")?;
    let title = title.trim().trim_end_matches('…');
    let title = title.replace('\'', "''");
    let prefix = title.replace(['%', '_'], "");
    if prefix.is_empty() {
        return None;
    }
    // The exact title uses Hermes' title index. The fallback only searches a
    // bounded recent set and the first 32 indexed messages of each session.
    let sql = format!(
        "SELECT coalesce(
          (SELECT id FROM sessions WHERE title = '{title}' ORDER BY started_at DESC LIMIT 1),
          (WITH recent AS MATERIALIZED (SELECT id,title,started_at FROM sessions ORDER BY started_at DESC LIMIT 128),
                matched AS (SELECT r.id, r.started_at, CASE WHEN r.title LIKE '{prefix}%' THEN 0 ELSE 1 END AS rank
                 FROM recent r WHERE r.title LIKE '{prefix}%' OR
                  (SELECT content FROM (SELECT content,role FROM messages WHERE session_id=r.id ORDER BY id LIMIT 32)
                   WHERE role='user' LIMIT 1) LIKE '{prefix}%')
           SELECT id FROM matched ORDER BY rank,started_at DESC LIMIT 1));"
    );
    readonly_sqlite(&home().join(".hermes/state.db"), &sql)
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
                        hermes(&w.title)
                    } {
                        let cmd = shlex::try_join([kind.as_str(), "--resume", id.as_str()])
                            .unwrap_or_default();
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
                    // Quote, never space-join: restore re-parses this with a
                    // shell. Whether it is re-run at all is decided at restore.
                    let a = argv(child);
                    if !a.is_empty() {
                        w.shell_cmd = shlex::try_join(a.iter().map(String::as_str)).ok();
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
/// Arguments that run a command in its own transient systemd user scope.
/// `systemd-run --scope` execs the command in place, so the PID is the app's.
pub(crate) fn scope_argv(program: &OsStr, args: &[&OsStr]) -> Vec<OsString> {
    let mut v: Vec<OsString> = ["--user", "--scope", "--quiet", "--collect", "--"]
        .iter()
        .map(OsString::from)
        .collect();
    v.push(program.to_owned());
    v.extend(args.iter().map(|a| (*a).to_owned()));
    v
}
/// Whether a user systemd manager can create scopes for launched apps. Checked
/// once per run; the probe is our own child and is killed if it hangs.
fn scopes_available() -> bool {
    scope_status().is_none()
}
/// Why launched apps can't get their own scope, if they can't. Probed once per
/// run, with one retry, because a busy user manager at login can be slow.
pub(crate) fn scope_status() -> Option<&'static str> {
    static STATUS: OnceLock<Option<&'static str>> = OnceLock::new();
    *STATUS.get_or_init(|| {
        if env::var_os("FREEZE_THAW_NO_SCOPE").is_some() {
            return Some("disabled by FREEZE_THAW_NO_SCOPE");
        }
        if probe_scope() || probe_scope() {
            None
        } else {
            Some("systemd-run --user --scope is unavailable")
        }
    })
}
fn probe_scope() -> bool {
    {
        let Ok(mut probe) = Command::new("systemd-run")
            .args(scope_argv(OsStr::new("true"), &[]))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if let Ok(Some(status)) = probe.try_wait() {
                return status.success();
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = probe.kill();
        let _ = probe.wait();
        false
    }
}
/// Restored apps must not belong to our own process group in systemd: when the
/// login service exits, systemd kills everything left in its cgroup.
fn detached(command: Command) -> Command {
    // A missing program must fail here, not later inside systemd-run.
    let runnable = command.get_program().to_str().is_some_and(executable);
    if !runnable || !scopes_available() {
        return command;
    }
    let args: Vec<&OsStr> = command.get_args().collect();
    let mut scoped = Command::new("systemd-run");
    scoped.args(scope_argv(command.get_program(), &args));
    for (k, v) in command.get_envs() {
        match v {
            Some(v) => scoped.env(k, v),
            None => scoped.env_remove(k),
        };
    }
    if let Some(dir) = command.get_current_dir() {
        scoped.current_dir(dir);
    }
    scoped
}
pub(crate) fn spawn(command: Command) -> Result<u32> {
    let mut command = detached(command);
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
/// The saved terminal command to run again on restore, re-quoted for a shell,
/// or `None` to restore the terminal to its working directory only.
///
/// Whatever happened to be in the foreground when a snapshot was taken (a
/// package upgrade, `rsync --delete`, `git push`) must never run again on its
/// own at the next login. Only interactive programs that are safe to start
/// again are re-run, and agents only to resume a session, never with a prompt.
pub(crate) fn restart_command(cmd: &str) -> Option<String> {
    let args = shlex::split(cmd)?;
    let program = Path::new(args.first()?).file_name()?.to_str()?;
    let rest = &args[1..];
    let safe = match program {
        // Bare, or plain file/page operands. Options such as `+cmd`, `-c`,
        // `-S`, `--headless` or `top -b` can script a one-shot run.
        "nvim" | "vim" | "vi" | "nano" | "htop" | "btop" | "top" | "less" | "man" | "lazygit"
        | "yazi" => rest
            .iter()
            .all(|a| !a.is_empty() && !a.starts_with(['-', '+'])),
        // `ssh host` only: `ssh host command` would run the command again.
        "ssh" => ssh_positionals(rest) == 1,
        "tmux" => tmux_restartable(rest),
        "hermes" => agent_resumes(rest, &["--resume"], true),
        "agy" => agent_resumes(rest, &["--resume", "--conversation", "-r"], false),
        "claude" | "maki" => claude_resumes(rest),
        "codex" => {
            rest.is_empty() || matches!(rest, [sub, id] if sub == "resume" && !id.is_empty())
        }
        _ => false,
    };
    safe.then(|| shlex::try_join(args.iter().map(String::as_str)).ok())
        .flatten()
}
fn ssh_positionals(args: &[String]) -> usize {
    // Options that take a value (ssh(1)).
    const VALUE: &str = "BbcDEeFIiJLlmOoPpQRSWw";
    let mut count = 0;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--" {
            return count + it.count();
        }
        if let Some(flags) = a.strip_prefix('-').filter(|f| !f.is_empty()) {
            // Grouped flags: a value option takes the rest, or the next arg.
            let Some(i) = flags.find(|c| VALUE.contains(c)) else {
                continue;
            };
            let value = if i + 1 == flags.len() {
                it.next().map(String::as_str).unwrap_or("")
            } else {
                &flags[i + 1..]
            };
            // A control command (-O) or an option that runs a command is never
            // "just connect"; report it as having extra positionals.
            let runs = |v: &str| {
                let key = v
                    .split(['=', ' '])
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                ["remotecommand", "localcommand", "permitlocalcommand"].contains(&key.as_str())
            };
            if flags[..=i].contains('O') || (flags.as_bytes()[i] == b'o' && runs(value)) {
                return usize::MAX;
            }
        } else {
            count += 1;
        }
    }
    count
}
/// Whether a tmux command only attaches to or creates a named session. A
/// trailing shell command (or `;` chain) would run again, so it is rejected.
fn tmux_restartable(args: &[String]) -> bool {
    let mut it = args.iter();
    let sub = loop {
        match it.next().map(String::as_str) {
            Some("-L" | "-S" | "-f" | "-T") => {
                it.next();
            }
            Some(a) if a.starts_with('-') => {}
            Some(sub) => break sub,
            None => return false,
        }
    };
    let (values, attach) = match sub {
        "attach" | "attach-session" | "a" => ("tcf", true),
        "new" | "new-session" => ("cefFnstxy", false),
        _ => return false,
    };
    let mut named = attach;
    while let Some(a) = it.next() {
        let Some(flags) = a.strip_prefix('-').filter(|f| !f.is_empty()) else {
            // A positional: a shell command, or a `;` command chain.
            return false;
        };
        for (i, c) in flags.char_indices() {
            if c == 'A' || c == 's' {
                named = true;
            }
            if values.contains(c) {
                // The value is the rest of this token, or the next argument.
                if i + c.len_utf8() == flags.len() && it.next().is_none() {
                    return false;
                }
                break;
            }
        }
    }
    named
}
/// hermes/agy: bare, or resuming one session (hermes optionally with a
/// profile). Any other token (a subcommand, a prompt, `--yolo`) is rejected.
fn agent_resumes(args: &[String], resume: &[&str], profile: bool) -> bool {
    let mut it = args.iter();
    let mut resumed = false;
    let mut profiled = false;
    let value = |v: Option<&String>| v.is_some_and(|v| !v.is_empty() && !v.starts_with('-'));
    while let Some(a) = it.next() {
        let a = a.as_str();
        if let Some((key, v)) = a.split_once('=') {
            let ok = if resume.contains(&key) && !resumed {
                resumed = true;
                true
            } else if profile && key == "--profile" && !profiled {
                profiled = true;
                true
            } else {
                false
            };
            if !ok || v.is_empty() || v.starts_with('-') {
                return false;
            }
        } else if resume.contains(&a) && !resumed {
            resumed = true;
            if !value(it.next()) {
                return false;
            }
        } else if profile && matches!(a, "-p" | "--profile") && !profiled {
            profiled = true;
            if !value(it.next()) {
                return false;
            }
        } else {
            return false;
        }
    }
    resumed || !profiled
}
fn claude_resumes(args: &[String]) -> bool {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--continue" | "-c" => {}
            "--resume" | "-r" => {
                if it.next().is_none_or(|id| id.starts_with('-')) {
                    return false;
                }
            }
            a if a.starts_with("--resume=") => {}
            // Anything else (a prompt, -p/--print) would act on its own.
            _ => return false,
        }
    }
    true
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
// A read-only query against a live SQLite WAL uses its existing `-shm`
// shared-memory index, which SQLite may update during the read. Fence sidecar
// creation and removal in the child, even if a writer exits after our sidecar check.
fn forbid_sqlite_file_creation() -> std::io::Result<()> {
    use std::{io::Error, mem::size_of};
    const MAKE_REG: u64 = 1 << 8;
    const REMOVE_FILE: u64 = 1 << 5;
    // Landlock ABI v1: the ruleset begins with one u64 handled_access_fs field.
    let handled = MAKE_REG | REMOVE_FILE;
    // SAFETY: The kernel receives a pointer to a live ABI-sized u64. Only raw
    // syscalls and stack values are used in the pre-exec child.
    unsafe {
        let fd = libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &raw const handled,
            size_of::<u64>(),
            0u32,
        );
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        let fd = fd as libc::c_int;
        let rc = libc::prctl(
            libc::PR_SET_NO_NEW_PRIVS,
            1 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        );
        let result = if rc < 0 || libc::syscall(libc::SYS_landlock_restrict_self, fd, 0u32) < 0 {
            Err(Error::last_os_error())
        } else {
            Ok(())
        };
        libc::close(fd);
        result
    }
}

fn readonly_sqlite(db: &Path, sql: &str) -> Result<Option<String>> {
    use std::os::unix::process::CommandExt;
    if !db.try_exists().context("checking session database")? {
        return Ok(None);
    }
    let sidecar = |suffix: &str| {
        let mut path = db.as_os_str().to_os_string();
        path.push(suffix);
        PathBuf::from(path)
    };
    let wal = sidecar("-wal");
    let has_wal = wal.try_exists().context("checking SQLite WAL")?;
    let active = has_wal
        && sidecar("-shm")
            .try_exists()
            .context("checking SQLite shared memory")?;
    let mut uri = String::from("file:");
    for &b in db.as_os_str().as_encoded_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            uri.push(char::from(b));
        } else {
            use std::fmt::Write;
            let _ = write!(uri, "%{b:02X}");
        }
    }
    uri.push_str(if active {
        "?mode=ro"
    } else {
        "?mode=ro&immutable=1"
    });
    let mut sqlite = Command::new("sqlite3");
    sqlite.args([
        "-readonly",
        "-batch",
        "-init",
        "/dev/null",
        "-cmd",
        "PRAGMA temp_store=MEMORY;",
        "--",
        &uri,
        sql,
    ]);
    if active {
        // SAFETY: the child hook uses only async-signal-safe syscalls; an error
        // prevents execution rather than permitting an unguarded SQLite open.
        unsafe {
            sqlite.pre_exec(forbid_sqlite_file_creation);
        }
    }
    let result = sqlite.output().context(if active {
        "running sqlite3 with a no-create WAL guard"
    } else {
        "running sqlite3"
    })?;
    if !active && (has_wal || wal.try_exists().context("rechecking SQLite WAL")?) {
        // Immutable ignores WAL data. An incomplete or newly appearing WAL is
        // not evidence that the requested session is missing (or still exists).
        anyhow::bail!(
            "SQLite WAL exists without an established live WAL/SHM pair; session unverified"
        );
    }
    anyhow::ensure!(
        result.status.success(),
        "sqlite3 query failed ({})",
        result.status
    );
    let output = String::from_utf8_lossy(&result.stdout).trim().to_owned();
    Ok((!output.is_empty()).then_some(output))
}
pub(crate) fn resume_info(cmd: &str) -> Option<Value> {
    let (agent, id, profile) = resume_fields(cmd)?;
    let found = if agent == "hermes" {
        let base = match profile.as_deref() {
            Some(p) if p != "default" => home().join(".hermes/profiles").join(p),
            _ => env::var_os("HERMES_HOME")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home().join(".hermes")),
        };
        readonly_sqlite(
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
    #[test]
    fn only_restart_safe_programs_are_rerun_and_always_requoted() {
        let rerun = |c: &str| restart_command(c);
        for (cmd, want) in [
            ("nvim", "nvim"),
            ("/usr/bin/vim 'my file'", "/usr/bin/vim 'my file'"),
            ("htop", "htop"),
            ("man 5 systemd.unit", "man 5 systemd.unit"),
            (
                "ssh -p 2222 -o 'ProxyJump a' host",
                "ssh -p 2222 -o 'ProxyJump a' host",
            ),
            ("ssh -vp 22 host", "ssh -vp 22 host"),
            ("tmux attach -t work", "tmux attach -t work"),
            ("tmux -L sock a", "tmux -L sock a"),
            ("tmux new -A -s work", "tmux new -A -s work"),
            ("tmux new -As work", "tmux new -As work"),
            ("tmux new -s lick-web-v3", "tmux new -s lick-web-v3"),
            (
                "tmux new-session -d -s w -c /tmp",
                "tmux new-session -d -s w -c /tmp",
            ),
            (
                "tmux attach-session -dt work",
                "tmux attach-session -dt work",
            ),
            ("vim notes.md", "vim notes.md"),
            ("less /var/log/x", "less /var/log/x"),
            ("maki", "maki"),
            ("maki --resume abc", "maki --resume abc"),
            ("maki -c", "maki -c"),
            ("hermes --resume=s1", "hermes '--resume=s1'"),
            (
                "hermes --profile=sandbox --resume s1",
                "hermes '--profile=sandbox' --resume s1",
            ),
            ("agy --conversation x", "agy --conversation x"),
            ("hermes", "hermes"),
            (
                "hermes -p sandbox --resume 's 1'",
                "hermes -p sandbox --resume 's 1'",
            ),
            ("agy --resume abc", "agy --resume abc"),
            ("claude", "claude"),
            ("claude --resume abc", "claude --resume abc"),
            ("claude -c", "claude -c"),
            ("codex resume abc", "codex resume abc"),
        ] {
            assert_eq!(rerun(cmd).as_deref(), Some(want), "{cmd}");
        }
        for cmd in [
            "",
            "sudo vim /etc/fstab",
            "sudo pacman -Syu",
            "bash -c 'vim x'",
            "make flash",
            "ssh host reboot",
            "ssh -O exit host",
            "ssh -o RemoteCommand=uptime host",
            "ssh -o 'RemoteCommand uptime' host",
            "ssh -oLocalCommand=true host",
            "ssh -o PermitLocalCommand=yes host",
            "ssh -t host tmux attach",
            "tmux",
            "tmux new",
            "tmux new -A -s work 'make deploy'",
            "tmux new -s work rm -rf x",
            "tmux attach -t work ';' kill-server",
            "tmux attach \\; kill-server",
            "tmux kill-server",
            "nvim --headless +PlugInstall +qa",
            "vim -c '!rm -rf x'",
            "vim +'!reboot' f",
            "vim -S script.vim",
            "vim -es",
            "nvim -u init.lua",
            "top -b -n 1",
            "htop -d 10",
            "less +F log",
            "maki 'refactor it'",
            "maki -p hi",
            "maki session list",
            "hermes --resume s1 chat -q 'x'",
            "hermes --resume s1 --yolo",
            "hermes -p x --resume s1 -q 'deploy'",
            "hermes -p sandbox",
            "hermes --resume s1 --resume s2",
            "hermes --resume",
            "hermes --resume -q",
            "agy --resume x -p 'do it'",
            "agy --resume x extra",
            "hermes chat -q 'deploy it'",
            "claude 'refactor everything'",
            "claude -p hi",
            "claude --resume",
            "codex exec 'ship it'",
            "vim 'unterminated",
        ] {
            assert_eq!(rerun(cmd), None, "{cmd}");
        }
        // Shell syntax in a legacy space-joined capture stays inert.
        assert_eq!(rerun("vim a;reboot").as_deref(), Some("vim 'a;reboot'"));
    }
}
