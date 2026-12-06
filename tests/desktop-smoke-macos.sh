#!/usr/bin/env bash
# GitHub-hosted macOS runner only. It exercises the real Accessibility result
# from freeze-thaw itself: untrusted runners validate the documented denial;
# trusted runners perform a two-window TextEdit freeze/thaw round trip.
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
document_one="$work_root/$token-0-Ω.txt"
document_two="$work_root/$token-1-Ω.txt"
needle_one="$(basename "$document_one")"
needle_two="$(basename "$document_two")"
expected_json="$logs/textedit-expected.json"
seeded_bounds=0

close_smoke_documents() {
  /usr/bin/osascript - "$token" >/dev/null 2>&1 <<'APPLESCRIPT' || true
on run argv
    set token to item 1 of argv
    if application "TextEdit" is not running then return
    tell application "TextEdit"
        set targets to every window whose name contains token
        repeat with targetWindow in targets
            try
                close targetWindow saving no
            end try
        end repeat
    end tell
end run
APPLESCRIPT
}
trap close_smoke_documents EXIT

invoke_freeze_thaw() {
  local log_name=$1
  shift
  local log="$logs/$log_name"
  printf '> %q' "$binary"
  printf ' %q' "$@"
  printf '\n'
  # Python's Popen owns the exact child PID it starts. On timeout it only
  # terminates that PID, never a process name or the runner's TextEdit app.
  if ! python3 - "$binary" "$log" "$@" <<'PY'
import subprocess
import sys
from pathlib import Path

binary, log, *args = sys.argv[1:]
stdout_path = Path(log)
stderr_path = Path(f'{log}.stderr')
process = subprocess.Popen([binary, *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
timed_out = False
try:
    stdout, stderr = process.communicate(timeout=120)
except subprocess.TimeoutExpired:
    timed_out = True
    process.kill()  # Exact child PID started above; no process-tree signal.
    try:
        stdout, stderr = process.communicate(timeout=10)
    except subprocess.TimeoutExpired:
        stdout, stderr = b'', b'[child pipes remained open after exact-child kill]\n'
stdout_path.write_bytes(stdout)
stderr_path.write_bytes(stderr)
if timed_out:
    Path(f'{log}.timeout-diagnostics.txt').write_text(
        f'freeze-thaw timeout after 120 seconds\npid: {process.pid}\narguments: {args!r}\n',
        encoding='utf-8',
    )
    raise SystemExit(124)
raise SystemExit(process.returncode)
PY
  then
    [[ -f "$log" ]] && cat "$log"
    [[ -s "$log.stderr" ]] && cat "$log.stderr" >&2
    return 1
  fi
  cat "$log"
  [[ -s "$log.stderr" ]] && cat "$log.stderr" >&2
  return 0
}

wait_for_target_windows() {
  local deadline=$((SECONDS + 20))
  while (( SECONDS < deadline )); do
    if /usr/bin/osascript - "$needle_one" "$needle_two" >"$logs/textedit-startup-check.log" 2>&1 <<'APPLESCRIPT'
on run argv
    tell application "TextEdit"
        repeat with needle in argv
            if (count of every window whose name contains (contents of needle)) is not 1 then error "missing or duplicate TextEdit window for " & (contents of needle)
        end repeat
    end tell
end run
APPLESCRIPT
    then
      return 0
    fi
    sleep 0.2
  done
  cat "$logs/textedit-startup-check.log" >&2
  return 1
}

seed_textedit_bounds() {
  /usr/bin/osascript - "$needle_one" "$needle_two" >"$logs/textedit-seed-bounds.log" 2>&1 <<'APPLESCRIPT'
on run argv
    set firstNeedle to item 1 of argv
    set secondNeedle to item 2 of argv
    tell application "TextEdit"
        activate
        set firstWindow to first window whose name contains firstNeedle
        set secondWindow to first window whose name contains secondNeedle
        set bounds of firstWindow to {80, 80, 410, 320}
        set bounds of secondWindow to {470, 150, 830, 410}
        return "seeded two distinct TextEdit rectangles"
    end tell
end run
APPLESCRIPT
}

targets_absent() {
  /usr/bin/osascript - "$needle_one" "$needle_two" >/dev/null 2>&1 <<'APPLESCRIPT'
on run argv
    if application "TextEdit" is not running then return
    tell application "TextEdit"
        repeat with needle in argv
            if (count of every window whose name contains (contents of needle)) is not 0 then error "TextEdit target remains open: " & (contents of needle)
        end repeat
    end tell
end run
APPLESCRIPT
}

wait_for_targets_absent() {
  local deadline=$((SECONDS + 20))
  while (( SECONDS < deadline )); do
    if targets_absent; then
      return 0
    fi
    sleep 0.2
  done
  printf 'TextEdit did not close the smoke documents before thaw.\n' >&2
  return 1
}

printf 'Freeze & Thaw TextEdit smoke: %s\n' "$token" > "$document_one"
printf 'Freeze & Thaw TextEdit smoke: %s\n' "$token" > "$document_two"
printf '> open -a TextEdit %q %q\n' "$document_one" "$document_two"
open -a TextEdit "$document_one" "$document_two" >"$logs/open-textedit.log" 2>&1
wait_for_target_windows
# Apple events normally work even when the freeze-thaw executable lacks
# Accessibility. Keep that mode valid: only the trusted branch requires this
# geometry setup to have succeeded.
if seed_textedit_bounds; then
  seeded_bounds=1
else
  printf 'WARN: could not seed TextEdit bounds before determining Accessibility mode.\n' | tee -a "$logs/textedit-seed-bounds.log"
fi

if ! invoke_freeze_thaw macos-freeze.log --state-dir "$state" freeze --name desktop-smoke; then
  exit 1
fi

snapshot=$(find "$state/freezes" -maxdepth 1 -type f -name '*.json' -print -quit 2>/dev/null || true)
if [[ -z "$snapshot" ]]; then
  printf 'TextEdit freeze did not create a snapshot.\n' >&2
  exit 1
fi
python3 - "$snapshot" "$token" "$expected_json" <<'PY'
import json
import sys

snapshot, token, output = sys.argv[1:]
with open(snapshot, encoding='utf-8') as handle:
    data = json.load(handle)
rows = [row for row in data.get('windows', []) if token in row.get('title', '')]
if len(rows) != 2:
    raise SystemExit(f'expected two captured TextEdit windows for {token!r}, found {len(rows)}: {rows!r}')
expected = []
for row in rows:
    if 'TextEdit.app' not in row.get('class', ''):
        raise SystemExit(f'captured smoke window is not TextEdit: {row!r}')
    title = row.get('title')
    at = row.get('at')
    size = row.get('size')
    if not isinstance(title, str) or not title or not isinstance(at, list) or not isinstance(size, list):
        raise SystemExit(f'captured TextEdit row lacks title or geometry: {row!r}')
    expected.append({'title': title, 'at': at, 'size': size})
if len({tuple(row['at']) for row in expected}) != 2:
    raise SystemExit(f'the two captured TextEdit windows do not have distinct positions: {expected!r}')
with open(output, 'w', encoding='utf-8') as handle:
    json.dump(expected, handle, indent=2)
print(json.dumps({'captured_titles': [row['title'] for row in expected], 'rects': [[row['at'], row['size']] for row in expected]}))
PY

if ! invoke_freeze_thaw macos-dry-run.json --state-dir "$state" thaw --dry-run --json --file "$snapshot"; then
  exit 1
fi
python3 - "$logs/macos-dry-run.json" "$expected_json" <<'PY'
import json
import sys

plan_path, expected_path = sys.argv[1:]
with open(plan_path, encoding='utf-8') as handle:
    plan = json.load(handle)
with open(expected_path, encoding='utf-8') as handle:
    expected = json.load(handle)
if not plan.get('source', {}).get('file'):
    raise SystemExit('dry-run did not identify the frozen snapshot')
for saved in expected:
    rows = [row for row in plan.get('windows', []) if row.get('title') == saved['title']]
    if len(rows) != 1 or rows[0].get('action') != 'already_open':
        raise SystemExit(f"dry-run expected exactly one already_open row for {saved['title']!r}, got {rows!r}")
PY

# TextEdit has saved, disposable documents. Quitting the app exercises the
# application-relaunch path; the current macOS runner restores those documents
# as regular windows when Accessibility is available.
printf '> osascript: quit TextEdit\n'
/usr/bin/osascript >"$logs/quit-textedit.log" 2>&1 <<'APPLESCRIPT'
tell application "TextEdit" to quit
APPLESCRIPT
wait_for_targets_absent

# prepare_restore calls AXIsProcessTrustedWithOptions before changing any
# windows. Its real result is the authoritative branch for this executable;
# don't infer TCC state from the shell or a different probe binary.
set +e
invoke_freeze_thaw macos-thaw.log --state-dir "$state" thaw --file "$snapshot"
thaw_status=$?
set -e
if [[ $thaw_status -ne 0 ]]; then
  expected_denial='Enable the terminal or app running freeze-thaw in System Settings > Privacy & Security > Accessibility, then retry.'
  if ! grep -F -- "$expected_denial" "$logs/macos-thaw.log" "$logs/macos-thaw.log.stderr"; then
    printf 'thaw failed for a reason other than the documented Accessibility denial (exit %s).\n' "$thaw_status" >&2
    exit 1
  fi
  printf 'MODE: accessibility-denied (freeze-thaw AXIsProcessTrusted=false); denial text verified.\n' \
    | tee "$logs/macos-result.txt"
  exit 0
fi

printf 'MODE: accessibility-granted (freeze-thaw AXIsProcessTrusted=true); running full two-window restore assertions.\n' \
  | tee "$logs/macos-mode.txt"
if [[ $seeded_bounds -ne 1 ]]; then
  cat "$logs/textedit-seed-bounds.log" >&2
  printf 'Accessibility was granted but the script could not seed distinct TextEdit positions.\n' >&2
  exit 1
fi
python3 - "$logs/macos-thaw.log" <<'PY'
import re
import sys

text = open(sys.argv[1], encoding='utf-8').read()
match = re.search(r'thawed:\s*(\d+) already open,\s*(\d+) reopened,\s*(\d+) skipped or failed', text)
if not match:
    raise SystemExit(f'could not parse thaw result: {text!r}')
already_open, reopened, failed = map(int, match.groups())
if already_open + reopened != 2 or failed != 0:
    raise SystemExit(f'first trusted thaw did not restore exactly two windows without failures: {match.group(0)}')
PY
python3 - "$expected_json" "$logs/macos-restored-windows.json" <<'PY'
import json
import subprocess
import sys
import time

expected_path, output_path = sys.argv[1:]
with open(expected_path, encoding='utf-8') as handle:
    expected = json.load(handle)
script = r'''
on run argv
    set wanted to item 1 of argv
    tell application "TextEdit"
        set matches to every window whose name is wanted
        if (count of matches) is not 1 then error "expected one window named " & wanted & ", found " & (count of matches)
        set windowRef to item 1 of matches
        set rect to bounds of windowRef
        return (name of windowRef) & tab & (item 1 of rect as text) & tab & (item 2 of rect as text) & tab & (item 3 of rect as text) & tab & (item 4 of rect as text)
    end tell
end run
'''
def inspect(row):
    result = subprocess.run(
        ['/usr/bin/osascript', '-', row['title']], input=script, text=True,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or 'osascript did not find the expected TextEdit window')
    title, left, top, right, bottom = result.stdout.rstrip('\n').split('\t')
    return {
        'title': title,
        'at': [int(float(left)), int(float(top))],
        'size': [int(float(right)) - int(float(left)), int(float(bottom)) - int(float(top))],
    }

last_error = None
for _ in range(100):
    try:
        actual = [inspect(row) for row in expected]
        for saved, restored in zip(expected, actual):
            if restored['title'] != saved['title']:
                raise AssertionError(f"title changed: expected {saved['title']!r}, got {restored['title']!r}")
            values = saved['at'] + saved['size'] + restored['at'] + restored['size']
            if any(abs(expected_value - actual_value) > 32 for expected_value, actual_value in zip(values[:4], values[4:])):
                raise AssertionError(f'geometry differs by more than 32 points: expected {saved!r}, got {restored!r}')
        with open(output_path, 'w', encoding='utf-8') as handle:
            json.dump(actual, handle, indent=2)
        break
    except (AssertionError, RuntimeError, ValueError) as error:
        last_error = error
        time.sleep(0.2)
else:
    raise SystemExit(f'restored TextEdit windows did not reach saved titles and rectangles: {last_error}')
PY

if ! invoke_freeze_thaw macos-second-thaw.log --state-dir "$state" thaw --file "$snapshot"; then
  exit 1
fi
python3 - "$logs/macos-second-thaw.log" <<'PY'
import re
import sys

text = open(sys.argv[1], encoding='utf-8').read()
expected = 'thawed: 2 already open, 0 reopened, 0 skipped or failed'
if expected not in text:
    raise SystemExit(f'second thaw did not report both windows already_open without duplicates: expected {expected!r}, got {text!r}')
PY
printf 'PASS: trusted macOS desktop smoke froze and restored two TextEdit windows with saved titles and approximate rectangles; second thaw was already_open.\n' \
  | tee "$logs/macos-result.txt"
