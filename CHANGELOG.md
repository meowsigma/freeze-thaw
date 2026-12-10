# Changelog

All notable changes to Freeze & Thaw are documented here.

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
