//! Conservative native identity: exact nonempty title and full executable path.
use freeze_thaw_core::{
    model::Window,
    thaw::{Decision, DesktopPlan},
};
use std::collections::HashSet;

pub(super) fn com_server_switch(args: &[String]) -> Option<&str> {
    args.iter().find_map(|arg| {
        let switch = arg
            .split(['=', ':'])
            .next()
            .unwrap_or(arg.as_str())
            .to_ascii_lowercase();
        matches!(
            switch.as_str(),
            "-embedding"
                | "/embedding"
                | "--embedding"
                | "-servername"
                | "/servername"
                | "--servername"
                | "-automation"
                | "/automation"
                | "--automation"
                | "-comserver"
                | "/comserver"
                | "--comserver"
                | "-regserver"
                | "/regserver"
                | "--regserver"
        )
        .then_some(arg.as_str())
    })
}

/// Turn a process command line into the snapshot argv, rejecting automation
/// server processes before their otherwise ordinary top-level window is saved.
pub(super) fn capture_argv(exe: &str, mut command_line: Vec<String>) -> Option<Vec<String>> {
    // argv[0] is process-controlled. Keep only the verified image path.
    if !command_line.is_empty() {
        command_line.remove(0);
    }
    if com_server_switch(&command_line).is_some() {
        return None;
    }
    command_line.insert(0, exe.to_owned());
    Some(command_line)
}

pub(super) fn same(saved: &Window, live: &Window, exe: impl Fn(&str) -> String) -> bool {
    !saved.class.trim().is_empty()
        && !saved.title.trim().is_empty()
        && saved.title == live.title
        && exe(&saved.class) == exe(&live.class)
}

pub(super) fn plan(
    saved: &[Window],
    baseline: Vec<Window>,
    exe: impl Fn(&str) -> String,
    argv: impl Fn(&Window) -> Result<Vec<String>, String>,
) -> DesktopPlan {
    let decisions = saved
        .iter()
        .map(|w| {
            if w.title.trim().is_empty() {
                return Decision::Skip("skipped window without a readable title".into());
            }
            if saved.iter().filter(|other| same(w, other, &exe)).count() > 1 {
                return Decision::Skip(
                    "skipped ambiguous saved window identity (duplicate title and executable)"
                        .into(),
                );
            }
            let mut matches = baseline
                .iter()
                .enumerate()
                .filter(|(_, other)| same(w, other, &exe));
            let first = matches.next().map(|(i, _)| i);
            if matches.next().is_some() {
                return Decision::Skip(
                    "skipped ambiguous live window identity (duplicate title and executable)"
                        .into(),
                );
            }
            Decision::new(first, || argv(w))
        })
        .collect();
    DesktopPlan {
        saved: saved.to_vec(),
        baseline,
        decisions,
    }
}

pub(super) fn launch_candidate(
    saved: &Window,
    live: impl IntoIterator<Item = Window>,
    pid: u32,
    prior: &HashSet<String>,
    allow_handoff: bool,
    exe: impl Fn(&str) -> String,
) -> Result<Option<Window>, &'static str> {
    let mut matches = live.into_iter().filter(|w| {
        !prior.contains(&w.address)
            && (allow_handoff || (pid != 0 && w.pid == pid))
            && same(saved, w, &exe)
    });
    let matched = matches.next();
    if matches.next().is_some() {
        return Err("skipped ambiguous launched window identity (duplicate title and executable)");
    }
    Ok(matched)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(title: &str, address: &str, pid: u32) -> Window {
        Window {
            title: title.into(),
            class: "example-editor".into(),
            address: address.into(),
            pid,
            ..Window::default()
        }
    }

    #[test]
    fn com_server_switches_are_never_relaunchable() {
        for args in [
            vec!["-Embedding".into()],
            vec!["/ServerName=window-layout".into()],
            vec!["-ServerName:window-layout".into()],
            vec!["--automation".into()],
            vec!["-RegServer".into()],
        ] {
            assert!(com_server_switch(&args).is_some(), "{args:?}");
        }
        assert!(com_server_switch(&["document.txt".into()]).is_none());
    }

    #[test]
    fn capture_argv_excludes_a_com_server_window_from_snapshots() {
        let exe = r"C:\Windows\System32\notepad.exe";
        assert_eq!(
            capture_argv(exe, vec![exe.into(), "-Embedding".into()]),
            None
        );
        assert_eq!(
            capture_argv(exe, vec![exe.into(), r"C:\Documents\draft.txt".into()]),
            Some(vec![exe.into(), r"C:\Documents\draft.txt".into()])
        );
    }

    #[test]
    fn duplicate_live_or_saved_identities_are_skipped() {
        let a = window("Report", "1", 7);
        let b = window("Report", "2", 9);
        for (saved, live) in [
            (vec![a.clone()], vec![a.clone(), b.clone()]),
            (vec![a.clone(), b.clone()], vec![]),
        ] {
            let plan = plan(&saved, live, str::to_owned, |_| {
                panic!("ambiguous window must not launch")
            });
            assert!(
                plan.decisions
                    .iter()
                    .all(|d| matches!(d, Decision::Skip(reason) if reason.contains("ambiguous")))
            );
        }
    }

    #[test]
    fn launch_rejects_splash_unrelated_process_and_preexisting_window() {
        let saved = window("Report", "saved", 1);
        let splash = window("Starting Editor", "splash", 7);
        let unrelated = window("Report", "unrelated", 8);
        let old = window("Report", "old", 7);
        let new = window("Report", "new", 7);
        let prior = HashSet::from([old.address.clone()]);
        let bad = [splash, unrelated, old];
        assert!(
            launch_candidate(&saved, bad.clone(), 7, &prior, false, str::to_owned)
                .unwrap()
                .is_none()
        );
        let matched = launch_candidate(
            &saved,
            bad.into_iter().chain([new.clone()]),
            7,
            &prior,
            false,
            str::to_owned,
        )
        .unwrap()
        .unwrap();
        assert_eq!(matched.address, new.address);
        assert!(
            launch_candidate(
                &saved,
                [new, window("Report", "also-new", 7)],
                7,
                &prior,
                false,
                str::to_owned
            )
            .unwrap_err()
            .contains("ambiguous")
        );
    }

    #[test]
    fn browser_handoff_matches_new_window_from_existing_process_and_rejects_ties() {
        let saved = window("Docs - Chromium", "saved", 1);
        let preexisting = window("Docs - Chromium", "old-hwnd", 42);
        let handed_off = window("Docs - Chromium", "new-hwnd", 42);
        let prior = HashSet::from([preexisting.address.clone()]);

        let matched = launch_candidate(
            &saved,
            [preexisting.clone(), handed_off.clone()],
            99,
            &prior,
            true,
            str::to_owned,
        )
        .unwrap()
        .unwrap();
        assert_eq!(matched.address, handed_off.address);

        assert!(
            launch_candidate(
                &saved,
                [
                    preexisting,
                    handed_off,
                    window("Docs - Chromium", "second-new", 42)
                ],
                99,
                &prior,
                true,
                str::to_owned,
            )
            .unwrap_err()
            .contains("ambiguous")
        );
    }
}
