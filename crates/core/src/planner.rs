pub mod layout;
use crate::{
    matching::pair,
    model::{Window, launchable},
};

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Keep(usize, usize),
    Elsewhere(usize),
    Launch(usize),
}
pub fn plan(saved: &[Window], live: &[Window], scope: &[i32]) -> Vec<Action> {
    let matches = pair(saved, live);
    saved
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            e.workspace > 0 && launchable(e) && (scope.is_empty() || scope.contains(&e.workspace))
        })
        .map(|(n, e)| match matches[n] {
            Some(j) if e.workspace == live[j].workspace => Action::Keep(n, j),
            Some(_) => Action::Elsewhere(n),
            None => Action::Launch(n),
        })
        .collect()
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Right,
    Down,
    Left,
    Up,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Dock {
    Root(usize),
    Split(usize, usize, Direction),
}
enum Tree {
    Leaf(usize),
    Split(Direction, Box<Tree>, Box<Tree>),
}
impl Tree {
    fn first(&self) -> usize {
        match self {
            Self::Leaf(i) => *i,
            Self::Split(_, a, _) => a.first(),
        }
    }
    fn emit(&self, out: &mut Vec<Dock>) {
        if let Self::Split(d, a, b) = self {
            out.push(Dock::Split(b.first(), a.first(), *d));
            a.emit(out);
            b.emit(out);
        }
    }
}
fn end(w: &Window, axis: usize) -> i64 {
    i64::from(w.at[axis]) + i64::from(w.size[axis])
}
fn tree(items: &mut [(usize, &Window)]) -> Tree {
    if items.len() == 1 {
        return Tree::Leaf(items[0].0);
    }
    let span = |a| {
        items.iter().map(|(_, w)| end(w, a)).max().unwrap()
            - i64::from(items.iter().map(|(_, w)| w.at[a]).min().unwrap())
    };
    let axes = if span(0) >= span(1) { [0, 1] } else { [1, 0] };
    for a in axes {
        items.sort_by_key(|(_, w)| (w.at[a], w.at[1 - a]));
        let mut high = i64::MIN;
        for i in 1..items.len() {
            high = high.max(end(items[i - 1].1, a));
            if high <= i64::from(items[i].1.at[a]) + 4 {
                let (l, r) = items.split_at_mut(i);
                return Tree::Split(
                    if a == 0 {
                        Direction::Right
                    } else {
                        Direction::Down
                    },
                    Box::new(tree(l)),
                    Box::new(tree(r)),
                );
            }
        }
    }
    items.sort_by_key(|(_, w)| w.at);
    let (l, r) = items.split_at_mut(1);
    Tree::Split(Direction::Right, Box::new(tree(l)), Box::new(tree(r)))
}
pub fn tile(items: &[(usize, &Window)]) -> Vec<Dock> {
    if items.is_empty() {
        return vec![];
    }
    let tree = tree(&mut items.to_vec());
    let mut out = vec![Dock::Root(tree.first())];
    tree.emit(&mut out);
    out
}
pub fn neighbor(e: &Window, candidates: &[(usize, &Window)]) -> Option<(usize, Direction)> {
    let center = |w: &Window, a: usize| 2 * i64::from(w.at[a]) + i64::from(w.size[a]);
    candidates
        .iter()
        .filter(|(_, w)| !w.floating)
        .map(|(i, w)| {
            let dx = center(e, 0) - center(w, 0);
            let dy = center(e, 1) - center(w, 1);
            let d = if dx.abs() >= dy.abs() {
                if dx >= 0 {
                    Direction::Right
                } else {
                    Direction::Left
                }
            } else if dy >= 0 {
                Direction::Down
            } else {
                Direction::Up
            };
            (dx.abs() + dy.abs(), *i, d)
        })
        .min_by_key(|(dist, _, _)| *dist)
        .map(|(_, i, d)| (i, d))
}

/// Choose an empty normal workspace, excluding the three primary workspaces.
pub fn stray_workspace(occupied: &[i32], restoring: &[i32], requested: Option<i32>) -> Option<i32> {
    let available =
        |i: &i32| (4..i32::MAX).contains(i) && !occupied.contains(i) && !restoring.contains(i);
    requested
        .filter(available)
        .or_else(|| (4..i32::MAX).find(available))
}
#[derive(Debug, PartialEq, Eq)]
pub enum Retry {
    None,
    Rebuild,
    Adjust,
}
#[derive(Debug)]
pub struct LayoutDiff {
    pub different: Vec<usize>,
    pub extra_tiled: usize,
}
impl LayoutDiff {
    pub fn retry(&self, new_windows: bool, cold: bool, retried: bool) -> Retry {
        if self.different.is_empty() || self.extra_tiled != 0 || !new_windows || retried {
            Retry::None
        } else if cold {
            Retry::Rebuild
        } else {
            Retry::Adjust
        }
    }
}
pub fn verify_layout(ws: i32, wanted: &[(&str, &Window)], actual: &[Window]) -> LayoutDiff {
    let differs = |(addr, w): &(&str, &Window)| {
        !actual.iter().any(|c| {
            c.address == *addr
                && c.workspace == ws
                && (if w.monitor_name.is_empty() {
                    w.monitor < 0 || c.monitor == w.monitor
                } else {
                    c.monitor_name == w.monitor_name
                })
                && c.at == w.at
                && c.size == w.size
                && c.floating == w.floating
        })
    };
    LayoutDiff {
        different: wanted
            .iter()
            .enumerate()
            .filter(|(_, w)| differs(w))
            .map(|(i, _)| i)
            .collect(),
        extra_tiled: actual
            .iter()
            .filter(|c| {
                c.workspace == ws && !c.floating && !wanted.iter().any(|(a, _)| *a == c.address)
            })
            .count(),
    }
}

impl Direction {
    fn opposite(self) -> Self {
        match self {
            Self::Right => Self::Left,
            Self::Left => Self::Right,
            Self::Down => Self::Up,
            Self::Up => Self::Down,
        }
    }
}
impl Tree {
    fn leaves(&self, out: &mut Vec<usize>) {
        match self {
            Self::Leaf(i) => out.push(*i),
            Self::Split(_, a, b) => {
                a.leaves(out);
                b.leaves(out);
            }
        }
    }
    fn leaf_ids(&self) -> Vec<usize> {
        let mut ids = vec![];
        self.leaves(&mut ids);
        ids
    }
    fn shallow(&self, depth: usize) -> (usize, usize) {
        match self {
            Self::Leaf(i) => (depth, *i),
            Self::Split(_, a, b) => a.shallow(depth + 1).min(b.shallow(depth + 1)),
        }
    }
    fn parent_of(&self, needle: usize) -> Option<(&Tree, Direction, bool)> {
        let Self::Split(d, a, b) = self else {
            return None;
        };
        if matches!(**a, Self::Leaf(i) if i == needle) {
            Some((b, d.opposite(), true))
        } else if matches!(**b, Self::Leaf(i) if i == needle) {
            Some((a, *d, true))
        } else {
            a.parent_of(needle)
                .or_else(|| b.parent_of(needle))
                .map(|(t, d, _)| (t, d, false))
        }
    }
}

/// Insert beside the saved sibling, not the globally closest retained tile.
/// A collapsed root with a subtree sibling also needs Hyprland's movetoroot.
pub fn insertion(i: usize, items: &[(usize, &Window)]) -> Option<(usize, Direction, bool)> {
    if items.len() < 2 {
        return None;
    }
    let desired = tree(&mut items.to_vec());
    let (sibling, dir, root) = desired.parent_of(i)?;
    let lift = root && matches!(sibling, Tree::Split(..));
    if lift {
        return Some((sibling.shallow(0).1, dir, true));
    }
    let rect = |id| {
        items
            .iter()
            .find(|(n, _)| *n == id)
            .map(|(_, w)| *w)
            .unwrap()
    };
    let current = rect(i);
    let dist = |id| {
        let other = rect(id);
        (0..2)
            .map(|a| {
                let d = 2 * (i128::from(current.at[a]) - i128::from(other.at[a]))
                    + i128::from(current.size[a])
                    - i128::from(other.size[a]);
                d * d
            })
            .sum::<i128>()
    };
    Some((
        sibling.leaf_ids().into_iter().min_by_key(|&id| dist(id))?,
        dir,
        false,
    ))
}

#[derive(Debug, PartialEq, Eq)]
pub enum SplitRepair {
    Exact,
    Toggle(usize),
    Swap(usize),
    Stuck,
}

/// Find the first saved split that differs from live geometry. A layout
/// dispatcher only addresses a tile's parent, so require a leaf at this split.
pub fn split_repair(wanted: &[(usize, &Window)], live: &[(usize, &Window)]) -> SplitRepair {
    use SplitRepair::*;
    if wanted.len() <= 1 {
        return Exact;
    }
    if wanted.len() != live.len() {
        return Stuck;
    }
    let bbox = |ids: &[usize]| -> Option<([i64; 2], [i64; 2])> {
        let mut lo = [i64::MAX; 2];
        let mut hi = [i64::MIN; 2];
        for id in ids {
            let (_, w) = live.iter().find(|(i, _)| i == id)?;
            for axis in 0..2 {
                lo[axis] = lo[axis].min(w.at[axis].into());
                hi[axis] = hi[axis].max(end(w, axis));
            }
        }
        Some((lo, hi))
    };
    fn repair(
        node: &Tree,
        bbox: &impl Fn(&[usize]) -> Option<([i64; 2], [i64; 2])>,
    ) -> SplitRepair {
        let Tree::Split(dir, a, b) = node else {
            return Exact;
        };
        let (Some((al, ah)), Some((bl, bh))) = (bbox(&a.leaf_ids()), bbox(&b.leaf_ids())) else {
            return Stuck;
        };
        let (current, reversed) = if ah[0] <= bl[0] + 4 {
            (Direction::Right, false)
        } else if bh[0] <= al[0] + 4 {
            (Direction::Right, true)
        } else if ah[1] <= bl[1] + 4 {
            (Direction::Down, false)
        } else if bh[1] <= al[1] + 4 {
            (Direction::Down, true)
        } else {
            return Stuck;
        };
        if *dir != current || reversed {
            let leaf = match (&**a, &**b) {
                (Tree::Leaf(i), _) | (_, Tree::Leaf(i)) => *i,
                _ => return Stuck,
            };
            return if *dir != current {
                Toggle(leaf)
            } else {
                Swap(leaf)
            };
        }
        match repair(a, bbox) {
            Exact => repair(b, bbox),
            other => other,
        }
    }
    repair(&tree(&mut wanted.to_vec()), &bbox)
}

/// Rebuild only the fresh tile's collapsed parent, preserving one retained
/// anchor in that branch. Siblings outside this parent are never re-tiled.
pub fn repair_branch(fresh: usize, items: &[(usize, &Window)]) -> Option<Vec<Dock>> {
    if items.len() < 3 {
        return None;
    }
    let full = tree(&mut items.to_vec());
    let (sibling, _, root) = full.parent_of(fresh)?;
    if root || matches!(sibling, Tree::Leaf(_)) {
        return None;
    }
    let anchor = sibling.shallow(0).1;
    let mut members = sibling.leaf_ids();
    members.push(fresh);
    let mut selected: Vec<_> = items
        .iter()
        .copied()
        .filter(|(i, _)| members.contains(i))
        .collect();
    let branch = tree(&mut selected);
    fn emit(t: &Tree, anchor: usize, out: &mut Vec<Dock>) {
        if let Tree::Split(d, a, b) = t {
            if a.leaf_ids().contains(&anchor) {
                let other = b.first();
                out.push(Dock::Split(other, anchor, *d));
                emit(a, anchor, out);
                emit(b, other, out);
            } else {
                let other = a.first();
                out.push(Dock::Split(other, anchor, d.opposite()));
                emit(b, anchor, out);
                emit(a, other, out);
            }
        }
    }
    let mut docks = Vec::new();
    emit(&branch, anchor, &mut docks);
    Some(docks)
}

#[cfg(test)]
mod warm_tests {
    use super::*;
    fn rect(at: [i32; 2], size: [i32; 2]) -> Window {
        Window {
            at,
            size,
            ..Window::default()
        }
    }
    #[test]
    fn collapsed_nested_branch_does_not_touch_outer_tile() {
        let a = rect([12, 12], [977, 605]);
        let b = rect([12, 631], [473, 413]);
        let c = rect([499, 631], [490, 413]);
        let d = rect([1003, 12], [905, 1032]);
        let layout = [(0, &a), (1, &b), (2, &c), (3, &d)];
        assert_eq!(
            repair_branch(0, &layout),
            Some(vec![
                Dock::Split(0, 1, Direction::Up),
                Dock::Split(2, 1, Direction::Right)
            ])
        );
        assert!(repair_branch(3, &layout).is_none());
        assert_eq!(insertion(3, &layout), Some((0, Direction::Right, true)));
    }
    #[test]
    fn split_repair_only_targets_incorrect_split() {
        let a = rect([0, 0], [50, 100]);
        let b = rect([60, 0], [50, 100]);
        let c = rect([0, 0], [110, 45]);
        let d = rect([0, 55], [110, 45]);
        let wanted = [(0, &a), (1, &b)];
        assert_eq!(split_repair(&wanted, &wanted), SplitRepair::Exact);
        assert_eq!(
            split_repair(&wanted, &[(0, &b), (1, &a)]),
            SplitRepair::Swap(0)
        );
        assert_eq!(
            split_repair(&wanted, &[(0, &c), (1, &d)]),
            SplitRepair::Toggle(0)
        );
    }
}
