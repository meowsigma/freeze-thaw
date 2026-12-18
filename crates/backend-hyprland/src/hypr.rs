use anyhow::{Context, Result, ensure};
use freeze_thaw_core::{
    backend::{Backend, Placement},
    model::{Monitor, Window, Workspace},
    planner::Direction,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    env, fs,
    io::{Read, Write},
    os::unix::fs::FileTypeExt,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

pub struct Hyprland {
    socket: PathBuf,
}

fn session_environment() -> String {
    ["XDG_CURRENT_DESKTOP", "WAYLAND_DISPLAY", "DISPLAY"]
        .into_iter()
        .map(|name| {
            let value = env::var(name)
                .ok()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "<unset>".into());
            format!("{name}={value}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[derive(Deserialize)]
struct Client {
    address: String,
    mapped: bool,
    class: String,
    title: String,
    floating: bool,
    at: [i32; 2],
    size: [i32; 2],
    pid: i64,
    workspace: Workspace,
    #[serde(default)]
    monitor: Option<i32>,
}
impl Hyprland {
    #[cfg(test)]
    pub(crate) fn from_socket(socket: PathBuf) -> Self {
        Self { socket }
    }
    pub fn connect() -> Result<Self> {
        let session = session_environment();
        let runtime = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                fs::read_to_string("/proc/self/status")
                    .ok()?
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("Uid:")?
                            .split_whitespace()
                            .next()
                            .map(|id| PathBuf::from(format!("/run/user/{id}")))
                    })
            })
            .with_context(|| {
                format!(
                    "cannot locate XDG runtime directory ({session}); only Hyprland is supported on Linux"
                )
            })?
            .join("hypr");
        let socket = if let Some(sig) =
            env::var_os("HYPRLAND_INSTANCE_SIGNATURE").filter(|s| !s.is_empty())
        {
            runtime.join(sig).join(".socket.sock")
        } else {
            fs::read_dir(&runtime)
                .with_context(|| {
                    format!(
                        "looking for Hyprland IPC sockets in {} ({session}); only Hyprland is supported on Linux",
                        runtime.display()
                    )
                })?
                .filter_map(Result::ok)
                .map(|e| e.path().join(".socket.sock"))
                .filter_map(|p| Some((fs::metadata(&p).ok()?.modified().ok()?, p)))
                .max()
                .with_context(|| {
                    format!(
                        "no Hyprland IPC sockets in {} ({session}); only Hyprland is supported on Linux",
                        runtime.display()
                    )
                })?
                .1
        };
        ensure!(
            fs::metadata(&socket).is_ok_and(|metadata| metadata.file_type().is_socket()),
            "no Hyprland IPC socket at {} ({session}); only Hyprland is supported on Linux",
            socket.display()
        );
        let connection = Self { socket };
        // A leftover AF_UNIX inode survives a compositor crash. Connect and
        // exchange a bounded version query before callers initialize state.
        let reply = connection
            .ipc_timeout("j/version", Duration::from_secs(1))
            .context("preflighting Hyprland IPC reachability")?;
        serde_json::from_str::<Value>(&reply).context("decoding Hyprland version preflight")?;
        Ok(connection)
    }
    pub fn instance_signature(&self) -> &str {
        // Use the actual selected socket, including when no signature was exported.
        self.socket
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .unwrap_or_default()
    }
    fn ipc(&self, request: &str) -> Result<String> {
        self.ipc_timeout(request, Duration::from_secs(3))
    }
    fn ipc_timeout(&self, request: &str, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        let remaining = || -> Result<Option<Duration>> {
            let left = deadline.saturating_duration_since(Instant::now());
            ensure!(!left.is_zero(), "Hyprland IPC {request} deadline exceeded");
            Ok(Some(left.max(Duration::from_micros(1))))
        };
        let mut s = UnixStream::connect(&self.socket)
            .with_context(|| format!("connecting to {}", self.socket.display()))?;
        let mut pending = request.as_bytes();
        while !pending.is_empty() {
            s.set_write_timeout(remaining()?)?;
            let n = s
                .write(pending)
                .with_context(|| format!("writing Hyprland IPC {request}"))?;
            ensure!(n > 0, "Hyprland IPC closed while writing {request}");
            pending = &pending[n..];
        }
        let mut reply = vec![];
        let mut buf = [0; 8192];
        loop {
            s.set_read_timeout(remaining()?)?;
            let n = s
                .read(&mut buf)
                .with_context(|| format!("reading Hyprland IPC {request}"))?;
            if n == 0 {
                break;
            }
            ensure!(
                reply.len() + n <= 32 * 1024 * 1024,
                "oversize Hyprland IPC reply for {request}"
            );
            reply.extend_from_slice(&buf[..n]);
        }
        String::from_utf8(reply).context("Hyprland IPC returned invalid UTF-8")
    }
    pub(crate) fn query<T: DeserializeOwned>(&self, cmd: &str) -> Result<T> {
        serde_json::from_str(&self.ipc(&format!("j/{cmd}"))?)
            .with_context(|| format!("decoding Hyprland {cmd}"))
    }
    fn control(&self, kind: &str, lua: &str) -> Result<()> {
        let r = self.ipc(&format!("/{kind} {lua}"))?;
        ensure!(r.trim() == "ok", "Hyprland {kind} {lua}: {}", r.trim());
        Ok(())
    }
    pub(crate) fn lua(&self, lua: &str) -> Result<()> {
        self.control("dispatch", lua)
    }
    pub(crate) fn animation(&self, on: bool) -> Result<()> {
        self.control(
            "eval",
            &format!("hl.config({{ animations = {{ enabled = {on} }} }})"),
        )
    }
    pub(crate) fn scope(&self, ws: i32, monitor: Option<&str>, move_workspace: bool) -> Result<()> {
        if let Some(m) = monitor {
            let m = quote(m);
            if move_workspace
                && self
                    .workspaces()?
                    .iter()
                    .any(|w| w.id == ws && Some(w.monitor.as_str()) != monitor)
            {
                ensure!(
                    !self.windows()?.iter().any(|w| w.workspace == ws)
                        && !self
                            .workspaces()?
                            .iter()
                            .any(|w| w.id == ws && w.windows > 0),
                    "refusing to relocate occupied workspace {ws}"
                );
                self.lua(&format!(
                    r#"hl.dsp.workspace.move({{ workspace = "{ws}", monitor = {m} }})"#
                ))?;
            }
            self.lua(&format!("hl.dsp.focus({{ monitor = {m} }})"))?;
        }
        self.lua(&format!(r#"hl.dsp.focus({{ workspace = "{ws}" }})"#))
    }
    pub(crate) fn focus(&self, address: &str) -> Result<()> {
        self.lua(&format!("hl.dsp.focus({{ {} }})", selector(address)?))
    }
    pub(crate) fn settle(&self, ws: i32) -> Result<Vec<Window>> {
        let start = Instant::now();
        let mut previous = vec![];
        let mut stable = 0;
        loop {
            let windows = self.windows()?;
            let mut stamp: Vec<_> = windows
                .iter()
                .filter(|w| w.workspace == ws)
                .map(|w| {
                    (
                        w.address.clone(),
                        w.at,
                        w.size,
                        w.floating,
                        w.monitor,
                        w.pid,
                    )
                })
                .collect();
            stamp.sort_unstable();
            stable = if previous == stamp { stable + 1 } else { 0 };
            if stable >= 2 {
                return Ok(windows);
            }
            ensure!(
                start.elapsed() < Duration::from_millis(900),
                "workspace {ws} geometry did not settle"
            );
            previous = stamp;
            thread::sleep(Duration::from_millis(60));
        }
    }
    pub fn monitors_with_timeout(&self, timeout: Duration) -> Result<Vec<Monitor>> {
        Ok(serde_json::from_str(
            &self.ipc_timeout("j/monitors", timeout)?,
        )?)
    }
    pub fn status_inputs(
        &self,
        snapshot: Option<&mut freeze_thaw_core::model::Snapshot>,
    ) -> Result<(Vec<Window>, Vec<Monitor>)> {
        let mut live: Vec<_> = self
            .windows()?
            .into_iter()
            .filter(freeze_thaw_core::model::tracked)
            .collect();
        if let Some(snap) = snapshot {
            crate::browsers::matching_inputs(
                &mut snap.windows,
                &mut live,
                &snap.saved,
                snap.extra.get("hyprland_instance"),
                self.instance_signature(),
            );
        }
        Ok((live, self.monitors()?))
    }
    pub(crate) fn shortcut(&self, addr: &str, key: &str) -> Result<()> {
        self.lua(&format!(
            "hl.dsp.send_shortcut({{ mods = \"CTRL\", key = {}, {} }})",
            quote(key),
            selector(addr)?
        ))
    }
    pub(crate) fn focus_before(&self) -> Result<Option<String>> {
        Ok(self.query::<Value>("activewindow")?["address"]
            .as_str()
            .map(str::to_owned)
            .filter(|s| s != "0x0"))
    }
    pub(crate) fn scan(&self) -> Result<Vec<Window>> {
        Ok(self
            .query::<Vec<Client>>("clients")?
            .into_iter()
            .filter(|c| c.mapped)
            .map(|c| Window {
                class: c.class,
                title: c.title,
                address: c.address,
                floating: c.floating,
                at: c.at,
                size: c.size,
                pid: u32::try_from(c.pid).unwrap_or(0),
                workspace: c.workspace.id,
                monitor: c.monitor.unwrap_or(-1),
                ..Default::default()
            })
            .collect())
    }
}
pub(crate) fn quote(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '\\' | '"' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_ascii_control() => {
                out.push('\\');
                out.push_str(&format!("{:03}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
fn selector(addr: &str) -> Result<String> {
    ensure!(
        addr.strip_prefix("0x")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())),
        "invalid Hyprland address"
    );
    Ok(format!(r#"window="address:{addr}""#))
}
impl Backend for Hyprland {
    fn windows(&self) -> Result<Vec<Window>> {
        self.scan()
    }
    fn monitors(&self) -> Result<Vec<Monitor>> {
        self.query("monitors")
    }
    fn workspaces(&self) -> Result<Vec<Workspace>> {
        self.query("workspaces")
    }
    fn capture(&self, state: &Path, scope: &[i32]) -> Result<Vec<Window>> {
        super::apps::capture(self, state, scope)
    }
    fn launch(&self, w: &Window) -> Result<Option<Window>> {
        let mut launches = crate::browsers::Launches::new(&self.windows()?);
        super::apps::launch(self, w, &mut launches)
    }
    fn place(&self, address: &str, placement: Placement<'_>) -> Result<()> {
        let sel = selector(address)?;
        match placement {
            Placement::Float(on) => self.lua(&format!(
                r#"hl.dsp.window.float({{ action = "{}", {sel} }})"#,
                if on { "enable" } else { "disable" }
            )),
            Placement::Workspace(ws) => self.lua(&format!(
                r#"hl.dsp.window.move({{ workspace = "{ws}", follow = false, {sel} }})"#
            )),
            Placement::Geometry { at: [x, y], size } => {
                self.place(address, Placement::Resize(size))?;
                self.lua(&format!(
                    "hl.dsp.window.move({{ x = {x}, y = {y}, {sel} }})"
                ))
            }
            Placement::Resize([x, y]) => self.lua(&format!(
                "hl.dsp.window.resize({{ x = {x}, y = {y}, {sel} }})"
            )),
            Placement::Dock { beside, direction } => {
                self.focus(beside)?;
                ensure!(
                    self.focus_before()?.as_deref() == Some(beside),
                    "dock anchor lost focus"
                );
                let d = match direction {
                    Direction::Right => "r",
                    Direction::Down => "d",
                    Direction::Left => "l",
                    Direction::Up => "u",
                };
                self.lua(&format!(r#"hl.dsp.layout("preselect {d}")"#))?;
                let result = self.place(address, Placement::Float(false));
                if result.is_err() {
                    self.lua(r#"hl.dsp.layout("preselect cancel")"#)?;
                }
                result
            }
        }
    }
}
