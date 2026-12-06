# Changelog

All notable changes to Freeze & Thaw are documented here.

## Unreleased

- Preflight Linux commands for a reachable Hyprland session before creating state, with a clear unsupported-session error.
- Clarify that dry-run does not change layout, snapshots, or application state, while SQLite may update an existing WAL `-shm` index during a read.
- Make Unix uninstall remove installer-owned systemd enable links when no user service manager is available.
- Add release, security, contribution, package-metadata, fixture, and browser-support documentation.

## 0.1.2

- Read live Hermes WAL session data without copying the database during dry-run.

## 0.1.1

- Fix the Linux installer fallback when GitHub release metadata is unavailable.
- Important: v0.1.0 copied the Hermes database on every autosave. Upgrade before using autosave on a machine with a large Hermes database.

## 0.1.0

- Initial public release.
