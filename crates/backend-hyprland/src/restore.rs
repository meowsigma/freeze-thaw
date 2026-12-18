use crate::{
    Hyprland, apps,
    browsers::{self, Launches},
    hypr::quote,
    plan::{ClassGroup, Launch, ThawPlan},
};
use anyhow::{Context, Result};
use freeze_thaw_core::{
    backend::{Backend, Placement},
    model::{Monitor, Snapshot, Window, launchable},
    planner::{
        self,
        layout::{Rect, reconstruct_for},
    },
    status::label,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    env,
};

/// A thaw that stopped partway. Carries the diagnostics gathered so far so the
/// caller can record the failed attempt, not just the final error.
#[derive(Debug)]
pub struct Failed {
    pub error: anyhow::Error,
    pub diagnostics: Vec<String>,
    pub quarantine: Vec<Value>,
    pub items: Vec<Value>,
}
impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.error)
    }
}
impl std::error::Error for Failed {}

#[derive(Debug, Default)]
pub struct Outcome {
    pub reopened: usize,
    pub open: usize,
    pub failed: usize,
    pub off: usize,
    pub items: Vec<Value>,
    pub layout: BTreeMap<i32, Value>,
    pub diagnostics: Vec<String>,
    pub strays: Vec<Value>,
    pub quarantine: Vec<Value>,
    addresses: BTreeMap<usize, String>,
    retried: BTreeSet<i32>,
}
#[derive(Default)]
struct Work {
    known: BTreeMap<usize, String>,
    launch: Vec<usize>,
}

struct Run {
    stage: i32,
    owned: Launches,
    browsers: BTreeMap<usize, Window>,
    browser_indices: BTreeSet<usize>,
    target: BTreeSet<i32>,
    protected: BTreeSet<i32>,
    parked: BTreeMap<String, i32>,
    class_windows: BTreeMap<usize, Window>,
    class_indices: BTreeSet<usize>,
    expected: i32,
}
// Guard the compositor option even when restore returns an error or unwinds.
struct Animation<'a> {
    h: &'a Hyprland,
    on: bool,
}
impl Animation<'_> {
    fn restore(&mut self) -> Result<()> {
        if self.on {
            self.h.animation(true)?;
            self.on = false;
        }
        Ok(())
    }
}
impl Drop for Animation<'_> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

impl Hyprland {
    pub fn restore(&self, saved: &[Window], scope: &[i32]) -> Result<Outcome> {
        let snapshot = Snapshot {
            saved: String::new(),
            name: None,
            windows: saved.to_vec(),
            extra: Default::default(),
        };
        self.execute_thaw(self.build_thaw_plan(&snapshot, scope)?)
    }
    pub fn execute_thaw(&self, plan: ThawPlan) -> Result<Outcome> {
        self.execute_recorded(plan, &mut |_| Ok(()))
    }
    pub fn execute_recorded(
        &self,
        plan: ThawPlan,
        dispatch: &mut dyn FnMut(&[usize]) -> Result<()>,
    ) -> Result<Outcome> {
        let ThawPlan {
            saved,
            baseline: existing,
            monitors,
            matched,
            launches,
            reasons,
            browsers,
            classes,
            cold,
            sessions,
            ..
        } = plan;
        let saved = &saved;
        let mut work = BTreeMap::<i32, Work>::new();
        let mut state = BTreeMap::new();
        let mut out = Outcome::default();
        for (i, j) in matched.iter().enumerate() {
            if let Some(j) = j {
                out.addresses.insert(i, existing[*j].address.clone());
            }
        }
        for (n, e) in saved.iter().enumerate().filter(|(_, e)| launchable(e)) {
            let w = work.entry(e.workspace).or_default();
            let status = match matched[n] {
                Some(j) if e.workspace == existing[j].workspace => {
                    w.known.insert(n, existing[j].address.clone());
                    "open"
                }
                Some(_) => "elsewhere",
                None => {
                    if launches.contains_key(&n) {
                        w.launch.push(n);
                    } else if let Some(reason) = reasons.get(&n) {
                        out.diagnostics
                            .push(format!("saved#{n} {}: {reason}", e.class));
                    }
                    "failed"
                }
            };
            state.insert(n, status);
        }
        for (n, session) in sessions {
            if launches.contains_key(&n) && session["found"] == false {
                out.diagnostics.push(format!(
                    "saved#{n}: {} session not found; directory only",
                    session["agent"]
                ));
            }
        }
        if !launches.is_empty() {
            let focus = self.focus_before()?;
            let occupied: Vec<_> = existing
                .iter()
                .map(|w| w.workspace)
                .chain(monitors.iter().map(|m| m.active.id))
                .chain(
                    self.workspaces()?
                        .into_iter()
                        .filter(|w| w.windows > 0)
                        .map(|w| w.id),
                )
                .collect();
            let targets: Vec<_> = saved.iter().map(|e| e.workspace).collect();
            let chosen = env::var("WL_STRAY_WS")
                .ok()
                .and_then(|s| s.trim().parse().ok());
            let stage = planner::stray_workspace(&occupied, &targets, chosen)
                .context("no empty normal workspace")?;
            let on = self.query::<Value>("getoption animations:enabled")?["bool"]
                .as_bool()
                .context("unknown Hyprland animations option")?;
            let mut animation = Animation { h: self, on };
            if on {
                self.animation(false)?;
            }
            let mut run = Run {
                stage,
                owned: Launches::new(&existing),
                browsers: BTreeMap::new(),
                browser_indices: browsers
                    .iter()
                    .flat_map(|g| g.members.iter().copied())
                    .collect(),
                target: targets.into_iter().collect(),
                protected: monitors.iter().map(|m| m.active.id).collect(),
                parked: BTreeMap::new(),
                class_windows: BTreeMap::new(),
                class_indices: classes
                    .iter()
                    .flat_map(|g| g.members.iter().copied())
                    .collect(),
                expected: monitors
                    .iter()
                    .find(|m| m.focused)
                    .context("no active monitor")?
                    .active
                    .id,
            };
            let result = (|| {
                if let Some(why) = crate::apps::scope_status() {
                    out.diagnostics.push(format!(
                        "apps start without their own scope ({why}); they close if the calling service stops"
                    ));
                }
                self.check_view(run.expected)?;
                if !browsers.is_empty() {
                    run.expected = stage;
                }
                browsers::restore_browsers(
                    self,
                    saved,
                    &browsers,
                    &launches,
                    stage,
                    &mut run.owned,
                    &mut out.diagnostics,
                    &mut run.browsers,
                    dispatch,
                )?;
                self.check_view(run.expected)?;
                self.restore_classes(
                    saved,
                    &classes,
                    &launches,
                    &mut run,
                    &mut out.diagnostics,
                    dispatch,
                )?;
                self.park(&mut run, &mut out.diagnostics)?;
                self.restore_work(
                    saved, work, &monitors, &mut state, &mut out, &mut run, &launches, &cold,
                    dispatch,
                )
            })();
            if let Err(e) = &result {
                out.diagnostics.push(format!("thaw failed: {e:#}"));
            }
            let view = if result.is_ok() {
                self.check_view(run.expected)
                    .and_then(|()| self.return_views(&monitors, focus.as_deref()))
            } else {
                Ok(())
            };
            let animations = animation.restore();
            let observed = self.windows();
            if let Ok(windows) = &observed {
                for w in windows {
                    if (run.parked.contains_key(&w.address)
                        || (w.workspace == run.stage && run.owned.owns(w)))
                        && let Some(mut value) = binding(w)
                    {
                        value["parked_workspace"] = serde_json::json!(w.workspace);
                        out.quarantine.push(value);
                    }
                }
            }
            let result = result.and_then(|checks| {
                view?;
                animations?;
                observed?;
                Ok(checks)
            });
            if let Err(e) = result {
                let items=state.iter().map(|(&i,&status)|json!({"slot":i,"ws":saved[i].workspace,"state":status,"verification":"interrupted"})).collect();
                return Err(Failed {
                    error: e,
                    diagnostics: out.diagnostics,
                    quarantine: out.quarantine,
                    items,
                }
                .into());
            }
            let mut counts = BTreeMap::<_, usize>::new();
            for ws in run.parked.values() {
                *counts.entry(*ws).or_default() += 1;
            }
            out.strays = counts
                .into_iter()
                .map(|(ws, count)| json!({"workspace":ws,"count":count}))
                .collect();
        }
        // A mapped Foot surface predates its child TUI. Share a single deadline
        // across all launches rather than waiting per terminal.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        let mut final_windows = loop {
            let windows = self.windows()?;
            let waiting = state.iter().any(|(&i, &status)| {
                status == "reopened"
                    && saved[i].extra.contains_key("agent_slot")
                    && out
                        .addresses
                        .get(&i)
                        .and_then(|addr| windows.iter().find(|c| c.address == *addr))
                        .is_some_and(|c| {
                            apps::agent_outcome(&saved[i], c).as_deref() == Some("unverified")
                        })
            });
            if !waiting || std::time::Instant::now() >= deadline {
                break windows;
            }
            std::thread::sleep(std::time::Duration::from_millis(400));
        };
        let mut unstable = BTreeSet::new();
        let workspaces: BTreeSet<_> = state.keys().map(|&i| saved[i].workspace).collect();
        for &ws in &workspaces {
            match self.settle(ws) {
                Ok(w) => final_windows = w,
                Err(err) => {
                    unstable.insert(ws);
                    out.diagnostics.push(format!("ws{ws}: {err:#}"));
                }
            }
        }
        name_outputs(&mut final_windows, &self.monitors()?);
        let browser_requests = if saved.iter().any(|w| w.extra.contains_key("tabs")) {
            browsers::add_identities(&mut final_windows);
            browsers::capture_browser_tabs_with_requests(&mut final_windows)
        } else {
            HashMap::new()
        };
        for ws in workspaces {
            let desired: Vec<_> = out
                .addresses
                .iter()
                .filter(|(i, _)| saved[**i].workspace == ws)
                .map(|(&i, addr)| (addr.as_str(), &saved[i]))
                .collect();
            let missing = state
                .keys()
                .filter(|&&i| {
                    saved[i].workspace == ws
                        && !out.addresses.get(&i).is_some_and(|addr| {
                            final_windows
                                .iter()
                                .any(|w| w.address == *addr && w.workspace == ws)
                        })
                })
                .count();
            let diff = planner::verify_layout(ws, &desired, &final_windows);
            out.off += diff.different.len();
            let mut row = layout(&diff, missing, out.retried.contains(&ws));
            if unstable.contains(&ws) {
                row["state"] = json!("off");
                row["unsettled"] = json!(true);
            }
            if row["state"] != "exact" {
                out.diagnostics.push(format!(
                    "ws{ws} settled layout off: {} differing, {} extra tiled, {missing} missing",
                    diff.different.len(),
                    diff.extra_tiled
                ));
            }
            out.layout.insert(ws, row);
        }
        for (i, mut s) in state {
            let live = out.addresses.get(&i).and_then(|addr| {
                final_windows
                    .iter()
                    .enumerate()
                    .find(|(_, c)| c.address == *addr)
            });
            if matches!(s, "open" | "reopened")
                && live.is_none_or(|(_, c)| c.workspace != saved[i].workspace)
            {
                s = "failed";
            }
            let verification = live.and_then(|(idx, c)| {
                apps::agent_outcome(&saved[i], c).or_else(|| {
                    browsers::outcome_with_requests(
                        &saved[i],
                        c,
                        browser_requests.get(&idx).map(Vec::as_slice),
                    )
                })
            });
            if let Some(value) = verification.as_deref().filter(|v| *v != "verified") {
                out.diagnostics.push(format!("saved#{i}: {value}"));
            }
            match s {
                "reopened" => out.reopened += 1,
                "failed" => out.failed += 1,
                _ => out.open += 1,
            }
            out.items
                .push(json!({"slot":i,"name":label(&saved[i]),"ws":saved[i].workspace,"state":s,"verification":verification,"binding":live.and_then(|(_, c)| binding(c))}));
        }
        Ok(out)
    }
    fn return_views(&self, original: &[Monitor], focus: Option<&str>) -> Result<()> {
        let now = self.monitors()?;
        let mut errors = vec![];
        for old in original {
            if old.active.id > 0
                && now
                    .iter()
                    .any(|m| m.name == old.name && m.active.id != old.active.id)
                && let Err(e) = self.scope(old.active.id, Some(&old.name), false)
            {
                errors.push(e.to_string());
            }
        }
        if let Some(m) = original.iter().find(|m| m.focused)
            && let Err(e) = self.lua(&format!("hl.dsp.focus({{ monitor = {} }})", quote(&m.name)))
        {
            errors.push(e.to_string());
        }
        if let Some(addr) = focus
            && self.windows()?.iter().any(|w| w.address == addr)
            && let Err(e) = self.focus(addr)
        {
            errors.push(e.to_string());
        }
        anyhow::ensure!(
            errors.is_empty(),
            "returning desktop views: {}",
            errors.join("; ")
        );
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    fn restore_work(
        &self,
        saved: &[Window],
        work: BTreeMap<i32, Work>,
        monitors: &[Monitor],
        state: &mut BTreeMap<usize, &str>,
        out: &mut Outcome,
        run: &mut Run,
        launches: &BTreeMap<usize, Launch>,
        cold_ws: &BTreeSet<i32>,
        dispatch: &mut dyn FnMut(&[usize]) -> Result<()>,
    ) -> Result<()> {
        for (ws, mut w) in work {
            let first = w
                .launch
                .first()
                .or_else(|| w.known.keys().next())
                .map(|i| &saved[*i]);
            let mon = first
                .and_then(|first| {
                    monitors
                        .iter()
                        .find(|m| m.name == first.monitor_name)
                        .or_else(|| monitors.iter().find(|m| m.id == first.monitor))
                })
                .map(|m| m.name.as_str());
            let has_unrelated = self
                .windows()?
                .iter()
                .any(|c| c.workspace == ws && !w.known.values().any(|a| a == &c.address));
            let cold = cold_ws.contains(&ws);
            let mut fresh = BTreeSet::new();
            for i in w.launch {
                self.check_view(run.expected)?;
                let e = &saved[i];
                let found = if run.browser_indices.contains(&i) {
                    Ok(run.browsers.remove(&i))
                } else if run.class_indices.contains(&i) {
                    Ok(run.class_windows.remove(&i))
                } else {
                    // Launch off-workspace so a new tiled client does not temporarily
                    // split an arbitrary retained tile before we can place it.
                    self.scope(run.stage, None, false)?;
                    run.expected = run.stage;
                    dispatch(&[i])?;
                    apps::launch_planned(self, e, &launches[&i].argv, &mut run.owned)
                };
                self.check_view(run.expected)?;
                match found {
                    Ok(Some(c)) => {
                        run.owned.pick(&c.address);
                        out.addresses.insert(i, c.address.clone());
                        self.place(&c.address, Placement::Float(true))?;
                        if c.workspace != ws {
                            self.scope(ws, mon, cold && !has_unrelated)?;
                            run.expected = ws;
                            self.place(&c.address, Placement::Workspace(ws))?;
                        }
                        fresh.insert(i);
                        w.known.insert(i, c.address);
                        state.insert(i, "reopened");
                    }
                    Ok(None) => {
                        out.diagnostics.push(format!(
                            "ws{ws} {}: no confidently identified window",
                            label(e)
                        ));
                    }
                    Err(err) => {
                        out.diagnostics
                            .push(format!("ws{ws} {}: {err:#}", label(e)));
                    }
                }
            }
            self.park(run, &mut out.diagnostics)?;
            if fresh.is_empty() {
                continue;
            }
            self.check_view(run.expected)?;
            self.scope(ws, mon, false)?;
            run.expected = ws;
            for &i in &fresh {
                let e = &saved[i];
                if e.floating {
                    self.place(
                        &w.known[&i],
                        Placement::Geometry {
                            at: e.at,
                            size: e.size,
                        },
                    )?;
                }
            }
            if fresh.iter().any(|&i| !saved[i].floating) {
                let tiled: Vec<_> = w
                    .known
                    .keys()
                    .filter(|&&i| !saved[i].floating)
                    .map(|&i| (i, &saved[i]))
                    .collect();
                let mut retry = false;
                let attempt = self.restore_splits(ws, &w.known, &tiled, &fresh, &mut retry);
                if retry {
                    out.retried.insert(ws);
                    out.diagnostics
                        .push(format!("ws{ws} collapsed bounds differ; retrying once"));
                }
                if let Err(err) = attempt {
                    self.check_view(ws)?;
                    if err.to_string().contains("focus")
                        || err.to_string().contains("identity")
                        || err.to_string().contains("missing or moved")
                    {
                        return Err(err);
                    }
                    out.diagnostics
                        .push(format!("ws{ws} stopped split reconstruction: {err:#}"));
                    self.tile_remaining_fresh(ws, saved, &w.known, &fresh, &mut out.diagnostics)?;
                }
            }
        }
        self.park(run, &mut out.diagnostics)?;
        Ok(())
    }
    fn tile_remaining_fresh(
        &self,
        ws: i32,
        saved: &[Window],
        known: &BTreeMap<usize, String>,
        fresh: &BTreeSet<usize>,
        diagnostics: &mut Vec<String>,
    ) -> Result<()> {
        let live = self.windows()?;
        for i in floating_fresh_tiled(ws, saved, known, fresh, &live) {
            self.check_view(ws)?;
            if let Err(err) = self.place(&known[&i], Placement::Float(false)) {
                diagnostics.push(format!("ws{ws} tiling fallback for saved#{i}: {err:#}"));
            }
        }
        Ok(())
    }
    fn restore_classes(
        &self,
        saved: &[Window],
        groups: &[ClassGroup],
        launches: &BTreeMap<usize, Launch>,
        run: &mut Run,
        log: &mut Vec<String>,
        dispatch: &mut dyn FnMut(&[usize]) -> Result<()>,
    ) -> Result<()> {
        use std::{
            thread,
            time::{Duration, Instant},
        };
        for group in groups {
            let first = &saved[group.members[0]];
            self.check_view(run.expected)?;
            self.scope(run.stage, None, false)?;
            run.expected = run.stage;
            let mut seen: BTreeSet<_> = self.windows()?.into_iter().map(|w| w.address).collect();
            let mut found = Vec::new();
            if group.startup.is_some() {
                dispatch(&group.members)?;
            }
            let startup_pid =
                group
                    .startup
                    .as_ref()
                    .and_then(|argv| match apps::spawn_argv(argv) {
                        Ok(pid) => {
                            run.owned.track(pid);
                            Some(pid)
                        }
                        Err(e) => {
                            log.push(format!("{} startup: {e:#}", first.class));
                            None
                        }
                    });
            let start = Instant::now();
            let mut changed = start;
            while let Some(pid) = startup_pid
                && start.elapsed() < Duration::from_secs(25)
                && changed.elapsed() < Duration::from_secs(5)
                && found.len() < group.members.len()
            {
                for c in self
                    .windows()?
                    .into_iter()
                    .filter(|c| c.class == first.class)
                {
                    if run.owned.belongs_to(&c, pid) && seen.insert(c.address.clone()) {
                        changed = Instant::now();
                        found.push(c);
                    }
                }
                if found.len() < group.members.len() {
                    thread::sleep(Duration::from_millis(300));
                }
            }
            while found.len() < group.members.len() {
                self.check_view(run.expected)?;
                dispatch(&[group.members[found.len()]])?;
                match apps::launch_planned(
                    self,
                    first,
                    &launches[&group.members[0]].argv,
                    &mut run.owned,
                ) {
                    Ok(Some(w)) => found.push(w),
                    Ok(None) => break,
                    Err(e) => {
                        log.push(format!("{} fallback: {e:#}", first.class));
                        break;
                    }
                }
            }
            if !found.is_empty() {
                // Startup windows can first expose a placeholder title.
                thread::sleep(Duration::from_millis(1500));
                for c in self.windows()? {
                    if let Some(w) = found.iter_mut().find(|w| w.address == c.address) {
                        w.title = c.title;
                    }
                }
            }
            self.check_view(run.expected)?;
            let titles: Vec<_> = found
                .iter()
                .map(|w| (w.address.as_str(), w.title.as_str()))
                .collect();
            let wanted: Vec<_> = group
                .members
                .iter()
                .map(|&i| saved[i].title.as_str())
                .collect();
            let pairs = freeze_thaw_core::matching::pair_startup_titles(&wanted, &titles);
            for (&i, j) in group.members.iter().zip(pairs) {
                if let Some(j) = j {
                    let c = &found[j];
                    run.owned.pick(&c.address);
                    self.place(&c.address, Placement::Float(true))?;
                    run.class_windows.insert(i, c.clone());
                }
            }
        }
        Ok(())
    }
    fn check_view(&self, expected: i32) -> Result<()> {
        anyhow::ensure!(
            self.query::<freeze_thaw_core::model::Workspace>("activeworkspace")?
                .id
                == expected,
            "workspace changed during restore; stopping placement"
        );
        Ok(())
    }
    fn park(&self, run: &mut Run, log: &mut Vec<String>) -> Result<()> {
        let current = self.windows()?;
        let pending: Vec<_> = current
            .iter()
            .filter(|w| {
                run.owned.owns(w)
                    && w.workspace == run.stage
                    && !run.parked.contains_key(&w.address)
            })
            .collect();
        if pending.is_empty() {
            return Ok(());
        }
        let reported = self.workspaces()?;
        let occupied: Vec<_> = current
            .iter()
            .filter(|w| {
                !run.owned.owns(w)
                    && run.parked.get(&w.address) != Some(&w.workspace)
                    && !run
                        .browsers
                        .values()
                        .any(|b| b.address == w.address && w.workspace == run.stage)
            })
            .map(|w| w.workspace)
            .chain(
                reported
                    .into_iter()
                    .filter(|ws| {
                        // Mapped owned/parked clients can be ignored; any additional
                        // compositor-reported occupants cannot be moved or co-located.
                        ws.windows > current.iter().filter(|w| w.workspace == ws.id).count()
                    })
                    .map(|ws| ws.id),
            )
            .chain(run.protected.iter().copied())
            .chain(
                self.monitors()?
                    .into_iter()
                    .map(|m| m.active.id)
                    .filter(|id| *id != run.stage),
            )
            .collect();
        let target: Vec<_> = run.target.iter().copied().collect();
        let requested = env::var("WL_STRAY_WS")
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok());
        let available =
            |i: &i32| (4..i32::MAX).contains(i) && !occupied.contains(i) && !target.contains(i);
        let dest = requested
            .filter(available)
            .or_else(|| available(&run.stage).then_some(run.stage))
            .or_else(|| run.parked.values().copied().filter(available).min())
            .or_else(|| planner::stray_workspace(&occupied, &target, None))
            .context("no empty workspace for strays")?;
        for w in pending {
            if w.workspace != dest
                && let Err(e) = self.place(&w.address, Placement::Workspace(dest))
            {
                log.push(format!("stray {}: {e:#}", w.address));
                continue;
            }
            if self
                .windows()?
                .iter()
                .any(|c| c.address == w.address && c.workspace == dest)
            {
                run.parked.insert(w.address.clone(), dest);
                run.owned.parked.insert(w.address.clone());
                run.owned.pick(&w.address);
                log.push(format!(
                    "stray {} parked on workspace {dest} (follow=false)",
                    w.address
                ));
            }
        }
        Ok(())
    }
    fn restore_splits(
        &self,
        ws: i32,
        known: &BTreeMap<usize, String>,
        tiled: &[(usize, &Window)],
        fresh: &BTreeSet<usize>,
        retry: &mut bool,
    ) -> Result<()> {
        use anyhow::ensure;
        let initial = self.settle(ws)?;
        let retained: BTreeMap<usize, Rect> = tiled
            .iter()
            .filter(|(i, _)| !fresh.contains(i))
            .filter_map(|(i, _)| {
                initial
                    .iter()
                    .find(|w| w.workspace == ws && w.address == known[i] && !w.floating)
                    .map(|w| (*i, Rect::of(w)))
            })
            .collect();
        // Removing a complete branch expands its sibling subtree. Dwindle can
        // only split one leaf, so temporarily detach displaced siblings while
        // keeping a live anchor and every already-correct leaf in the tree.
        let mut insert = fresh.clone();
        let plan = reconstruct_for(tiled, fresh, &retained)
            .or_else(|| {
                if retained.len() < 2
                    || retained.len() > 32
                    || initial
                        .iter()
                        .any(|c| c.workspace == ws && !known.values().any(|a| a == &c.address))
                {
                    return None;
                }
                let displaced: BTreeSet<_> = tiled
                    .iter()
                    .filter_map(|&(i, w)| {
                        retained.get(&i).filter(|r| **r != Rect::of(w)).map(|_| i)
                    })
                    .collect();
                let fixed: BTreeMap<_, _> = retained
                    .iter()
                    .filter(|(i, _)| !displaced.contains(i))
                    .map(|(&i, &r)| (i, r))
                    .collect();
                for pivot in &displaced {
                    let mut candidate = fresh.clone();
                    candidate.extend(displaced.iter().filter(|i| *i != pivot).copied());
                    if let Some(plan) = reconstruct_for(tiled, &candidate, &fixed) {
                        insert = candidate;
                        return Some(plan);
                    }
                }
                None
            })
            .context("no compatible split tree for current output and retained windows")?;
        let mut expected = plan.initial;
        let rebuilding = insert != *fresh;
        let membership =
            |windows: &[Window]| -> Result<BTreeMap<String, (u32, String, i32, String)>> {
                windows
                    .iter()
                    .filter(|c| c.workspace == ws)
                    .map(|c| {
                        Ok((
                            c.address.clone(),
                            (
                                c.pid,
                                c.class.clone(),
                                c.monitor,
                                apps::valid_proc_key(c.pid)
                                    .context("client identity unavailable")?,
                            ),
                        ))
                    })
                    .collect()
            };
        let original = membership(&initial)?;
        let guard = |live: &[Window]| -> Result<()> {
            ensure!(
                membership(live)? == original,
                "workspace membership or identity changed"
            );
            self.check_view(ws)
        };
        let before_dispatch = || guard(&self.windows()?);
        let read = |active: &BTreeMap<usize, Rect>| -> Result<BTreeMap<usize, Rect>> {
            let live = self.settle(ws)?;
            guard(&live)?;
            let monitors = self.monitors()?;
            let output = monitors
                .iter()
                .find(|m| m.focused && m.active.id == ws)
                .context("workspace no longer focused")?;
            ensure!(
                live.iter()
                    .filter(|w| w.workspace == ws && !w.floating)
                    .count()
                    == active.len(),
                "tile membership changed"
            );
            let mut rects = BTreeMap::new();
            for &(i, w) in tiled {
                let c = live
                    .iter()
                    .find(|c| c.address == known[&i] && c.workspace == ws)
                    .context("tile missing or moved")?;
                ensure!(
                    c.monitor == output.id
                        && if w.monitor_name.is_empty() {
                            w.monitor < 0 || w.monitor == output.id
                        } else {
                            w.monitor_name == output.name
                        },
                    "output changed"
                );
                ensure!(
                    c.floating != active.contains_key(&i),
                    "tile identity or mode changed"
                );
                if !c.floating {
                    rects.insert(i, Rect::of(c));
                }
            }
            Ok(rects)
        };
        let mut detached = Vec::new();
        let attempt = (|| -> Result<()> {
            let mut active = retained.clone();
            if rebuilding {
                ensure!(read(&active)? == active, "retained geometry changed");
                for &(i, w) in tiled {
                    if !fresh.contains(&i) {
                        let c = initial
                            .iter()
                            .find(|c| c.address == known[&i])
                            .context("tile missing or moved")?;
                        ensure!(
                            w.pid == c.pid
                                && w.address == c.address
                                && w.class == c.class
                                && w.extra
                                    .get("proc_identity")
                                    .and_then(Value::as_str)
                                    .is_some_and(
                                        |id| apps::valid_proc_key(c.pid).as_deref() == Some(id)
                                    ),
                            "retained identity not proven"
                        );
                    }
                }
                for i in insert.difference(fresh) {
                    read(&active)?;
                    before_dispatch()?;
                    detached.push(*i);
                    self.place(&known[i], Placement::Float(true))?;
                    active.remove(i);
                }
            }
            let fresh = &insert;
            if let Some(&root) = expected.keys().find(|i| fresh.contains(i)) {
                ensure!(expected.len() == 1, "cannot insert independent root");
                read(&BTreeMap::new())?;
                self.place(&known[&root], Placement::Float(false))?;
            }
            if read(&expected)? != expected && tiled.len() == 1 && retained.is_empty() {
                *retry = true;
                let addr = &known[&tiled[0].0];
                self.place(addr, Placement::Float(true))?;
                read(&BTreeMap::new())?;
                self.place(addr, Placement::Float(false))?;
            }
            ensure!(read(&expected)? == expected, "collapsed bounds differ");
            for seam in plan.seams {
                let (i, j) = (seam.child, seam.anchor);
                let child = &known[&i];
                let anchor = &known[&j];
                ensure!(fresh.contains(&i), "refusing to move retained tile");
                let parent = expected[&j];
                before_dispatch()?;
                self.place(
                    child,
                    Placement::Dock {
                        beside: anchor,
                        direction: seam.direction,
                    },
                )?;
                expected.insert(i, seam.child_rect);
                expected.insert(j, seam.anchor_rect);
                let observed = read(&expected)?;
                let focus = self.focus_before()?;
                ensure!(
                    focus.as_ref() == Some(child) || focus.as_ref() == Some(anchor),
                    "focus moved during split"
                );
                if observed == expected {
                    continue;
                }
                let axis = seam.axis();
                let mut actual = observed[&i];
                let other = observed[&j];
                let available = i64::from(actual.size[axis]) + i64::from(other.size[axis]);
                // Only the unsplit siblings may change. Request the new side's
                // absolute span, never a sequence of coupled final-leaf resizes.
                let mut after = observed;
                if valid_pair(parent, actual, other, &seam)
                    && after
                        .iter()
                        .all(|(k, r)| *k == i || *k == j || expected[k] == *r)
                {
                    actual.size[axis] = seam.child_span(available).context("invalid split span")?;
                    // Dwindle moves the positive edge of the leading tile. Resizing
                    // the trailing tile instead can invert the requested delta.
                    before_dispatch()?;
                    let resized = if seam.child_rect.at[axis] < seam.anchor_rect.at[axis] {
                        self.place(child, Placement::Resize(actual.size))
                    } else {
                        self.place(anchor, Placement::Resize(seam.anchor_rect.size))
                    };
                    after = read(&expected)?;
                    ensure!(self.focus_before()? == focus, "focus moved during resize");
                    if after == expected {
                        resized?;
                    }
                }
                if after != expected {
                    // Undo just this insertion, preserving all previously verified seams.
                    ensure!(
                        self.focus_before()? == focus,
                        "focus moved; rollback skipped"
                    );
                    before_dispatch()?;
                    self.place(child, Placement::Float(true))?;
                    expected.remove(&i);
                    expected.insert(j, parent);
                    ensure!(read(&expected)? == expected, "split rollback diverged");
                    anyhow::bail!("split diverged; restored previous frontier");
                }
            }
            Ok(())
        })();
        if let Err(err) = attempt {
            if detached.is_empty() {
                return Err(err);
            }
            // Undo temporary mode changes only while we still own the view.
            // Never chase a departed client or steal focus back from the user.
            let recover = (|| -> Result<()> {
                ensure!(!err.to_string().contains("focus"), "focus moved");
                for i in detached.iter().rev() {
                    let live = self.windows()?;
                    guard(&live)?;
                    if live.iter().any(|c| c.address == known[i] && c.floating) {
                        self.place(&known[i], Placement::Float(false))?;
                    }
                }
                let live = self.settle(ws)?;
                guard(&live)?;
                ensure!(
                    detached
                        .iter()
                        .all(|i| live.iter().any(|c| c.address == known[i] && !c.floating)),
                    "retained tile still floating"
                );
                Ok(())
            })();
            if let Err(reason) = recover {
                anyhow::bail!(
                    "partial restore: retained tile recovery unverified; {reason:#}; {err:#}"
                );
            }
            return Err(err);
        }
        Ok(())
    }
}
fn binding(w: &Window) -> Option<Value> {
    Some(
        json!({"address":w.address,"pid":w.pid,"process":apps::valid_proc_key(w.pid)?,"class":w.class}),
    )
}
fn valid_pair(parent: Rect, child: Rect, anchor: Rect, seam: &planner::layout::Seam) -> bool {
    let a = seam.axis();
    let b = 1 - a;
    let (l, r) = if seam.child_rect.at[a] < seam.anchor_rect.at[a] {
        (child, anchor)
    } else {
        (anchor, child)
    };
    let end = |r: Rect| i64::from(r.at[a]) + i64::from(r.size[a]);
    [l, r]
        .iter()
        .all(|x| x.at[b] == parent.at[b] && x.size[b] == parent.size[b] && x.size[a] > 0)
        && l.at[a] == parent.at[a]
        && end(r) == end(parent)
        && i64::from(r.at[a]) - end(l)
            == i64::from(parent.size[a])
                - i64::from(seam.child_rect.size[a])
                - i64::from(seam.anchor_rect.size[a])
}
fn name_outputs(windows: &mut [Window], monitors: &[Monitor]) {
    for w in windows {
        w.monitor_name = monitors
            .iter()
            .find(|m| m.id == w.monitor)
            .map(|m| m.name.clone())
            .unwrap_or_default();
    }
}
fn layout(diff: &planner::LayoutDiff, missing: usize, retried: bool) -> Value {
    json!({"state":if diff.different.is_empty()&&diff.extra_tiled==0&&missing==0 {"exact"} else {"off"},"retried":retried,"different":diff.different.len(),"extra_tiled":diff.extra_tiled,"missing":missing})
}

fn floating_fresh_tiled(
    ws: i32,
    saved: &[Window],
    known: &BTreeMap<usize, String>,
    fresh: &BTreeSet<usize>,
    live: &[Window],
) -> Vec<usize> {
    let mut remaining: Vec<usize> = fresh
        .iter()
        .copied()
        .filter(|&i| {
            !saved[i].floating
                && known.get(&i).is_some_and(|addr| {
                    live.iter()
                        .any(|c| c.address == *addr && c.workspace == ws && c.floating)
                })
        })
        .collect();
    remaining.sort_by_key(|&i| (saved[i].at[0], saved[i].at[1], i));
    remaining
}

#[cfg(test)]
mod tests {
    use super::floating_fresh_tiled;
    use freeze_thaw_core::model::Window;
    use std::collections::{BTreeMap, BTreeSet};

    fn win(addr: &str, ws: i32, floating: bool, at: [i32; 2]) -> Window {
        Window {
            address: addr.into(),
            workspace: ws,
            floating,
            at,
            ..Default::default()
        }
    }

    #[test]
    fn fallback_tiles_only_still_floating_fresh_tiled_windows_in_reading_order() {
        let saved = vec![
            win("0x1", 23, false, [5274, 535]), // fresh, floating -> include (2nd)
            win("0x2", 23, false, [5274, 12]),  // fresh, floating -> include (1st)
            win("0x3", 23, false, [4792, 12]),  // fresh, already tiled -> skip
            win("0x4", 23, true, [4000, 12]),   // fresh, saved floating -> skip
            win("0x5", 23, false, [3852, 12]),  // retained, floating -> skip
        ];
        let known = BTreeMap::from([
            (0, "0x1".into()),
            (1, "0x2".into()),
            (2, "0x3".into()),
            (3, "0x4".into()),
            (4, "0x5".into()),
        ]);
        let fresh = BTreeSet::from([0, 1, 2, 3]);
        let live = vec![
            win("0x1", 23, true, [5760, -12]),
            win("0x2", 23, true, [5760, -12]),
            win("0x3", 23, false, [3852, 12]),
            win("0x4", 23, true, [4000, 12]),
            win("0x5", 23, true, [3852, 12]),
        ];
        assert_eq!(
            floating_fresh_tiled(23, &saved, &known, &fresh, &live),
            vec![1, 0]
        );
    }
}
