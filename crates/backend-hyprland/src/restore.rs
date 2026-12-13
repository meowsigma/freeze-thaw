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
    planner::{self, Dock, Retry, SplitRepair},
    status::label,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
};

/// A thaw that stopped partway. Carries the diagnostics gathered so far so the
/// caller can record the failed attempt, not just the final error.
#[derive(Debug)]
pub struct Failed {
    pub error: anyhow::Error,
    pub diagnostics: Vec<String>,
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
    /// Identified windows (address -> saved target workspace), so a failed
    /// thaw can still move them off the staging workspace.
    placed: BTreeMap<String, i32>,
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
                    "saved#{n}: {} session {} not found; attempting saved command",
                    session["agent"], session["id"]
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
                placed: BTreeMap::new(),
            };
            let result = (|| {
                if let Some(why) = crate::apps::scope_status() {
                    out.diagnostics.push(format!(
                        "apps start without their own scope ({why}); they close if the calling service stops"
                    ));
                }
                // Browser and app-group trouble is per-window: report it and keep
                // restoring everything else instead of abandoning the thaw.
                if let Err(e) = browsers::restore_browsers(
                    self,
                    saved,
                    &browsers,
                    &launches,
                    stage,
                    &mut run.owned,
                    &mut out.diagnostics,
                    &mut run.browsers,
                ) {
                    out.diagnostics
                        .push(format!("browser restore stopped early: {e:#}"));
                }
                if let Err(e) = self.restore_classes(
                    saved,
                    &classes,
                    &launches,
                    &monitors,
                    &mut run,
                    &mut out.diagnostics,
                ) {
                    out.diagnostics
                        .push(format!("app restore stopped early: {e:#}"));
                }
                for (i, c) in run.browsers.iter().chain(run.class_windows.iter()) {
                    run.placed.insert(c.address.clone(), saved[*i].workspace);
                }
                self.park(&mut run, &mut out.diagnostics)?;
                self.restore_work(
                    saved, work, &monitors, &mut state, &mut out, &mut run, &launches, &cold,
                )
            })();
            if let Err(e) = &result {
                out.diagnostics.push(format!("thaw failed: {e:#}"));
                self.salvage(&mut run, &mut out.diagnostics);
            }
            let view = self.return_views(&monitors, focus.as_deref());
            let animations = animation.restore();
            if let Err(e) = result {
                return Err(Failed {
                    error: e,
                    diagnostics: out.diagnostics,
                }
                .into());
            }
            view?;
            animations?;
            for w in self.windows()? {
                if (run.parked.contains_key(&w.address)
                    || (w.workspace == run.stage && run.owned.owns(&w)))
                    && let Some(binding) = binding(&w)
                {
                    out.quarantine.push(binding);
                }
            }
            let mut counts = BTreeMap::<_, usize>::new();
            for ws in run.parked.values() {
                *counts.entry(*ws).or_default() += 1;
            }
            out.strays = counts
                .into_iter()
                .map(|(ws, count)| json!({"workspace":ws,"count":count}))
                .collect();
        } else {
            for (ws, w) in &work {
                let desired: Vec<_> = w
                    .known
                    .iter()
                    .map(|(i, a)| (a.as_str(), &saved[*i]))
                    .collect();
                let diff = planner::verify_layout(*ws, &desired, &existing);
                out.off += diff.different.len();
                let missing = state
                    .iter()
                    .filter(|(i, s)| saved[**i].workspace == *ws && **s == "failed")
                    .count();
                out.layout.insert(*ws, layout(&diff, missing, false));
            }
        }
        let mut final_windows = self.windows()?;
        if saved.iter().any(|w| w.extra.contains_key("tabs")) {
            browsers::add_identities(&mut final_windows);
            browsers::capture_browser_tabs(&mut final_windows);
        }
        for (i, mut s) in state {
            let live = out
                .addresses
                .get(&i)
                .and_then(|addr| final_windows.iter().find(|c| c.address == *addr));
            if matches!(s, "open" | "reopened")
                && live.is_none_or(|c| c.workspace != saved[i].workspace)
            {
                s = "failed";
            }
            let verification = live.and_then(|c| browsers::outcome(&saved[i], c));
            if let Some(value) = verification.as_deref().filter(|v| *v != "verified") {
                out.diagnostics.push(format!("saved#{i}: {value}"));
            }
            match s {
                "reopened" => out.reopened += 1,
                "failed" => out.failed += 1,
                _ => out.open += 1,
            }
            out.items
                .push(json!({"slot":i,"name":label(&saved[i]),"ws":saved[i].workspace,"state":s,"verification":verification,"binding":live.and_then(binding)}));
        }
        Ok(out)
    }
    fn return_views(&self, original: &[Monitor], focus: Option<&str>) -> Result<()> {
        let now = self.monitors()?;
        let mut errors = vec![];
        for old in original {
            if now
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
    ) -> Result<()> {
        let mut verify = vec![];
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
            let mut missing = state
                .iter()
                .filter(|(i, s)| {
                    saved[**i].workspace == ws && **s == "failed" && !launches.contains_key(i)
                })
                .count();
            for i in w.launch {
                let e = &saved[i];
                let found = if run.browser_indices.contains(&i) {
                    Ok(run.browsers.remove(&i))
                } else if run.class_indices.contains(&i) {
                    Ok(run.class_windows.remove(&i))
                } else {
                    // Launch off-workspace so a new tiled client does not temporarily
                    // split an arbitrary retained tile before we can place it.
                    self.scope(
                        if cold { ws } else { run.stage },
                        mon,
                        cold && !has_unrelated,
                    )?;
                    apps::launch_planned(self, e, &launches[&i].argv, &mut run.owned)
                };
                match found {
                    Ok(Some(c)) => {
                        run.owned.pick(&c.address);
                        run.placed.insert(c.address.clone(), ws);
                        self.place(&c.address, Placement::Float(true))?;
                        if c.workspace != ws {
                            self.scope(ws, mon, cold && !has_unrelated)?;
                            self.place(&c.address, Placement::Workspace(ws))?;
                        }
                        fresh.insert(i);
                        w.known.insert(i, c.address);
                        state.insert(i, "reopened");
                    }
                    Ok(None) => {
                        missing += 1;
                        out.diagnostics.push(format!(
                            "ws{ws} {}: no confidently identified window",
                            label(e)
                        ));
                    }
                    Err(err) => {
                        missing += 1;
                        out.diagnostics
                            .push(format!("ws{ws} {}: {err:#}", label(e)));
                    }
                }
            }
            self.park(run, &mut out.diagnostics)?;
            if fresh.is_empty() {
                verify.push((ws, w.known, fresh, mon, cold, missing));
                continue;
            }
            self.scope(ws, mon, false)?;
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
                let current = self.windows()?;
                let no_extras = current
                    .iter()
                    .filter(|c| c.workspace == ws && !c.floating)
                    .all(|c| w.known.values().any(|a| a == &c.address));
                let tiled: Vec<_> = w
                    .known
                    .keys()
                    .filter(|&&i| !saved[i].floating)
                    .map(|&i| (i, &saved[i]))
                    .collect();
                if cold && no_extras {
                    self.rebuild(ws, &w.known, &tiled)?;
                } else {
                    let mut inserted: Vec<_> = tiled
                        .iter()
                        .copied()
                        .filter(|(i, _)| {
                            !fresh.contains(i)
                                && current
                                    .iter()
                                    .any(|c| c.address == w.known[i] && !c.floating)
                        })
                        .collect();
                    for &(i, e) in &tiled {
                        if !fresh.contains(&i) {
                            continue;
                        }
                        inserted.push((i, e));
                        inserted.sort_by_key(|(i, _)| *i);
                        if no_extras && let Some(docks) = planner::repair_branch(i, &inserted) {
                            for action in &docks {
                                if let Dock::Split(new, _, _) = action
                                    && *new != i
                                {
                                    self.place(&w.known[new], Placement::Float(true))?;
                                }
                            }
                            for action in docks {
                                if let Dock::Split(new, anchor, direction) = action {
                                    self.place(
                                        &w.known[&new],
                                        Placement::Dock {
                                            beside: &w.known[&anchor],
                                            direction,
                                        },
                                    )?;
                                }
                            }
                        } else if let Some((j, direction, lift)) = planner::insertion(i, &inserted)
                        {
                            self.place(
                                &w.known[&i],
                                Placement::Dock {
                                    beside: &w.known[&j],
                                    direction,
                                },
                            )?;
                            if lift && no_extras {
                                self.settle(ws)?;
                                self.focus(&w.known[&i])?;
                                self.lua(r#"hl.dsp.layout("movetoroot")"#)?;
                            }
                        } else {
                            self.place(&w.known[&i], Placement::Float(false))?;
                        }
                        if no_extras {
                            self.fix_tree(ws, &w.known, &inserted)?;
                        }
                    }
                    if no_extras && self.fix_tree(ws, &w.known, &inserted)? {
                        self.fit(ws, &w.known, &inserted)?;
                    }
                }
            }
            verify.push((ws, w.known, fresh, mon, cold, missing));
        }
        self.park(run, &mut out.diagnostics)?;
        for (ws, known, fresh, mon, cold, mut missing) in verify {
            out.addresses.extend(known.clone());
            let mut current = self.settle(ws)?;
            let misplaced: Vec<_> = fresh
                .iter()
                .filter(|i| {
                    current
                        .iter()
                        .any(|c| c.address == known[i] && c.workspace != ws)
                })
                .copied()
                .collect();
            for i in &misplaced {
                let address = &known[i];
                if let Err(e) = self
                    .place(address, Placement::Float(true))
                    .and_then(|()| self.place(address, Placement::Workspace(ws)))
                {
                    out.diagnostics
                        .push(format!("ws{ws} placement retry: {e:#}"));
                }
            }
            if !misplaced.is_empty() {
                current = self.settle(ws)?;
            }
            let desired: Vec<_> = known
                .iter()
                .map(|(i, a)| (a.as_str(), &saved[*i]))
                .collect();
            let retry = planner::verify_layout(ws, &desired, &current).retry(
                !fresh.is_empty(),
                cold,
                false,
            );
            let retried = retry != Retry::None || !misplaced.is_empty();
            if retry != Retry::None {
                self.scope(ws, mon, false)?;
                out.diagnostics
                    .push(format!("ws{ws} geometry mismatch: retrying once"));
                let tiled: Vec<_> = known
                    .iter()
                    .filter(|(i, _)| !saved[**i].floating)
                    .filter(|(_, a)| {
                        current
                            .iter()
                            .any(|c| c.address == **a && c.workspace == ws)
                    })
                    .map(|(i, _)| (*i, &saved[*i]))
                    .collect();
                if retry == Retry::Rebuild {
                    self.rebuild(ws, &known, &tiled)?;
                } else if self.fix_tree(ws, &known, &tiled)? {
                    self.fit(ws, &known, &tiled)?;
                } else if self
                    .windows()?
                    .iter()
                    .filter(|w| w.workspace == ws && !w.floating)
                    .all(|w| known.values().any(|a| *a == w.address))
                {
                    // A stuck incremental repair is only safe to rebuild when
                    // the target has no unrelated tiles.
                    self.rebuild(ws, &known, &tiled)?;
                }
                for &i in &fresh {
                    let e = &saved[i];
                    if e.floating
                        && current
                            .iter()
                            .any(|c| c.address == known[&i] && c.workspace == ws)
                    {
                        self.place(&known[&i], Placement::Float(true))?;
                        self.place(
                            &known[&i],
                            Placement::Geometry {
                                at: e.at,
                                size: e.size,
                            },
                        )?;
                    }
                }
                self.park(run, &mut out.diagnostics)?;
                current = self.settle(ws)?;
            }
            for &i in &fresh {
                if !current
                    .iter()
                    .any(|w| w.address == known[&i] && w.workspace == ws)
                {
                    state.insert(i, "failed");
                    missing += 1;
                    out.diagnostics.push(format!(
                        "ws{ws} {}: reopened window not mapped on target",
                        label(&saved[i])
                    ));
                }
            }
            let diff = planner::verify_layout(ws, &desired, &current);
            if !diff.different.is_empty() || diff.extra_tiled > 0 || missing > 0 {
                out.diagnostics.push(format!(
                    "ws{ws} layout off: {} differing, {} extra tiled, {missing} missing",
                    diff.different.len(),
                    diff.extra_tiled
                ));
            }
            out.off += diff.different.len();
            out.layout.insert(ws, layout(&diff, missing, retried));
        }
        Ok(())
    }
    fn restore_classes(
        &self,
        saved: &[Window],
        groups: &[ClassGroup],
        launches: &BTreeMap<usize, Launch>,
        monitors: &[Monitor],
        run: &mut Run,
        log: &mut Vec<String>,
    ) -> Result<()> {
        use std::{
            thread,
            time::{Duration, Instant},
        };
        for group in groups {
            let first = &saved[group.members[0]];
            let mon = monitors.iter().find(|m| {
                m.name == first.monitor_name
                    || (first.monitor_name.is_empty() && m.id == first.monitor)
            });
            self.scope(first.workspace, mon.map(|m| m.name.as_str()), true)?;
            let mut seen: BTreeSet<_> = self.windows()?.into_iter().map(|w| w.address).collect();
            let mut found = Vec::new();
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
    /// Best effort after a failed thaw: windows we identified go to their saved
    /// workspace, anything else we launched is parked as a stray. Never touches
    /// windows that existed before the thaw.
    fn salvage(&self, run: &mut Run, log: &mut Vec<String>) {
        let live = match self.windows() {
            Ok(live) => live,
            Err(e) => {
                log.push(format!("cleanup: listing windows: {e:#}"));
                return;
            }
        };
        let mut moved = 0;
        for w in &live {
            let Some(&ws) = run.placed.get(&w.address) else {
                continue;
            };
            if w.workspace == ws {
                continue;
            }
            match self.place(&w.address, Placement::Workspace(ws)) {
                Ok(()) => moved += 1,
                Err(e) => log.push(format!("cleanup {}: {e:#}", w.address)),
            }
        }
        for addr in run.placed.keys() {
            run.owned.pick(addr);
        }
        if let Err(e) = self.park(run, log) {
            log.push(format!("cleanup: parking strays: {e:#}"));
        }
        let left = self.windows().map_or(0, |now| {
            now.iter()
                .filter(|w| w.workspace == run.stage && run.placed.contains_key(&w.address))
                .count()
        });
        log.push(format!(
            "cleanup: moved {moved} identified windows to their workspaces; {left} left on staging ws{}",
            run.stage
        ));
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
    fn fix_tree(
        &self,
        ws: i32,
        known: &BTreeMap<usize, String>,
        tiled: &[(usize, &Window)],
    ) -> Result<bool> {
        for _ in 0..10 {
            let current = self.settle(ws)?;
            let live: Vec<_> = tiled
                .iter()
                .filter_map(|(i, _)| {
                    current
                        .iter()
                        .find(|c| c.workspace == ws && c.address == known[i] && !c.floating)
                        .map(|w| (*i, w))
                })
                .collect();
            let (i, op) = match planner::split_repair(tiled, &live) {
                SplitRepair::Exact => return Ok(true),
                SplitRepair::Stuck => return Ok(false),
                SplitRepair::Toggle(i) => (i, "togglesplit"),
                SplitRepair::Swap(i) => (i, "swapsplit"),
            };
            self.focus(&known[&i])?;
            self.lua(&format!(r#"hl.dsp.layout("{op}")"#))?;
        }
        Ok(false)
    }
    fn rebuild(
        &self,
        ws: i32,
        known: &BTreeMap<usize, String>,
        tiled: &[(usize, &Window)],
    ) -> Result<()> {
        for &(i, _) in tiled {
            self.place(&known[&i], Placement::Float(true))?;
        }
        for action in planner::tile(tiled) {
            match action {
                Dock::Root(i) => self.place(&known[&i], Placement::Float(false))?,
                Dock::Split(i, j, direction) => self.place(
                    &known[&i],
                    Placement::Dock {
                        beside: &known[&j],
                        direction,
                    },
                )?,
            }
        }
        self.fit(ws, known, tiled)
    }
    fn fit(
        &self,
        ws: i32,
        known: &BTreeMap<usize, String>,
        tiled: &[(usize, &Window)],
    ) -> Result<()> {
        let mut previous = None;
        for _ in 0..8 {
            let current = self.settle(ws)?;
            let mut diff = vec![];
            for &(i, e) in tiled {
                if let Some(c) = current.iter().find(|c| c.address == known[&i])
                    && c.size != e.size
                {
                    diff.push((c, e));
                }
            }
            let error = diff
                .iter()
                .flat_map(|(c, e)| c.size.into_iter().zip(e.size))
                .map(|(a, b)| u64::from(a.abs_diff(b)))
                .sum::<u64>();
            if diff.is_empty() || previous.is_some_and(|p| p <= error) {
                break;
            }
            previous = Some(error);
            // One resize changes neighboring windows too. Re-read before the next resize.
            for (old, e) in diff {
                if self
                    .windows()?
                    .iter()
                    .any(|c| c.address == old.address && c.size != e.size)
                {
                    self.place(&old.address, Placement::Resize(e.size))?;
                }
            }
        }
        Ok(())
    }
}
fn binding(w: &Window) -> Option<Value> {
    Some(
        json!({"address":w.address,"pid":w.pid,"process":apps::valid_proc_key(w.pid)?,"class":w.class}),
    )
}
fn layout(diff: &planner::LayoutDiff, missing: usize, retried: bool) -> Value {
    json!({"state":if diff.different.is_empty()&&diff.extra_tiled==0&&missing==0 {"exact"} else {"off"},"retried":retried,"different":diff.different.len(),"extra_tiled":diff.extra_tiled,"missing":missing})
}
