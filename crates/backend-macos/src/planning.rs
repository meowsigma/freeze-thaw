//! Exact native-window matching with multiplicity for macOS.
//!
//! A single title is not globally unique. Within an executable/title identity,
//! however, equal saved and live counts can be paired one-to-one. More live
//! windows than saved ones remain unsafe and are deliberately skipped.
use freeze_thaw_core::{
    model::Window,
    thaw::{Decision, DesktopPlan},
};

pub(crate) fn same(saved: &Window, live: &Window) -> bool {
    !saved.class.trim().is_empty()
        && !saved.title.trim().is_empty()
        && saved.class == live.class
        && saved.title == live.title
}

pub(crate) fn plan(
    saved: &[Window],
    baseline: Vec<Window>,
    argv: impl Fn(&Window) -> Result<Vec<String>, String>,
) -> DesktopPlan {
    let decisions = saved
        .iter()
        .enumerate()
        .map(|(index, window)| {
            if window.title.trim().is_empty() {
                return Decision::Skip("skipped window without a readable title".into());
            }
            let saved_count = saved
                .iter()
                .filter(|candidate| same(window, candidate))
                .count();
            let live = baseline
                .iter()
                .enumerate()
                .filter_map(|(live_index, candidate)| same(window, candidate).then_some(live_index))
                .collect::<Vec<_>>();
            if live.len() > saved_count {
                return Decision::Skip(
                    "skipped ambiguous live window identity (more live windows than saved title multiplicity)"
                        .into(),
                );
            }
            let rank = saved[..index]
                .iter()
                .filter(|candidate| same(window, candidate))
                .count();
            Decision::new(live.get(rank).copied(), || argv(window))
        })
        .collect();
    DesktopPlan {
        saved: saved.to_vec(),
        baseline,
        decisions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(title: &str, address: &str) -> Window {
        Window {
            class: "/Applications/Editor.app/Contents/MacOS/Editor".into(),
            title: title.into(),
            address: address.into(),
            ..Window::default()
        }
    }

    #[test]
    fn retains_each_duplicate_title_when_multiplicity_matches() {
        let saved = vec![window("Report", "saved-one"), window("Report", "saved-two")];
        let plan = plan(
            &saved,
            vec![window("Report", "live-one"), window("Report", "live-two")],
            |_| panic!("all matching windows should be retained"),
        );
        assert!(matches!(plan.decisions[0], Decision::Retain(0)));
        assert!(matches!(plan.decisions[1], Decision::Retain(1)));
    }

    #[test]
    fn launches_only_the_missing_member_of_a_duplicate_title_group() {
        let saved = vec![window("Report", "saved-one"), window("Report", "saved-two")];
        let plan = plan(&saved, vec![window("Report", "live-one")], |_| {
            Ok(vec!["app".into()])
        });
        assert!(matches!(plan.decisions[0], Decision::Retain(0)));
        assert!(matches!(plan.decisions[1], Decision::Launch(_)));
    }

    #[test]
    fn skips_when_extra_live_title_makes_identity_ambiguous() {
        let saved = vec![window("Report", "saved")];
        let plan = plan(
            &saved,
            vec![window("Report", "live-one"), window("Report", "live-two")],
            |_| panic!("ambiguous windows must not launch"),
        );
        assert!(
            matches!(plan.decisions[0], Decision::Skip(ref reason) if reason.contains("multiplicity"))
        );
    }
}
