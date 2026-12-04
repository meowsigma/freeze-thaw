"""Read-only owner check. Outputs digests and counts, never owner argv or titles."""
import hashlib
import json
import os
from pathlib import Path
import shlex
import subprocess
import tempfile

HOME = Path('/home/sigma')
STATE = HOME / '.local/state'
DATA = STATE / 'window-layout'
RUST = Path(os.environ.get('FREEZE_THAW_BIN', Path(__file__).resolve().parents[2] / 'target/debug/freeze-thaw')).resolve(strict=True)
PYTHON = HOME / '.local/bin/window-layout'
ENV = dict(os.environ, XDG_STATE_HOME=str(STATE))
assert os.environ.get('HYPRLAND_INSTANCE_SIGNATURE'), 'owner instance signature not exported'
assert Path(os.environ['XDG_RUNTIME_DIR']).resolve() == Path(f'/run/user/{os.getuid()}')
os.umask(0o077)


def run(*args):
    p = subprocess.run(args, env=ENV, capture_output=True, timeout=12)
    if p.returncode:
        raise SystemExit(f'{shlex.join(map(str, args))} exit {p.returncode}: {p.stderr.decode()}')
    return p.stdout


def sha(data):
    return hashlib.sha256(data).hexdigest()


def manifest():
    return {str(p.relative_to(DATA)): [p.stat().st_mtime_ns, sha(p.read_bytes())]
            for p in sorted(DATA.rglob('*')) if p.is_file()}


def compositor():
    return (run('hyprctl', 'clients', '-j'), run('hyprctl', 'getoption', 'animations:enabled'))


def protect_default_chromium(live):
    explicit = (DATA / 'current').read_text()
    src = Path(explicit) if explicit else max((DATA / 'freezes').glob('*.json'), default=None)
    if src is None:
        src = max((DATA / 'autosaves').glob('*.json'))
    saved = json.loads(src.read_bytes())['windows']
    for w in saved:
        chromium = w['class'].lower() in ('chromium-browser', 'chromium') or any('chromium' in Path(a.split(' ')[0]).name for a in (w.get('cmd') or [])[:1])
        if not chromium:
            continue
        # Require this browser to be unequivocally retained. Do not run a preview
        # that may inspect owner Chromium preferences to predict its startup mode.
        safe = any(c['mapped'] and c['workspace']['id'] > 0 and c['class'] == w['class']
                   and c['pid'] == w.get('pid') and c['address'] == w.get('address')
                   and c['title'] == w['title'] for c in live)
        if not safe:
            raise SystemExit(f'SAFETY: {RUST} thaw --dry-run: saved Chromium is not unequivocally retained; preview not run')


before = manifest()
watch_before = compositor()
protect_default_chromium(json.loads(watch_before[0]))
text = run(str(RUST), 'thaw', '--dry-run')
a = json.loads(run(str(RUST), 'thaw', '--dry-run', '--json'))
b = json.loads(run(str(PYTHON), 'thaw', '--dry-run', '--json'))
watch_after = compositor()
after = manifest()

assert 'THAW PLAN:' in text.decode()
proof = Path(tempfile.mkdtemp(prefix='wl-owner-proof-', dir=os.environ['TMPDIR']))
for name, value in [('state-before.json', before), ('state-after.json', after)]:
    (proof / name).write_text(json.dumps(value, indent=2) + '\n')
print('private evidence:', proof)
print('XDG_STATE_HOME:', ENV['XDG_STATE_HOME'])
print('file count:', len(before), len(after), 'unchanged:', before == after)
for name, old, new in zip(('clients -j', 'getoption animations:enabled'), watch_before, watch_after):
    print('hyprctl', name, 'unchanged:', old == new, 'sha256:', sha(old), sha(new))
print('animation:', watch_after[1].decode().strip())
for i, (left, right) in enumerate(zip(a['windows'], b['windows'])):
    fields = ('workspace', 'class', 'at', 'size', 'action', 'launch')
    diff = [k for k in fields if left.get(k) != right.get(k)]
    print('row', i, 'ws', left['workspace'], left['class'], left['action'], 'differences:', diff)
    if diff:
        print('row comparison digests:', *(sha(json.dumps({k: w.get(k) for k in fields}, sort_keys=True).encode()) for w in (left, right)))
rows = lambda p: [(w['workspace'], w['class'], w['at'], w['size'], w['action'], w.get('launch')) for w in p['windows']]
print('actions and argv match:', rows(a) == rows(b), 'windows:', len(a['windows']), len(b['windows']))
assert before == after and watch_before == watch_after and rows(a) == rows(b)
