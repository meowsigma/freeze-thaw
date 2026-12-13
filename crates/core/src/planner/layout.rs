use super::{Direction, Window, end};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub at: [i32; 2],
    pub size: [i32; 2],
}
impl Rect {
    pub fn of(w: &Window) -> Self {
        Self {
            at: w.at,
            size: w.size,
        }
    }
    fn bounds(items: &[(usize, &Window)]) -> Option<Self> {
        let mut rect = Self::of(items.first()?.1);
        for a in 0..2 {
            rect.at[a] = items.iter().map(|(_, w)| w.at[a]).min()?;
            rect.size[a] = (items.iter().map(|(_, w)| end(w, a)).max()? - i64::from(rect.at[a]))
                .try_into()
                .ok()?;
        }
        Some(rect)
    }
}
#[derive(Clone, Debug)]
pub struct Seam {
    pub anchor: usize,
    pub child: usize,
    pub direction: Direction,
    pub anchor_rect: Rect,
    pub child_rect: Rect,
}
impl Seam {
    pub fn axis(&self) -> usize {
        usize::from(matches!(self.direction, Direction::Up | Direction::Down))
    }
    // Keep the ratio rational; convert to pixels only after measuring the live gutter.
    pub fn child_span(&self, available: i64) -> Option<i32> {
        let a = self.axis();
        let n = i64::from(self.child_rect.size[a]);
        let d = n + i64::from(self.anchor_rect.size[a]);
        if !(2..=i64::from(i32::MAX)).contains(&available) || n <= 0 || d <= n {
            return None;
        }
        let span = (available * n + d / 2) / d;
        (0 < span && span < available).then_some(span as i32)
    }
}
#[derive(Clone, Debug, Default)]
pub struct Reconstruction {
    pub initial: BTreeMap<usize, Rect>,
    pub seams: Vec<Seam>,
}

/// Each initial tile must already occupy its collapsed subtree. Never remove
/// retained leaves to manufacture a missing parent in a warm workspace.
pub fn reconstruct(items: &[(usize, &Window)], fresh: &BTreeSet<usize>) -> Option<Reconstruction> {
    reconstruct_for(items, fresh, &BTreeMap::new())
}
pub fn reconstruct_for(
    items: &[(usize, &Window)],
    fresh: &BTreeSet<usize>,
    live: &BTreeMap<usize, Rect>,
) -> Option<Reconstruction> {
    if items.is_empty()
        || items.len() > 128
        || items
            .iter()
            .any(|(_, w)| w.floating || w.size.iter().any(|&v| v <= 0))
        || items.iter().map(|x| x.0).collect::<BTreeSet<_>>().len() != items.len()
    {
        return None;
    }
    let mut plan = Reconstruction::default();
    visit(&mut items.to_vec(), fresh, &mut plan, live, &mut 1024usize)?;
    Some(plan)
}
fn visit(
    items: &mut [(usize, &Window)],
    fresh: &BTreeSet<usize>,
    plan: &mut Reconstruction,
    live: &BTreeMap<usize, Rect>,
    budget: &mut usize,
) -> Option<()> {
    *budget = budget.checked_sub(1)?;
    let parent = Rect::bounds(items)?;
    // A retained rectangle may span fresh descendants, but never two retained branches.
    let mut retained_ids = items
        .iter()
        .filter(|(i, _)| !fresh.contains(i))
        .map(|(i, _)| *i);
    if let Some(id) = retained_ids.next()
        && retained_ids.next().is_none()
        && live.get(&id).is_some_and(|r| *r != parent)
    {
        return None;
    }
    if items.len() == 1 {
        plan.initial.insert(items[0].0, parent);
        return Some(());
    }
    // Prefer near-half cuts along the longer dimension. Both children must
    // render the full transverse span, all the way down to the saved leaves.
    let first = usize::from(parent.size[1] > parent.size[0]);
    for a in [first, 1 - first] {
        items.sort_by_key(|(_, w)| (w.at[a], w.at[1 - a]));
        let mut cuts = vec![];
        for i in 1..items.len() {
            let l = Rect::bounds(&items[..i])?;
            let r = Rect::bounds(&items[i..])?;
            if i64::from(l.at[a]) + i64::from(l.size[a]) <= i64::from(r.at[a])
                && l.at[1 - a] == r.at[1 - a]
                && l.size[1 - a] == r.size[1 - a]
            {
                cuts.push((l.size[a].abs_diff(r.size[a]), i, l, r));
            }
        }
        cuts.sort_by_key(|c| c.0);
        for (_, i, l, r) in cuts {
            if *budget == 0 {
                return None;
            }
            let mut trial = items.to_vec();
            let (left, right) = trial.split_at_mut(i);
            let retained =
                |xs: &[(usize, &Window)]| xs.iter().filter(|(id, _)| !fresh.contains(id)).count();
            let (nl, nr) = (retained(left), retained(right));
            let at = plan.seams.len();
            if nl + nr > 1 && (nl == 0 || nr == 0) {
                continue;
            }
            // Once a collapsed subtree has one retained anchor, its live bounds
            // were checked above. Below this seam only future (split) bounds apply.
            let vacant = BTreeMap::new();
            let live = if nl + nr == 1 { &vacant } else { live };
            let previous = plan.clone();
            if visit(left, fresh, plan, live, budget).is_none()
                || visit(right, fresh, plan, live, budget).is_none()
            {
                *plan = previous;
                continue;
            }
            if nl > 0 && nr > 0 {
                return Some(());
            }

            let root = |xs: &[(usize, &Window)]| {
                xs.iter()
                    .find(|(id, _)| plan.initial.contains_key(id))
                    .map(|x| x.0)
            };
            let (x, y) = (root(left)?, root(right)?);
            let (anchor, child, anchor_rect, child_rect, direction) = if nr > 0 {
                (
                    y,
                    x,
                    r,
                    l,
                    if a == 0 {
                        Direction::Left
                    } else {
                        Direction::Up
                    },
                )
            } else {
                (
                    x,
                    y,
                    l,
                    r,
                    if a == 0 {
                        Direction::Right
                    } else {
                        Direction::Down
                    },
                )
            };
            plan.initial.remove(&child);
            plan.initial.insert(anchor, parent);
            plan.seams.insert(
                at,
                Seam {
                    anchor,
                    child,
                    anchor_rect,
                    child_rect,
                    direction,
                },
            );
            return Some(());
        }
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    fn tile(x: i32, y: i32, w: i32, h: i32) -> Window {
        Window {
            at: [x, y],
            size: [w, h],
            ..Default::default()
        }
    }
    #[test]
    fn audited_grids_render_parent_before_children() {
        for grid in [
            vec![
                tile(0, 0, 466, 509),
                tile(480, 0, 461, 509),
                tile(955, 0, 941, 509),
                tile(0, 523, 466, 509),
                tile(480, 523, 461, 509),
                tile(955, 523, 941, 509),
            ],
            vec![
                tile(0, 0, 941, 1032),
                tile(955, 0, 941, 250),
                tile(955, 264, 941, 245),
                tile(955, 523, 941, 509),
            ],
        ] {
            let rows: Vec<_> = grid.iter().enumerate().collect();
            let plan = reconstruct(&rows, &(0..grid.len()).collect()).unwrap();
            let mut live = plan.initial;
            assert_eq!(live[&0].size, [1896, 1032]);
            assert_eq!(plan.seams[0].child_rect.size[0], 941);
            for s in plan.seams {
                let a = s.axis();
                let parent = live[&s.anchor];
                assert_eq!(
                    s.child_span(i64::from(parent.size[a]) - 14),
                    Some(s.child_rect.size[a])
                );
                assert_eq!(parent.at, s.anchor_rect.at);
                assert_eq!(
                    parent.at[a] + parent.size[a],
                    s.child_rect.at[a] + s.child_rect.size[a]
                );
                live.insert(s.anchor, s.anchor_rect);
                live.insert(s.child, s.child_rect);
            }
            for (i, w) in rows {
                assert_eq!(live[&i], Rect::of(w));
            }
        }
    }
    #[test]
    fn connector_beats_numeric_monitor_and_slot_must_match() {
        let mut saved = tile(0, 0, 300, 400);
        saved.monitor_name = "DP-1".into();
        saved.workspace = 1;
        let mut live = saved.clone();
        live.address = "0x1".into();
        live.monitor = 5;
        let check =
            |w: Window| crate::planner::verify_layout(1, &[("0x1", &saved)], &[w]).different;
        assert!(check(live.clone()).is_empty());
        live.monitor_name = "DP-2".into();
        assert_eq!(check(live.clone()), [0]);
        live.monitor_name = "DP-1".into();
        live.address = "0x2".into();
        assert_eq!(check(live), [0]);
    }
    #[test]
    fn warm_retained_topology_selects_an_alternative_axis() {
        let tiles = [
            tile(0, 0, 100, 45),
            tile(110, 0, 100, 45),
            tile(0, 55, 100, 45),
            tile(110, 55, 100, 45),
        ];
        let rows: Vec<_> = tiles.iter().enumerate().collect();
        let live = BTreeMap::from([
            (
                0,
                Rect {
                    at: [0, 0],
                    size: [210, 45],
                },
            ),
            (
                2,
                Rect {
                    at: [0, 55],
                    size: [210, 45],
                },
            ),
        ]);
        let plan = reconstruct_for(&rows, &BTreeSet::from([1, 3]), &live).unwrap();
        assert_eq!(plan.initial, live);
        assert_eq!(plan.seams.len(), 2);
        let mut incompatible = live;
        incompatible.get_mut(&0).unwrap().size[0] -= 1;
        assert!(reconstruct_for(&rows, &BTreeSet::from([1, 3]), &incompatible).is_none());
    }
    #[test]
    fn warm_reverse_split_and_invalid_geometry() {
        let l = tile(-100, 0, 30, 80);
        let r = tile(-60, 0, 60, 80);
        let items = [(0, &l), (1, &r)];
        let plan = reconstruct(&items, &BTreeSet::from([0])).unwrap();
        assert_eq!(plan.seams[0].direction, Direction::Left);
        assert_eq!(plan.seams[0].child_span(90), Some(30));
        assert!(
            reconstruct(&items, &BTreeSet::new())
                .unwrap()
                .seams
                .is_empty()
        );
        assert!(reconstruct(&[(0, &l), (1, &l)], &BTreeSet::new()).is_none());
    }
}
