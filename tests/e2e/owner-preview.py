"""Owner-authorized read-only proof. Logs counts, never titles, URLs, or session IDs."""
import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

HOME = Path.home()
DATA = HOME / '.local/state/window-layout'
CONFIG = Path(os.environ.get('XDG_CONFIG_HOME') or HOME / '.config')
RUST = Path(os.environ.get('FREEZE_THAW_BIN', Path(__file__).resolve().parents[2] / 'target/debug/freeze-thaw')).resolve(strict=True)
assert os.environ.get('HYPRLAND_INSTANCE_SIGNATURE'), 'owner instance signature not exported'
assert Path(os.environ['XDG_RUNTIME_DIR']).resolve() == Path(f'/run/user/{os.getuid()}')
os.umask(0o077)
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--file', type=Path)
args = parser.parse_args()


def run(*argv):
    p = subprocess.run(argv, capture_output=True, timeout=45)
    if p.returncode:
        raise SystemExit(f'{Path(argv[0]).name} exited {p.returncode}; see command diagnostics locally')
    return p.stdout


def sha(data):
    return hashlib.sha256(data).hexdigest()


def manifest():
    return {str(p.relative_to(DATA)): [p.stat().st_mtime_ns, sha(p.read_bytes())]
            for p in sorted(DATA.rglob('*')) if p.is_file()}


def compositor():
    return (run('hyprctl', 'clients', '-j'), run('hyprctl', 'getoption', 'animations:enabled'))


def file_stat(path):
    s = path.stat()
    return (s.st_dev, s.st_ino, s.st_mtime_ns, s.st_size)


def preferences():
    inputs = set()
    for config in {CONFIG, HOME / '.config'}:
        roots = {config / 'chromium', *config.glob('brave*'), *(config / 'BraveSoftware').glob('Brave*')}
        for root in roots:
            inputs.update(root.glob('*/Preferences'))
            local_state = root / 'Local State'
            if local_state.is_file():
                inputs.add(local_state)
    return {str(p): file_stat(p) for p in sorted(inputs)}


def hermes_database_files():
    profiles = HOME / '.hermes/profiles'
    roots = {HOME / '.hermes', Path(os.environ.get('HERMES_HOME') or HOME / '.hermes'),
             *(p for p in profiles.glob('*') if p.is_dir())}
    directory_entries = {str(root): sorted(p.name for p in root.iterdir()) for root in roots if root.is_dir()}
    files = {}
    for root in roots:
        for name in ('state.db', 'state.db-wal', 'state.db-shm'):
            path = root / name
            try:
                files[str(path)] = file_stat(path)
            except FileNotFoundError:
                pass
    return files, directory_entries


before = manifest()
watch_before = compositor()
prefs_before = preferences()
db_before, entries_before = hermes_database_files()
argv = [str(RUST), '--state-dir', str(DATA), 'thaw', '--dry-run']
if args.file:
    argv.extend(['--file', str(args.file)])
started = time.monotonic()
a = json.loads(run(*argv, '--json'))
elapsed = time.monotonic() - started
db_after, entries_after = hermes_database_files()
prefs_after = preferences()
watch_after = compositor()
after = manifest()

proof = Path(tempfile.mkdtemp(prefix='wl-owner-proof-', dir=os.environ['TMPDIR']))
for name, value in [('state-before.json', before), ('state-after.json', after),
                    ('prefs-before.json', prefs_before), ('prefs-after.json', prefs_after),
                    ('sqlite-before.json', db_before), ('sqlite-after.json', db_after)]:
    (proof / name).write_text(json.dumps(value, indent=2) + '\n')
print('private evidence:', proof)
print('layout state files:', len(before), len(after), 'sha256+mtime unchanged:', before == after)
for name, old, new in zip(('clients -j', 'getoption animations:enabled'), watch_before, watch_after):
    print('hyprctl', name, 'unchanged:', old == new, 'sha256:', sha(old), sha(new))
print('Chromium and Brave Preferences/Local State files:', len(prefs_before), len(prefs_after),
      'mtime+size unchanged:', prefs_before == prefs_after)
identity = lambda files: {p: s[:2] for p, s in files.items()}
new_entries = sum(len(set(names) - set(entries_before.get(root, []))) for root, names in entries_after.items())
print('Hermes SQLite files:', len(db_before), len(db_after), 'mtime+size unchanged:', db_before == db_after,
      'inode unchanged:', identity(db_before) == identity(db_after), 'new directory entries:', new_entries)
main_db = Path(os.environ.get('HERMES_HOME') or HOME / '.hermes')
for path in sorted(db_before.keys() | db_after.keys()):
    if Path(path).parent == main_db or db_before.get(path) != db_after.get(path):
        print('SQLite', Path(path).name, 'before/after (inode, mtime_ns, size):',
              db_before.get(path, (None, None, None, None))[1:], db_after.get(path, (None, None, None, None))[1:])
print('preview rows:', len(a['windows']), 'seconds:', round(elapsed, 3))
for w in a['windows']:
    if any(x in w['class'].lower() for x in ('brave', 'chromium')):
        print('browser preview:', 'workspace', w['workspace'], w['class'], w['action'])
sessions = Counter({True: 0, False: 0, None: 0})
for w in a['windows']:
    if (session := w.get('session')) and session['agent'] == 'hermes':
        sessions[session['found']] += 1
print('Hermes sessions found:', sessions[True], 'missing:', sessions[False], 'unverified:', sessions[None])
assert a['source'] and before == after and watch_before == watch_after and prefs_before == prefs_after
assert identity(db_before) == identity(db_after) and new_entries == 0
assert sessions[True] > 0 and sessions[None] == 0
