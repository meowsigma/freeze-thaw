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

/// Choose an empty numbered workspace. Override is fail-closed, never an occupied workspace.
pub fn stray_workspace(occupied: &[i32], restoring: &[i32], requested: Option<i32>) -> Option<i32> {
    let available = |i: &i32| *i > 0 && !occupied.contains(i) && !restoring.contains(i);
    match requested {
        Some(i) => Some(i).filter(available),
        None => (1..=i32::MAX).find(available),
    }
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
