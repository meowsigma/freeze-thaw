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
    repo=meowsigma/freeze-thaw
    os=$(uname -s)
    if [ "$mode" = uninstall ]; then
        if [ "$os" = Linux ] && [ -f "$units/.freeze-thaw-installed" ]; then
            if systemctl --user show-environment >/dev/null 2>&1; then
                systemctl --user disable --now freeze-thaw-autosave.timer || fail 'Could not stop the managed timer; retry uninstall'
                systemctl --user disable freeze-thaw-login.service || fail 'Could not disable the managed login service; retry uninstall'
            else
                printf '%s\n' 'User service manager unavailable; removing managed unit files and enable links. Reload your user manager at next login.' >&2
                remove_offline_unit_links
            fi
            rm -f "$units/.freeze-thaw-installed" "$units/freeze-thaw-autosave.service" "$units/freeze-thaw-autosave.timer" "$units/freeze-thaw-login.service"
            if systemctl --user show-environment >/dev/null 2>&1; then systemctl --user daemon-reload; fi
        fi
        if [ -f "$marker" ]; then
            if [ -L "$alias" ] && [ "$(readlink "$alias")" = freeze-thaw ]; then rm "$alias"; fi
            rm -f "$exe" "$marker"
        fi
        printf '%s\n' 'Uninstalled managed files; snapshots were kept.'
        return
    fi
    case $version in
        latest) release=latest ;;
        v?*) release=tags/$version ;;
        *) fail 'Use a tag starting with v, or latest' ;;
    esac
    case $version in *[!a-zA-Z0-9._-]*) fail 'Invalid release tag' ;; esac
    case $os in
        Linux) suffix=unknown-linux-musl ;;
        Darwin) suffix=apple-darwin ;;
        *) fail "Unsupported OS: $os" ;;
    esac
    machine=$(uname -m)
    if [ "$os" = Darwin ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || :)" = 1 ]; then machine=arm64; fi
    case $machine in x86_64|amd64) arch=x86_64 ;; arm64|aarch64) arch=aarch64 ;; *) fail 'Unsupported CPU architecture' ;; esac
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
    if [ -z "$asset_dir" ]; then
        api_available=no
        if release_metadata; then
            api_available=yes
            if command -v jq >/dev/null 2>&1; then
                tag=$(jq -er '.tag_name | strings' "$tmp/release.json") || fail 'Release metadata has no tag'
            else
                tag=$(sed -n 's/^  "tag_name": "\([a-zA-Z0-9._-]*\)",\{0,1\}$/\1/p' "$tmp/release.json")
            fi
        elif [ "$version" = latest ]; then
            tag=$(latest_tag) || fail 'Could not resolve the latest release without the GitHub API'
        else
            tag=$version
        fi
        case $tag in v?*) ;; *) fail 'Invalid tag in release metadata' ;; esac
        case $tag in *[!a-zA-Z0-9._-]*) fail 'Invalid tag in release metadata' ;; esac
        [ "$version" = latest ] || [ "$version" = "$tag" ] || fail 'Release metadata did not match the requested tag'
        # The already-published v0.1.0 has only GNU Linux binaries. Keep
        # its pinned remote installer path working without renaming old assets.
        if [ "$os" = Linux ] && [ "$tag" = v0.1.0 ]; then asset=freeze-thaw-$arch-unknown-linux-gnu; fi
    fi
    stage "$asset"
    if [ "$systemd" = yes ]; then
        for unit in freeze-thaw-autosave.service freeze-thaw-autosave.timer freeze-thaw-login.service; do stage "$unit"; done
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
remove_managed_unit_link() {
    link=$1
    unit=$2
    [ -L "$link" ] || return 0
    target=$(readlink "$link") || return 0
    case $target in
        "$units/$unit"|../"$unit") rm -f "$link" ;;
    esac
}
remove_offline_unit_links() {
    # systemctl --user --no-reload still needs a user bus on some systems.
    # Remove only enable links that point at this installer's marked units.
    remove_managed_unit_link "$units/timers.target.wants/freeze-thaw-autosave.timer" freeze-thaw-autosave.timer
    remove_managed_unit_link "$units/graphical-session.target.wants/freeze-thaw-login.service" freeze-thaw-login.service
}
release_metadata() (
    # Keep credentials out of argv, curl tracing, and shell xtrace. Do not
    # follow API redirects or send credentials to the test endpoint.
    set +x
    api=https://api.github.com
    token=${GITHUB_TOKEN:-${GH_TOKEN:-}}
    if [ "${FREEZE_THAW_TEST_API_UNREACHABLE:-}" = 1 ]; then
        api=https://freeze-thaw-api.invalid
        token=
    fi
    set -- --proto '=https' -fsS --connect-timeout 5 --max-time 15 \
        "$api/repos/$repo/releases/$release" -o "$tmp/release.json"
    status=$(
        if [ -n "$token" ]; then
            printf '%s: %s %s\n' Authorization Bearer "$token" | curl -q -H @- -w '%{http_code}' "$@" 2>/dev/null
        else
            curl -q -w '%{http_code}' "$@" 2>/dev/null
        fi
    ) || return 1
    [ "$status" = 200 ]
)
latest_tag() {
    prefix=https://github.com/$repo/releases/tag/
    curl -q --proto '=https' -fsSI --connect-timeout 5 --max-time 15 \
        "https://github.com/$repo/releases/latest" > "$tmp/latest.headers" || return 1
    awk -v prefix="$prefix" '
        tolower($1) == "location:" {
            sub(/\r$/, "", $2)
            if (index($2, prefix) == 1) { count++; tag = substr($2, length(prefix) + 1) }
        }
        END { if (count != 1) exit 1; print tag }
    ' "$tmp/latest.headers"
}
release_digest() {
    if command -v jq >/dev/null 2>&1; then
        jq -r --arg name "$1" '[.assets[] | select(.name == $name)]
            | if length > 1 then error("duplicate asset name")
              elif .[0].digest == null then ""
              else .[0].digest end' "$tmp/release.json"
    else
        # GitHub pretty-prints one key per line. Read only the direct fields
        # of each object in assets, never the release or nested uploader fields.
        awk -v name="$1" '
            /^  "assets": \[\],?$/ { complete = 1; exit }
            /^  "assets": \[/ { in_assets = 1; next }
            in_assets && /^  \],?$/ { complete = 1; exit }
            in_assets && /^    \{$/ { asset_name = digest = ""; next }
            in_assets && /^      "name": / {
                asset_name = $0; sub(/^      "name": "/, "", asset_name); sub(/",?$/, "", asset_name)
            }
            in_assets && /^      "digest": / {
                digest = $0; sub(/^      "digest": /, "", digest); sub(/,$/, "", digest)
                if (digest == "null") digest = ""
                else if (digest ~ /^".*"$/) digest = substr(digest, 2, length(digest) - 2)
            }
            in_assets && /^    \},?$/ && asset_name == name { matches++; result = digest }
            END {
                if (!complete || matches > 1) exit 1
                print result
            }
        ' "$tmp/release.json"
    fi
}
stage() {
    file=$1
    if [ -n "$asset_dir" ]; then
        cp "$asset_dir/$file" "$tmp/$file"
        expected=$(awk 'NR==1 {print tolower($1)}' "$asset_dir/$file.sha256")
    else
        url=https://github.com/$repo/releases/download/$tag/$file
        digest=
        if [ "$api_available" = yes ]; then
            digest=$(release_digest "$file") || fail "Could not read tagged release digest for $file"
        fi
        if [ -n "$digest" ]; then
            case $digest in sha256:*) expected=${digest#sha256:} ;; *) fail "Invalid release digest for $file" ;; esac
            case $expected in *[!0-9a-f]*) fail "Invalid release digest for $file" ;; esac
            [ "${#expected}" -eq 64 ] || fail "Invalid release digest for $file"
        else
            printf '%s\n' "GitHub API digest unavailable for $file; using its .sha256 sidecar (weaker integrity check)." >&2
            curl -q --proto '=https' -fsSL --retry 3 "$url.sha256" -o "$tmp/$file.sha256"
            expected=$(awk 'NR==1 {print tolower($1)}' "$tmp/$file.sha256")
        fi
        curl -q --proto '=https' -fsSL --retry 3 "$url" -o "$tmp/$file"
    fi
    if command -v sha256sum >/dev/null 2>&1; then actual=$(sha256sum < "$tmp/$file");
    else actual=$(shasum -a 256 < "$tmp/$file"); fi
    [ "$expected" = "${actual%% *}" ] || fail "SHA-256 mismatch; not installing $file"
}
fail() { printf '%s\n' "$*" >&2; exit 1; }
main "$@"