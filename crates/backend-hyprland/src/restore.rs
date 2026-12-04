use crate::{Hyprland, hypr::quote};
use anyhow::{Context, Result};
use freeze_thaw_core::{
    backend::{Backend, Placement},
    model::{Monitor, Window},
    planner::{self, Action, Dock},
    status::label,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default)]
pub struct Outcome {
    pub reopened: usize,
    pub open: usize,
    pub failed: usize,
    pub off: usize,
    pub items: Vec<Value>,
    pub diagnostics: Vec<String>,
}
#[derive(Default)]
struct Work {
    known: BTreeMap<usize, String>,
    launch: Vec<usize>,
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
        let existing = self.windows()?;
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
            let on = self.query::<Value>("getoption animations:enabled")?["bool"]
                .as_bool()
                .context("unknown Hyprland animations option")?;
            let mut animation = Animation { h: self, on };
            if on {
                self.animation(false)?;
            }
            let result = self.restore_work(saved, work, &monitors, &mut state, &mut out);
            let view = self.return_views(&monitors, focus.as_deref());
            let animations = animation.restore();
            result?;
            view?;
            animations?;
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
    ) -> Result<()> {
        for (ws, mut w) in work {
            if w.launch.is_empty() {
                continue;
            }
            let first = &saved[w.launch[0]];
            let mon = monitors
                .iter()
                .find(|m| m.name == first.monitor_name)
                .or_else(|| monitors.iter().find(|m| m.id == first.monitor))
                .map(|m| m.name.as_str());
            let has_unrelated = self
                .windows()?
                .iter()
                .any(|c| c.workspace == ws && !w.known.values().any(|a| a == &c.address));
            let mut fresh = BTreeSet::new();
            for i in w.launch {
                let e = &saved[i];
                self.scope(ws, mon, !has_unrelated)?;
                match self.launch(e) {
                    Ok(Some(c)) => {
                        self.place(&c.address, Placement::Float(true))?;
                        if c.workspace != ws {
                            self.scope(ws, mon, false)?;
                            self.place(&c.address, Placement::Workspace(ws))?;
                        }
                        fresh.insert(i);
                        w.known.insert(i, c.address);
                        state.insert(i, "reopened");
                    }
                    Ok(None) => out.diagnostics.push(format!(
                        "ws{ws} {}: no confidently identified window",
                        label(e)
                    )),
                    Err(err) => out
                        .diagnostics
                        .push(format!("ws{ws} {}: {err:#}", label(e))),
                }
            }
            if fresh.is_empty() {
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
                    for &(i, _) in &tiled {
                        self.place(&w.known[&i], Placement::Float(true))?;
                    }
                    for action in planner::tile(&tiled) {
                        match action {
                            Dock::Root(i) => self.place(&w.known[&i], Placement::Float(false))?,
                            Dock::Split(i, j, direction) => self.place(
                                &w.known[&i],
                                Placement::Dock {
                                    beside: &w.known[&j],
                                    direction,
                                },
                            )?,
                        }
                    }
                    self.fit(ws, &w.known, &tiled)?;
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
            let final_windows = self.settle(ws)?;
            for (i, addr) in &w.known {
                let e = &saved[*i];
                let actual = final_windows.iter().find(|c| &c.address == addr);
                if !actual.is_some_and(|c| {
                    c.workspace == ws
                        && c.floating == e.floating
                        && c.at == e.at
                        && c.size == e.size
                }) {
                    out.off += 1;
                    out.diagnostics.push(format!(
                        "ws{ws} {}: wanted {:?} {:?} floating={}; observed {:?}",
                        label(e),
                        e.at,
                        e.size,
                        e.floating,
                        actual.map(|c| (c.workspace, c.at, c.size, c.floating))
                    ));
                }
            }
        }
        Ok(())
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
