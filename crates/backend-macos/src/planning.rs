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
    if saved.class.trim().is_empty() || saved.class != live.class {
        return false;
    }
    match (&saved.document_path, &live.document_path) {
        (Some(saved_doc), Some(live_doc)) => saved_doc == live_doc,
        (None, None) => !saved.title.trim().is_empty() && saved.title == live.title,
        // Do not treat a document-backed window as a title-only match.
        _ => false,
    }
}

/// Confirm that an Accessibility element still represents the paired document.
///
/// A title and CoreGraphics rect alone are not enough when documents with the
/// same title exchanged their enumeration order between planning and placement.
pub(crate) fn placement_document_matches(
    target: &Window,
    live: &Window,
    accessibility_document: Option<&str>,
) -> bool {
    same(target, live)
        && match live.document_path.as_deref() {
            Some(document) => accessibility_document == Some(document),
            None => accessibility_document.is_none(),
        }
}

/// Keep a browser restore request per saved window. Chromium can route every
/// `--new-window` request to one running profile process, so merging argv would
/// lose window geometry and collapse repeated URLs.
pub(crate) fn browser_window_launches(
    entries: impl IntoIterator<Item = (usize, Vec<String>)>,
) -> Result<Vec<(usize, Vec<String>)>, String> {
    entries
        .into_iter()
        .map(|entry| {
            entry
                .1
                .iter()
                .any(|argument| argument == "--new-window")
                .then_some(entry)
                .ok_or_else(|| "browser launch is missing --new-window".into())
        })
        .collect()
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

    fn document_window(title: &str, address: &str, document: &str) -> Window {
        Window {
            document_path: Some(document.into()),
            ..window(title, address)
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
    fn pairs_same_title_documents_by_path_when_enumeration_is_swapped() {
        let alpha = "/Users/example/alpha/Report.txt";
        let beta = "/Users/example/beta/Report.txt";
        let saved = vec![
            document_window("Report.txt", "saved-alpha", alpha),
            document_window("Report.txt", "saved-beta", beta),
        ];
        let live = vec![
            document_window("Report.txt", "live-beta", beta),
            document_window("Report.txt", "live-alpha", alpha),
        ];
        let plan = plan(&saved, live.clone(), |_| {
            panic!("both documents are already open")
        });

        assert!(matches!(plan.decisions[0], Decision::Retain(1)));
        assert!(matches!(plan.decisions[1], Decision::Retain(0)));
        assert!(placement_document_matches(&saved[0], &live[1], Some(alpha)));
        assert!(!placement_document_matches(&saved[0], &live[1], Some(beta)));
    }

    #[test]
    fn pairs_document_by_path_even_when_title_changes() {
        let doc = "/Users/example/notes/draft.txt";
        let saved = vec![document_window("draft.txt", "saved", doc)];
        let live = vec![document_window("draft.txt — Edited", "live", doc)];
        let plan = plan(&saved, live.clone(), |_| {
            panic!("matching document path should retain even after title change")
        });
        assert!(matches!(plan.decisions[0], Decision::Retain(0)));
        assert!(placement_document_matches(&saved[0], &live[0], Some(doc)));
    }

    #[test]
    fn title_fallback_requires_both_windows_to_lack_a_document() {
        let no_document = window("Report", "live");
        let saved_document = document_window("Report", "saved", "/Users/example/Report");
        assert!(!same(&saved_document, &no_document));
        assert!(same(&window("Report", "saved"), &no_document));
    }

    #[test]
    fn browser_window_launches_preserve_repeated_urls_across_windows() {
        let shared = "https://example.test/shared";
        let launches = browser_window_launches([
            (
                3,
                vec![
                    "--user-data-dir=/tmp/profile".into(),
                    "--new-window".into(),
                    shared.into(),
                    "https://example.test/one".into(),
                ],
            ),
            (
                8,
                vec![
                    "--user-data-dir=/tmp/profile".into(),
                    "--new-window".into(),
                    shared.into(),
                    "https://example.test/two".into(),
                ],
            ),
        ])
        .unwrap();

        assert_eq!(launches.len(), 2);
        assert_eq!(launches[0].0, 3);
        assert_eq!(launches[1].0, 8);
        assert_eq!(launches[0].1[2], shared);
        assert_eq!(launches[1].1[2], shared);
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
