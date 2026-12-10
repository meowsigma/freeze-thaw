# Changelog

All notable changes to Freeze & Thaw are documented here.

## Unreleased

- Linux: the login service now waits (up to the same 90 seconds it already gave monitors, and at least 30 seconds for monitors after a late start) for Hyprland to come up, instead of failing straight away when it starts before the compositor. The login unit also retries on failure (`Restart=on-failure`, `RestartSec=5`, at most 5 starts in 10 minutes) and still uses `KillMode=process`.
- Linux: if the login notification can't be shown (no `notify-send`, or no notification daemon), `login` now fails with the reason and tells you to run `freeze-thaw thaw --dry-run`, then `freeze-thaw thaw`, instead of saying it offered a thaw. The pending reminder is kept.
- Linux: a thaw now says whether it restored everything, only some windows, or nothing, and points to `restore.log` when windows couldn't be reopened. These outcomes are shown even with `--quiet`. A thaw where no saved window ended up open exits with an error, and the pending reminder is only cleared when nothing is missing any more. When you accept the login prompt, a failed or partial thaw is shown as a notification but doesn't fail the login service, so it isn't restarted into a second prompt and duplicate launches.
- Linux: for 30 minutes after a login thaw offer, autosave is skipped while saved windows are still missing, so a half-restored desktop right after boot can't become the newest snapshot. After that, or once nothing is missing, autosave runs again, even if the offer was ignored or couldn't be shown. Thaw, `seen` or a new freeze also end the wait.
- Linux: terminals are restored to their working directory without re-running the command that happened to be in the foreground. Only interactive programs that are safe to start again are re-run, in exact shapes: editors, pagers, `man`, `htop`/`btop`/`top`, `lazygit` and `yazi` with no options (file names only); `ssh host`; `tmux attach` and `tmux new -s NAME`/`new -A` without a trailing command; and agents started bare or resuming a session with no prompt or extra flags (`hermes` with an optional profile, `agy`, `claude`, `maki`, `codex`). Saved commands are always shell-quoted, never space-joined, and the dry run lists commands that won't be re-run.
- Snapshots and state files are flushed to disk before they replace the old file, and the directory is synced afterwards, so a crash or power loss can't leave an empty newest autosave.
- Release: publishing now waits for the CI and Desktop smoke workflows to pass for the exact commit being released; a failed, cancelled or missing run blocks it, judged by each run's latest attempt so a passing re-run unblocks it. Transient GitHub API errors are retried.

## 0.1.5 - 2026-12-10

- Linux: restored apps now start in their own systemd user scope (`systemd-run --user --scope`) when available, and the thaw log says when they cannot. Before, everything the login thaw opened was killed when the login service exited, and Brave crashed. The example login unit also sets `KillMode=process`.
- Hyprland: browser windows are identified even when an extension opens its own page on start (for example a welcome tab), by ignoring extension pages when comparing tab lists.
- Hyprland: active-tab selection focuses the window only while it and the active workspace are the staging workspace, confirms the result from the window title, and retries up to 3 times. It reports when it can't confirm.
- Hyprland: report when a browser opens a restored window's tabs inside an existing window as well.

## 0.1.4 - 2026-12-08

- Hyprland: a workspace change during browser staging (common right after login) no longer aborts the whole thaw. The staging workspace is refocused, and if focus keeps moving, windows are still placed by address. Browser or app-group trouble is reported per window, and everything else is still restored.
- Hyprland: if a thaw fails partway, windows it already identified are moved to their saved workspaces and other launched windows are parked on the stray workspace instead of being left on the staging workspace.
- Failed thaws now write `last-thaw.json` (with `failed` and `error`) and `restore.log` with the diagnostics gathered so far.
- Freezing while the current layout still has missing windows now says how to get it back. `undo` returns to the exact layout the freeze replaced, even when that was the implicit newest autosave, and that autosave is kept from thinning while the undo is available.

## 0.1.3 - 2026-12-06

- Add native Windows and macOS capture/restore smoke coverage on hosted desktop runners, with bounded CLI calls and retained diagnostics.
- Restore macOS document windows from private Accessibility document paths, match same-title documents by path, remap geometry for changed or missing displays, and keep document paths out of previews and diagnostics.
- Restore native browser windows as separate `--new-window` requests while reusing one existing profile process, preserving repeated URLs and per-window geometry where the browser exposes matching windows.
- Capture Windows monitor geometry, remap placements on changed or missing displays, confirm queued Win32 geometry/show-state changes, and prevent GUI children from inheriting redirected CLI handles.
- Ship the Windows x64 binary with the MSVC CRT linked statically and test local-asset installation in PowerShell 7 and Windows PowerShell 5.1.
- Preflight a reachable Hyprland IPC service before state initialization; make Unix uninstall remove installer-owned systemd enable links when no user service manager is available.
- Add release, security, contribution, package-metadata, fixture, and browser-support documentation; clarify dry-run SQLite WAL behavior.
- Remaining hardware coverage is manual: multi-monitor and Retina macOS, ARM64 Windows, and macOS Gatekeeper/browser-download behavior are not exercised by hosted CI.

## 0.1.2

- Read live Hermes WAL session data without copying the database during dry-run.

## 0.1.1

- Fix the Linux installer fallback when GitHub release metadata is unavailable.
- Important: v0.1.0 copied the Hermes database on every autosave. Upgrade before using autosave on a machine with a large Hermes database.

## 0.1.0

- Initial public release.
