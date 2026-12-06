#!/bin/sh
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
check="$root/tests/check-release-version.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/freeze-thaw-release-version.XXXXXX")
trap 'rm -rf "$work"' EXIT HUP INT TERM

cat >"$work/matching" <<'EOF'
#!/bin/sh
printf '%s\n' 'freeze-thaw 0.1.3'
EOF
cat >"$work/mismatched" <<'EOF'
#!/bin/sh
printf '%s\n' 'freeze-thaw 0.1.2'
EOF
cat >"$work/ambiguous" <<'EOF'
#!/bin/sh
printf '%s\n' 'unexpected output 0.1.3'
EOF
cat >"$work/windows-crlf" <<'EOF'
#!/bin/sh
printf 'freeze-thaw 0.1.3\r\n'
EOF
chmod 700 "$work/matching" "$work/mismatched" "$work/ambiguous" "$work/windows-crlf"

sh "$check" v0.1.3 "$work/matching"
sh "$check" v0.1.3 "$work/windows-crlf"
if sh "$check" v0.1.3 "$work/mismatched" >/dev/null 2>&1; then
    printf '%s\n' 'accepted a mismatched native-runner version' >&2
    exit 1
fi
if sh "$check" v0.1.3 "$work/ambiguous" >/dev/null 2>&1; then
    printf '%s\n' 'accepted an ambiguous native-runner version string' >&2
    exit 1
fi

grep -F 'Verify built native runner matches release tag' "$root/.github/workflows/artifacts.yml" >/dev/null
grep -F 'needs: validate-version' "$root/.github/workflows/release.yml" >/dev/null
