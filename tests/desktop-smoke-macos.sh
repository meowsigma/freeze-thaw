#!/usr/bin/env bash
# GitHub-hosted macOS runner only. It uses Freeze & Thaw's Accessibility
# backend, snapshots, and JSON preview rather than Apple Events, whose TCC
# consent is independent from Accessibility and cannot be answered in CI.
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
seed_snapshot="$state/freezes/textedit-position-seed.json"
seed_expected="$logs/textedit-seed-expected.json"
expected_json="$logs/textedit-expected.json"
target_snapshot="$state/freezes/textedit-smoke-targets.json"
accessibility_guidance='Enable the terminal or app running freeze-thaw in System Settings > Privacy & Security > Accessibility, then retry.'
textedit_pid=''
textedit_command=''
textedit_start=''
existing_textedit_pids=''

invoke_freeze_thaw() {
  local log_name=$1
  shift
  local log="$logs/$log_name"
  printf '> %q' "$binary"
  printf ' %q' "$@"
  printf '\n'
  # Python owns the exact child PID it starts. On timeout it signals only that
  # PID, never TextEdit by process name or a process tree.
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
    try:
        process.kill()  # Exact CLI child PID started above; no process-tree signal.
    except ProcessLookupError:
        pass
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

contains_accessibility_denial() {
  local log=$1
  grep -Fqs -- "$accessibility_guidance" "$log" "$log.stderr"
}

latest_snapshot() {
  python3 - "$state/freezes" <<'PY'
import sys
from pathlib import Path

root = Path(sys.argv[1])
files = list(root.glob('*.json'))
if not files:
    raise SystemExit('no snapshots exist')
print(max(files, key=lambda path: path.stat().st_mtime_ns))
PY
}

write_accessibility_probe() {
  mkdir -p "$state/freezes"
  python3 - "$state/freezes/accessibility-probe.json" <<'PY'
import json
import sys
from pathlib import Path

path = Path(sys.argv[1])
probe = {
    'saved': '2000-01-01 00:00:00',
    'name': 'accessibility-probe',
    'windows': [{
        'class': '/System/Applications/TextEdit.app/Contents/MacOS/TextEdit',
        'title': 'freeze-thaw accessibility probe',
        'floating': True,
        'at': [80, 80],
        'size': [320, 240],
        'workspace': 1,
        'monitor': 0,
        'monitor_name': 'CGDisplay-1',
        'cmd': ['/System/Applications/TextEdit.app/Contents/MacOS/TextEdit'],
    }],
}
path.write_text(json.dumps(probe), encoding='utf-8')
PY
}

verify_accessibility_denial() {
  local probe="$state/freezes/accessibility-probe.json"
  write_accessibility_probe
  set +e
  invoke_freeze_thaw macos-accessibility-denied.log --state-dir "$state" thaw --file "$probe"
  local status=$?
  set -e
  if [[ $status -eq 0 ]] || ! contains_accessibility_denial "$logs/macos-accessibility-denied.log"; then
    printf 'freeze-thaw did not return the documented Accessibility denial for the probe snapshot.\n' >&2
    exit 1
  fi
  printf 'MODE: accessibility-denied (freeze-thaw AXIsProcessTrusted=false); capture and thaw denial text verified.\n' \
    | tee "$logs/macos-result.txt"
}

make_seed_snapshot() {
  local source=$1
  python3 - "$source" "$token" "$document_one" "$document_two" "$seed_snapshot" "$seed_expected" <<'PY'
import copy
import json
import sys
from pathlib import Path

source = Path(sys.argv[1])
token = sys.argv[2]
documents = {
    f'{token}-0-Ω.txt': Path(sys.argv[3]).resolve(),
    f'{token}-1-Ω.txt': Path(sys.argv[4]).resolve(),
}
output = Path(sys.argv[5])
expected_output = Path(sys.argv[6])
with source.open(encoding='utf-8') as handle:
    snapshot = json.load(handle)
needles = [f'{token}-0-Ω.txt', f'{token}-1-Ω.txt']
placements = {
    needles[0]: {'at': [80, 80], 'size': [330, 240]},
    needles[1]: {'at': [470, 150], 'size': [360, 260]},
}
targets = []
for needle in needles:
    rows = [row for row in snapshot.get('windows', []) if needle in row.get('title', '')]
    if len(rows) != 1:
        raise SystemExit(f'waiting for one TextEdit window named like {needle!r}, found {len(rows)}')
    row = copy.deepcopy(rows[0])
    if 'TextEdit.app' not in row.get('class', ''):
        raise SystemExit(f'captured smoke window is not TextEdit: {row!r}')
    if not isinstance(row.get('pid'), int) or row['pid'] <= 0:
        raise SystemExit(f'captured TextEdit window lacks a usable PID: {row!r}')
    document_path = row.get('document_path')
    if not isinstance(document_path, str) or Path(document_path).resolve() != documents[needle]:
        raise SystemExit(f'captured TextEdit document path differs for {needle!r}: {row!r}')
    row.update(placements[needle])
    targets.append(row)
pids = {row['pid'] for row in targets}
if len(pids) != 1:
    raise SystemExit(f'target documents must belong to one fresh TextEdit process: {targets!r}')
seed = copy.deepcopy(snapshot)
seed['name'] = 'desktop-smoke-position-seed'
seed['windows'] = targets
output.write_text(json.dumps(seed, indent=2), encoding='utf-8')
expected = [
    {
        'title': row['title'],
        'class': row['class'],
        'at': row['at'],
        'size': row['size'],
        'pid': row['pid'],
        'document_path': row['document_path'],
    }
    for row in targets
]
expected_output.write_text(json.dumps(expected, indent=2), encoding='utf-8')
PY
}

make_target_snapshot() {
  local source=$1
  python3 - "$source" "$token" "$seed_expected" "$target_snapshot" "$expected_json" <<'PY'
import copy
import json
import sys
from pathlib import Path

source = Path(sys.argv[1])
token = sys.argv[2]
seed_expected_path = Path(sys.argv[3])
target_path = Path(sys.argv[4])
expected_path = Path(sys.argv[5])
with source.open(encoding='utf-8') as handle:
    snapshot = json.load(handle)
with seed_expected_path.open(encoding='utf-8') as handle:
    seed_expected = json.load(handle)
by_title = {row['title']: row for row in seed_expected}
if len(by_title) != 2:
    raise SystemExit(f'expected exactly two seeded TextEdit rows: {seed_expected!r}')
rows = [row for row in snapshot.get('windows', []) if token in row.get('title', '')]
if len(rows) != 2:
    raise SystemExit(f'expected two captured TextEdit windows after placement, found {len(rows)}: {rows!r}')
actual = []
for row in rows:
    wanted = by_title.get(row.get('title'))
    if wanted is None:
        raise SystemExit(f'captured unexpected TextEdit title: {row!r}')
    if 'TextEdit.app' not in row.get('class', ''):
        raise SystemExit(f'captured smoke window is not TextEdit: {row!r}')
    if not isinstance(row.get('pid'), int) or row['pid'] <= 0:
        raise SystemExit(f'captured TextEdit window lacks a usable PID: {row!r}')
    if not isinstance(row.get('at'), list) or not isinstance(row.get('size'), list):
        raise SystemExit(f'captured TextEdit row lacks geometry: {row!r}')
    if row.get('document_path') != wanted.get('document_path'):
        raise SystemExit(f'captured TextEdit document path changed: expected {wanted!r}, got {row!r}')
    saved = wanted['at'] + wanted['size']
    observed = row['at'] + row['size']
    if len(observed) != 4 or any(abs(a - b) > 32 for a, b in zip(saved, observed)):
        raise SystemExit(f'freeze-thaw did not place {row["title"]!r} near its seeded rect: expected {wanted!r}, got {row!r}')
    actual.append(copy.deepcopy(row))
pids = {row['pid'] for row in actual}
if len(pids) != 1:
    raise SystemExit(f'target documents must remain in one TextEdit process: {actual!r}')
if len({tuple(row['at']) for row in actual}) != 2:
    raise SystemExit(f'the two TextEdit windows do not have distinct positions: {actual!r}')
target = copy.deepcopy(snapshot)
target['name'] = 'desktop-smoke'
target['windows'] = actual
target_path.write_text(json.dumps(target, indent=2), encoding='utf-8')
expected = [
    {
        'title': row['title'],
        'class': row['class'],
        'at': row['at'],
        'size': row['size'],
        'pid': row['pid'],
        'document_path': row['document_path'],
    }
    for row in actual
]
expected_path.write_text(json.dumps(expected, indent=2), encoding='utf-8')
print(json.dumps({'captured_titles': [row['title'] for row in expected], 'rects': [[row['at'], row['size']] for row in expected]}))
PY
}

assert_plan_actions() {
  local plan_path=$1
  local expected_path=$2
  local action=$3
  python3 - "$plan_path" "$expected_path" "$action" <<'PY'
import json
import sys
from pathlib import Path

plan_path = Path(sys.argv[1])
expected_path = Path(sys.argv[2])
wanted_action = sys.argv[3]
with plan_path.open(encoding='utf-8') as handle:
    plan = json.load(handle)
with expected_path.open(encoding='utf-8') as handle:
    expected = json.load(handle)
if not plan.get('source', {}).get('file'):
    raise SystemExit('dry-run did not identify the frozen snapshot')
rows = plan.get('windows')
if not isinstance(rows, list) or len(rows) != len(expected):
    raise SystemExit(f'dry-run expected {len(expected)} rows, got {rows!r}')
if any('document_path' in row for row in rows):
    raise SystemExit('dry-run exposed a saved document_path field')
public_plan = json.dumps(plan, ensure_ascii=False)
# DesktopPlan intentionally emits a privacy-safe 64-character display title.
# These fixture titles contain no URL, so whitespace normalization plus truncation
# exactly mirrors the public preview without requiring its private full title.
def preview_title(title):
    return ' '.join(title.split())[:64]
for saved in expected:
    if saved['document_path'] in public_plan:
        raise SystemExit('dry-run leaked a saved document path')
    matches = [
        row for row in rows
        if row.get('action') == wanted_action
        and row.get('title') == preview_title(saved['title'])
        and row.get('class') == saved['class']
        and row.get('at') == saved['at']
        and row.get('size') == saved['size']
    ]
    if len(matches) != 1:
        raise SystemExit(
            f'expected one {wanted_action!r} dry-run row for title/geometry {saved!r}, got {matches!r}'
        )
PY
}

assert_thaw_result() {
  local log=$1
  local expected_open=$2
  local expected_reopened=$3
  local expected_failed=$4
  python3 - "$log" "$expected_open" "$expected_reopened" "$expected_failed" <<'PY'
import re
import sys
from pathlib import Path

path = Path(sys.argv[1])
expected = tuple(map(int, sys.argv[2:]))
text = path.read_text(encoding='utf-8')
match = re.search(r'thawed:\s*(\d+) already open,\s*(\d+) reopened,\s*(\d+) skipped or failed', text)
if not match:
    raise SystemExit(f'could not parse thaw result: {text!r}')
actual = tuple(map(int, match.groups()))
if actual != expected:
    raise SystemExit(f'expected thaw result {expected}, got {actual}: {match.group(0)}')
PY
}

assert_restored_snapshot() {
  local snapshot=$1
  python3 - "$snapshot" "$expected_json" "$token" <<'PY'
import json
import sys
from pathlib import Path

snapshot_path = Path(sys.argv[1])
expected_path = Path(sys.argv[2])
token = sys.argv[3]
with snapshot_path.open(encoding='utf-8') as handle:
    snapshot = json.load(handle)
with expected_path.open(encoding='utf-8') as handle:
    expected = json.load(handle)
by_title = {row['title']: row for row in expected}
rows = [row for row in snapshot.get('windows', []) if token in row.get('title', '')]
if len(rows) != 2:
    raise SystemExit(f'expected two restored TextEdit windows, found {len(rows)}: {rows!r}')
for row in rows:
    saved = by_title.get(row.get('title'))
    if saved is None:
        raise SystemExit(f'restored unexpected title: {row!r}')
    if row.get('class') != saved['class']:
        raise SystemExit(f'restored class changed: expected {saved!r}, got {row!r}')
    if row.get('document_path') != saved['document_path']:
        raise SystemExit(f'restored document path changed: expected {saved!r}, got {row!r}')
    observed = row.get('at', []) + row.get('size', [])
    wanted = saved['at'] + saved['size']
    if len(observed) != 4 or any(abs(a - b) > 32 for a, b in zip(wanted, observed)):
        raise SystemExit(f'restored geometry differs by more than 32 points: expected {saved!r}, got {row!r}')
PY
}

bind_opened_textedit_pid() {
  local deadline=$((SECONDS + 20))
  local candidate command start
  while (( SECONDS < deadline )); do
    candidate=$(/usr/bin/pgrep -n -x TextEdit 2>/dev/null || true)
    if [[ "$candidate" =~ ^[0-9]+$ ]]; then
      case $'\n'"$existing_textedit_pids"$'\n' in
        *$'\n'"$candidate"$'\n'*) ;;
        *)
          command=$(/bin/ps -p "$candidate" -o comm= 2>/dev/null | /usr/bin/sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
          start=$(/bin/ps -p "$candidate" -o lstart= 2>/dev/null | /usr/bin/sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
          if [[ "$command" == */TextEdit.app/Contents/MacOS/TextEdit && -n "$start" ]]; then
            textedit_pid=$candidate
            textedit_command=$command
            textedit_start=$start
            return 0
          fi
          ;;
      esac
    fi
    sleep 0.2
  done
  printf 'open -n did not create a fresh, identifiable TextEdit process within 20 seconds.\n' >&2
  return 1
}

bind_textedit_pid() {
  local source=$1
  local prior_pid=$textedit_pid
  local prior_start=$textedit_start
  local snapshot_pid
  snapshot_pid=$(python3 - "$source" "$token" <<'PY'
import json
import sys
from pathlib import Path

path = Path(sys.argv[1])
token = sys.argv[2]
with path.open(encoding='utf-8') as handle:
    snapshot = json.load(handle)
rows = [row for row in snapshot.get('windows', []) if token in row.get('title', '')]
pids = {row.get('pid') for row in rows}
if len(rows) != 2 or len(pids) != 1 or not isinstance(next(iter(pids)), int) or next(iter(pids)) <= 0:
    raise SystemExit(f'could not bind an exact TextEdit PID from target snapshot: {rows!r}')
print(next(iter(pids)))
PY
)
  if [[ -n "$prior_pid" ]] && /bin/kill -0 "$prior_pid" 2>/dev/null \
    && [[ "$snapshot_pid" != "$prior_pid" ]]; then
    printf 'captured target windows belong to PID %s, not the TextEdit PID %s created by this smoke test (%s).\n' \
      "$snapshot_pid" "$prior_pid" "$prior_start" >&2
    exit 1
  fi
  textedit_pid=$snapshot_pid
  textedit_command=$(/bin/ps -p "$textedit_pid" -o comm= 2>/dev/null | /usr/bin/sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
  textedit_start=$(/bin/ps -p "$textedit_pid" -o lstart= 2>/dev/null | /usr/bin/sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
  case "$textedit_command" in
    */TextEdit.app/Contents/MacOS/TextEdit) ;;
    *)
      printf 'refusing to manage PID %s: target snapshot does not resolve to TextEdit (%s)\n' "$textedit_pid" "$textedit_command" >&2
      exit 1
      ;;
  esac
  if [[ -z "$textedit_start" ]]; then
    printf 'refusing to manage PID %s: no process start identity\n' "$textedit_pid" >&2
    exit 1
  fi
}

stop_textedit() {
  [[ -n "$textedit_pid" ]] || return 0
  if ! /bin/kill -0 "$textedit_pid" 2>/dev/null; then
    return 0
  fi
  local command start
  command=$(/bin/ps -p "$textedit_pid" -o comm= 2>/dev/null | /usr/bin/sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
  start=$(/bin/ps -p "$textedit_pid" -o lstart= 2>/dev/null | /usr/bin/sed 's/^[[:space:]]*//;s/[[:space:]]*$//')
  if [[ "$command" != "$textedit_command" || "$start" != "$textedit_start" || "$command" != */TextEdit.app/Contents/MacOS/TextEdit ]]; then
    printf 'refusing to signal reused/non-TextEdit PID %s\n' "$textedit_pid" >&2
    return 1
  fi
  printf '> kill -TERM %s (exact TextEdit PID created or recorded by this smoke)\n' "$textedit_pid"
  /bin/kill -TERM "$textedit_pid"
  local deadline=$((SECONDS + 20))
  while /bin/kill -0 "$textedit_pid" 2>/dev/null; do
    if (( SECONDS >= deadline )); then
      printf 'TextEdit PID %s did not exit after TERM.\n' "$textedit_pid" >&2
      return 1
    fi
    sleep 0.2
  done
}
trap 'stop_textedit || true' EXIT

printf 'Freeze & Thaw TextEdit smoke: %s\n' "$token" > "$document_one"
printf 'Freeze & Thaw TextEdit smoke: %s\n' "$token" > "$document_two"
existing_textedit_pids=$(/usr/bin/pgrep -x TextEdit 2>/dev/null || true)
printf '> open -n -a TextEdit %q %q --args -ApplePersistenceIgnoreState YES\n' "$document_one" "$document_two"
open -n -a TextEdit "$document_one" "$document_two" --args -ApplePersistenceIgnoreState YES >"$logs/open-textedit.log" 2>&1
bind_opened_textedit_pid

# Poll through freeze-thaw itself until its own capture sees the two windows.
# A nonzero first capture with the documented guidance is the authoritative
# AXIsProcessTrusted=false branch for this exact executable.
discovery_snapshot=''
for attempt in $(seq 1 20); do
  discovery_log="macos-discovery-$attempt.log"
  set +e
  invoke_freeze_thaw "$discovery_log" --state-dir "$state" freeze --name desktop-smoke-discovery
  capture_status=$?
  set -e
  if [[ $capture_status -ne 0 ]]; then
    if contains_accessibility_denial "$logs/$discovery_log"; then
      verify_accessibility_denial
      exit 0
    fi
    printf 'freeze failed before the two TextEdit windows were captured.\n' >&2
    exit 1
  fi
  candidate=$(latest_snapshot)
  if make_seed_snapshot "$candidate" 2>"$logs/textedit-discovery-check.log"; then
    discovery_snapshot=$candidate
    break
  fi
  sleep 0.5
done
if [[ -z "$discovery_snapshot" ]]; then
  cat "$logs/textedit-discovery-check.log" >&2
  printf 'TextEdit did not expose two separately titled windows through freeze-thaw within 10 seconds.\n' >&2
  exit 1
fi

# The derived snapshot contains only the two disposable target documents with
# known distinct rectangles. Thawing it places the live windows through the
# same macOS backend that production restore uses; no Apple Event is involved.
set +e
invoke_freeze_thaw macos-seed-placement.log --state-dir "$state" thaw --file "$seed_snapshot"
seed_thaw_status=$?
set -e
if [[ $seed_thaw_status -ne 0 ]]; then
  if contains_accessibility_denial "$logs/macos-seed-placement.log"; then
    printf 'MODE: accessibility-denied (freeze-thaw AXIsProcessTrusted=false); thaw denial text verified.\n' \
      | tee "$logs/macos-result.txt"
    exit 0
  fi
  printf 'freeze-thaw could not place the live TextEdit windows.\n' >&2
  exit 1
fi
assert_thaw_result "$logs/macos-seed-placement.log" 2 0 0

# Capture the product-applied geometry. The final fixture again contains only
# our two target documents, while preserving the real titles and final rects.
if ! invoke_freeze_thaw macos-freeze.log --state-dir "$state" freeze --name desktop-smoke; then
  exit 1
fi
captured_snapshot=$(latest_snapshot)
make_target_snapshot "$captured_snapshot"
bind_textedit_pid "$captured_snapshot"

if ! invoke_freeze_thaw macos-dry-run.json --state-dir "$state" thaw --dry-run --json --file "$target_snapshot"; then
  exit 1
fi
assert_plan_actions "$logs/macos-dry-run.json" "$expected_json" already_open

# The PID came from a snapshot whose two target titles were created by this
# script's open -n invocation. Revalidate executable and start time before
# signaling exactly that PID; never kill by process name or process tree.
stop_textedit

if ! invoke_freeze_thaw macos-closed-dry-run.json --state-dir "$state" thaw --dry-run --json --file "$target_snapshot"; then
  exit 1
fi
assert_plan_actions "$logs/macos-closed-dry-run.json" "$expected_json" will_relaunch

if ! invoke_freeze_thaw macos-thaw.log --state-dir "$state" thaw --file "$target_snapshot"; then
  exit 1
fi
assert_thaw_result "$logs/macos-thaw.log" 0 2 0

if ! invoke_freeze_thaw macos-restored-freeze.log --state-dir "$state" freeze --name desktop-smoke-restored; then
  exit 1
fi
restored_snapshot=$(latest_snapshot)
assert_restored_snapshot "$restored_snapshot"
bind_textedit_pid "$restored_snapshot"

if ! invoke_freeze_thaw macos-second-thaw.log --state-dir "$state" thaw --file "$target_snapshot"; then
  exit 1
fi
assert_thaw_result "$logs/macos-second-thaw.log" 2 0 0

if ! invoke_freeze_thaw macos-second-dry-run.json --state-dir "$state" thaw --dry-run --json --file "$target_snapshot"; then
  exit 1
fi
assert_plan_actions "$logs/macos-second-dry-run.json" "$expected_json" already_open
printf 'PASS: trusted macOS desktop smoke used freeze-thaw to place, restore, and re-check two TextEdit windows without Apple Events.\n' \
  | tee "$logs/macos-result.txt"
