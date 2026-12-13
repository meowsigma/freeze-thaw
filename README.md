# Freeze & Thaw

Freeze records open windows and their geometry. Thaw reopens missing windows and tries to restore their placement. On Hyprland, a window already open on another workspace is not moved back or relaunched. On Windows and macOS, an exact match can be repositioned on the current desktop or Space. This is not process hibernation: sessions resume only when the app supports it.

| Platform | Support |
| --- | --- |
| Linux, Hyprland 0.56+ with Lua and dwindle | Tested on Hyprland 0.56.2; Static musl builds for x86_64 and arm64 do not require a host libc. |
| Other Linux compositors and layouts | Not supported. |
| Windows 10 (1703+) / 11 | Win32 backend built and CI-tested; desktop restore not yet tested on real hardware. x64 binaries only; Windows 11 ARM64 requires x64 emulation. Current desktop only. |
| macOS | Intel and Apple Silicon builds and installer smoke tests in CI (macOS 15 Intel, macOS 26 ARM); desktop restore not yet tested on real hardware. Current Space only. |

## Install

### Linux and macOS

Replace `vX.Y.Z` in **both** places with the [release tag](https://github.com/meowsigma/freeze-thaw/releases) you want. Download and inspect the installer before you run it:

```sh
curl -fsSLo install.sh https://raw.githubusercontent.com/meowsigma/freeze-thaw/vX.Y.Z/install.sh
# Review install.sh before running it.
sh ./install.sh --version vX.Y.Z
export PATH="$HOME/.local/bin:$PATH"
```

The version flag alone pins assets, not the installer source. For a stricter source pin, use the independently verified **commit SHA** behind the release tag in the raw URL and keep the version flag set to the tag. Omitting the flag (and unsetting `FREEZE_THAW_VERSION`) intentionally tracks the latest release. The installer shipped after v0.1.0 compares each remote payload against the SHA-256 in GitHub’s tagged-release API metadata. `jq` is optional. Both installers use `GITHUB_TOKEN` or `GH_TOKEN` for GitHub API calls if set. If the API is unreachable or provides no digest, they warn and use the release’s weaker `.sha256` sidecar; v0.1.0 used `.sha256` sidecars. Both checks detect mismatched bytes, not compromise of the publisher. See provenance verification below.

The installer writes to `~/.local/bin` without `sudo`. Add the `export` line to your shell startup file if needed. The optional `window-layout` compatibility symlink can shadow an older implementation elsewhere on `PATH`; it does not overwrite an existing file in the install directory. The static Linux builds can run on glibc- and musl-based distributions, subject to the Hyprland requirements and optional helpers below. The older `v0.1.0` tag still ships GNU binaries that require glibc 2.39+. On Apple Silicon, a translated shell still selects the native arm64 asset.

On Linux, `sh ./install.sh --version vX.Y.Z --systemd` installs the optional user units. It requires an active user manager and a desktop session that starts `graphical-session.target`. `sh ./install.sh --uninstall` removes managed files and leaves snapshots and your shell startup files alone.

### Windows

In a normal, non-admin session, use **Windows PowerShell 5.1** (`powershell.exe`) or current **PowerShell 7** (`pwsh`). The installer enables TLS 1.2 for Windows PowerShell 5.1 when needed. Replace `vX.Y.Z` below with the reviewed released tag; published `v0.1.2` predates this PowerShell 5.1 installer update.

```powershell
Invoke-WebRequest https://raw.githubusercontent.com/meowsigma/freeze-thaw/vX.Y.Z/install.ps1 -OutFile install.ps1
# Review install.ps1 before running it.
.\install.ps1 -Version vX.Y.Z
```

Pin both references as above. Neither the script nor the current Windows binary is Authenticode-signed; no signing certificate is bundled or purchased for this release. SmartScreen, Defender, or organization policy can block an unfamiliar download. If policy blocks it, verify the release provenance and follow your organization’s approved installation route rather than disabling or bypassing protections. The script installs in `%LOCALAPPDATA%\Programs\freeze-thaw` and adds the directory to your user `PATH`. If existing apps don’t pick up the change, sign out and back in. `-Autosave` registers an interactive-only task. `.\install.ps1 -Uninstall` removes managed files, PATH entry and task without removing snapshots. See [Windows testing](docs/testing-windows.md).

### Verify release provenance

For releases built by the attesting workflow, download the asset without running it, then verify its signature against the repository, release workflow and tag with `gh`. For example, on Linux x64 (replace `vX.Y.Z` with the published attested tag):

```sh
tag=vX.Y.Z
asset=freeze-thaw-x86_64-unknown-linux-musl
curl -fsSLo "$asset" "https://github.com/meowsigma/freeze-thaw/releases/download/$tag/$asset"
gh attestation verify "$asset" --repo meowsigma/freeze-thaw \
  --signer-workflow meowsigma/freeze-thaw/.github/workflows/release.yml \
  --source-ref "refs/tags/$tag" --deny-self-hosted-runners
```

Verify each payload you intend to install. To install those exact bytes, put them and their release `.sha256` files in a local directory and use `sh ./install.sh --asset-dir /path/to/verified-assets` (Windows: `.\install.ps1 -AssetDir C:\path\to\verified-assets`). Do not expect old releases such as v0.1.0 to have attestations. Attestations bind assets to a build, not the raw bootstrap script to the browser download. To build from a reviewed checkout with stable Rust: `cargo install --locked --path crates/cli`.

### macOS Accessibility and autosave

`freeze` and a non-empty actual `thaw` request **Accessibility** permission. If it is not granted, either command exits non-zero before saving a snapshot, launching an app, or moving a window. In **System Settings → Privacy & Security → Accessibility**, enable the **terminal or app that runs `freeze-thaw`** (for example Terminal or iTerm2), then retry. Restart that app if macOS still reports permission denied.

`autosave` performs the same check without showing a consent prompt; without an existing grant it exits non-zero and saves nothing. `status` and `thaw --dry-run` do not request the permission. Freeze reports and excludes windows without a readable native title, and refuses to save an otherwise non-empty capture when every native window lacks a title.

macOS does not install or manage a LaunchAgent, so macOS autosave is manual: schedule `freeze-thaw autosave` yourself only after testing it with a separate state directory. Restore works in the current Space only. Missing windows are grouped by app bundle (and browser profile). For a document window that reports a local Accessibility document URL, Freeze & Thaw keeps that private path in the snapshot and asks Launch Services to open the document, reusing a running app or starting it with the document when absent. That does not depend on the app's “reopen windows when quitting” preference. Document paths are not emitted in thaw previews or diagnostics. Other apps use normal Launch Services activation rather than forcing a new instance, then thaw waits up to five seconds for an exact title. A running non-browser app whose window does not return is reported as `not restored: app did not reopen this window in time`; thaw does not create a speculative replacement window. Browser URLs are passed only when an unambiguous saved URL list was captured. Each saved browser window gets its own `--new-window` request, while Chromium routes those requests to the one running profile process; all browser windows in one thaw share a 15-second limit, and any not reached in time are reported rather than launched unplaced.

New snapshots retain the captured display frame. If that display moves or changes logical size, thaw scales the saved geometry proportionally; if it is gone, thaw maps it to the primary visible display and keeps the title bar reachable. Old snapshots without display-frame metadata are clamped into view without guessing a scale.

CI checks the ad-hoc code signature and stable identifier `com.meowsigma.freeze-thaw` on each macOS build. Ad-hoc signing is not notarization or a certificate-backed identity: macOS may ask for permission again after an upgrade. Grant persistence still needs testing on a Mac. See [macOS testing](docs/testing-macos.md).

## Quick start (all supported platforms)

On Hyprland, older snapshots may lack reliable session or tab information. See [terminal recovery](examples/agents/README.md) for explicit legacy session selection. `FT_RECOVER_BROWSER_SESSION=1 freeze-thaw thaw --dry-run` previews optional cold-start recovery. Using the same setting on thaw can open the browser profile’s entire last session, including unrelated windows. Duplicate titles alone cannot determine placement. No blank fallback is launched.

**Only restore snapshots you trust.** `thaw` can execute commands or arguments recorded in the snapshot. Snapshots and previews can contain private titles, paths, URLs, or session information; don’t post them publicly.

```sh
freeze-thaw --version
freeze-thaw freeze --name demo
freeze-thaw thaw --dry-run
freeze-thaw thaw
```

`thaw --dry-run` previews without changing window layout, snapshots, or application state; it does not move or launch windows. When it checks a live Hermes SQLite database in WAL mode, SQLite may update that database's existing shared-memory index (`-shm`) as part of the read. It does not modify the database or `-wal` bytes, and it does not create files. Add `--json` to `--dry-run` for structured preview output. `show` (also the default when no command is given) prints a human-readable snapshot summary; `status` emits structured status about the current session and saved state. Run `freeze-thaw thaw --help` for restore flags.

`thaw` reads the selected snapshot, or falls back to the newest freeze, then the newest autosave. `use` changes the selection without touching windows; `name` edits the snapshot name. Both require an existing JSON file directly in the active state’s `freezes/` or `autosaves/` directory. For example (substitute the actual filename):

```sh
state="${XDG_STATE_HOME:-$HOME/.local/state}/window-layout"
freeze-thaw use "$state/freezes/20261204-153500.json"
freeze-thaw name "$state/freezes/20261204-153500.json" 'Friday desk'
freeze-thaw thaw --file /path/to/trusted-snapshot.json
```

On Windows the default root is `%LOCALAPPDATA%\window-layout`; for example, use `"$env:LOCALAPPDATA\window-layout\freezes\20261204-153500.json"` in PowerShell. `thaw --file` (or a positional snapshot path) uses that file for a single restore without changing the selection. `undo` reverses the last freeze or selection; it **does not** undo a thaw.

Native thaw can reposition matching windows on the current desktop or Space but does not restore virtual desktop assignments or tiling. A different title is not a match, and duplicate identities are skipped. Native Chromium capture uses read-only session journals; only unambiguous title matches yield tab lists. Thaw opens supported URLs in order but may not restore the selected tab or identify a window after process handoff. Windows skips hosted packaged-app frames and cannot reconstruct a minimized window’s next maximized state reliably.

### Hyprland workspace example

```sh
freeze-thaw freeze --name 'Friday desk' --ws 2,3
freeze-thaw thaw --ws 2,3 --dry-run
freeze-thaw thaw --ws 2,3
```

`--ws` takes positive comma-separated workspace IDs and is Hyprland-only. Without `--ws`, freeze captures all normal workspaces. The binary uses the Hyprland socket as the logged-in user; set `HYPRLAND_INSTANCE_SIGNATURE` explicitly if you run multiple compositors. Optional helpers: `foot` for foot relaunch, `bash` for re-running restart-safe terminal programs (editors and pagers without options, `ssh host`, `tmux attach` or `tmux new -s NAME`, agents started bare or resuming a session; other foreground commands are not re-run, the terminal just opens in its saved directory), `sqlite3` for read-only Hermes session lookup, and `notify-send` for notices. `login` needs a `notify-send` that supports actions (`-A`) and a running notification daemon; if it can't show the prompt it fails and tells you to run `freeze-thaw thaw --dry-run`, then `freeze-thaw thaw`.

`login` offers an actionable thaw notification if windows are missing; `seen` clears its pending indicator. `--quiet` suppresses informational notices, not the login offer. `autosave` expects to run every two minutes; it refreshes one snapshot per ten minutes, keeps the recent hour, then one per hour for six hours and one per day for five days. It retains a selected autosave and skips abrupt drops in window count and the five minutes after thaw. Review the example units and binary path before enabling them.

### Compatibility and testing without touching existing state

State lives in `$XDG_STATE_HOME/window-layout` or `~/.local/state/window-layout`; `--state-dir /absolute/path` overrides it. The JSON snapshot structure is compatible with the Python `window-layout` tool; `status.json` is rewritten in place for inode-based bar watchers. For a gradual migration, run the Rust binary beside Python against a copied state directory first. For a drop-in invocation, put a symlink named `window-layout` to the Rust executable earlier on `PATH` after review. No shell, compositor, or widget configuration is installed automatically; the installer changes systemd only when explicitly requested. `save` and `restore` are accepted as legacy aliases.

### Hyprland restore limits

- Tiled restore infers a dwindle split tree from rectangles, not compositor-private layout metadata. It rebuilds only when every tiled window on the workspace is matched; when unrelated tiles are present, it inserts matched windows without floating the unrelated windows. A final check compares exact coordinates, size, and floating state and retries once when new windows were placed and no unrelated tiles are present. Results are stored in `last-thaw.json` and `restore.log`. Changing monitor layouts, gaps, scaling, client size hints, or the tiler can prevent exact geometry.
- Chromium-family browsers (including Brave and Brave Origin) use their newest read-only SNSS session journal per profile. Freeze records tab order and active tab only when it can correlate the journal with the live window; identical titles with different tab lists remain ambiguous. Thaw reuses exact startup matches or opens an explicit `--new-window` with the saved URLs and selects the saved tab. Snapshots with tab URLs are sensitive; new snapshot files are owner-only on Unix.
- Browser launches are staged on the lowest-numbered empty normal workspace not being restored. Strays positively identified as belonging to a launch are sent there without following them or forcing them to float. Set `WL_STRAY_WS` to choose an empty workspace explicitly; invalid, occupied, or targeted overrides fail closed. The detection window is bounded, so very late windows or windows without reliable process provenance may remain outside this guarantee.
- `foot` can restore captured argv or look up `agy` and Hermes sessions. Foot server/child layouts and session discovery on alternate profiles are best effort. Fullscreen modes, groups, special workspaces, app internals, and unsaved application data are not captured.

See [Linux agent integrations](examples/agents/README.md) before upgrading.
Legacy terminal snapshots cannot prove which conversation a title or bare command
represented. Without a verified session they reopen **directory only**. In
particular, Maki requires one held session lock and a matching persisted header; AGY needs an explicit mode marker.

### Hyprland: limit capture and restore (0.2.0 candidate)

`freeze-thaw scope 1,2,3` sets a persistent workspace selection for manual saves,
autosaves, login, previews and restores. It filters older snapshots without editing
them. `scope all` restores the default. Explicit workspace arguments override it
for that invocation. Check `freeze-thaw thaw --dry-run --json` before restoring.

A thaw keeps its source under `recovery/` in the private state directory (ten
attempts), separately from rotating autosaves. Preview one with
`freeze-thaw thaw --file /absolute/path/to/recovery/file.json --dry-run`.
`last-thaw.json` records per-window verification separately from mapping and
layout. The last 30 summaries are under `receipts/`. Unconfirmed launches have
a two-minute retry guard. A partial result warrants inspection, not another
immediate launch. A staging workspace may remain if extra windows appeared;
the program doesn't close them. Parked windows are excluded from subsequent
captures while their compositor, process and window identities still match.

Browser windows with missing tabs or inferred blank pages are not recreated
as empty substitutes. Old snapshots containing only blank pages lack evidence
that they were intentional. Re-freeze with known pages to recover that detail.

## Development

- `crates/core`: serde model, matching, status format, persistence/retention, portable planner, and the `Backend` contract.
- `crates/backend-hyprland`: socket transport, app capture and launch, scoped tiling, and geometry verification.
- `crates/backend-windows` and `crates/backend-macos`: native window capture and restore.
- `crates/backend-desktop`: shared native Chromium session correlation and launch arguments.
- `crates/cli`: orchestration, user commands, notification and timer entry points.

Run `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace`. Unit/contract tests don't need a graphical session. With local profile-owner permission, `cargo test -p freeze-thaw-hyprland owner_snss_counts_only -- --ignored --nocapture` reads the local session journals and prints only aggregate counts. Desktop tests should use throwaway windows on an isolated workspace and a separate state directory.