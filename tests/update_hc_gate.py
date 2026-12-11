"""Herdr update gating against stored app sessions, with no real host calls."""
import json
import contextlib
import io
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


class RuntimeRecognition(unittest.TestCase):
    def test_codex_and_unknown_records_require_codex_migration(self):
        for agent in ('codex', 'claude', 'claude-code', 'antigravity', 'agy',
                      'antigravity-cli', 'other', None):
            for pane in ({'agent': agent}, {'agent_session': {'agent': agent}}):
                with self.subTest(pane=pane):
                    self.assertEqual(update.is_codex(pane), agent in (None, 'codex'))
        self.assertTrue(update.is_codex({}))
        self.assertTrue(update.is_codex({'agent_session': None}))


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

    def retarget_binding(self, endpoint, pane='ghost'):
        with contextlib.closing(sqlite3.connect(self.state / 'namedrop.sqlite3')) as db, db:
            for table in ('pane_addresses', 'pane_bindings', 'agent_session_observations', 'integration_registrations'):
                db.execute(f'UPDATE {table} SET session_socket_id=?', (endpoint,))
            db.execute('UPDATE pane_bindings SET pane_id=?', (pane,))

    def test_live_herdr_ghost_binding_is_not_imported(self):
        self.retarget_binding('/fixture/herdr.sock')
        state, agents = update.preflight()
        self.assertEqual(agents, [])
        self.assertEqual(state['session_count'], 0)
        self.socket.connect.assert_not_called()

    def test_stopped_herdr_binding_is_not_surveyed(self):
        self.retarget_binding('/fixture/old-herdr.sock')
        self.socket.connect.side_effect = FileNotFoundError('missing')
        state, agents = update.preflight()
        self.assertEqual(agents, [])
        self.assertEqual(update.rex_notices(state), [])
        self.socket.connect.assert_not_called()

    def test_unchecked_rex_preserves_survey_with_hc_registered(self):
        self.retarget_binding('rex:/fixture/rex.sock')
        self.socket.connect.side_effect = PermissionError(13, 'denied')
        registered = update.preflight()
        self.record.unlink()
        unregistered = update.preflight()
        self.assertEqual(registered, unregistered)
        self.assertEqual(registered[0]['other_servers'], [])
        self.assertEqual(registered[0]['unchecked_rex_servers'], [('rex:/fixture/rex.sock', 'denied')])

    def test_hc_agent_label_names_herdr_app(self):
        _, agents = update.preflight()
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            update.show_agents(agents, {'workspace': {}, 'tab': {}})
        self.assertIn('[Herdr app: hc:expected]', output.getvalue())

    def test_hc_metadata_does_not_query_herdr(self):
        _, agents = update.preflight()
        with mock.patch.object(update, 'structured', return_value={
                'result': {'workspaces': [], 'tabs': []}}) as query:
            update.labels(agents)
        self.assertEqual(query.call_args_list, [
            mock.call('workspace', 'list', socket='/fixture/herdr.sock'),
            mock.call('tab', 'list', socket='/fixture/herdr.sock')])

    def test_hc_stopped_notice_names_herdr_app(self):
        self.socket.connect.side_effect = FileNotFoundError('missing')
        state, _ = update.preflight()
        self.assertEqual(update.rex_notices(state), [
            'Not counted: the Herdr app server at hc:expected is not running, so its sessions have ended.'])

    def test_hc_unchecked_notice_names_herdr_app(self):
        self.socket.connect.side_effect = PermissionError('denied')
        state, _ = update.preflight()
        self.assertEqual(update.rex_notices(state), [
            'Counted: could not check the Herdr app server at hc:expected (denied), so its sessions count as open.'])

    def test_hc_wait_prompt_does_not_claim_herdr_session(self):
        self.socket.connect.side_effect = PermissionError('denied')
        output = io.StringIO()
        with mock.patch.object(update, 'registration', return_value='fixture'), \
                mock.patch.object(update, 'labels', return_value={'workspace': {}, 'tab': {}}), \
                mock.patch('builtins.input', return_value='2'), contextlib.redirect_stdout(output):
            update.confirm_when_ready('fixture')
        self.assertIn('could not check the Herdr app server', output.getvalue())
        self.assertNotIn('another Herdr session: hc:', output.getvalue())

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
