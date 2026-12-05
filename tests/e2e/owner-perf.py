"""Measure candidate CLI against live windows/SQLite, with throwaway layout state only."""
import argparse
from collections import Counter
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

REPO = Path(__file__).resolve().parents[2]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--file', type=Path, required=True, help='owner snapshot to copy into scratch layout state')
parser.add_argument('--bin', type=Path, default=REPO / 'target/debug/freeze-thaw')
args = parser.parse_args()
assert os.environ.get('HYPRLAND_INSTANCE_SIGNATURE'), 'owner Hyprland instance required'
assert Path(os.environ['XDG_RUNTIME_DIR']).resolve() == Path(f'/run/user/{os.getuid()}')
os.umask(0o077)


def run(exe, verb, extra, env):
    started = time.monotonic()
    p = subprocess.Popen([exe, verb, *extra], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    # These commands emit bounded JSON or a status line. Drain both pipes
    # without Popen.wait(), so wait4 can collect this invocation's own usage.
    import selectors
    blobs = {'stdout': bytearray(), 'stderr': bytearray()}
    with selectors.DefaultSelector() as sel:
        for name in blobs:
            sel.register(getattr(p, name), selectors.EVENT_READ, name)
        try:
            while sel.get_map():
                for key, _ in sel.select(timeout=2):
                    data = os.read(key.fd, 65536)
                    if data:
                        blobs[key.data].extend(data)
                    else:
                        sel.unregister(key.fileobj)
                        key.fileobj.close()
                if time.monotonic() - started > 10:
                    raise TimeoutError(verb)
            _, status, usage = os.wait4(p.pid, 0)
            p.returncode = os.waitstatus_to_exitcode(status)
        finally:
            if p.returncode is None:
                p.kill()
                p.wait()
    elapsed = time.monotonic() - started
    # Linux exposes ru_maxrss in KiB; compare against decimal 150 MB.
    print(f'{verb}: exit={p.returncode} wall={elapsed:.4f}s max_rss={usage.ru_maxrss} KiB '
          f'cpu={usage.ru_utime + usage.ru_stime:.4f}s', flush=True)
    assert p.returncode == 0, verb
    assert elapsed < 1 and usage.ru_maxrss * 1024 < 150_000_000, verb
    return bytes(blobs['stdout'])


def db_files(home):
    result = {}
    for suffix in ('', '-wal', '-shm'):
        p = home / ('state.db' + suffix)
        try:
            s = p.stat()
        except FileNotFoundError:
            continue
        result[p.name] = (s.st_ino, s.st_size, s.st_mtime_ns)
    return result


exe = args.bin.resolve(strict=True)
hermes = Path.home() / '.hermes'
hermes_db = Path(os.environ.get('HERMES_HOME') or hermes)
watched = {hermes, hermes_db, Path('/tmp'), Path(os.environ['TMPDIR'])}
with tempfile.TemporaryDirectory(prefix='owner-perf-', dir=REPO / 'target') as state:
    env = dict(os.environ, XDG_STATE_HOME=state)
    freezes = Path(state) / 'window-layout/freezes'
    freezes.mkdir(parents=True)
    shutil.copyfile(args.file, freezes / args.file.name)
    before = {d: set(os.listdir(d)) for d in watched}
    sqlite_before = db_files(hermes_db)
    plan = json.loads(run(exe, 'thaw', ['--dry-run', '--json'], env))
    sessions = Counter(w['session']['found'] for w in plan['windows']
                       if w.get('session', {}).get('agent') == 'hermes')
    print('Hermes sessions:', sessions[True], 'found;', sessions[False], 'missing;', sessions[None], 'unverified')
    assert sessions == {True: 5}, sessions
    status = json.loads(run(exe, 'status', [], env))
    assert status['source']['file'] == str(freezes / args.file.name)
    output = run(exe, 'autosave', [], env).decode()
    assert 'autosaved ' in output, output
    assert len(list((freezes.parent / 'autosaves').glob('*.json'))) == 1
    print('scratch:', output.strip())
    after = {d: set(os.listdir(d)) for d in watched}
    for d in sorted(watched):
        print(f'{d}: listing unchanged={before[d] == after[d]} new={len(after[d] - before[d])}')
    sqlite_after = db_files(hermes_db)
    for name in sorted(sqlite_before.keys() | sqlite_after.keys()):
        print('Hermes SQLite', name, 'before/after (inode, size, mtime_ns):', sqlite_before.get(name), sqlite_after.get(name))
    assert before == after
    assert {k: v[0] for k, v in sqlite_before.items()} == {k: v[0] for k, v in sqlite_after.items()}
