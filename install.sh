#!/bin/sh
set -eu
# Wrap the body so a truncated curl stream cannot kick off an install.
main() {
    version=${FREEZE_THAW_VERSION:-latest}
    asset_dir=${FREEZE_THAW_ASSET_DIR:-}
    mode=install
    systemd=no
    while [ "$#" -gt 0 ]; do
        case $1 in
            --version) version=${2:?missing release tag}; shift ;;
            --asset-dir) asset_dir=${2:?missing asset directory}; shift ;;
            --systemd) systemd=yes ;;
            --uninstall) mode=uninstall ;;
            --help) printf '%s\n' 'Usage: install.sh [--version vTAG] [--systemd] [--uninstall] [--asset-dir DIR]'; return ;;
            *) fail "Unknown argument: $1" ;;
        esac
        shift
    done
    bin=${HOME:?HOME is not set}/.local/bin
    exe=$bin/freeze-thaw
    alias=$bin/window-layout
    marker=$bin/.freeze-thaw-installed
    units=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
    repo=https://github.com/meowsigma/freeze-thaw
    os=$(uname -s)
    if [ "$mode" = uninstall ]; then
        if [ "$os" = Linux ] && [ -f "$units/.freeze-thaw-installed" ]; then
            systemctl --user disable --now freeze-thaw-autosave.timer
            systemctl --user disable freeze-thaw-login.service
            rm -f "$units/.freeze-thaw-installed" "$units/freeze-thaw-autosave.service" "$units/freeze-thaw-autosave.timer" "$units/freeze-thaw-login.service"
            systemctl --user daemon-reload
        fi
        if [ -f "$marker" ]; then
            if [ -L "$alias" ] && [ "$(readlink "$alias")" = freeze-thaw ]; then rm "$alias"; fi
            rm -f "$exe" "$marker"
        fi
        printf '%s\n' 'Uninstalled managed files; snapshots were kept.'
        return
    fi
    case $version in latest) base=$repo/releases/latest/download ;; v*) base=$repo/releases/download/$version ;; *) fail 'Use a tag starting with v, or latest' ;; esac
    case $version in *[!a-zA-Z0-9._-]*) fail 'Invalid release tag' ;; esac
    case $os in Linux) suffix=unknown-linux-gnu ;; Darwin) suffix=apple-darwin ;; *) fail "Unsupported OS: $os" ;; esac
    case $(uname -m) in x86_64|amd64) arch=x86_64 ;; arm64|aarch64) arch=aarch64 ;; *) fail 'Unsupported CPU architecture' ;; esac
    asset=freeze-thaw-$arch-$suffix
    if [ "$systemd" = yes ]; then
        [ "$os" = Linux ] || fail '--systemd is Linux-only'
        systemctl --user show-environment >/dev/null
        for unit in freeze-thaw-autosave.service freeze-thaw-autosave.timer freeze-thaw-login.service; do
            if [ ! -f "$units/.freeze-thaw-installed" ] && { [ -e "$units/$unit" ] || [ -L "$units/$unit" ]; }; then
                fail "Refusing to overwrite unmanaged unit: $units/$unit"
            fi
        done
    fi
    if [ ! -f "$marker" ] && { [ -e "$exe" ] || [ -L "$exe" ]; }; then fail "Refusing to overwrite unmanaged executable: $exe"; fi
    mkdir -p "$bin"
    # Stage on the same filesystem so replacing the executable is atomic.
    tmp=$(mktemp -d "$bin/.freeze-thaw.XXXXXX")
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM
    for file in "$asset" "$asset.sha256"; do
        if [ -n "$asset_dir" ]; then cp "$asset_dir/$file" "$tmp/$file";
        else curl -fsSL --retry 3 "$base/$file" -o "$tmp/$file";
        fi
    done
    expected=$(awk 'NR==1 {print tolower($1)}' "$tmp/$asset.sha256")
    if command -v sha256sum >/dev/null 2>&1; then actual=$(sha256sum < "$tmp/$asset");
    else actual=$(shasum -a 256 < "$tmp/$asset"); fi
    [ "$expected" = "${actual%% *}" ] || fail 'SHA-256 mismatch; not installing'
    if [ "$systemd" = yes ]; then
        for unit in freeze-thaw-autosave.service freeze-thaw-autosave.timer freeze-thaw-login.service; do
            if [ -n "$asset_dir" ]; then cp "$asset_dir/$unit" "$tmp/$unit";
            else curl -fsSL --retry 3 "$base/$unit" -o "$tmp/$unit";
            fi
            expected=$(if [ -n "$asset_dir" ]; then cat "$asset_dir/$unit.sha256"; else curl -fsSL --retry 3 "$base/$unit.sha256"; fi)
            actual=$(sha256sum < "$tmp/$unit")
            [ "${expected%% *}" = "${actual%% *}" ] || fail "SHA-256 mismatch for $unit"
        done
    fi
    chmod 755 "$tmp/$asset"
    mv -f "$tmp/$asset" "$exe"
    touch "$marker"
    if [ ! -e "$alias" ] && [ ! -L "$alias" ]; then ln -s freeze-thaw "$alias";
    elif [ ! -L "$alias" ] || [ "$(readlink "$alias")" != freeze-thaw ]; then
        printf 'Kept existing alias: %s\n' "$alias" >&2
    fi
    if [ "$systemd" = yes ]; then
        mkdir -p "$units"
        for unit in freeze-thaw-autosave.service freeze-thaw-autosave.timer freeze-thaw-login.service; do
            install -m 644 "$tmp/$unit" "$units/$unit"
        done
        touch "$units/.freeze-thaw-installed"
        systemctl --user daemon-reload
        systemctl --user enable freeze-thaw-login.service
        systemctl --user enable --now freeze-thaw-autosave.timer
    fi
    printf 'Installed %s; add %s to PATH if needed.\n' "$exe" "$bin"
}
fail() { printf '%s\n' "$*" >&2; exit 1; }
main "$@"
