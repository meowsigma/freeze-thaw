use crate::model::Window;
use std::{cmp::Reverse, collections::HashSet};

pub fn class_alias(s: &str) -> &str {
    match s {
        "chromium-browser" | "Chromium" => "chromium",
        _ => s,
    }
}
pub fn norm_title(t: &str) -> &str {
    let t = t.trim();
    match t.chars().next() {
        Some(c) if !c.is_alphanumeric() => t[c.len_utf8()..].trim_start(),
        _ => t,
    }
}
pub fn same_title(a: &Window, b: &Window) -> bool {
    let a = norm_title(&a.title);
    !matches!(
        a.to_lowercase().as_str(),
        "" | "foot" | "new tab" | "sigma@sigma-ball:~"
    ) && a.eq_ignore_ascii_case(norm_title(&b.title))
}
pub fn pair(saved: &[Window], live: &[Window]) -> Vec<Option<usize>> {
    let mut scores = vec![];
    for (i, a) in saved.iter().enumerate() {
        for (j, b) in live.iter().enumerate() {
            if class_alias(&a.class) != class_alias(&b.class) {
                continue;
            }
            let address = !a.address.is_empty() && a.address == b.address;
            let pid = a.pid != 0 && a.pid == b.pid;
            let title = same_title(a, b);
            let workspace = a.workspace == b.workspace;
            let distance =
                a.at.into_iter()
                    .chain(a.size)
                    .zip(b.at.into_iter().chain(b.size))
                    .map(|(a, b)| u64::from(a.abs_diff(b)))
                    .sum::<u64>();
            if !(address || title || (a.class == "foot" && pid && workspace && distance == 0)) {
                continue;
            }
            scores.push((
                address,
                pid,
                workspace,
                title,
                Reverse(distance),
                Reverse(i),
                Reverse(j),
            ));
        }
    }
    scores.sort_unstable_by(|a, b| b.cmp(a));
    let mut used = HashSet::new();
    let mut out = vec![None; saved.len()];
    for (_, _, _, _, _, Reverse(i), Reverse(j)) in scores {
        if out[i].is_none() && used.insert(j) {
            out[i] = Some(j);
        }
    }
    out
}
