# Freeze & Thaw

Freeze saves the windows you have open, their workspaces and monitors, and their geometry. Thaw reopens windows that are missing and tries to put them back where they were. A window already open on another workspace is not moved back or relaunched. This is not process hibernation: sessions resume only when the app supports it.

| Platform | Support |
| --- | --- |
| Linux, Hyprland 0.56+ with Lua and dwindle | Working; tested on Hyprland 0.56.2. |
| Other Linux compositors and layouts | Planned. |
| Windows 10 (1703+) / 11 | Basic Win32 capture, launch, placement, status and autosave; CI-built. No virtual desktops. Surface Pro desktop test pending. |
| macOS | Working native capture, launch and Accessibility placement; CI-built, not yet tested on real hardware. Current Space only. |

## Install

**Linux or macOS:**

```sh
curl -fsSL https://raw.githubusercontent.com/meowsigma/freeze-thaw/main/install.sh | sh
```

The script checks the release SHA-256 and installs to `~/.local/bin` (put it on `PATH` if needed). It creates the `window-layout` symlink unless that name is already taken. Linux GNU binaries target the glibc baseline of Ubuntu 24.04; they do not require a Rust toolchain. On Linux, add `--systemd` to install and enable the optional user units; this requires an active user manager and a desktop that starts `graphical-session.target`. Pin or uninstall with `| sh -s -- --version v0.1.0` or `| sh -s -- --uninstall` in place of `| sh`. On macOS, `curl` downloads do not get a browser quarantine attribute. Release executables are ad-hoc signed with a fixed identifier; macOS may ask you to reauthorize on upgrade. See [macOS testing and permissions](docs/testing-macos.md).

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/meowsigma/freeze-thaw/main/install.ps1 | iex
```

The script checks the SHA-256, installs into `%LOCALAPPDATA%\Programs\freeze-thaw`, and adds that directory to your user `PATH`. For a pinned release, set `$env:FREEZE_THAW_VERSION = 'v0.1.0'` before running the one-liner. Download a copy and run `./install.ps1 -Version v0.1.0`, `./install.ps1 -Autosave`, or `./install.ps1 -Uninstall` for explicit options. The optional scheduled task requires an interactive user session. See [Windows testing](docs/testing-windows.md).

From a checkout, with a current stable Rust toolchain:

```sh
cargo install --locked --path crates/cli
```

Hyprland access is via its Unix socket, not a `hyprctl` subprocess. The process must run as the logged-in desktop user. Install `foot` for foot relaunch, `bash` for saved shell commands, `sqlite3` for read-only Hermes session lookup, and `notify-send` for desktop notices and the login action. An unset `HYPRLAND_INSTANCE_SIGNATURE` selects the newest socket in the runtime directory; set it explicitly if you run multiple compositors.

## Usage

```sh
freeze-thaw freeze --name 'Friday desk'
freeze-thaw thaw --ws 2,3
freeze-thaw thaw --file /path/to/trusted-snapshot.json
freeze-thaw use /path/to/saved-snapshot.json
freeze-thaw name /path/to/saved-snapshot.json 'New name'
freeze-thaw undo
freeze-thaw status
```

- Windows and macOS use the same snapshot format but do not implement Hyprland workspace filters, tiling, login notifications or cross-platform app migration. Their Chromium capture reads session journals for supported browsers and matches by active title; unambiguous matches only. Native thaw reopens supported tab URLs in order, but not necessarily the selected tab. macOS `thaw` requires Accessibility; `status` and `freeze` can read WindowServer information without it, though titles may be unavailable. Windows uses `%LOCALAPPDATA%\window-layout` by default.
- On Hyprland, `freeze` without `--ws` captures all normal workspaces; `freeze --ws 7` captures only workspace 7. `show` (also the default) prints the chosen snapshot; `seen` clears the pending login indicator.
- `use` changes what thaw reads without touching windows. By default thaw chooses the newest freeze, then the newest autosave. `undo` removes the last freeze or reverses a selection; it **does not** undo a thaw.
- `autosave` expects to be called every two minutes (sample user units under `examples/systemd/`). It refreshes one snapshot per ten minutes, keeps the recent hour, then one per hour for six hours and one per day for five days. It keeps a selected autosave and skips abrupt drops in window count and the five minutes after thaw. Review the example units before copying them and adjust the binary path to your install.
- `login` offers an actionable thaw notification if windows are missing. Start it in your desktop session after the notification service is ready. `--quiet` suppresses informational notifications but not the login offer.
- Only restore snapshots you trust: `thaw` intentionally executes saved program arguments and shell commands. Snapshots may contain titles, commands, working directories, and agent session IDs. Don't publish them.

### Compatibility and testing without touching existing state

State lives in `$XDG_STATE_HOME/window-layout` or `~/.local/state/window-layout`; `--state-dir /absolute/path` overrides it. The JSON snapshot structure is compatible with the Python `window-layout` tool; `status.json` is rewritten in place for inode-based bar watchers. For a gradual migration, run the Rust binary beside Python against a copied state directory first. For a drop-in invocation, put a symlink named `window-layout` to the Rust executable earlier on `PATH` after review. No shell, compositor, or widget configuration is installed automatically; the installer changes systemd only when explicitly requested. `save` and `restore` are accepted as legacy aliases.

### Hyprland restore limits

- Tiled restore infers a dwindle split tree from rectangles, not compositor-private layout metadata. It rebuilds only when every tiled window on the workspace is matched; when unrelated tiles are present, it inserts matched windows without floating the unrelated windows. A final check compares exact coordinates, size, and floating state and retries once when new windows were placed and no unrelated tiles are present. Results are stored in `last-thaw.json` and `restore.log`. Changing monitor layouts, gaps, scaling, client size hints, or the tiler can prevent exact geometry.
- Chromium-family browsers (including Brave) use their newest read-only SNSS session journal per profile. Freeze records tab order and active tab only when it can correlate the journal with the live window; identical titles with different tab lists remain ambiguous. Thaw reuses exact startup matches or opens an explicit `--new-window` with the saved URLs and selects the saved tab. Snapshots with tab URLs are sensitive; new snapshot files are owner-only on Unix.
- Browser launches are staged on the lowest-numbered empty normal workspace not being restored. Strays positively identified as belonging to a launch are sent there without following them or forcing them to float. Set `WL_STRAY_WS` to choose an empty workspace explicitly; invalid, occupied, or targeted overrides fail closed. The detection window is bounded, so very late windows or windows without reliable process provenance may remain outside this guarantee.
- `foot` can restore captured argv or look up `agy` and Hermes sessions. Foot server/child layouts and session discovery on alternate profiles are best effort. Fullscreen modes, groups, special workspaces, app internals, and unsaved application data are not captured.

## Development

- `crates/core`: serde model, matching, status format, persistence/retention, portable planner, and the `Backend` contract.
- `crates/backend-hyprland`: socket transport, app capture and launch, scoped tiling, and geometry verification.
- `crates/backend-windows` and `crates/backend-macos`: native window capture and restore.
- `crates/backend-desktop`: shared native Chromium session correlation and launch arguments.
- `crates/cli`: orchestration, user commands, notification and timer entry points.

Run `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`. Unit/contract tests don't need a graphical session. With local profile-owner permission, `cargo test -p freeze-thaw-hyprland owner_snss_counts_only -- --ignored --nocapture` reads the local session journals and prints only aggregate counts. Desktop tests should use throwaway windows on an isolated workspace and a separate state directory.
