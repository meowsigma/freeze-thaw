use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use freeze_thaw_core::{
    model::Snapshot,
    store::{Store, load},
};
use std::{env, path::PathBuf};

#[derive(Parser)]
#[command(
    version,
    about = "Save and restore desktop windows (window-layout compatible)"
)]
struct Cli {
    /// Suppress informational notifications (not the actionable login offer).
    #[arg(long, global = true)]
    quiet: bool,
    /// Override the window-layout state directory.
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Verb>,
}
#[derive(Subcommand)]
enum Verb {
    /// Save a named or unnamed freeze.
    #[command(alias = "save")]
    Freeze {
        #[arg(long)]
        name: Option<String>,
        #[arg(long,value_delimiter=',',value_parser=ws_id)]
        ws: Vec<i32>,
    },
    /// Restore the selected snapshot (or one specified explicitly).
    #[command(alias = "restore")]
    Thaw {
        #[arg(long,value_delimiter=',',value_parser=ws_id)]
        ws: Vec<i32>,
        #[arg(long, conflicts_with = "path")]
        file: Option<PathBuf>,
        path: Option<PathBuf>,
    },
    /// Pick the snapshot used for thaw (without moving anything).
    Use {
        file: PathBuf,
    },
    /// Name a snapshot; omit the name or use an empty string to clear it.
    Name {
        file: PathBuf,
        name: Vec<String>,
    },
    Undo,
    Autosave,
    Login,
    Status,
    Seen,
    Show,
}
fn ws_id(v: &str) -> std::result::Result<i32, String> {
    v.trim()
        .parse::<i32>()
        .ok()
        .filter(|&id| id > 0)
        .ok_or_else(|| format!("invalid workspace ID: {v}"))
}
fn main() -> Result<()> {
    let cli = Cli::parse();
    let root = cli
        .state_dir
        .or_else(|| env::var_os("XDG_STATE_HOME").map(|p| PathBuf::from(p).join("window-layout")))
        .or_else(|| {
            env::var_os("LOCALAPPDATA")
                .filter(|_| cfg!(windows))
                .map(|p| PathBuf::from(p).join("window-layout"))
        })
        .or_else(|| {
            env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state/window-layout"))
        })
        .context("set --state-dir or XDG_STATE_HOME")?;
    let store = Store::new(std::path::absolute(root)?);
    let verb = cli.command.unwrap_or(Verb::Show);
    if matches!(verb, Verb::Show) {
        show(&store);
        return Ok(());
    }
    let result = platform::run(verb, &store, cli.quiet);
    #[cfg(target_os = "linux")]
    if let Err(err) = &result {
        platform::log_error(&store, err);
    }
    result
}
fn show(store: &Store) {
    let Some(d) = store.source().as_deref().and_then(load::<Snapshot>) else {
        println!("nothing frozen");
        return;
    };
    println!("frozen {} {}", d.saved, d.name.unwrap_or_default());
    for e in d.windows {
        println!(
            "ws{} {:14} {} {:?} {:?} {}",
            e.workspace,
            e.class,
            if e.floating { 'F' } else { 'T' },
            e.at,
            e.size,
            e.shell_cmd.unwrap_or_default()
        );
    }
}

#[cfg(any(target_os = "macos", windows))]
#[path = "native_platform.rs"]
mod platform;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod platform {
    use super::*;
    pub fn run(_: Verb, _: &Store, _: bool) -> Result<()> {
        anyhow::bail!("desktop backend not implemented on this platform")
    }
}
#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use chrono::{DateTime, Local};
    use freeze_thaw_core::{
        backend::Backend, model::sort_windows, status::write_status, store::save,
    };
    use freeze_thaw_hyprland::Hyprland;
    use serde_json::{Value, json};
    use std::{
        fs,
        path::Path,
        process::{Command, Stdio},
        time::{SystemTime, UNIX_EPOCH},
    };
    fn boot() -> Result<String> {
        Ok(fs::read_to_string("/proc/sys/kernel/random/boot_id")?
            .trim()
            .into())
    }
    pub fn log_error(s: &Store, err: &anyhow::Error) {
        use std::io::Write;
        if let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(s.path("error.log"))
        {
            let _ = writeln!(file, "{} {err:#}", Local::now().format("%F %T"));
        }
    }
    fn epoch() -> f64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
    }
    fn status(h: &Hyprland, s: &Store) -> Result<Value> {
        let (wins, mons) = h.status_inputs()?;
        write_status(s, &wins, &mons, epoch())
    }
    fn notify(message: &str) {
        let _ = Command::new("notify-send")
            .args(["-a", "window-layout", "Window layout", message])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    fn snapshot(
        h: &Hyprland,
        s: &Store,
        name: Option<String>,
        ws: &[i32],
        now: DateTime<Local>,
    ) -> Result<Snapshot> {
        Ok(Snapshot {
            saved: now.format("%F %T").to_string(),
            name: name.filter(|n| !n.is_empty()),
            windows: h.capture(&s.root, ws)?,
            extra: Default::default(),
        })
    }
    fn thaw(h: &Hyprland, s: &Store, path: Option<&Path>, ws: &[i32]) -> Result<String> {
        let selected = s.source();
        let Some(path) = path.or(selected.as_deref()) else {
            return Ok("nothing frozen yet".into());
        };
        let mut d = load::<Snapshot>(path)
            .with_context(|| format!("invalid snapshot {}", path.display()))?;
        sort_windows(&mut d.windows);
        let out = h.restore(&d.windows, ws)?;
        s.put(
            "last-thaw.json",
            &json!({"at":epoch(),"items":out.items,"layout":out.layout}),
        )?;
        s.set("restore.log", &out.diagnostics.join("\n"))?;
        s.set("armed", &boot()?)?;
        s.set("no-autosave-until", &(epoch() + 300.0).to_string())?;
        s.clear("pending-thaw")?;
        let scope = if ws.is_empty() {
            String::new()
        } else {
            format!(
                " on workspace {}",
                ws.iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let mut message = format!(
            "🔥 thawed{scope}: reopened {}, {} were already open",
            out.reopened, out.open
        );
        if out.failed > 0 {
            message += &format!(", {} couldn't be reopened", out.failed);
        }
        if out.off > 0 {
            message += &format!(", {} geometry mismatches (see restore.log)", out.off);
        }
        Ok(message)
    }
    fn offer(h: &Hyprland, s: &Store) -> Result<String> {
        let st = status(h, s)?;
        let n = st["missing"].as_u64().unwrap_or_default();
        if n == 0 {
            return Ok("nothing missing".into());
        }
        s.set("pending-thaw", "")?;
        status(h, s)?;
        let when = st["source"]["when"]
            .as_str()
            .and_then(|s| s.get(11..16))
            .unwrap_or("saved");
        let stdout = Command::new("notify-send")
            .args([
                "-a",
                "Freeze & thaw",
                "-t",
                "60000",
                "-A",
                "default=Thaw now",
                "❄ Thaw your windows?",
                &format!("{n} window(s) from your {when} freeze aren't open. Click to thaw."),
            ])
            .output()
            .context("offering thaw via notify-send")?
            .stdout;
        if String::from_utf8_lossy(&stdout).trim() == "default" {
            thaw(h, s, None, &[])
        } else {
            Ok("offered a thaw".into())
        }
    }
    pub fn run(verb: Verb, s: &Store, quiet: bool) -> Result<()> {
        let h = Hyprland::connect()?;
        s.initialize()?;
        let now = Local::now();
        let (message, tell) = match verb {
            Verb::Freeze { name, ws } => {
                let d = snapshot(&h, s, name, &ws, now)?;
                let m = if d.windows.is_empty() {
                    "nothing to freeze (no windows)".into()
                } else {
                    s.freeze(&d, now)?;
                    s.set("armed", &boot()?)?;
                    format!("❄ froze {} windows", d.windows.len())
                };
                (m, true)
            }
            Verb::Thaw { ws, file, path } => {
                (thaw(&h, s, file.as_deref().or(path.as_deref()), &ws)?, true)
            }
            Verb::Undo => (s.undo()?, true),
            Verb::Use { file } => {
                s.select(&file)?;
                let d = load::<Snapshot>(&s.safe(&file)?).context("invalid snapshot")?;
                (
                    format!(
                        "Thaw now uses {} from {}",
                        d.name
                            .filter(|n| !n.is_empty())
                            .map(|n| format!("“{n}”"))
                            .unwrap_or_else(|| "the snapshot".into()),
                        d.saved.get(5..16).unwrap_or(&d.saved)
                    ),
                    true,
                )
            }
            Verb::Name { file, name } => {
                let file = s.safe(&file)?;
                let mut d = load::<Snapshot>(&file).context("invalid snapshot")?;
                let name: String = name
                    .join(" ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(40)
                    .collect();
                d.name = (!name.is_empty()).then_some(name.clone());
                save(&file, &d)?;
                (
                    if name.is_empty() {
                        "name removed".into()
                    } else {
                        format!("named it “{name}”")
                    },
                    true,
                )
            }
            Verb::Autosave => {
                let hold = s
                    .text("no-autosave-until")
                    .trim()
                    .parse::<f64>()
                    .unwrap_or_default();
                let uptime = fs::read_to_string("/proc/uptime")?
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or_default();
                let m = if epoch() < hold {
                    "holding autosave right after a thaw".into()
                } else if uptime < 1200.0 && s.text("armed") != boot()? {
                    "not yet: freeze/thaw first, or 20 min after boot".into()
                } else {
                    let d = snapshot(&h, s, None, &[], now)?;
                    let n = d.windows.len();
                    if n == 0 {
                        "no windows".into()
                    } else if s.autosave(d, now)? {
                        format!("autosaved {n} windows")
                    } else {
                        "skipped: lots of windows just closed (shutting down?)".into()
                    }
                };
                (m, false)
            }
            Verb::Login => (offer(&h, s)?, false),
            Verb::Seen => {
                s.clear("pending-thaw")?;
                (String::new(), false)
            }
            Verb::Status => {
                println!("{}", status(&h, s)?);
                return Ok(());
            }
            Verb::Show => unreachable!(),
        };
        status(&h, s)?;
        if !message.is_empty() {
            println!("{message}");
            if tell && !quiet {
                notify(&message);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_name_accepts_restore_alias_with_workspace_scope_and_quiet() {
        let cli = Cli::try_parse_from([
            "window-layout",
            "restore",
            "--ws",
            "2,7",
            "--file",
            "fixture.json",
            "--quiet",
        ])
        .unwrap();
        assert!(cli.quiet);
        assert!(
            matches!(cli.command,Some(Verb::Thaw{ws,file:Some(file),path:None}) if ws==[2,7]&&file==std::path::Path::new("fixture.json"))
        );
    }
    #[test]
    fn workspace_filter_never_silently_broadens_scope() {
        assert!(Cli::try_parse_from(["freeze-thaw", "thaw", "--ws", "7,nope"]).is_err());
        assert!(Cli::try_parse_from(["freeze-thaw", "thaw", "--ws=0"]).is_err());
    }
}
