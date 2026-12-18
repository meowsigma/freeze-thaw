use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
#[cfg(any(target_os = "macos", windows))]
use freeze_thaw_core::store::load;
use freeze_thaw_core::{model::Snapshot, store::Store};
#[cfg(windows)]
use freeze_thaw_windows::Windows;
use std::{env, path::PathBuf};

#[derive(Parser)]
#[command(
    version,
    about = "Save and restore desktop windows (window-layout compatible). With no subcommand, runs show."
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
    /// Persist Hyprland workspaces, e.g. scope 1,2,3 or scope all.
    #[cfg(target_os = "linux")]
    Scope { value: String },
    /// Save a named or unnamed freeze.
    #[command(alias = "save")]
    Freeze {
        /// Check foreground agent sessions without saving or moving windows.
        #[cfg(target_os = "linux")]
        #[arg(long, conflicts_with = "name")]
        check_agents: bool,
        #[arg(long)]
        name: Option<String>,
        #[arg(long,value_delimiter=',',value_parser=ws_id)]
        ws: Vec<i32>,
    },
    /// Restore the selected snapshot (or one specified explicitly).
    #[command(alias = "restore")]
    Thaw {
        /// Limit restore to comma-separated positive workspace IDs (Hyprland only).
        #[arg(long,value_delimiter=',',value_parser=ws_id)]
        ws: Vec<i32>,
        /// Read this snapshot instead of the default; cannot be combined with PATH.
        #[arg(long, conflicts_with = "path")]
        file: Option<PathBuf>,
        /// Snapshot to read, as an alternative to --file.
        path: Option<PathBuf>,
        /// Preview without changing layout, snapshots, or app state. A live SQLite WAL read may update its -shm index.
        #[arg(long)]
        dry_run: bool,
        /// Print the preview as JSON (requires --dry-run).
        #[arg(long, requires = "dry_run")]
        json: bool,
    },
    /// Pick the snapshot used for thaw (without moving anything).
    Use { file: PathBuf },
    /// Name a snapshot; omit the name or use an empty string to clear it.
    Name { file: PathBuf, name: Vec<String> },
    /// Undo the last freeze or snapshot selection.
    Undo,
    /// Save a background recovery snapshot.
    Autosave,
    /// Offer restoration if saved windows are missing.
    Login,
    /// Report the current snapshot and open/missing windows as JSON.
    Status,
    /// Dismiss the pending thaw indicator.
    Seen,
    /// Show the current snapshot without moving any windows.
    Show,
}
#[cfg(target_os = "linux")]
mod policy;
fn ws_id(v: &str) -> std::result::Result<i32, String> {
    v.trim()
        .parse::<i32>()
        .ok()
        .filter(|&id| id > 0)
        .ok_or_else(|| format!("invalid workspace ID: {v}"))
}
fn main() -> Result<()> {
    // Do this before CLI parsing or platform setup can reach a spawn. On
    // Windows, `Command` otherwise passes any inheritable parent pipe to GUI
    // children even when their configured stdin/stdout/stderr are null.
    #[cfg(windows)]
    Windows::prevent_stdio_handle_inheritance()?;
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
    #[cfg(target_os = "linux")]
    if let Verb::Scope { value } = &verb {
        return policy::configure(&store, value);
    }
    if matches!(verb, Verb::Show) {
        return show(&store);
    }
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if let Verb::Thaw {
        dry_run: true,
        json,
        ws,
        file,
        path,
    } = &verb
    {
        return platform::preview(&store, file.as_deref().or(path.as_deref()), ws, *json);
    }
    #[cfg(target_os = "linux")]
    if let Verb::Freeze {
        check_agents: true,
        ws,
        ..
    } = &verb
    {
        return platform::check_agents(&store, ws);
    }
    let result = platform::run(verb, &store, cli.quiet);
    #[cfg(target_os = "linux")]
    if store.root.is_dir()
        && let Err(err) = &result
    {
        platform::log_error(&store, err);
    }
    result
}
fn show(store: &Store) -> Result<()> {
    let mut warnings = vec![];
    let resolved = store.resolve_source(None, &mut warnings)?;
    for warning in warnings {
        eprintln!("{warning}");
    }
    let Some((_, d)) = resolved else {
        println!("nothing frozen");
        return Ok(());
    };
    println!("frozen {} {}", d.saved, d.name.unwrap_or_default());
    #[cfg(target_os = "linux")]
    let ids = policy::scope(store, &[])?;
    for e in d.windows {
        #[cfg(target_os = "linux")]
        if !ids.is_empty() && !ids.contains(&e.workspace) {
            continue;
        }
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
    Ok(())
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
        backend::Backend,
        status::write_status_for_with_warnings,
        store::{read_snapshot, save},
    };
    use freeze_thaw_hyprland::{Failed, Hyprland};
    use serde_json::{Value, json};
    use std::{
        collections::BTreeSet,
        fs,
        path::Path,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };
    fn armed() -> PathBuf {
        env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("window-layout.armed")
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
        let mut warnings = vec![];
        let mut source = s.resolve_source(None, &mut warnings)?;
        if let Some((_, ref mut snap)) = source {
            policy::prepare(s, snap, &[], h.instance_signature())?;
        }
        let (wins, mons) = h.status_inputs(source.as_mut().map(|(_, snap)| snap))?;
        write_status_for_with_warnings(
            s,
            &wins,
            &mons,
            epoch(),
            source.as_ref().map(|(p, snap)| (p.as_path(), snap)),
            &warnings,
        )
    }
    /// Explain how to get back a layout that still had missing windows.
    pub(crate) fn replaced_note(before: &Value) -> Option<String> {
        // Only after a thaw that didn't finish, not whenever windows were closed.
        if before["pending"] != true {
            return None;
        }
        let missing = before["missing"].as_u64().filter(|n| *n > 0)?;
        let when = before["source"]["when"]
            .as_str()
            .and_then(|w| w.get(11..16))
            .unwrap_or("previous");
        let what = if missing == 1 { "window" } else { "windows" };
        Some(format!(
            ". Your {when} layout ({missing} {what} not open) is still saved: run undo or pick it in the list to restore it"
        ))
    }
    #[derive(Default)]
    struct WsLabels {
        blocks: std::collections::HashMap<String, i32>,
        monitors: std::collections::HashMap<String, String>,
    }
    impl WsLabels {
        fn parse(text: &str, monitors: &[freeze_thaw_core::model::Monitor]) -> Self {
            let mut blocks = std::collections::HashMap::new();
            for line in text.lines() {
                let mut fields = line.split('\t');
                let (Some(block), Some(connector), Some(_)) =
                    (fields.next(), fields.next(), fields.next())
                else {
                    continue;
                };
                // Omarchy emits empty connectors for unplugged displays; never map them.
                if connector.is_empty() {
                    continue;
                }
                if let Ok(b) = block.parse::<i32>()
                    && b >= 0
                {
                    blocks.insert(connector.to_owned(), b);
                }
            }
            let monitors = freeze_thaw_core::status::monitor_labels(monitors)
                .into_iter()
                .map(|(m, label)| (m.name.clone(), label.to_owned()))
                .collect();
            Self { blocks, monitors }
        }
        fn load(monitors: &[freeze_thaw_core::model::Monitor]) -> Self {
            let path = env::var_os("XDG_STATE_HOME")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".local/state")))
                .map(|p| p.join("omarchy/monitors/workspaces"));
            let text = path
                .and_then(|p| fs::read_to_string(p).ok())
                .unwrap_or_default();
            Self::parse(&text, monitors)
        }
        fn format(&self, ws: i32, monitor_name: &str) -> String {
            if ws >= 1
                && !monitor_name.is_empty()
                && let Some(&block) = self.blocks.get(monitor_name)
                && let Some(label) = self.monitors.get(monitor_name)
                && (ws - 1) / 10 == block
            {
                let slot = (ws - 1) % 10 + 1;
                let slot_str = if slot == 10 {
                    "0".to_owned()
                } else {
                    slot.to_string()
                };
                return if label.is_empty() {
                    format!("ws{slot_str}")
                } else {
                    format!("{label} ws{slot_str}")
                };
            }
            format!("ws{ws}")
        }
    }
    fn agent_note(
        wins: &[freeze_thaw_core::model::Window],
        verbose: bool,
        labels: &WsLabels,
    ) -> String {
        let mut issues = Vec::new();
        let mut verified = 0;
        let mut total = 0;
        for w in wins.iter().filter(|w| w.class == "foot") {
            let ws = labels.format(w.workspace, &w.monitor_name);
            if let Some(slot) = w.extra.get("agent_slot") {
                total += 1;
                let agent = slot["agent"].as_str().unwrap_or("agent");
                if slot["confidence"] == "verified"
                    && slot["session"].is_object()
                    && w.shell_cmd
                        .as_deref()
                        .is_some_and(|c| c.starts_with("ft-session-v1:"))
                {
                    verified += 1;
                    if verbose {
                        issues.push(format!("{ws} {agent}: verified"));
                    }
                } else {
                    issues.push(format!("{ws} {agent}: directory only"));
                }
            } else if w.extra.contains_key("foreground_unknown")
                || w.extra.contains_key("agent_failed")
            {
                issues.push(format!("{ws}: terminal unverified"));
            }
        }
        if total == 0 && issues.is_empty() && !verbose {
            return String::new();
        }
        let mut text = format!("{verified}/{total} agent sessions verified");
        if !issues.is_empty() {
            text.push_str(": ");
            text.push_str(&issues.join("; "));
        }
        text
    }
    pub fn check_agents(s: &Store, ws: &[i32]) -> Result<()> {
        let h = Hyprland::connect()?;
        let monitors = h.monitors()?;
        let labels = WsLabels::load(&monitors);
        let mut wins = h.check_agents(&policy::scope(s, ws)?)?;
        policy::filter(s, h.instance_signature(), &mut wins)?;
        println!("{}", agent_note(&wins, true, &labels));
        Ok(())
    }
    fn notify(message: &str) {
        let _ = Command::new("notify-send")
            .args(["-a", "window-layout", "Window layout", message])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    fn capture_warning(wins: &[freeze_thaw_core::model::Window], labels: &WsLabels) -> String {
        let mut gaps = Vec::new();
        for w in wins {
            let ws = labels.format(w.workspace, &w.monitor_name);
            let x = &w.extra;
            if (x.contains_key("browser_root")
                || x.contains_key("tabs")
                || matches!(
                    w.class.as_str(),
                    "chromium" | "brave-origin" | "brave-browser" | "google-chrome"
                ))
                && !(x.get("tab_evidence") == Some(&json!("journal"))
                    && x.get("browser_profile").is_some_and(Value::is_string)
                    && x.get("active").and_then(Value::as_u64).is_some_and(|i| {
                        x.get("tabs")
                            .and_then(Value::as_array)
                            .is_some_and(|t| i < t.len() as u64)
                    }))
            {
                gaps.push(format!("{ws} browser tabs"));
            }
            if x.get("agent_slot").is_some_and(|a| {
                a["confidence"] != "verified"
                    || !a["session"]["id"].is_string()
                    || !w
                        .shell_cmd
                        .as_deref()
                        .is_some_and(|s| s.starts_with("ft-session-v1:"))
            }) || x.contains_key("foreground_unknown")
                || x.contains_key("agent_failed")
            {
                gaps.push(format!("{ws} terminal session"));
            }
        }
        if gaps.is_empty() {
            String::new()
        } else {
            format!("Incomplete recovery: {}", gaps.join(", "))
        }
    }
    fn snapshot(
        h: &Hyprland,
        s: &Store,
        name: Option<String>,
        ws: &[i32],
        now: DateTime<Local>,
    ) -> Result<Snapshot> {
        let ids = policy::scope(s, ws)?;
        let mut windows = h.capture(&s.root, &ids)?;
        policy::filter(s, h.instance_signature(), &mut windows)?;
        let incomplete = !capture_warning(&windows, &WsLabels::default()).is_empty();
        Ok(Snapshot {
            saved: now.format("%F %T").to_string(),
            name: name.filter(|n| !n.is_empty()),
            windows,
            extra: [
                ("hyprland_instance".into(), json!(h.instance_signature())),
                ("workspace_scope".into(), json!(ids)),
                ("recovery_incomplete".into(), json!(incomplete)),
            ]
            .into(),
        })
    }
    pub fn preview(s: &Store, path: Option<&Path>, ws: &[i32], json_out: bool) -> Result<()> {
        let mut warnings = vec![];
        let mut labels = WsLabels::default();
        let mut report = if let Some((path, mut snapshot)) =
            s.resolve_source(path, &mut warnings)?
        {
            let h = Hyprland::connect()?;
            let monitors = h.monitors()?;
            labels = WsLabels::load(&monitors);
            policy::prepare(s, &mut snapshot, ws, h.instance_signature())?;
            let gap = capture_warning(&snapshot.windows, &labels);
            if !gap.is_empty() {
                warnings.push(gap);
            }
            h.build_thaw_plan(&snapshot, ws)?.preview(&path, &snapshot)
        } else {
            json!({"source":null,"windows":[],"missing_monitors":[],"warnings":["nothing frozen yet"]})
        };
        report["warnings"]
            .as_array_mut()
            .unwrap()
            .extend(warnings.into_iter().map(Value::String));
        if json_out {
            println!("{report}");
            return Ok(());
        }
        let source = &report["source"];
        if source.is_null() {
            println!("THAW PLAN: no snapshot");
        } else {
            println!(
                "THAW PLAN: {} (saved {}, age {}s)",
                source["file"].as_str().unwrap_or("?"),
                source["saved"].as_str().unwrap_or("?"),
                source["age_seconds"]
            );
        }
        let argv = |v: &Value| {
            shlex::try_join(v.as_array().into_iter().flatten().filter_map(Value::as_str))
                .unwrap_or_default()
        };
        for row in report["windows"].as_array().into_iter().flatten() {
            let ws_label = row["workspace"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .map(|ws| labels.format(ws, row["monitor"].as_str().unwrap_or("")))
                .unwrap_or_else(|| format!("ws{}", row["workspace"]));
            print!(
                "{} {} {} {} at {} size {}: ",
                ws_label,
                row["monitor"].as_str().unwrap_or("?"),
                row["class"].as_str().unwrap_or(""),
                row["title"],
                row["at"],
                row["size"]
            );
            match row["action"].as_str() {
                Some("already_open") => {
                    let c = &row["current"];
                    let cur_ws = c["workspace"]
                        .as_i64()
                        .and_then(|n| i32::try_from(n).ok())
                        .map(|ws| labels.format(ws, c["monitor"].as_str().unwrap_or("")))
                        .unwrap_or_else(|| format!("ws{}", c["workspace"]));
                    println!(
                        "already open on {} {} at {} size {}",
                        cur_ws,
                        c["monitor"].as_str().unwrap_or("?"),
                        c["at"],
                        c["size"]
                    );
                }
                Some("cannot_relaunch") => {
                    println!("cannot relaunch: {}", row["reason"].as_str().unwrap_or(""))
                }
                _ => {
                    let l = &row["launch"];
                    if !l["startup_argv"].is_null() {
                        println!(
                            "will relaunch (shared {} startup): {}",
                            l["startup_mode"].as_str().unwrap_or(""),
                            argv(&l["startup_argv"])
                        );
                        println!(
                            "  {}: {}",
                            if l["fallback_if_no_match"] == true {
                                "if not restored"
                            } else {
                                "then open window"
                            },
                            argv(&l["argv"])
                        );
                    } else {
                        println!(
                            "will relaunch{}: {}",
                            if l["fallback_if_no_match"] == true {
                                " if not opened by running app"
                            } else {
                                ""
                            },
                            argv(&l["argv"])
                        );
                    }
                    if let Some(cmd) = l["command_not_rerun"].as_str() {
                        println!(
                            "  saved command not re-run (not on the restart-safe list): {cmd}"
                        );
                    }
                }
            }
            if let Some(browser) = row.get("browser") {
                println!(
                    "  browser profile {}, user-data-dir {}: {}",
                    browser["profile"],
                    browser["user_data_dir"],
                    browser["warning"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!(
                            "{} tabs, active index {} (zero-based): {}",
                            browser["tab_count"],
                            browser["active_index"],
                            browser["tabs"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("; ")
                        ))
                );
            }
            if let Some(agent) = row.get("session") {
                println!(
                    "  {} session {}: {}",
                    agent["agent"].as_str().unwrap_or(""),
                    agent["id"].as_str().unwrap_or(""),
                    match agent["found"].as_bool() {
                        Some(true) => "found",
                        Some(false) => "not found",
                        None => "unverified",
                    }
                );
            }
        }
        println!("WARNINGS");
        let warnings = report["warnings"].as_array().unwrap();
        if warnings.is_empty() {
            println!("  none");
        }
        for w in warnings {
            println!("  {}", w.as_str().unwrap_or(""));
        }
        Ok(())
    }
    /// Content of `pending-thaw` after a thaw that left windows missing. The
    /// reminder stays, but the offer was taken, so autosave may run again.
    const PENDING_PARTIAL: &str = "partial";
    /// How long an untaken login offer holds autosave back.
    const OFFER_HOLD_SECS: f64 = 30.0 * 60.0;
    fn offered_marker(now: f64) -> String {
        format!("offered {now:.0}")
    }
    /// Whether a `pending-thaw` marker holds autosave back at `now`: only an
    /// `offered <epoch>` marker, and only for 30 minutes after the offer. The
    /// reminder itself (`partial`, or an empty marker from 0.1.5) never does,
    /// so an ignored or failed offer can't stop autosave for good.
    pub(crate) fn offer_holds_autosave(marker: &str, now: f64) -> bool {
        marker
            .trim()
            .strip_prefix("offered ")
            .and_then(|t| t.trim().parse::<f64>().ok())
            .is_some_and(|at| now >= at - 60.0 && now - at < OFFER_HOLD_SECS)
    }
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(crate) enum Recovery {
        Complete,
        Partial,
        Nothing,
    }
    /// `Nothing` only when no saved window ended up present at all.
    pub(crate) fn recovery(reopened: usize, open: usize, failed: usize) -> Recovery {
        if failed == 0 {
            Recovery::Complete
        } else if reopened + open == 0 {
            Recovery::Nothing
        } else {
            Recovery::Partial
        }
    }
    /// The thaw summary headline; never says "thawed" when windows are missing.
    pub(crate) fn thaw_headline(
        kind: Recovery,
        scope: &str,
        reopened: usize,
        open: usize,
        failed: usize,
        log: &Path,
    ) -> String {
        let windows = |n: usize| if n == 1 { "window" } else { "windows" };
        let details = format!("Details are in {}", log.display());
        match kind {
            Recovery::Complete => {
                format!("🔥 thawed{scope}: reopened {reopened}, {open} were already open")
            }
            Recovery::Partial => format!(
                "⚠ partly thawed{scope}: reopened {reopened}, {open} were already open, {failed} {} couldn't be reopened. {details}",
                windows(failed)
            ),
            Recovery::Nothing => format!(
                "⚠ nothing thawed{scope}: {failed} {} couldn't be reopened. {details}",
                windows(failed)
            ),
        }
    }
    /// Set once thaw() has told the user that it stopped.
    static THAW_NOTIFIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    fn thaw(
        h: &Hyprland,
        s: &Store,
        path: Option<&Path>,
        ws: &[i32],
        pinned: Option<&Snapshot>,
    ) -> Result<(String, Recovery)> {
        s.initialize()?;
        let _guard = policy::lock(s)?;
        let mut warnings = vec![];
        let file = if pinned.is_none() {
            s.resolve_source(path, &mut warnings)?
        } else {
            None
        };
        for warning in warnings {
            eprintln!("{warning}");
        }
        let Some(d) = pinned.or(file.as_ref().map(|(_, snap)| snap)) else {
            s.initialize()?;
            return Ok(("nothing frozen yet".into(), Recovery::Complete));
        };
        let mut selected = Snapshot {
            saved: d.saved.clone(),
            name: d.name.clone(),
            extra: d.extra.clone(),
            windows: d.windows.clone(),
        };
        policy::prepare(s, &mut selected, ws, h.instance_signature())?;
        anyhow::ensure!(
            !selected.windows.is_empty(),
            "No saved windows in the selected workspaces"
        );
        let plan = h.build_thaw_plan(&selected, ws)?;
        // Never rotate the original recovery point out of reach during a partial recovery.
        let recovery_path = policy::protect(s, d)?;
        let mut ledger = policy::begin(s, h.instance_signature(), &selected, std::iter::empty())?;
        let out = match h.execute_recorded(plan, &mut |slots| {
            ledger = policy::begin(s, h.instance_signature(), &selected, slots.iter().copied())?;
            Ok(())
        }) {
            Ok(out) => out,
            Err(err) => {
                // Record failed attempts too, so they can be diagnosed later.
                // pending-thaw stays set: the windows are still missing.
                let interrupted = err.downcast_ref::<Failed>();
                if let Some(f) = interrupted {
                    policy::finish(s, ledger, &selected, &f.items, &f.quarantine)?;
                }
                let log = match interrupted {
                    Some(f) => f.diagnostics.clone(),
                    None => vec![format!("thaw failed: {err:#}")],
                };
                let _ = policy::receipt(
                    s,
                    &json!({"at":epoch(),"failed":true,"error":format!("{err:#}"),"items":interrupted.map(|f|&f.items),"layout":{},"strays":interrupted.map(|f|f.quarantine.len()),"recovery":recovery_path.file_name()}),
                );
                let _ = s.set("restore.log", &log.join("\n"));
                let _ = status(h, s);
                notify(&format!(
                    "Thaw stopped: {err:#}. Details are in restore.log"
                ));
                THAW_NOTIFIED.store(true, std::sync::atomic::Ordering::Relaxed);
                return Err(err);
            }
        };
        policy::finish(s, ledger, &selected, &out.items, &out.quarantine)?;
        policy::receipt(
            s,
            &json!({"at":epoch(),"recovery":recovery_path.file_name(),"items":out.items,"layout":out.layout,"strays":out.strays}),
        )?;
        s.set("restore.log", &out.diagnostics.join("\n"))?;
        fs::File::create(armed())?;
        s.set("no-autosave-until", &(epoch() + 300.0).to_string())?;
        let degraded = out
            .items
            .iter()
            .filter(|v| {
                v["state"] == "elsewhere"
                    || v["verification"].as_str().is_some_and(|s| s != "verified")
            })
            .count();
        let kind = if out.failed == 0
            && (degraded > 0
                || !out.strays.is_empty()
                || out.layout.values().any(|v| v["state"] != "exact"))
        {
            Recovery::Partial
        } else {
            recovery(out.reopened, out.open, out.failed)
        };
        if kind == Recovery::Complete {
            s.clear("pending-thaw")?;
        } else if s.path("pending-thaw").exists() {
            // Windows are still missing: keep the reminder.
            s.set("pending-thaw", PENDING_PARTIAL)?;
        }
        let scope = if ws.is_empty() {
            String::new()
        } else {
            format!(
                " on workspace {}",
                ws.iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let mut message = thaw_headline(
            kind,
            &scope,
            out.reopened,
            out.open,
            out.failed,
            &s.path("restore.log"),
        );
        if kind == Recovery::Partial && out.failed == 0 {
            message = format!(
                "⚠ Partial restore{scope}: {} reopened, {} already present; {degraded} unverified or elsewhere",
                out.reopened, out.open
            );
        }
        if kind != Recovery::Complete {
            message.push_str(&format!(
                ". Original recovery point: {}",
                recovery_path.display()
            ));
        }
        for stray in out.strays {
            let count = stray["count"].as_u64().unwrap_or(0);
            message += &format!(
                ", moved {count} extra window{} to workspace {}",
                if count == 1 { "" } else { "s" },
                stray["workspace"]
            );
        }
        let off: Vec<_> = out
            .layout
            .iter()
            .filter(|(_, v)| v["state"] == "off")
            .map(|(ws, _)| ws.to_string())
            .collect();
        if !off.is_empty() {
            message += &format!(", layout off on workspace {}", off.join(", "));
        }
        Ok((message, kind))
    }
    const MONITOR_CAP: Duration = Duration::from_secs(90);
    const CONNECT_POLL: Duration = Duration::from_secs(1);
    const MONITOR_MIN: Duration = Duration::from_secs(30);
    /// Retry `attempt` until it succeeds or `cap` runs out. At login the
    /// service can start before Hyprland has created its IPC socket.
    fn wait_for<T>(
        cap: Duration,
        poll: Duration,
        mut attempt: impl FnMut() -> Result<T>,
    ) -> Result<T> {
        let deadline = Instant::now() + cap;
        let mut logged = false;
        loop {
            match attempt() {
                Ok(v) => return Ok(v),
                Err(e) if Instant::now() + poll >= deadline => {
                    return Err(e.context(format!(
                        "Hyprland was not reachable within {}s",
                        cap.as_secs()
                    )));
                }
                Err(e) => {
                    if !std::mem::replace(&mut logged, true) {
                        eprintln!("waiting for Hyprland: {e:#}");
                    }
                    thread::sleep(poll);
                }
            }
        }
    }
    #[derive(Debug, PartialEq)]
    pub(crate) enum Prompt {
        Accepted,
        /// Shown, then dismissed or expired.
        Shown,
        /// Never shown; carries the reason.
        Failed(String),
    }
    pub(crate) fn prompt_result(result: std::io::Result<std::process::Output>) -> Prompt {
        match result {
            Err(e) => Prompt::Failed(format!("notify-send: {e}")),
            Ok(o) if !o.status.success() => {
                let err = String::from_utf8_lossy(&o.stderr);
                let err = err.trim();
                Prompt::Failed(if err.is_empty() {
                    format!("notify-send {}", o.status)
                } else {
                    format!("notify-send {}: {err}", o.status)
                })
            }
            Ok(o) if String::from_utf8_lossy(&o.stdout).trim() == "default" => Prompt::Accepted,
            Ok(_) => Prompt::Shown,
        }
    }
    const MONITOR_STABLE: Duration = Duration::from_secs(2);
    const MONITOR_POLL: Duration = Duration::from_millis(500);
    struct MonitorWait {
        missing: Vec<String>,
        timed_out: bool,
    }
    fn wait_for_monitors(
        required: &BTreeSet<String>,
        cap: Duration,
        stable: Duration,
        poll: Duration,
        mut query: impl FnMut(Duration) -> Option<BTreeSet<String>>,
    ) -> MonitorWait {
        let start = Instant::now();
        let deadline = start + cap;
        let mut last = None;
        let mut changed = start;
        let mut observed = BTreeSet::new();
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            let current = query(poll.min(remaining));
            let now = Instant::now();
            if current != last {
                changed = now;
                last = current.clone();
            }
            if let Some(names) = current {
                observed = names;
                if !observed.is_empty()
                    && required.is_subset(&observed)
                    && now.duration_since(changed) >= stable
                    && now <= deadline
                {
                    return MonitorWait {
                        missing: vec![],
                        timed_out: false,
                    };
                }
            }
            thread::sleep(poll.min(deadline.saturating_duration_since(now)));
        }
        MonitorWait {
            missing: required.difference(&observed).cloned().collect(),
            timed_out: true,
        }
    }
    fn offer(s: &Store, h: &Hyprland, budget: Duration) -> Result<String> {
        let mut warnings = vec![];
        let Some((src, original)) = s.resolve_source(None, &mut warnings)? else {
            status(h, s)?;
            return Ok("nothing missing".into());
        };
        let mut snap = Snapshot {
            windows: original.windows.clone(),
            saved: original.saved.clone(),
            name: original.name.clone(),
            extra: original.extra.clone(),
        };
        policy::prepare(s, &mut snap, &[], h.instance_signature())?;
        let required = snap
            .windows
            .iter()
            .filter(|w| !w.monitor_name.is_empty())
            .map(|w| w.monitor_name.clone())
            .collect();
        let wait = wait_for_monitors(&required, budget, MONITOR_STABLE, MONITOR_POLL, |timeout| {
            Some(
                Hyprland::connect()
                    .ok()?
                    .monitors_with_timeout(timeout)
                    .ok()?
                    .into_iter()
                    .map(|m| m.name)
                    .collect(),
            )
        });
        if wait.timed_out {
            eprintln!(
                "monitor wait timed out after {}s; missing monitors: {}",
                MONITOR_CAP.as_secs(),
                if wait.missing.is_empty() {
                    "none (monitor set did not stabilize)".into()
                } else {
                    wait.missing.join(", ")
                }
            );
        }
        let h = Hyprland::connect()?;
        let (wins, mons) = h.status_inputs(Some(&mut snap))?;
        let st = write_status_for_with_warnings(
            s,
            &wins,
            &mons,
            epoch(),
            Some((&src, &snap)),
            &warnings,
        )?;
        let n = st["missing"].as_u64().unwrap_or_default();
        if n == 0 {
            return Ok("nothing missing".into());
        }
        s.set("pending-thaw", &offered_marker(epoch()))?;
        write_status_for_with_warnings(s, &wins, &mons, epoch(), Some((&src, &snap)), &warnings)?;
        let when = snap.saved.get(11..16).unwrap_or("");
        let note = if wait.missing.is_empty() {
            String::new()
        } else {
            format!("\nMissing monitors: {}.", wait.missing.join(", "))
        };
        let message = if n == 1 {
            format!("1 window from your {when} freeze isn't open. Click to thaw.{note}")
        } else {
            format!("{n} windows from your {when} freeze aren't open. Click to thaw.{note}")
        };
        let result = Command::new("notify-send")
            .args([
                "-a",
                "Freeze & thaw",
                "-t",
                "60000",
                "-A",
                "default=Thaw now",
                "❄ Thaw your windows?",
                &message,
            ])
            .output();
        match prompt_result(result) {
            // The user asked for it, so report a failed restore but don't fail
            // the service: a restart would offer the same thaw again.
            Prompt::Accepted => Ok(match thaw(&h, s, Some(&src), &[], Some(&original)) {
                Ok((message, kind)) => {
                    if kind != Recovery::Complete {
                        notify(&message);
                    }
                    message
                }
                // Apps may already be starting: a service restart would
                // re-prompt and could launch duplicates, so report and succeed.
                Err(err) => {
                    log_error(s, &err);
                    let message = format!("thaw failed: {err:#}");
                    if !THAW_NOTIFIED.load(std::sync::atomic::Ordering::Relaxed) {
                        notify(&format!("{message}. Details are in restore.log"));
                    }
                    message
                }
            }),
            Prompt::Shown => Ok("offered a thaw".into()),
            // pending-thaw stays set, so the layout is still the thaw source.
            Prompt::Failed(why) => Err(anyhow::anyhow!(
                "could not show the login thaw prompt ({why}). {n} saved {} not open; preview with `freeze-thaw thaw --dry-run`, then run `freeze-thaw thaw`",
                if n == 1 { "window is" } else { "windows are" }
            )),
        }
    }
    pub fn run(verb: Verb, s: &Store, quiet: bool) -> Result<()> {
        if matches!(verb, Verb::Login) {
            // The compositor wait and the monitor wait share one budget.
            let start = Instant::now();
            let h = wait_for(MONITOR_CAP, CONNECT_POLL, Hyprland::connect)?;
            s.initialize()?;
            // Monitors still get a fair wait after a late compositor start.
            let budget = MONITOR_CAP.saturating_sub(start.elapsed()).max(MONITOR_MIN);
            println!("{}", offer(s, &h, budget)?);
            status(&h, s)?;
            return Ok(());
        }
        let h = Hyprland::connect()?;
        if !matches!(verb, Verb::Thaw { .. }) {
            s.initialize()?;
        }
        let _guard = if matches!(verb, Verb::Thaw { .. } | Verb::Status) {
            None
        } else {
            Some(policy::lock(s)?)
        };
        let now = Local::now();
        let mut failed_thaw = None;
        let (message, tell) = match verb {
            Verb::Freeze { name, ws, .. } => {
                // Note what the current layout is still missing before replacing it,
                // e.g. a freeze made right after a failed or partial thaw at login.
                let before = status(&h, s).ok();
                let d = snapshot(&h, s, name, &ws, now)?;
                let m = if d.windows.is_empty() {
                    "nothing to freeze (no windows)".into()
                } else {
                    s.freeze(&d, now)?;
                    fs::File::create(armed())?;
                    let labels = WsLabels::load(&h.monitors().unwrap_or_default());
                    let warning = capture_warning(&d.windows, &labels);
                    let mut m = if warning.is_empty() {
                        format!("❄ froze {} windows", d.windows.len())
                    } else {
                        format!("⚠ {warning} · saved {} windows", d.windows.len())
                    };
                    let note = agent_note(&d.windows, false, &labels);
                    if !note.is_empty() {
                        m.push_str(" · ");
                        m.push_str(&note);
                    }
                    if let Some(note) = before.as_ref().and_then(replaced_note) {
                        m.push_str(&note);
                    }
                    m
                };
                (m, true)
            }
            Verb::Thaw { ws, file, path, .. } => {
                let (m, kind) = thaw(&h, s, file.as_deref().or(path.as_deref()), &ws, None)?;
                if kind != Recovery::Complete {
                    failed_thaw = Some(kind);
                }
                (m, true)
            }
            Verb::Undo => (s.undo()?, true),
            Verb::Use { file } => {
                s.select(&file)?;
                let d = read_snapshot(&s.safe(&file)?)?;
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
                let mut d = read_snapshot(&file)?;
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
                let m = if offer_holds_autosave(&s.text("pending-thaw"), epoch())
                    && status(&h, s)?["missing"].as_u64().unwrap_or_default() > 0
                {
                    // Don't let a partial desktop right after boot become the
                    // newest snapshot while the restore offer is outstanding.
                    "skipped: a login thaw offer from the last 30 min is still pending (run thaw, or seen to dismiss it)"
                        .into()
                } else if epoch() < hold {
                    "holding autosave right after a thaw".into()
                } else if uptime < 1200.0 && !armed().is_file() {
                    "not yet: freeze/thaw first, or 20 min after boot".into()
                } else {
                    let d = snapshot(&h, s, None, &[], now)?;
                    let n = d.windows.len();
                    let labels = WsLabels::load(&h.monitors().unwrap_or_default());
                    let warning = capture_warning(&d.windows, &labels);
                    if n == 0 {
                        "no windows".into()
                    } else if s.autosave(d, now)? {
                        let prior = s.text("capture-warning");
                        if serde_json::from_str::<String>(prior.trim()).ok().as_deref()
                            != Some(warning.as_str())
                        {
                            s.put("capture-warning", &warning)?;
                            if !warning.is_empty() && prior.trim_matches(['"', '\n']).is_empty() {
                                notify(&warning);
                            }
                        }
                        if warning.is_empty() {
                            format!("autosaved {n} windows")
                        } else {
                            format!("autosaved {n} windows · {warning}")
                        }
                    } else {
                        "skipped: lots of windows just closed (shutting down?)".into()
                    }
                };
                (m, false)
            }
            Verb::Login | Verb::Scope { .. } => unreachable!(),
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
            // A thaw that left windows missing is not an informational notice.
            if tell
                && (!quiet || failed_thaw.is_some() || message.starts_with("⚠ Incomplete recovery"))
            {
                notify(&message);
            }
        }
        if failed_thaw == Some(Recovery::Nothing) {
            anyhow::bail!(
                "thaw restored nothing; see {}",
                s.path("restore.log").display()
            );
        }
        Ok(())
    }
    #[cfg(test)]
    mod monitor_tests {
        use super::*;
        #[test]
        fn capture_health_checks_selected_tab_and_agent() {
            let labels = WsLabels::default();
            let mut w = freeze_thaw_core::model::Window {
                class: "chromium".into(),
                workspace: 3,
                ..Default::default()
            };
            assert!(capture_warning(&[w.clone()], &labels).contains("ws3 browser"));
            w.extra
                .insert("tabs".into(), json!(["https://example.test/"]));
            w.extra.insert("active".into(), json!(0));
            w.extra.insert("browser_root".into(), json!("/profile"));
            w.extra.insert("browser_profile".into(), json!("Default"));
            w.extra.insert("tab_evidence".into(), json!("journal"));
            assert!(capture_warning(&[w.clone()], &labels).is_empty());
            w.extra.insert("active".into(), json!(1));
            assert!(!capture_warning(&[w], &labels).is_empty());
            let mut a = freeze_thaw_core::model::Window {
                class: "foot".into(),
                ..Default::default()
            };
            a.extra
                .insert("agent_slot".into(), json!({"confidence":"directory_only"}));
            assert!(capture_warning(&[a], &labels).contains("terminal session"));
        }
        fn set(items: &[&str]) -> BTreeSet<String> {
            items.iter().map(|s| s.to_string()).collect()
        }
        #[test]
        fn incomplete_capture_reports_workspace_without_private_data() {
            let mut w = freeze_thaw_core::model::Window {
                class: "foot".into(),
                workspace: 3,
                ..Default::default()
            };
            w.extra.insert(
                "agent_slot".into(),
                json!({"agent":"hermes","confidence":"directory_only"}),
            );
            let text = agent_note(&[w], false, &WsLabels::default());
            assert!(text.contains("0/1") && text.contains("ws3 hermes: directory only"));
        }
        #[test]
        fn omarchy_workspace_labels_translate_blocks_and_fall_back_safely() {
            let mon = |id, name: &str, x| freeze_thaw_core::model::Monitor {
                id,
                name: name.into(),
                x,
                y: 0,
                focused: id == 0,
                active: freeze_thaw_core::model::Workspace {
                    id: 1,
                    monitor: name.into(),
                    windows: 0,
                },
            };
            let monitors = [
                mon(0, "HDMI-A-1", 0),
                mon(1, "DP-2", 1920),
                mon(2, "DP-3", 3840),
            ];
            // Includes an unplugged row with an empty connector and a stale disconnected connector.
            let map = "0\tHDMI-A-1\tM0\n1\tDP-2\tM1\n2\tDP-3\tM2\n3\t\tUNPLUGGED\n4\tDP-9\tSTALE\n";
            let labels = WsLabels::parse(map, &monitors);

            assert_eq!(labels.format(1, "HDMI-A-1"), "left ws1");
            assert_eq!(labels.format(12, "DP-2"), "middle ws2");
            assert_eq!(labels.format(23, "DP-3"), "right ws3");
            // Slot 10 displays as 0 (matching Omarchy Workspaces.qml).
            assert_eq!(labels.format(30, "DP-3"), "right ws0");
            // Guest workspace, empty connector, or disconnected monitor falls back to raw ws ID.
            assert_eq!(labels.format(23, "HDMI-A-1"), "ws23");
            assert_eq!(labels.format(31, ""), "ws31");
            assert_eq!(labels.format(43, "DP-9"), "ws43");

            let browser = freeze_thaw_core::model::Window {
                class: "brave-origin".into(),
                workspace: 23,
                monitor_name: "DP-3".into(),
                ..Default::default()
            };
            assert_eq!(
                capture_warning(&[browser], &labels),
                "Incomplete recovery: right ws3 browser tabs"
            );
        }
        #[test]
        fn wait_uses_last_successful_observation_at_cap() {
            let mut first = true;
            let result = wait_for_monitors(
                &set(&["a", "z"]),
                Duration::from_millis(22),
                Duration::from_millis(6),
                Duration::from_millis(3),
                |_| {
                    if std::mem::take(&mut first) {
                        Some(set(&["a"]))
                    } else {
                        None
                    }
                },
            );
            assert!(result.timed_out);
            assert_eq!(result.missing, ["z"]);
        }
        #[test]
        fn wait_resets_stability_when_any_output_changes() {
            let mut polls = 0;
            let result = wait_for_monitors(
                &set(&["a"]),
                Duration::from_millis(300),
                Duration::from_millis(20),
                Duration::from_millis(5),
                |_| {
                    polls += 1;
                    Some(if polls <= 2 {
                        set(&["a"])
                    } else {
                        set(&["a", "b"])
                    })
                },
            );
            assert!(!result.timed_out);
            assert!(polls >= 4);
        }
        #[test]
        fn login_waits_for_a_late_compositor_within_the_budget() {
            let mut tries = 0;
            let got = wait_for(Duration::from_millis(500), Duration::from_millis(5), || {
                tries += 1;
                if tries < 4 {
                    anyhow::bail!("no Hyprland IPC sockets")
                }
                Ok(tries)
            });
            assert_eq!(got.unwrap(), 4);
            let start = Instant::now();
            let err = wait_for::<()>(Duration::from_millis(40), Duration::from_millis(5), || {
                anyhow::bail!("no Hyprland IPC sockets")
            })
            .unwrap_err();
            assert!(start.elapsed() < Duration::from_secs(2));
            assert!(
                format!("{err:#}").contains("no Hyprland IPC sockets"),
                "{err:#}"
            );
        }
        fn output(code: i32, stdout: &str, stderr: &str) -> std::io::Result<std::process::Output> {
            use std::os::unix::process::ExitStatusExt;
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout: stdout.into(),
                stderr: stderr.into(),
            })
        }
        #[test]
        fn login_prompt_distinguishes_failed_shown_and_accepted() {
            assert_eq!(prompt_result(output(0, "default\n", "")), Prompt::Accepted);
            assert_eq!(prompt_result(output(0, "", "")), Prompt::Shown);
            assert!(matches!(
                prompt_result(output(1, "", "no notification daemon")),
                Prompt::Failed(why) if why.contains("no notification daemon")
            ));
            // A failing helper that still prints the action is not an acceptance.
            assert!(matches!(
                prompt_result(output(1, "default", "")),
                Prompt::Failed(_)
            ));
            assert!(matches!(
                prompt_result(Err(std::io::ErrorKind::NotFound.into())),
                Prompt::Failed(_)
            ));
        }
        #[test]
        fn thaw_summary_reports_complete_partial_and_nothing() {
            let log = Path::new("/state/restore.log");
            assert_eq!(recovery(0, 0, 0), Recovery::Complete);
            assert_eq!(recovery(0, 3, 0), Recovery::Complete);
            assert_eq!(recovery(2, 0, 1), Recovery::Partial);
            // One failure among many already-open windows is partial.
            assert_eq!(recovery(0, 5, 1), Recovery::Partial);
            assert_eq!(recovery(0, 0, 1), Recovery::Nothing);
            let all = thaw_headline(Recovery::Complete, "", 2, 1, 0, log);
            assert_eq!(all, "🔥 thawed: reopened 2, 1 were already open");
            let some = thaw_headline(Recovery::Partial, " on workspace 2", 2, 1, 1, log);
            assert!(some.starts_with("⚠ partly thawed on workspace 2"), "{some}");
            assert!(some.contains("1 window couldn't") && some.contains("/state/restore.log"));
            let none = thaw_headline(Recovery::Nothing, "", 0, 0, 3, log);
            assert!(
                !none.contains("🔥") && none.contains("3 windows couldn't"),
                "{none}"
            );
        }
        #[test]
        fn autosave_hold_expires_and_ignores_reminder_only_markers() {
            let now = 1_000_000.0;
            let marker = offered_marker(now);
            assert!(offer_holds_autosave(&marker, now));
            assert!(offer_holds_autosave(&marker, now + 29.0 * 60.0));
            // Ignored, dismissed or never shown: autosave resumes after 30 min.
            assert!(!offer_holds_autosave(&marker, now + 30.0 * 60.0));
            assert!(!offer_holds_autosave(&marker, now + 86400.0));
            // A marker from far in the future (clock jump) doesn't hold either.
            assert!(!offer_holds_autosave(&offered_marker(now + 3600.0), now));
            // 0.1.5's empty marker and the after-thaw reminder never hold.
            assert!(!offer_holds_autosave("", now));
            assert!(!offer_holds_autosave("offered", now));
            assert!(!offer_holds_autosave(PENDING_PARTIAL, now));
            assert!(!offer_holds_autosave("offered soon", now));
        }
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
            matches!(cli.command,Some(Verb::Thaw{ws,file:Some(file),path:None,..}) if ws==[2,7]&&file==std::path::Path::new("fixture.json"))
        );
    }
    #[test]
    fn json_requires_dry_run_but_works_with_scope_and_file() {
        assert!(Cli::try_parse_from(["window-layout", "thaw", "--json"]).is_err());
        assert!(
            Cli::try_parse_from([
                "window-layout",
                "thaw",
                "--dry-run",
                "--json",
                "--ws",
                "2",
                "--file",
                "f.json"
            ])
            .is_ok()
        );
    }
    #[test]
    fn workspace_filter_never_silently_broadens_scope() {
        assert!(Cli::try_parse_from(["freeze-thaw", "thaw", "--ws", "7,nope"]).is_err());
        assert!(Cli::try_parse_from(["freeze-thaw", "thaw", "--ws=0"]).is_err());
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn freeze_note_points_back_to_layout_with_missing_windows() {
        let before =
            serde_json::json!({"pending":true,"missing":6,"source":{"when":"2026-12-08 00:01:48"}});
        let note = platform::replaced_note(&before).unwrap();
        assert!(note.contains("00:01 layout (6 windows not open)"), "{note}");
        assert!(note.contains("undo"));
        assert!(platform::replaced_note(&serde_json::json!({"missing":0})).is_none());
        // Windows closed on purpose, no unfinished thaw: no note.
        assert!(
            platform::replaced_note(&serde_json::json!({"pending":false,"missing":6})).is_none()
        );
        assert!(platform::replaced_note(&serde_json::json!({"source":null})).is_none());
    }
}
