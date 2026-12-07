"""Herdr update gating against stored app sessions, with no real host calls."""
import json
import contextlib
import os
from pathlib import Path
import sqlite3
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'scripts'))
import update


class HcUpdateGate(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix='nd-update-hc-')
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name)
        self.state = self.home / 'state'
        (self.state / 'runtime').mkdir(parents=True)
        self.record = self.home / '.config/namedrop/hc.json'
        self.record.parent.mkdir(parents=True)
        self.record.write_text(json.dumps(dict(state=str(self.state))))
        env = dict(HOME=str(self.home), HERDR_PLUGIN_STATE_DIR=str(self.state),
                   HERDR_SOCKET_PATH='/fixture/herdr.sock', HERDR_PANE_ID='source',
                   HERDR_WORKSPACE_ID='w', HC_SOCKET=str(self.home / 'core.sock'),
                   XDG_STATE_HOME=str(self.home / 'xdg-state'), XDG_CONFIG_HOME=str(self.home / 'xdg-config'),
                   XDG_RUNTIME_DIR=str(self.home / 'xdg-runtime'))
        self.patch(mock.patch.dict(os.environ, env, clear=True))
        self.patch(mock.patch('subprocess.run', side_effect=AssertionError('no host CLI calls')))
        self.patch(mock.patch.object(update, 'session_panes', side_effect=lambda: ([dict(
            _socket='/fixture/herdr.sock', workspace_id='w', pane_id='source')], [])))
        self.socket = self.patch(mock.patch('socket.socket')).return_value.__enter__.return_value
        self.socket.recv.return_value = b'{"jsonrpc":"2.0","id":1,"result":{"core":{"id":"expected"}}}\n'
        with contextlib.closing(sqlite3.connect(self.state / 'namedrop.sqlite3')) as db, db:
            for source in ('src/store.rs', 'src/store/coordination.rs'):
                schema = (ROOT / source).read_text().split('const SCHEMA: &str = r#"', 1)[1].split('"#;', 1)[0]
                db.executescript(schema)
            db.execute(f'PRAGMA user_version={update.SCHEMA_VERSION}')
            db.execute("INSERT INTO pane_addresses VALUES ('hc:expected','w','a','a',0,0,0)")
            db.execute("INSERT INTO pane_bindings VALUES ('hc:expected','w','b','a','p',1,'t',0,NULL)")
            db.execute("INSERT INTO agent_session_observations VALUES ('hc:expected','w','o','a','session','idle',1)")
            db.execute("INSERT INTO integration_registrations VALUES ('hc:expected','w','r','a','session','codex','1','x',1)")

    def patch(self, patcher):
        value = patcher.start()
        self.addCleanup(patcher.stop)
        return value

    def test_registered_live_hc_blocks_breaking_update(self):
        state, agents = update.preflight()
        self.assertEqual([p['_socket'] for p in agents], ['hc:expected'])
        self.assertEqual(state['session_count'], 1)
        self.socket.sendall.assert_called_once_with(b'{"jsonrpc":"2.0","id":1,"method":"server.status","params":{}}\n')

    def test_live_update_keeps_legacy_gate(self):
        for sessions, expected in [([], []), ([['hc:expected', 'session']], ['hc:expected'])]:
            with self.subTest(sessions=sessions):
                (self.state / 'runtime/legacy-sessions.json').write_text(json.dumps(dict(
                    sessions=sessions, codex_ready=True, packages_ready=True)))
                state, agents = update.preflight(live=True)
                self.assertEqual([p['_socket'] for p in agents], expected)
                self.assertEqual(state['session_count'], 1)

    def test_stopped_hc_is_excluded(self):
        self.socket.connect.side_effect = FileNotFoundError('missing')
        state, agents = update.preflight()
        self.assertEqual(agents, [])
        self.assertEqual(state['stopped_rex_servers'], ['hc:expected'])
        self.assertEqual(state['other_servers'], [])

    def test_uncertain_hc_stays_counted_and_unverified(self):
        for failure in ('identity', 'permission', 'timeout'):
            with self.subTest(failure=failure):
                self.socket.recv.return_value = b'{"jsonrpc":"2.0","id":1,"result":{"core":{"id":"other"}}}\n'
                self.socket.connect.side_effect = {'identity': None, 'permission': PermissionError('denied'),
                                                   'timeout': TimeoutError('timed out')}[failure]
                state, agents = update.preflight()
                self.assertEqual([p['_socket'] for p in agents], ['hc:expected'])
                self.assertEqual(state['other_servers'], ['hc:expected'])
                self.assertEqual(state['unchecked_rex_servers'][0][0], 'hc:expected')

    def test_no_matching_registration_preserves_rex_only_survey(self):
        for record in (None, dict(state=str(self.home / 'other-state'))):
            with self.subTest(record=record):
                if record is None:
                    self.record.unlink()
                else:
                    self.record.write_text(json.dumps(record))
                with mock.patch.object(update, 'rex_session_panes', wraps=update.rex_session_panes) as survey:
                    state, agents = update.preflight()
                    survey.assert_called_once_with()
                self.assertEqual(agents, [])
                self.assertEqual(state['session_count'], 0)
                self.socket.connect.assert_not_called()

    def test_existing_herdr_pane_is_not_counted_twice(self):
        with contextlib.closing(sqlite3.connect(self.state / 'namedrop.sqlite3')) as db, db:
            for table in ('pane_addresses', 'pane_bindings', 'agent_session_observations', 'integration_registrations'):
                db.execute(f"UPDATE {table} SET session_socket_id='/fixture/herdr.sock'")
            db.execute("UPDATE pane_bindings SET pane_id='source'")
        with mock.patch.object(update, 'session_panes', return_value=([dict(
                _socket='/fixture/herdr.sock', workspace_id='w', pane_id='source',
                agent='codex', agent_session={'value': 'session'})], [])):
            state, agents = update.preflight()
        self.assertEqual(state['session_count'], 1)
        self.assertEqual(len(agents), 1)

    def test_rex_remains_counted_without_hc_registration(self):
        self.record.unlink()
        with contextlib.closing(sqlite3.connect(self.state / 'namedrop.sqlite3')) as db, db:
            for table in ('pane_addresses', 'pane_bindings', 'agent_session_observations', 'integration_registrations'):
                db.execute(f"UPDATE {table} SET session_socket_id='rex:/fixture/rex.sock'")
        state, agents = update.preflight()
        self.assertEqual(state['session_count'], 1)
        self.assertEqual([p['_socket'] for p in agents], ['rex:/fixture/rex.sock'])
        self.socket.sendall.assert_not_called()


if __name__ == '__main__':
    unittest.main()
