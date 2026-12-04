# Hyprland CLI parity tests

These tests drive the compiled Rust binary, not Rust or Python restore internals. They require Linux, a Lua-capable Hyprland, `hyprctl`, `foot`, the actual Chromium executable at `/usr/lib/chromium/chromium`, and Python 3. For the nested Wayland backend, the runner expects the QA build of Weston with headless GL and `--fake-seat` under `$TMPDIR/wl-weston/usr` and the existing Aquamarine/Weston compatibility shim at `$TMPDIR/wl-weston-compat.so`. The shim is preloaded only into the nested Hyprland process. A unique symlink under `/run/user/$UID` keeps both compositors' socket paths short.

Build and run from the checkout:

```sh
cargo build
export TMPDIR="$HOME/.cache/freeze-thaw-e2e"
# Optional: collect the private compositor, app, restore and notification logs here.
export WL_EVIDENCE_DIR="$HOME/.local/state/window-layout/qa/rust-parity"
mkdir -p -m 700 "$WL_EVIDENCE_DIR"
python3 -u tests/e2e/nested.py
python3 -u tests/e2e/nested.py parity late cap ws5 compat
python3 -u tests/e2e/nested.py mixed 1
```

`FREEZE_THAW_BIN` defaults to this checkout's `target/debug/freeze-thaw`. An individual reboot cycle can be selected with `nested.py on 1`, `off 1` or `legacy 1`. The default suite runs ON ×3, OFF ×3 and a legacy freeze without tab metadata. Each starts a new compositor with three outputs after capturing two disposable Chromium profiles and seven terminals. Tests compare exact geometry, new process identities, no duplicates, journal tabs/order/active tab and the correct startup/explicit branch. The mixed case exercises startup plus explicit fallback, and tests that an unsafe `WL_STRAY_WS` falls back to workspace 4. The legacy case requires the extra journal window on workspace 6 only.

- `parity`: scoped `--file`/`--ws`, identical preview and spawned argv, unchanged excluded window, no dry-run side effects, and an impossible geometry negative control for exactly one retry.
- `late` and `cap`: real CLI `login` with delayed monitors and the real 90-second cap. Notifications are intercepted in scratch only. `cap` does not click the offer.
- `ws5`: the 18 retained-window and cold cases, with exact rectangles, retained PIDs, restored monitor views and no strays. Two warm repairs sample every already-correct retained tile during thaw; private JSONL logs record each sample.
- `compat`: compares Python and Rust status on the **same scratch copy** of the owner's freezes and autosaves, checks the status inode, and exercises the `window-layout` symlink with the bar's exact CLI flags. The copied browser snapshots are never thawed.

The runner uses a private runtime, HOME, state, Wayland sockets, notification shim and nonexistent session bus. It checks the compositor PID and private socket before IPC, passes only scratch profiles to Chromium, and lets the kernel assign DevTools ports. Its cleanup only signals nonce-verified child PIDs. Never point it at the owner's actual display or override its state sandbox. Test output is private (`umask 077`); without `WL_EVIDENCE_DIR`, logs live under the scratch path printed at startup.

The synthetic fuzzy-title fixtures are shared by the core Rust tests and `python3 tests/e2e/title-oracle.py`, which executes the reference Python cold-start ranking expression.

## Separate read-only owner proof

From an owner shell with the real `HYPRLAND_INSTANCE_SIGNATURE` and runtime dir exported, and **after** the nested suites finish writing evidence:

```sh
python3 tests/e2e/owner-preview.py
```

This alone uses the owner compositor and explicitly sets `XDG_STATE_HOME="$HOME/.local/state"`. It only issues `hyprctl clients -j`, `hyprctl getoption animations:enabled`, and both implementations' dry-run commands. It refuses to run if the saved Chromium window is not unequivocally retained, to avoid inspecting the owner's Chromium preferences. It compares both plans in memory and emits only digests and row outcomes, not raw argv or live window titles. Keep the before/after file manifests from the printed scratch path with the proof log. Redirect the proof log to scratch first so it cannot change a file under the state root during the measurement.
