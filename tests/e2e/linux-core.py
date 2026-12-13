"""CLI regressions on a query-only Unix socket; no compositor or GUI is launched."""
import json
import os
from pathlib import Path
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import threading
import unittest

BIN = Path(os.environ.get(
    'FREEZE_THAW_BIN', Path(__file__).resolve().parents[2] / 'target/debug/freeze-thaw'))


class LinuxCore(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='wl-core-')
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.state = self.root / 'state'
        self.freezes = self.state / 'freezes'
        self.freezes.mkdir(parents=True)
        self.tools = self.root / 'bin'
        self.tools.mkdir()
        scratch = self.root / 'scratch'
        scratch.mkdir()
        self.env = dict(os.environ, HOME=str(self.root), XDG_CONFIG_HOME=str(self.root / 'config'),
                        HERMES_HOME=str(self.root / 'hermes'), PATH=str(self.tools), TMPDIR=str(scratch),
                        HYPRLAND_INSTANCE_SIGNATURE='test', XDG_RUNTIME_DIR=str(self.root))
        path = self.root / 'hypr/test/.socket.sock'
        path.parent.mkdir(parents=True)
        self.sock = socket.socket(socket.AF_UNIX)
        self.addCleanup(self.sock.close)
        self.sock.bind(str(path))
        self.sock.listen()
        self.sock.settimeout(0.1)
        self.reply = {b'j/version': dict(tag='test'), b'j/clients': [],
                      b'j/monitors': [dict(id=0, name='TEST', x=0, y=0,
                      focused=True, activeWorkspace=dict(id=2))]}
        self.requests = []
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self.serve)
        self.thread.start()
        self.addCleanup(self.cleanup)

    def cleanup(self):
        self.stop.set()
        self.thread.join()
        self.assertLessEqual(set(self.requests), {b'j/version', b'j/clients', b'j/monitors'})

    def serve(self):
        while not self.stop.is_set():
            try:
                conn, _ = self.sock.accept()
            except TimeoutError:
                continue
            with conn:
                request = conn.recv(4096)
                self.requests.append(request)
                conn.sendall(json.dumps(self.reply.get(request)).encode())

    def cli(self, *args, check=True):
        p = subprocess.run([BIN, '--state-dir', self.state, *args], env=self.env,
                           capture_output=True, text=True, timeout=10)
        if check:
            self.assertEqual(p.returncode, 0, p.stderr)
        return p

    def freeze(self, **changes):
        w = dict(class_='foot', title='Example window', floating=False, at=[0, 0],
                 size=[300, 300], workspace=2, monitor=0, monitor_name='TEST')
        w.update(changes)
        w['class'] = w.pop('class_')
        path = self.freezes / '20260101-000000.json'
        path.write_text(json.dumps(dict(saved='2026-01-01 00:00:00', windows=[w])))
        return path

    def preview(self):
        return json.loads(self.cli('thaw', '--dry-run', '--json').stdout)

    def test_persistent_scope_limits_old_snapshot_without_modifying_it(self):
        path = self.freeze()
        data = json.loads(path.read_text())
        data['windows'] = [dict(data['windows'][0], workspace=i) for i in range(1, 10)]
        path.write_text(json.dumps(data))
        original = path.read_bytes()
        self.cli('scope', '1,2,3')
        for _ in range(3):
            self.assertEqual([w['workspace'] for w in self.preview()['windows']], [1,2,3])
        self.assertNotEqual(self.cli('scope', '0', check=False).returncode, 0)
        self.assertEqual(len(self.preview()['windows']), 3)
        self.cli('scope', 'all')
        self.assertEqual(len(self.preview()['windows']), 9)
        self.assertEqual(path.read_bytes(), original)

    def test_legacy_cold_browser_recovery_never_requests_blank_windows(self):
        (self.tools / 'chromium').symlink_to('/bin/false')
        path = self.freeze(class_='chromium', cmd=['chromium'], browser_root=str(self.root / 'profile'),
                           browser_profile='Default', title='Work - Chromium')
        doc = json.loads(path.read_text())
        doc['windows'] *= 4
        path.write_text(json.dumps(doc))
        self.env.pop('FT_RECOVER_BROWSER_SESSION', None)
        self.assertTrue(all(r['action']=='cannot_relaunch' for r in self.preview()['windows']))
        self.env['FT_RECOVER_BROWSER_SESSION'] = '1'
        rows = self.preview()['windows']
        self.assertEqual(len(rows), 4)
        for row in rows:
            self.assertEqual(row['action'], 'will_relaunch')
            self.assertIn('--restore-last-session', row['launch']['startup_argv'])
            self.assertNotIn('--new-window', row['launch']['argv'])
            self.assertFalse(row['launch']['fallback_if_no_match'])

    def test_legacy_agent_exact_store_and_argv(self):
        for exe in ['foot', 'bash']:
            (self.tools / exe).symlink_to('/bin/false')
        sid = 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee'
        store = self.root / '.gemini/antigravity-cli/conversations'
        store.mkdir(parents=True)
        for name in ['agy', 'agyapi']:
            self.freeze(shell_cmd=f'{name} --resume {sid}')
            db = store / (sid + '.db')
            self.assertEqual(len(self.preview()['windows'][0]['launch']['argv']), 2)
            db.touch()
            self.env.pop('FT_LEGACY_RESUME', None)
            self.assertEqual(len(self.preview()['windows'][0]['launch']['argv']), 2)
            self.env['FT_LEGACY_RESUME'] = f'{name}:{sid}'
            row = self.preview()['windows'][0]
            self.assertIn(f'FT_AGY_MODE={name} {name} --resume {sid}', row['launch']['argv'][-1])
            self.freeze(shell_cmd=f'{name} --resume {sid} --prompt bad')
            self.assertEqual(len(self.preview()['windows'][0]['launch']['argv']), 2)
            db.unlink()

    def test_legacy_browser_status_plan_and_login_agree(self):
        self.freeze(class_='brave-browser', cmd=['brave-browser', '--user-data-dir', str(self.root / 'other')])
        # These marker executables cannot launch a GUI. The offer is dismissed.
        for name in ['brave-browser', 'notify-send']:
            path = self.tools / name
            path.write_text('#!/bin/sh\nexit 0\n')
            path.chmod(0o700)
        self.reply[b'j/clients'] = [{'class': 'brave', 'title': 'Example window', 'floating': False,
                                     'at': [0, 0], 'size': [300, 300], 'workspace': {'id': 2},
                                     'monitor': 0, 'pid': 0, 'address': '0x1', 'mapped': True}]
        self.assertEqual(self.preview()['windows'][0]['action'], 'cannot_relaunch')
        status = json.loads(self.cli('status').stdout)
        login = self.cli('login').stdout
        offered = json.loads((self.state / 'status.json').read_text())
        self.assertEqual((status['missing'], login.strip(), offered['pending']),
                         (1, 'offered a thaw', True))

    def test_browser_tab_change_preserves_same_session_and_legacy_identity(self):
        # Current PID and an unchanged synthetic compositor address, but a new tab title.
        if getconf := shutil.which('getconf'):
            (self.tools / 'getconf').symlink_to(getconf)
        path = self.freeze(class_='chromium', title='Saved tab - Chromium', pid=os.getpid(),
                           address='0x123', cmd=['chromium'], tabs=['https://example.test/'], active=0)
        marker = self.tools / 'chromium'
        marker.write_text('#!/bin/sh\nexit 1\n')
        marker.chmod(0o700)
        self.reply[b'j/clients'] = [{'class': 'chromium', 'title': 'Switched tab - Chromium',
                                     'floating': False, 'at': [0, 0], 'size': [300, 300],
                                     'workspace': {'id': 2}, 'monitor': 0, 'pid': os.getpid(),
                                     'address': '0x123', 'mapped': True}]
        from datetime import datetime, timedelta
        snapshot = json.loads(path.read_text())
        for saved, signature, expected in (
            (datetime.now() - timedelta(days=1), 'test', 'already_open'),
            (datetime.now() + timedelta(seconds=2), None, 'already_open'),
            (datetime.now() - timedelta(days=1), None, 'will_relaunch'),
            (datetime.now() + timedelta(seconds=2), 'other-session', 'will_relaunch'),
        ):
            with self.subTest(signature=signature, expected=expected):
                snapshot['saved'] = saved.strftime('%Y-%m-%d %H:%M:%S')
                if signature is None:
                    snapshot.pop('hyprland_instance', None)
                else:
                    snapshot['hyprland_instance'] = signature
                path.write_text(json.dumps(snapshot))
                self.assertEqual(self.preview()['windows'][0]['action'], expected)
                status = json.loads(self.cli('status').stdout)
                self.assertEqual(status['missing'], int(expected == 'will_relaunch'))

    def test_corrupt_newest_is_skipped_in_status_and_preview(self):
        old = self.freeze()
        corrupt = self.freezes / '20260102-000000.json'
        corrupt.write_text('{')
        for report in (self.preview(), json.loads(self.cli('status').stdout)):
            self.assertEqual(report['source']['file'], str(old))
            self.assertTrue(any(str(corrupt) in w for w in report['warnings']))
        self.assertEqual(corrupt.read_text(), '{')

    def test_explicit_missing_and_invalid_sources_fail(self):
        self.freeze()
        corrupt = self.freezes / 'invalid.json'
        corrupt.write_text('{"saved":"2026-01-01 00:00:00","windows":[{}]}')
        for path in (self.freezes / 'missing.json', corrupt):
            for args in (('thaw', '--dry-run', '--file'), ('thaw', '--file'), ('use',)):
                with self.subTest(path=path, args=args):
                    p = self.cli(*args, path, check=False)
                    self.assertNotEqual(p.returncode, 0, p.stdout)
                    self.assertIn(str(path), p.stderr)
        (self.state / 'current').write_text(str(corrupt))
        self.assertNotEqual(self.cli('thaw', '--dry-run', check=False).returncode, 0)

    def db(self):
        self.freeze(shell_cmd='hermes --resume test_sid')
        db = Path(self.env['HERMES_HOME']) / 'state.db'
        db.parent.mkdir()
        return db

    def use_sqlite(self, db, mode):
        sqlite = self.tools / 'sqlite3'
        # Inspect the actual argv and scratch tree while SQLite is running,
        # so a transient copy cannot escape the post-run manifest check.
        import shlex
        uri = db.as_uri().replace('file://', 'file:', 1) + mode
        scratch = shlex.quote(self.env['TMPDIR'])
        binary = shlex.quote(shutil.which('sqlite3'))
        sqlite.write_text(f"""#!/bin/sh
for p in {scratch}/*; do [ -e "$p" ] && exit 91; done
for arg do [ "$arg" = {shlex.quote(uri)} ] && exec {binary} "$@"; done
exit 92
""")
        sqlite.chmod(0o700)

    @unittest.skipUnless(shutil.which('sqlite3'), 'requires sqlite3')
    def test_preview_without_sidecars_uses_live_immutable_db(self):
        db = self.db()
        with sqlite3.connect(db) as conn:
            conn.executescript("CREATE TABLE sessions(id PRIMARY KEY); INSERT INTO sessions VALUES ('test_sid');")
        self.use_sqlite(db, '?mode=ro&immutable=1')
        before = {p.name: (p.read_bytes(), p.stat().st_mtime_ns) for p in db.parent.iterdir()}
        self.assertTrue(self.preview()['windows'][0]['session']['found'])
        self.assertEqual(before, {p.name: (p.read_bytes(), p.stat().st_mtime_ns) for p in db.parent.iterdir()})
        self.assertEqual(list(Path(self.env['TMPDIR']).iterdir()), [])

    @unittest.skipUnless(shutil.which('sqlite3'), 'requires sqlite3')
    def test_preview_resolves_uncheckpointed_wal_without_a_temp_copy(self):
        db = self.db()
        conn = sqlite3.connect(db)
        self.addCleanup(conn.close)
        conn.execute('PRAGMA journal_mode=WAL')
        conn.executescript("CREATE TABLE sessions(id PRIMARY KEY); INSERT INTO sessions VALUES ('test_sid');")
        self.use_sqlite(db, '?mode=ro')
        before = {p.name: p.read_bytes() for p in db.parent.iterdir()}
        self.assertEqual(set(before), {'state.db', 'state.db-shm', 'state.db-wal'})
        row = self.preview()['windows'][0]['session']
        self.assertTrue(row['found'], row)
        after = {p.name: p.read_bytes() for p in db.parent.iterdir()}
        self.assertEqual(set(before), set(after))
        for name in ('state.db', 'state.db-wal'):
            self.assertEqual(before[name], after[name])
        # SQLite can update an existing -shm index while serving a read-only WAL query.
        self.assertEqual(list(Path(self.env['TMPDIR']).iterdir()), [])

    @unittest.skipUnless(shutil.which('sqlite3'), 'requires sqlite3')
    def test_wal_without_shm_does_not_create_shared_memory(self):
        db = self.db()
        conn = sqlite3.connect(db)
        self.addCleanup(conn.close)
        conn.execute('PRAGMA journal_mode=WAL')
        conn.executescript("CREATE TABLE sessions(id PRIMARY KEY); INSERT INTO sessions VALUES ('test_sid');")
        Path(str(db) + '-shm').unlink()
        self.use_sqlite(db, '?mode=ro&immutable=1')
        row = self.preview()['windows'][0]['session']
        self.assertIsNone(row['found'], row)
        self.assertIn('WAL/SHM', row['warning'])
        self.assertEqual({p.name for p in db.parent.iterdir()}, {'state.db', 'state.db-wal'})
        self.assertEqual(list(Path(self.env['TMPDIR']).iterdir()), [])

    def test_sqlite_unavailable_is_not_session_missing(self):
        db = self.db()
        with sqlite3.connect(db) as conn:
            conn.executescript("CREATE TABLE sessions(id); INSERT INTO sessions VALUES ('test_sid');")
        row = self.preview()['windows'][0]['session']
        self.assertIsNone(row['found'])
        self.assertIn('sqlite3', row['warning'])

    def test_missing_hyprland_preflight_does_not_initialize_state(self):
        state = self.root / 'uninitialized-state'
        env = dict(self.env,
                   XDG_RUNTIME_DIR=str(self.root / 'no-hypr-runtime'),
                   HYPRLAND_INSTANCE_SIGNATURE='missing',
                   XDG_CURRENT_DESKTOP='GNOME', WAYLAND_DISPLAY='wayland-0', DISPLAY=':0')
        p = subprocess.run([BIN, '--state-dir', state, 'freeze'], env=env,
                           capture_output=True, text=True, timeout=10)
        self.assertNotEqual(p.returncode, 0, p.stdout)
        self.assertIn('only Hyprland is supported on Linux', p.stderr)
        self.assertIn('XDG_CURRENT_DESKTOP=GNOME', p.stderr)
        self.assertIn('WAYLAND_DISPLAY=wayland-0', p.stderr)
        self.assertIn('DISPLAY=:0', p.stderr)
        self.assertFalse(state.exists(), p.stderr)

    def test_stale_hyprland_socket_preflight_does_not_initialize_state(self):
        state = self.root / 'uninitialized-state'
        signature = 'stale'
        path = self.root / 'hypr' / signature / '.socket.sock'
        path.parent.mkdir(parents=True)
        stale = socket.socket(socket.AF_UNIX)
        stale.bind(str(path))
        stale.close()
        env = dict(self.env, HYPRLAND_INSTANCE_SIGNATURE=signature)
        p = subprocess.run([BIN, '--state-dir', state, 'freeze'], env=env,
                           capture_output=True, text=True, timeout=10)
        self.assertNotEqual(p.returncode, 0, p.stdout)
        self.assertIn('preflighting Hyprland IPC', p.stderr)
        self.assertFalse(state.exists(), p.stderr)

    def tool(self, name, body):
        path = self.tools / name
        path.write_text('#!/bin/sh\n' + body + '\n')
        path.chmod(0o700)

    def test_failed_login_prompt_keeps_pending_and_blocks_autosave(self):
        self.freeze()
        self.tool('notify-send', 'echo "no notification daemon" >&2; exit 1')
        p = self.cli('login', check=False)
        self.assertNotEqual(p.returncode, 0, p.stdout)
        self.assertNotIn('offered a thaw', p.stdout)
        self.assertIn('no notification daemon', p.stderr)
        self.assertIn('freeze-thaw thaw --dry-run', p.stderr)
        self.assertTrue(json.loads((self.state / 'status.json').read_text())['pending'])
        self.assertTrue((self.state / 'pending-thaw').read_text().startswith('offered '))
        autosave = self.cli('autosave')
        self.assertIn('is still pending', autosave.stdout)
        self.assertFalse(any((self.state / 'autosaves').glob('*.json')))
        self.cli('seen')
        self.assertNotIn('still pending', self.cli('autosave').stdout)

    def test_stale_or_legacy_offer_markers_do_not_block_autosave(self):
        import time
        self.freeze()
        for marker in ('', f'offered {int(time.time()) - 31 * 60}'):
            with self.subTest(marker=marker):
                (self.state / 'pending-thaw').write_text(marker)
                self.assertNotIn('still pending', self.cli('autosave').stdout)
                self.assertTrue(json.loads(self.cli('status').stdout)['pending'])

    def test_accepted_login_thaw_that_restores_nothing_does_not_fail_the_service(self):
        self.freeze(class_='fixture', cmd=['fixture-exe'])
        self.tool('notify-send', 'echo default')
        p = self.cli('login', check=False)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertIn('nothing thawed', p.stdout)
        self.assertEqual((self.state / 'pending-thaw').read_text(), 'partial')

    def test_login_waits_for_a_late_hyprland_socket(self):
        self.freeze()
        self.tool('notify-send', 'exit 0')
        env = dict(self.env, HYPRLAND_INSTANCE_SIGNATURE='late')
        late = self.root / 'hypr/late'
        timer = threading.Timer(1.5, lambda: late.symlink_to(self.root / 'hypr/test'))
        timer.start()
        self.addCleanup(timer.cancel)
        p = subprocess.run([BIN, '--state-dir', self.state, 'login'], env=env,
                           capture_output=True, text=True, timeout=20)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(p.stdout.strip(), 'offered a thaw')
        self.assertIn('waiting for Hyprland', p.stderr)

    def test_thaw_that_restores_nothing_fails_and_keeps_the_reminder(self):
        self.freeze(class_='fixture', cmd=['fixture-exe'])
        self.tool('notify-send', 'exit 0')
        (self.state / 'pending-thaw').write_text('offered')
        p = self.cli('thaw', '--quiet', check=False)
        self.assertNotEqual(p.returncode, 0, p.stdout)
        self.assertIn('nothing thawed', p.stdout)
        self.assertNotIn('🔥', p.stdout)
        self.assertIn('restore.log', p.stdout)
        self.assertTrue((self.state / 'pending-thaw').exists())
        # The offer was taken; only the reminder stays, so autosave may run.
        self.assertNotIn('still pending', self.cli('autosave').stdout)

    def test_malformed_monitor_telemetry_fails_preview(self):
        self.freeze()
        self.reply[b'j/monitors'] = None
        p = self.cli('thaw', '--dry-run', check=False)
        self.assertNotEqual(p.returncode, 0, p.stdout)
        self.assertIn('monitors', p.stderr)


if __name__ == '__main__':
    unittest.main()
