#!/bin/sh
set -eu
export HOME="$1/home"
export XDG_RUNTIME_DIR="$1/runtime"
export HYPRLAND_INSTANCE_SIGNATURE=freeze-thaw-ci
export FREEZE_THAW_ASSET_DIR="$2"
export PATH="$HOME/.local/bin:$PATH"
mkdir -p "$HOME" "$XDG_RUNTIME_DIR"
sh < install.sh
sh install.sh --version v0.1.0
[ "$(readlink "$HOME/.local/bin/window-layout")" = freeze-thaw ]
freeze-thaw --version
window-layout --version
case $(uname -s) in
  Linux)
    python3 tests/hyprland-empty.py &
    fixture=$!
    trap 'kill "$fixture" 2>/dev/null || :' EXIT
    n=0
    until [ -S "$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock" ]; do
      n=$((n+1)); [ "$n" -lt 50 ] || exit 1; sleep 0.1
    done
    freeze-thaw --state-dir "$1/state" status
    ;;
  Darwin)
    codesign --verify --strict "$HOME/.local/bin/freeze-thaw"
    freeze-thaw --state-dir "$1/state" status
    ;;
esac
# Deliberately corrupt a checksum and make sure the installed binary survives.
mkdir "$1/bad-assets"
cp "$FREEZE_THAW_ASSET_DIR"/* "$1/bad-assets/"
for checksum in "$1/bad-assets/"*.sha256; do printf '%064d\n' 0 > "$checksum"; done
if FREEZE_THAW_ASSET_DIR="$1/bad-assets" sh install.sh; then exit 1; fi
freeze-thaw --version
sh install.sh --uninstall
sh install.sh --uninstall
[ ! -e "$HOME/.local/bin/freeze-thaw" ]
[ ! -L "$HOME/.local/bin/window-layout" ]
# Never overwrite the previous Python program or an unrelated alias.
printf 'legacy\n' > "$HOME/.local/bin/window-layout"
sh install.sh
sh install.sh --uninstall
[ "$(cat "$HOME/.local/bin/window-layout")" = legacy ]
