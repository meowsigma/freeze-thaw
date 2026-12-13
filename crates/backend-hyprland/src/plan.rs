use crate::{
    Hyprland, apps,
    browsers::{self, BrowserGroup, Mode, Profile},
};
use anyhow::Result;
use chrono::{Local, NaiveDateTime, TimeZone};
use freeze_thaw_core::{
    backend::Backend,
    matching::{browser_family, pair},
    model::{Monitor, Snapshot, Window, launchable, sort_windows, tracked},
    thaw::{Decision, display_arg, short_title, url_caption},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::Path,
};

#[derive(Clone, Debug)]
pub(crate) struct Launch {
    pub(crate) argv: Vec<String>,
    startup: Option<(String, Vec<String>)>,
    fallback: Option<bool>,
}
impl Launch {
    fn new(argv: Vec<String>) -> Self {
        Self {
            argv,
            startup: None,
            fallback: None,
        }
    }
    fn preview(&self) -> Value {
        let redact = |a: &[String]| a.iter().map(|s| display_arg(s)).collect::<Vec<_>>();
        let mut v = json!({"argv":redact(&self.argv)});
        if let Some((mode, argv)) = &self.startup {
            v["startup_mode"] = json!(mode);
            v["startup_argv"] = json!(redact(argv));
        }
        if let Some(fallback) = self.fallback {
            v["fallback_if_no_match"] = json!(fallback);
        }
        v
    }
}
pub(crate) struct ClassGroup {
    pub(crate) members: Vec<usize>,
    pub(crate) startup: Option<Vec<String>>,
}
pub struct ThawPlan {
    pub(crate) saved: Vec<Window>,
    pub(crate) baseline: Vec<Window>,
    pub(crate) monitors: Vec<Monitor>,
    pub(crate) matched: Vec<Option<usize>>,
    pub(crate) launches: BTreeMap<usize, Launch>,
    pub(crate) reasons: BTreeMap<usize, String>,
    pub(crate) browsers: Vec<BrowserGroup>,
    pub(crate) classes: Vec<ClassGroup>,
    pub(crate) cold: BTreeSet<i32>,
    profiles: BTreeMap<usize, Option<Profile>>,
    pub(crate) sessions: BTreeMap<usize, Value>,
}
impl Hyprland {
    /// Build without dispatching, launching, migrating or writing state.
    pub fn build_thaw_plan(&self, snapshot: &Snapshot, only: &[i32]) -> Result<ThawPlan> {
        Ok(ThawPlan::build(
            snapshot,
            only,
            self.windows()?,
            self.monitors()?,
            self.instance_signature(),
        ))
    }
}
/// How a saved foot terminal is reopened: in its saved directory, re-running
/// the saved command only when it is restart-safe (see `apps::restart_command`).
pub(crate) fn terminal_argv(e: &Window) -> Vec<String> {
    let mut argv = vec![
        "foot".into(),
        format!(
            "--working-directory={}",
            e.cwd
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| apps::home().display().to_string())
        ),
    ];
    if let Some(cmd) = e.shell_cmd.as_deref().and_then(apps::restart_command) {
        argv.extend(["bash".into(), "-ic".into(), format!("{cmd}; exec bash")]);
    }
    argv
}
impl ThawPlan {
    fn build(
        snapshot: &Snapshot,
        only: &[i32],
        mut baseline: Vec<Window>,
        monitors: Vec<Monitor>,
        instance: &str,
    ) -> Self {
        let mut saved: Vec<_> = snapshot
            .windows
            .iter()
            .filter(|w| only.is_empty() || only.contains(&w.workspace))
            .cloned()
            .collect();
        sort_windows(&mut saved);
        let mut matching = saved.clone();
        browsers::matching_inputs(
            &mut matching,
            &mut baseline,
            &snapshot.saved,
            snapshot.extra.get("hyprland_instance"),
            instance,
        );
        for (w, m) in saved.iter_mut().zip(&mut matching) {
            apps::upgrade_legacy(w, &baseline);
            if let Some(slot) = w.extra.get("agent_slot") {
                m.extra.insert("agent_slot".into(), slot.clone());
            }
        }
        let live: Vec<_> = baseline
            .iter()
            .enumerate()
            .filter(|(_, w)| tracked(w))
            .collect();
        let matched: Vec<_> = pair(
            &matching,
            &live.iter().map(|(_, w)| (*w).clone()).collect::<Vec<_>>(),
        )
        .into_iter()
        .map(|j| j.map(|j| live[j].0))
        .collect();
        let cold = saved
            .iter()
            .filter(|w| w.workspace > 0)
            .map(|w| w.workspace)
            .filter(|ws| {
                !baseline.iter().any(|w| w.workspace == *ws)
                    && !saved.iter().zip(&matched).any(|(w, m)| {
                        w.workspace == *ws && m.is_some_and(|j| baseline[j].workspace == *ws)
                    })
            })
            .collect::<BTreeSet<_>>();
        let mut running: HashSet<_> = live.iter().map(|(_, w)| w.class.clone()).collect();
        let mut launches = BTreeMap::new();
        let mut reasons = BTreeMap::new();
        let mut profiles = BTreeMap::new();
        let mut sessions = BTreeMap::new();
        let mut pending_browser = BTreeMap::<_, Vec<_>>::new();
        let mut pending_cold = BTreeMap::<_, Vec<_>>::new();
        for (n, e) in saved.iter().enumerate() {
            let key = apps::normalize_argv(e.cmd.clone().unwrap_or_default());
            if e.class == "foot"
                && let Some(session) = apps::resume_info(e.shell_cmd.as_deref().unwrap_or_default())
            {
                sessions.insert(n, session);
            }
            if browser_family(&Window {
                cmd: Some(key.clone()),
                ..e.clone()
            })
            .is_some()
            {
                profiles.insert(n, browsers::profile(e, false));
            }
            if matched[n].is_some() {
                continue;
            }
            let reason = if e.extra.contains_key("restore_pending") {
                "a recent launch is still unconfirmed; retry after two minutes".into()
            } else if profiles.contains_key(&n)
                && !browsers::restorable(e)
                && !browsers::startup_only(e)
            {
                "browser has no confirmed restorable pages; not opening a blank substitute".into()
            } else if !launchable(e) {
                "restore policy excludes this class".into()
            } else if e.class == "foot" {
                let argv = terminal_argv(e);
                let shell = argv.len() > 2;
                if let Some(binary) = ["foot", "bash"]
                    .into_iter()
                    .take(if shell { 2 } else { 1 })
                    .find(|b| !apps::executable(b))
                {
                    format!("missing binary: {binary}")
                } else {
                    launches.insert(n, Launch::new(argv));
                    continue;
                }
            } else if let Some(profile) = profiles.get(&n) {
                if let Some(p) = profile {
                    match browsers::launch_args(
                        e,
                        p,
                        if browsers::startup_only(e) {
                            Mode::Startup
                        } else {
                            Mode::Window
                        },
                    ) {
                        Some(args) if apps::executable(&args[0]) => {
                            pending_browser
                                .entry((p.root.clone(), p.name.clone()))
                                .or_default()
                                .push(n);
                            launches.insert(n, Launch::new(args));
                            continue;
                        }
                        Some(args) => format!("missing binary: {}", args[0]),
                        None if key.is_empty() => "no saved launch command".into(),
                        None => "invalid saved browser tabs".into(),
                    }
                } else {
                    "invalid browser profile or user-data directory".into()
                }
            } else if key.is_empty() {
                "no saved launch command".into()
            } else if !apps::executable(&key[0]) {
                format!("missing binary: {}", key[0])
            } else {
                if cold.contains(&e.workspace) {
                    pending_cold.entry(e.class.clone()).or_default().push(n);
                }
                continue;
            };
            reasons.insert(n, reason);
        }
        let mut browsers = Vec::new();
        for members in pending_browser.into_values() {
            let p = profiles[&members[0]].clone().unwrap();
            let mut group = BrowserGroup::new(&saved, p, members);
            if group.bootstrap.is_none() {
                group.members.retain(|i| {
                    if !browsers::startup_only(&saved[*i]) {
                        return true;
                    }
                    launches.remove(i);
                    reasons.insert(
                        *i,
                        "no saved tabs; session recovery requires a cold browser start".into(),
                    );
                    false
                });
                if group.members.is_empty() {
                    continue;
                }
            }
            if let Some((mode, argv)) = &group.bootstrap {
                for i in &group.members {
                    let l = launches.get_mut(i).unwrap();
                    l.startup = Some((mode.name().into(), argv.clone()));
                    if browsers::startup_only(&saved[*i]) {
                        l.argv = argv.clone();
                        l.fallback = Some(false);
                    } else {
                        l.fallback = Some(*mode != Mode::Idle);
                    }
                }
            }
            browsers.push(group);
        }
        let mut classes = Vec::new();
        for (class, members) in pending_cold {
            let key = apps::normalize_argv(saved[members[0]].cmd.clone().unwrap_or_default());
            let startup = running.insert(class).then(|| key.clone());
            let mut argv = key;
            argv.push("--new-window".into());
            for i in &members {
                let mut launch = Launch::new(argv.clone());
                launch.fallback = Some(true);
                launch.startup = startup.clone().map(|a| ("class".into(), a));
                launches.insert(*i, launch);
            }
            classes.push(ClassGroup { members, startup });
        }
        for (n, e) in saved.iter().enumerate() {
            if matched[n].is_some() || reasons.contains_key(&n) || launches.contains_key(&n) {
                continue;
            }
            let mut argv = apps::normalize_argv(e.cmd.clone().unwrap_or_default());
            if !running.insert(e.class.clone()) {
                argv.push("--new-window".into());
            }
            launches.insert(n, Launch::new(argv));
        }
        Self {
            saved,
            baseline,
            monitors,
            matched,
            launches,
            reasons,
            browsers,
            classes,
            cold,
            profiles,
            sessions,
        }
    }
    pub(crate) fn decision(&self, i: usize) -> Decision<&Launch> {
        Decision::new(self.matched[i], || {
            self.launches
                .get(&i)
                .ok_or_else(|| self.reasons[&i].clone())
        })
    }
    pub fn preview(&self, path: &Path, snapshot: &Snapshot) -> Value {
        let missing: BTreeSet<_> = self
            .saved
            .iter()
            .filter_map(|w| {
                (!w.monitor_name.is_empty()
                    && !self.monitors.iter().any(|m| m.name == w.monitor_name))
                .then_some(&w.monitor_name)
            })
            .collect();
        let mut warnings = vec![];
        if !missing.is_empty() {
            warnings.push(format!(
                "Missing monitors: {}",
                missing
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let timestamp = NaiveDateTime::parse_from_str(&snapshot.saved, "%F %T")
            .ok()
            .and_then(|t| Local.from_local_datetime(&t).latest())
            .or_else(|| Some(std::fs::metadata(path).ok()?.modified().ok()?.into()));
        let age = timestamp.map_or(0, |t| (Local::now() - t).num_seconds().max(0));
        if age >= 86400 {
            warnings.push(format!(
                "Old source snapshot: {}d {}h old",
                age / 86400,
                (age / 3600) % 24
            ));
        }
        let name = |id| {
            self.monitors
                .iter()
                .find(|m| m.id == id)
                .map(|m| m.name.as_str())
        };
        let mut windows = vec![];
        for (i, e) in self.saved.iter().enumerate() {
            let monitor = if e.monitor_name.is_empty() {
                name(e.monitor)
            } else {
                Some(e.monitor_name.as_str())
            };
            let mut title = short_title(&e.title, 64);
            if title.is_empty() {
                title.clone_from(&e.class);
            }
            let mut row = json!({"workspace":e.workspace,"monitor":monitor,"at":e.at,"size":e.size,"class":e.class,"title":title});
            if let Decision::Retain(j) = self.decision(i) {
                let c = &self.baseline[j];
                row["action"] = json!("already_open");
                row["current"] = json!({"workspace":c.workspace,"monitor":name(c.monitor),"at":c.at,"size":c.size});
            } else if let Decision::Launch(l) = self.decision(i) {
                row["action"] = json!("will_relaunch");
                row["launch"] = l.preview();
                if e.class == "foot"
                    && let Some(cmd) = e.shell_cmd.as_deref().filter(|c| !c.trim().is_empty())
                    && apps::restart_command(cmd).is_none()
                {
                    row["launch"]["command_not_rerun"] = json!(display_arg(cmd));
                }
            } else {
                let reason = &self.reasons[&i];
                row["action"] = json!("cannot_relaunch");
                row["reason"] = json!(reason);
                if reason.starts_with("missing binary:") {
                    warnings.push(format!("ws{} {}: {reason}", e.workspace, e.class));
                }
            }
            if let Some(profile) = self.profiles.get(&i) {
                let urls = e
                    .extra
                    .get("tabs")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let titles: Vec<_> = urls
                    .iter()
                    .enumerate()
                    .map(|(n, u)| {
                        e.extra
                            .get("tab_titles")
                            .and_then(|v| v.get(n))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty() && Some(*s) != u.as_str())
                            .map(|s| short_title(s, 100))
                            .unwrap_or_else(|| {
                                u.as_str()
                                    .map_or_else(|| "[invalid URL]".into(), url_caption)
                            })
                    })
                    .collect();
                row["browser"] = json!({"user_data_dir":profile.as_ref().map(|p| &p.root),"profile":profile.as_ref().map(|p| p.name.as_deref().unwrap_or("Default (implicit)")),"tab_count":urls.len(),"active_index":if urls.is_empty() { Value::Null } else { e.extra.get("active").cloned().unwrap_or(json!(0)) },"tabs":titles});
                if urls.is_empty() {
                    let warning = if browsers::startup_only(e) {
                        "no saved tabs: cold browser session recovery only; title-based placement is unverified"
                    } else {
                        "no saved tabs: no blank substitute will be launched"
                    };
                    row["browser"]["warning"] = json!(warning);
                    warnings.push(format!("ws{} {}: {warning}", e.workspace, e.class));
                }
            }
            if let Some(session) = self.sessions.get(&i) {
                row["session"] = session.clone();
                let agent = session["agent"].as_str().unwrap_or_default();
                if let Some(warning) = session["warning"].as_str() {
                    warnings.push(format!(
                        "ws{} {agent}: session unverified: {warning}",
                        e.workspace
                    ));
                } else if session["found"] == false {
                    warnings.push(format!(
                        "ws{} {agent}: session {} not found",
                        e.workspace,
                        session["id"].as_str().unwrap_or_default()
                    ));
                }
                if session["found"] == true && row["launch"].get("command_not_rerun").is_some() {
                    warnings.push(format!(
                        "ws{} {agent}: old snapshot has no verified binding; directory only",
                        e.workspace
                    ));
                }
                if agent == "agyapi" && !apps::executable(agent) {
                    warnings.push(format!(
                        "ws{}: agyapi requires an interactive Bash function or executable",
                        e.workspace
                    ));
                } else if !apps::executable(agent) {
                    warnings.push(format!("ws{} foot: missing binary: {agent}", e.workspace));
                }
            }
            windows.push(row);
        }
        let mut seen = HashSet::new();
        warnings.retain(|w| seen.insert(w.clone()));
        json!({"source":{"file":path,"saved":snapshot.saved,"name":snapshot.name,"age_seconds":age},"windows":windows,"missing_monitors":missing,"warnings":warnings})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_hides_url_details_without_changing_launch_args() {
        let arg = "agent https://name:secret@Example.org/a?secret=x#x";
        assert_eq!(display_arg(arg), "agent <example.org: redacted URL>");
        assert_eq!(
            short_title("  Tab https://EXAMPLE.org/a?secret=x", 64),
            "Tab example.org"
        );
        assert_eq!(display_arg("file:///test.htm"), "file:///test.htm");
        assert_eq!(
            display_arg("data:text/html,password"),
            "<data:: redacted URL>"
        );
        assert_eq!(Launch::new(vec![arg.to_owned()]).argv, [arg]);
    }
    fn terminal(cmd: &str) -> Window {
        Window {
            class: "foot".into(),
            cwd: Some("/w d".into()),
            shell_cmd: Some(cmd.into()),
            ..Window::default()
        }
    }
    #[test]
    fn terminals_reopen_in_their_directory_without_rerunning_unsafe_commands() {
        for cmd in [
            "sudo pacman -Syu",
            "rsync -a --delete src/ dst/",
            "git push",
            "rm -rf build",
            "ssh host 'rm -rf x'",
            "claude -p 'delete the repo'",
            "tmux new -s work make",
            "vim -c '!rm -rf x'",
            "hermes --resume s1 --yolo",
            "vim 'unbalanced",
        ] {
            assert_eq!(
                terminal_argv(&terminal(cmd)),
                ["foot", "--working-directory=/w d"],
                "{cmd}"
            );
        }
    }
    #[test]
    fn restart_safe_terminal_commands_are_requoted_for_the_shell() {
        let argv = terminal_argv(&terminal("nvim 'my file; rm -rf x'"));
        assert_eq!(
            argv,
            [
                "foot",
                "--working-directory=/w d",
                "bash",
                "-ic",
                "nvim 'my file; rm -rf x'; exec bash"
            ]
        );
        // A legacy space-joined capture can't smuggle shell syntax through.
        let argv = terminal_argv(&terminal("less a;b $(touch x)"));
        assert_eq!(argv[4], "less 'a;b' '$(touch' 'x)'; exec bash");
    }
}
