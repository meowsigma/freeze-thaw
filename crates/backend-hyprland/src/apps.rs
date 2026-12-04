use crate::{
    Hyprland,
    browsers::{self, Launches},
};
use anyhow::{Context, Result, ensure};
use freeze_thaw_core::{
    backend::Backend,
    matching::class_key,
    model::{Window, Workspace, tracked},
    store::{load, save},
};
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
fn hermes(title: &str) -> Option<String> {
    let (_, title) = title.split_once(char::is_whitespace)?;
    let (title, _) = title.split_once('·')?;
    let title = title.trim().trim_end_matches('…');
    if title.is_empty() {
        return None;
    }
    // SQL literal is quoted; instr() also prevents wildcard matching from titles.
    let title = title.replace(char::from(39), "''");
    let sql = format!(
        "SELECT id FROM (SELECT id, 0 AS priority, started_at AS stamp FROM sessions WHERE title = '{title}' UNION ALL SELECT id, 1, started_at FROM sessions WHERE instr(title, '{title}') = 1 UNION ALL SELECT session_id, 2, timestamp FROM messages WHERE role = 'user' AND instr(content, '{title}') = 1) ORDER BY priority, stamp DESC LIMIT 1;"
    );
    let db = env::var_os("HERMES_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".hermes"))
        .join("state.db");
    let result = Command::new("sqlite3")
        .args(["-readonly", "-batch", "-cmd", ".timeout 750"])
        .arg(db)
        .arg(sql)
        .output()
        .ok()?;
    let sid = String::from_utf8(result.stdout).ok()?.trim().to_owned();
    (result.status.success()
        && !sid.is_empty()
        && sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)))
    .then_some(sid)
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
            w.cmd = Some(argv(w.pid));
            continue;
        }
        let args = argv(w.pid);
        let shell = children(w.pid)
            .into_iter()
            .find(|&p| matches!(comm(p).as_str(), "bash" | "sh" | "zsh" | "fish"));
        let mut cwd = home();
        let mut agent = false;
        if let Some(pid) = shell {
            cwd = fs::read_link(proc(pid, "cwd")).unwrap_or(cwd);
            let k = proc_key(pid);
            seen.insert(k.clone());
            if let Some(child) = children(pid).first().copied() {
                let kind = comm(child);
                if matches!(kind.as_str(), "agy" | "hermes") {
                    agent = true;
                    let id = if kind == "agy" {
                        agy(child)
                    } else {
                        hermes(&w.title)
                    };
                    w.shell_cmd = Some(if let Some(id) = id {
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
                    w.shell_cmd = shlex::try_join(a.iter().map(String::as_str))
                        .ok()
                        .filter(|s| !s.is_empty());
                }
            }
        }
        w.cwd = Some(cwd.to_string_lossy().into_owned());
        // Preserve exact argv of an explicitly launched foot (including shell -c quoting).
        // Avoid copying global/server flags and prefer a resolved agent resume command.
        if !agent
            && args
                .first()
                .is_some_and(|s| Path::new(s).file_name().is_some_and(|s| s == "foot"))
            && args.len() > 1
            && !args
                .iter()
                .any(|a| a == "--server" || a == "-s" || a.starts_with("--server="))
        {
            w.cmd = Some(args);
        }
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
    let before = h.windows()?;
    let known: HashSet<_> = before.iter().map(|c| c.address.as_str()).collect();
    let foot = w.class == "foot";
    let args = normalize_argv(w.cmd.clone().unwrap_or_default());
    let command = if foot {
        let mut c = Command::new("foot");
        if !args.is_empty() {
            c.args(&args[1..]);
            if let Some(cwd) = w.cwd.as_deref().filter(|p| Path::new(p).is_dir()) {
                c.current_dir(cwd);
            }
        } else {
            c.arg(format!(
                "--working-directory={}",
                w.cwd
                    .clone()
                    .unwrap_or_else(|| home().to_string_lossy().into_owned())
            ));
            if let Some(cmd) = &w.shell_cmd {
                c.args(["bash", "-ic", &format!("{cmd}; exec bash")]);
            }
        }
        c
    } else {
        let Some(bin) = args.first() else {
            return Ok(None);
        };
        let mut c = Command::new(bin);
        c.args(&args[1..]);
        c
    };
    ensure!(
        h.query::<Workspace>("activeworkspace")?.id == w.workspace,
        "active workspace changed before launch"
    );
    let pid = spawn(command)?;
    owned.track(pid);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(8) {
        let mut matches = h.windows()?.into_iter().filter(|c| {
            c.workspace == w.workspace
                && !known.contains(c.address.as_str())
                && class_key(&c.class) == class_key(&w.class)
                && owned.owns(c)
                && c.pid == pid
        });
        if let Some(w) = matches.next()
            && matches.next().is_none()
        {
            owned.pick(&w.address);
            return Ok(Some(w));
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(None)
}
