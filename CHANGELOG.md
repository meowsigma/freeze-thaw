# Changelog

All notable changes to Freeze & Thaw are documented here.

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
