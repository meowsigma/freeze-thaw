use crate::{
    Hyprland, apps,
    browsers::{self, Launches},
    hypr::quote,
};
use anyhow::{Context, Result};
use freeze_thaw_core::{
    backend::{Backend, Placement},
    model::{Monitor, Window},
    planner::{self, Action, Dock, Retry},
    status::label,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
};

#[derive(Debug, Default)]
pub struct Outcome {
    pub reopened: usize,
    pub open: usize,
    pub failed: usize,
    pub off: usize,
    pub items: Vec<Value>,
    pub layout: BTreeMap<i32, Value>,
    pub diagnostics: Vec<String>,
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
        let mut existing = self.windows()?;
        browsers::add_identities(&mut existing);
        let mut work = BTreeMap::<i32, Work>::new();
        let mut state = BTreeMap::new();
        for action in planner::plan(saved, &existing, scope) {
            match action {
                Action::Keep(n, j) => {
                    work.entry(saved[n].workspace)
                        .or_default()
                        .known
                        .insert(n, existing[j].address.clone());
                    state.insert(n, "open");
                }
                Action::Elsewhere(n) => {
                    work.entry(saved[n].workspace).or_default();
                    state.insert(n, "elsewhere");
                }
                Action::Launch(n) => {
                    work.entry(saved[n].workspace).or_default().launch.push(n);
                    state.insert(n, "failed");
                }
            }
        }
        let mut out = Outcome::default();
        if work.values().any(|w| !w.launch.is_empty()) {
            let monitors = self.monitors()?;
            let focus = self.focus_before()?;
            let occupied: Vec<_> = existing.iter().map(|w| w.workspace).collect();
            let targets: Vec<_> = work.keys().copied().chain(scope.iter().copied()).collect();
            let chosen = env::var("WL_STRAY_WS")
                .ok()
                .map(|s| s.parse::<i32>())
                .transpose()
                .context("WL_STRAY_WS must be a positive workspace number")?;
            let stage = planner::stray_workspace(&occupied, &targets, chosen)
                .context("WL_STRAY_WS is occupied, invalid, or among restored workspaces")?;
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
                browser_indices: BTreeSet::new(),
            };
            let result = (|| {
                let need: Vec<_> = work
                    .values()
                    .flat_map(|w| w.launch.iter().copied())
                    .filter(|i| browsers::profile(&saved[*i], false).is_some())
                    .collect();
                run.browser_indices.extend(need.iter().copied());
                run.browsers = browsers::restore_browsers(
                    self,
                    saved,
                    &need,
                    stage,
                    &mut run.owned,
                    &mut out.diagnostics,
                )?;
                self.park(&mut run, &mut out.diagnostics)?;
                self.restore_work(saved, work, &monitors, &mut state, &mut out, &mut run)
            })();
            let view = self.return_views(&monitors, focus.as_deref());
            let animations = animation.restore();
            result?;
            view?;
            animations?;
        } else {
            for (ws, w) in &work {
                let desired: Vec<_> = w
                    .known
                    .iter()
                    .map(|(i, a)| (a.as_str(), &saved[*i]))
                    .collect();
                let diff = planner::verify_layout(*ws, &desired, &existing);
                out.off += diff.different.len();
                out.layout.insert(*ws, layout(&diff, 0, false));
            }
        }
        for (i, s) in state {
            match s {
                "reopened" => out.reopened += 1,
                "failed" => out.failed += 1,
                _ => out.open += 1,
            }
            out.items
                .push(json!({"name":label(&saved[i]),"ws":saved[i].workspace,"state":s}));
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
    fn restore_work(
        &self,
        saved: &[Window],
        work: BTreeMap<i32, Work>,
        monitors: &[Monitor],
        state: &mut BTreeMap<usize, &str>,
        out: &mut Outcome,
        run: &mut Run,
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
            let cold = w.known.is_empty() && !has_unrelated;
            let mut fresh = BTreeSet::new();
            let mut missing = 0;
            for i in w.launch {
                let e = &saved[i];
                let found = if run.browser_indices.contains(&i) {
                    Ok(run.browsers.remove(&i))
                } else {
                    self.scope(ws, mon, !has_unrelated)?;
                    apps::launch(self, e, &mut run.owned)
                };
                match found {
                    Ok(Some(c)) => {
                        self.place(&c.address, Placement::Float(true))?;
                        if c.workspace != ws {
                            self.scope(ws, mon, !has_unrelated)?;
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
                // Rebuild only a wholly owned tiled set. Unrelated tiles never get floated,
                // moved or targeted, even if their presence means a partial geometry match.
                let tiled: Vec<_> = w
                    .known
                    .keys()
                    .filter(|&&i| !saved[i].floating)
                    .map(|&i| (i, &saved[i]))
                    .collect();
                if no_extras {
                    self.rebuild(ws, &w.known, &tiled)?;
                } else {
                    let mut inserted: Vec<_> = tiled
                        .iter()
                        .copied()
                        .filter(|(i, _)| !fresh.contains(i))
                        .filter(|(i, _)| {
                            current
                                .iter()
                                .any(|c| c.address == w.known[i] && !c.floating)
                        })
                        .collect();
                    for &(i, e) in &tiled {
                        if !fresh.contains(&i) {
                            continue;
                        }
                        if let Some((j, direction)) = planner::neighbor(e, &inserted) {
                            self.place(
                                &w.known[&i],
                                Placement::Dock {
                                    beside: &w.known[&j],
                                    direction,
                                },
                            )?;
                        } else {
                            self.place(&w.known[&i], Placement::Float(false))?;
                        }
                        inserted.push((i, e));
                    }
                }
            }
            verify.push((ws, w.known, fresh, mon, cold, missing));
        }
        self.park(run, &mut out.diagnostics)?;
        for (ws, known, fresh, mon, cold, missing) in verify {
            let desired: Vec<_> = known
                .iter()
                .map(|(i, a)| (a.as_str(), &saved[*i]))
                .collect();
            let current = self.settle(ws)?;
            let mut diff = planner::verify_layout(ws, &desired, &current);
            let retry = diff.retry(!fresh.is_empty(), cold, false);
            let retried = retry != Retry::None;
            if retried {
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
                } else {
                    let observed: Vec<_> = tiled
                        .iter()
                        .filter_map(|(i, _)| {
                            Some((
                                *i,
                                current
                                    .iter()
                                    .find(|c| c.address == known[i] && !c.floating)?,
                            ))
                        })
                        .collect();
                    if planner::tile(&tiled) == planner::tile(&observed) {
                        self.fit(ws, &known, &tiled)?;
                    }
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
                diff = planner::verify_layout(ws, &desired, &self.settle(ws)?);
            }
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
    fn park(&self, run: &mut Run, log: &mut Vec<String>) -> Result<()> {
        let current = self.windows()?;
        // Avoid sending any windows into a workspace that gained a concurrent unrelated client.
        let safe = current
            .iter()
            .filter(|c| c.workspace == run.stage)
            .all(|c| run.owned.owns(c) || run.browsers.values().any(|b| b.address == c.address));
        for w in &current {
            if !run.owned.owns(w) {
                continue;
            }
            if w.workspace != run.stage {
                anyhow::ensure!(
                    safe,
                    "stray workspace {} gained an unrelated client",
                    run.stage
                );
                self.place(&w.address, Placement::Workspace(run.stage))?;
            }
            if run.owned.parked.insert(w.address.clone()) {
                log.push(format!(
                    "stray {} parked on workspace {} (follow=false)",
                    w.address, run.stage
                ));
            }
        }
        Ok(())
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
fn layout(diff: &planner::LayoutDiff, missing: usize, retried: bool) -> Value {
    json!({"state":if diff.different.is_empty()&&diff.extra_tiled==0&&missing==0 {"exact"} else {"off"},"retried":retried,"different":diff.different.len(),"extra_tiled":diff.extra_tiled,"missing":missing})
}
