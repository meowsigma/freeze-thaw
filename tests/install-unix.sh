#!/bin/sh
set -eu
export HOME="$1/home"
export XDG_CONFIG_HOME="$1/config"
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
case $(uname -s) in
  Linux)
    units=$XDG_CONFIG_HOME/systemd/user
    mkdir -p "$units/timers.target.wants" "$units/graphical-session.target.wants" "$1/systemctl"
    for unit in freeze-thaw-autosave.service freeze-thaw-autosave.timer freeze-thaw-login.service; do : > "$units/$unit"; done
    : > "$units/.freeze-thaw-installed"
    ln -s ../freeze-thaw-autosave.timer "$units/timers.target.wants/freeze-thaw-autosave.timer"
    ln -s ../freeze-thaw-login.service "$units/graphical-session.target.wants/freeze-thaw-login.service"
    : > "$units/keep.service"
    ln -s ../keep.service "$units/timers.target.wants/keep.service"
    cat > "$1/systemctl/systemctl" <<'EOF'
#!/bin/sh
if [ "${1:-}" = --user ] && [ "${2:-}" = show-environment ]; then exit 1; fi
printf '%s\n' "unexpected offline systemctl invocation: $*" >&2
exit 1
EOF
    chmod 755 "$1/systemctl/systemctl"
    offline=$(PATH="$1/systemctl:$PATH" sh install.sh --uninstall 2>&1)
    case $offline in
      *'User service manager unavailable; removing managed unit files and enable links.'*) : ;;
      *) printf '%s\n' "$offline" >&2; exit 1 ;;
    esac
    [ ! -e "$units/.freeze-thaw-installed" ]
    [ ! -e "$units/freeze-thaw-autosave.service" ]
    [ ! -e "$units/freeze-thaw-autosave.timer" ]
    [ ! -e "$units/freeze-thaw-login.service" ]
    [ ! -e "$units/timers.target.wants/freeze-thaw-autosave.timer" ]
    [ ! -e "$units/graphical-session.target.wants/freeze-thaw-login.service" ]
    [ -L "$units/timers.target.wants/keep.service" ]
    ;;
esac
sh install.sh --uninstall
sh install.sh --uninstall
[ ! -e "$HOME/.local/bin/freeze-thaw" ]
[ ! -L "$HOME/.local/bin/window-layout" ]
# Never overwrite the previous Python program or an unrelated alias.
printf 'legacy\n' > "$HOME/.local/bin/window-layout"
sh install.sh
sh install.sh --uninstall
[ "$(cat "$HOME/.local/bin/window-layout")" = legacy ]
