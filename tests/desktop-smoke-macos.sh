#!/usr/bin/env bash
# GitHub-hosted macOS runner only. Deliberately validates the ungranted-TCC path.
set -euo pipefail

binary=${1:?usage: desktop-smoke-macos.sh BINARY WORK_ROOT}
work_root=${2:?usage: desktop-smoke-macos.sh BINARY WORK_ROOT}
if [[ ! -x "$binary" ]]; then
  printf 'missing executable: %s\n' "$binary" >&2
  exit 1
fi

logs="$work_root/logs"
state="$work_root/state"
mkdir -p "$logs" "$state"
token="freeze-thaw-textedit-smoke-$$"
document="$work_root/$token.txt"
printf 'Freeze & Thaw TextEdit smoke: %s\n' "$token" > "$document"

printf '> open -n -a TextEdit %q\n' "$document"
open -n -a TextEdit "$document" >"$logs/open-textedit.log" 2>&1
# The runner has a graphical session; leave a short deterministic startup window
# before native capture and retain all command output below as an artifact.
sleep 3

printf '> %q --state-dir %q freeze --name desktop-smoke\n' "$binary" "$state"
if ! "$binary" --state-dir "$state" freeze --name desktop-smoke >"$logs/macos-freeze.log" 2>&1; then
  cat "$logs/macos-freeze.log"
  exit 1
fi
cat "$logs/macos-freeze.log"

snapshot=$(find "$state/freezes" -maxdepth 1 -type f -name '*.json' -print -quit 2>/dev/null || true)
if [[ -z "$snapshot" ]]; then
  printf 'TextEdit freeze did not create a snapshot.\n' >&2
  exit 1
fi
python3 - "$snapshot" "$token" <<'PY'
import json
import sys

snapshot, token = sys.argv[1:]
with open(snapshot, encoding='utf-8') as handle:
    data = json.load(handle)
rows = [row for row in data.get('windows', []) if token in row.get('title', '')]
if len(rows) != 1:
    raise SystemExit(f'expected one captured TextEdit window for {token!r}, found {len(rows)}: {rows!r}')
row = rows[0]
if 'TextEdit.app' not in row.get('class', ''):
    raise SystemExit(f'captured smoke window is not TextEdit: {row!r}')
print(json.dumps({'captured_title': row['title'], 'rect': [row['at'], row['size']]}))
PY

printf '> %q --state-dir %q thaw --dry-run --json --file %q\n' "$binary" "$state" "$snapshot"
if ! "$binary" --state-dir "$state" thaw --dry-run --json --file "$snapshot" >"$logs/macos-dry-run.json" 2>&1; then
  cat "$logs/macos-dry-run.json"
  exit 1
fi
cat "$logs/macos-dry-run.json"
python3 - "$logs/macos-dry-run.json" "$token" <<'PY'
import json
import sys

path, token = sys.argv[1:]
with open(path, encoding='utf-8') as handle:
    plan = json.load(handle)
if not plan.get('source', {}).get('file'):
    raise SystemExit('dry-run did not identify the frozen snapshot')
if not any(token in row.get('title', '') for row in plan.get('windows', [])):
    raise SystemExit('dry-run did not include the captured TextEdit window')
PY

printf '> %q --state-dir %q thaw --file %q (expected Accessibility denial)\n' "$binary" "$state" "$snapshot"
set +e
"$binary" --state-dir "$state" thaw --file "$snapshot" >"$logs/macos-accessibility-denied.log" 2>&1
status=$?
set -e
cat "$logs/macos-accessibility-denied.log"
if [[ $status -eq 0 ]]; then
  printf 'Expected hosted runner Accessibility denial, but thaw exited 0. No TCC grant is attempted by this workflow.\n' >&2
  exit 1
fi
expected='Enable the terminal or app running freeze-thaw in System Settings > Privacy & Security > Accessibility, then retry.'
if ! grep -F -- "$expected" "$logs/macos-accessibility-denied.log"; then
  printf 'Expected documented Accessibility denial text was absent (exit %s).\n' "$status" >&2
  exit 1
fi
printf 'PASS: macOS dry-run captured TextEdit; ungranted Accessibility thaw failed cleanly (exit %s).\n' "$status" \
  | tee "$logs/macos-result.txt"
