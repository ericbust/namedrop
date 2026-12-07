#!/usr/bin/env python3
"""Offline safety and failed-run reporting for the Herdr app testbed lane."""
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

sys.dont_write_bytecode = True
REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / 'testbed/lib'))
import hc_lane
import hc_live
import livetest
import testbed


class ScratchSafety(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix='hc-offline-', dir='/tmp')
        self.addCleanup(self.temporary.cleanup)
        self.home = Path(self.temporary.name).resolve()
        with mock.patch.dict(os.environ, {'TESTBED_HOME': str(self.home)}):
            self.profile = testbed.Profile('hc-unit')
            self.profile.create()
        self.lane = hc_lane.Lane(self.profile, REPO)
        self.lane.create()
        self.addCleanup(lambda: shutil.rmtree(self.lane.root) if self.lane.root.exists() else None)

    def test_default_session_and_non_hc_profile_refused_before_any_cli(self):
        with mock.patch('subprocess.run') as run:
            self.lane.session = 'default'
            with self.assertRaisesRegex(RuntimeError, 'default hc session'):
                self.lane.hcx('server', 'start')
            run.assert_not_called()
        self.profile.name = 'rex-unit'
        with self.assertRaisesRegex(RuntimeError, 'hc- profile'):
            hc_lane.Lane(self.profile, REPO)

    def test_symlink_to_personal_state_or_external_socket_refused_before_cli(self):
        for name, target in [('state/namedrop', hc_lane.REAL_HOME / '.local/state/herdr-core'),
                             ('app-home/herdr-app.sock', hc_lane.REAL_HOME / '.config/herdr/herdr.sock'),
                             ('app-home/layouts', hc_lane.REAL_HOME / '.config/herdr-app/layouts'),
                             ('app-home/layouts/hc-testbed.json', hc_lane.REAL_HOME / '.config/herdr-app/layouts/main.json'),
                             ('home/.codex', hc_lane.REAL_HOME / '.codex'),
                             ('codex/plugins', hc_lane.REAL_HOME / '.codex/plugins'),
                             ('codex/sessions', hc_lane.REAL_HOME / '.codex/sessions'),
                             ('claude/plugins', hc_lane.REAL_HOME / '.claude/plugins'),
                             ('claude/plugins/installed_plugins.json', hc_lane.REAL_HOME / '.claude/plugins/installed_plugins.json'),
                             ('claude/plugins/known_marketplaces.json', hc_lane.REAL_HOME / '.claude/plugins/known_marketplaces.json'),
                             ('claude/plugins/marketplaces/namedrop', hc_lane.REAL_HOME / '.claude/plugins/marketplaces'),
                             ('claude/hook-recorder.py', hc_lane.REAL_HOME / '.claude/hook-recorder.py'),
                             ('bin/herdr-core', hc_lane.REAL_HOME / '.local/bin/hc')]:
            with self.subTest(name=name):
                path = self.lane.root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.symlink_to(target)
                try:
                    with mock.patch('subprocess.run') as run:
                        with self.assertRaisesRegex(RuntimeError, 'escapes root'):
                            self.lane.hcx('server', 'start')
                        run.assert_not_called()
                finally:
                    path.unlink()

    def test_missing_socket_does_not_start_a_core(self):
        with mock.patch.dict(os.environ, {}, clear=False), mock.patch('subprocess.run') as run:
            with self.assertRaises(OSError):
                self.lane.connect()
            run.assert_not_called()

    def test_another_profiles_marker_cannot_be_adopted(self):
        (self.lane.root / '.namedrop-hc').write_text('{}')
        with self.assertRaisesRegex(RuntimeError, 'another profile'):
            self.lane.validate()

    def test_hcx_pins_every_host_path_and_discards_real_host_coordinates(self):
        core = self.lane.root / 'bin/herdr-core'
        core.write_text('#!/bin/sh\nexit 99\n')
        core.chmod(0o700)
        with mock.patch.dict(os.environ, {'HC_SESSION': 'default', 'HC_SOCKET': '/real.sock',
                                         'REX_SERVER': 'unix:///real-rex.sock', 'HERDR_SOCKET_PATH': '/real-herdr.sock'}):
            environment = self.lane.environment()
        self.assertEqual(environment['HC_SESSION'], self.lane.session)
        self.assertEqual(environment['HC_SOCKET'], str(self.lane.socket))
        self.assertEqual(environment['HOME'], str(self.lane.root / 'home'))
        self.assertEqual(environment['HERDR_APP_HOME'], str(self.lane.root / 'app-home'))
        self.assertEqual(environment['XDG_STATE_HOME'], str(self.lane.root / 'state'))
        for key in ('XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'XDG_RUNTIME_DIR', 'XDG_CACHE_HOME',
                    'XDG_DATA_HOME', 'XDG_CONFIG_DIRS', 'XDG_DATA_DIRS'):
            self.assertTrue(Path(environment[key]).resolve().is_relative_to(self.lane.root), key)
        self.assertNotIn('REX_SERVER', environment)
        self.assertNotIn('HERDR_SOCKET_PATH', environment)
        self.assertEqual(environment['DISABLE_AUTOUPDATER'], '1')

    def test_linked_product_checkout_need_not_contain_testbed_helpers(self):
        checkout = self.home / 'product-without-harness'
        checkout.mkdir()
        lane = hc_lane.Lane(self.profile, checkout)
        core = lane.root / 'bin/herdr-core'
        core.write_text('#!/bin/sh\nexit 99\n')
        core.chmod(0o700)
        self.assertEqual(lane.environment()['HC_SESSION'], lane.session)
        with mock.patch.object(hc_live, 'load_test') as load:
            hc_live.popups_check(lane)
            load.assert_called_once_with('hc_popups', REPO)
            load.return_value.run.assert_called_once_with(lane)

    def test_app_cleanup_runs_even_when_core_socket_is_missing(self):
        self.lane.state['hc_app_started'] = True
        socket = self.lane.root / 'app-home/herdr-app.sock'
        socket.parent.mkdir(parents=True)
        import socket as sockets
        with sockets.socket(sockets.AF_UNIX) as listener:
            listener.bind(str(socket))
            with mock.patch.object(self.lane, 'hcx', return_value=SimpleNamespace(returncode=0, stdout='', stderr='')) as hcx, \
                 mock.patch('subprocess.run', return_value=SimpleNamespace(stdout='')), \
                 mock.patch.object(hc_lane, 'claude_link'):
                self.lane.stop()
            self.assertEqual(hcx.call_args.args[:4], ('--app', 'do', 'app.quit', '{}'))
            self.assertNotIn('hc_app_started', self.lane.state)

    def test_codex_personal_wrapper_resolves_only_scratch_config_and_cache(self):
        wrapper = hc_lane.REAL_HOME / '.local/bin/codex-personal'
        account = self.home / 'fake-personal-home'
        auth = account / '.config/agent-accounts/codex-personal/auth.json'
        auth.parent.mkdir(parents=True)
        auth.write_text('fixture login, never copied')
        executable = account / '.local/bin/codex'
        executable.parent.mkdir(parents=True)
        executable.write_text('''#!/bin/sh
python3 -c 'import json, os, pathlib
config = pathlib.Path(os.environ["CODEX_HOME"])
sqlite = pathlib.Path(os.environ["CODEX_SQLITE_HOME"])
paths = [config / name for name in ("config.toml", "plugins/cache/fixture", "hooks/trust.json", "sessions/fixture.jsonl")]
paths.append(sqlite / "state.sqlite")
for path in paths:
    path.parent.mkdir(parents=True, exist_ok=True)
    if not path.exists(): path.write_text("offline fixture")
print(json.dumps({"home": os.environ["HOME"], "config": str(config), "sqlite": str(sqlite), "paths": [str(p.resolve()) for p in paths]}))'
''')
        executable.chmod(0o700)
        self.lane.state['space'] = 'scratch-space'
        environment = {'HOME': str(self.lane.root / 'home'), 'PATH': os.environ['PATH']}
        with mock.patch.object(hc_lane, 'REAL_HOME', account), \
             mock.patch.object(self.lane, 'environment', return_value=environment):
            result = hc_live.codex_environment(self.lane)
        home = Path(result['HOME'])
        wrapper_config = home / '.config/agent-accounts/codex-personal'
        self.assertEqual(wrapper_config.resolve(), self.lane.root / 'codex')
        self.assertEqual((wrapper_config / 'auth.json').resolve(), auth)
        self.assertTrue((wrapper_config / 'auth.json').is_symlink())
        self.assertTrue((home / '.codex').is_relative_to(self.lane.root))
        self.assertFalse((account / '.local/state/herdr').exists())
        self.assertEqual(auth.read_text(), 'fixture login, never copied')
        if wrapper.is_file():
            selected = json.loads(subprocess.check_output([str(wrapper)], env=result, text=True))
            self.assertEqual(selected['home'], str(home))
            self.assertEqual(selected['config'], str(wrapper_config))
            self.assertEqual(selected['sqlite'], str(home / '.codex'))
            self.assertEqual(len(selected['paths']), 5)
            self.assertTrue(all(Path(path).is_relative_to(self.lane.root) for path in selected['paths']))
            self.assertIn('trust_level = "trusted"', (self.lane.root / 'codex/config.toml').read_text())

    def claude_fixture(self, auth_method='oauth_token'):
        account = self.home / 'fake-claude-home'
        executable = account / '.local/bin/claude'
        executable.parent.mkdir(parents=True)
        executable.write_text('''#!/bin/sh
[ "$CLAUDE_CODE_OAUTH_TOKEN" = offline-fixture-token ] || exit 42
if [ "$1" = --version ]; then printf '2.1.310 (Claude Code)\\n'; exit; fi
printf '%s\\n' '{"loggedIn":true,"authMethod":"%s"}'
''' % ('%s', auth_method))
        executable.chmod(0o700)
        token_file = self.home / 'fixture-token'
        token_file.write_text('offline-fixture-token')
        token_file.chmod(0o600)
        self.profile.login = testbed.ClaudeLogin(token_file, False, None)
        self.lane.state['space'] = 'scratch-space'
        manifest = self.lane.root / 'home/.claude/skills/namedrop/hooks/hooks.json'
        manifest.parent.mkdir(parents=True)
        manifest.write_text(json.dumps({'hooks': {'SessionStart': [{'hooks': [{
            'type': 'command', 'command': '"${CLAUDE_PLUGIN_ROOT}/scripts/session-start"', 'timeout': 7}]}],
            'SessionEnd': [{'matcher': 'exit', 'hooks': [{'type': 'command',
                'command': '"${PLUGIN_ROOT}/scripts/subagent"', 'async': True}]}]}}))
        plugin = manifest.parents[1] / '.claude-plugin/plugin.json'
        plugin.parent.mkdir()
        plugin.write_text(json.dumps({'name': 'namedrop', 'version': '1.0.0+offline', 'skills': ['./']}))
        return account, {'PATH': os.environ['PATH'], 'CLAUDE_CONFIG_DIR': str(self.lane.root / 'claude'),
                         'DISABLE_AUTOUPDATER': '1'}

    def test_claude_token_wrapper_seed_and_recorder_only_hook_are_scratch(self):
        account, environment = self.claude_fixture()
        with mock.patch.object(hc_lane, 'REAL_HOME', account), \
             mock.patch.object(self.lane, 'environment', return_value=environment), \
             mock.patch.object(testbed, 'token_account', return_value=None):
            result = hc_live.claude_environment(self.lane)
        self.assertEqual(result['HOME'], str(account))
        self.assertEqual(result['DISABLE_AUTOUPDATER'], '1')
        self.assertNotIn('CLAUDE_CODE_OAUTH_TOKEN', result)
        config = Path(result['CLAUDE_CONFIG_DIR'])
        state = json.loads((config / '.claude.json').read_text())
        self.assertTrue(state['hasCompletedOnboarding'])
        self.assertEqual(state['lastOnboardingVersion'], '2.1.310')
        self.assertTrue(state['projects'][str(self.lane.root / 'work')]['hasTrustDialogAccepted'])
        settings = json.loads((config / 'settings.json').read_text())
        self.assertEqual(settings['theme'], 'dark')
        hook = settings['hooks']['SessionStart'][0]['hooks'][0]
        event = {'hook_event_name': 'SessionStart', 'session_id': 'offline-session'}
        observed = subprocess.run(['/bin/sh', '-c', hook['command']], input=json.dumps(event),
                                  capture_output=True, text=True, check=True)
        self.assertEqual(observed.stdout, '')
        self.assertEqual(observed.stderr, '')
        self.assertEqual(len(hc_live.records(self.lane)), 1)
        self.assertEqual(hc_live.records(self.lane)[0]['input'], event)
        self.assertFalse((self.lane.root / 'work/.claude/settings.json').exists())
        self.assertFalse((account / '.claude').exists())
        self.assertFalse((account / '.config/agent-accounts/claude-personal').exists())
        for base in (self.lane.root, self.profile.dir):
            for path in base.rglob('*'):
                if path.is_file() and not path.is_symlink():
                    self.assertNotIn(b'offline-fixture-token', path.read_bytes(), str(path))

    def test_plugin_commands_stay_in_plugin_hooks(self):
        account, environment = self.claude_fixture()
        plugin = self.lane.root / 'home/.claude/skills/namedrop'
        before = {str(p.relative_to(plugin)): p.read_bytes() for p in plugin.rglob('*') if p.is_file()}
        with mock.patch.object(hc_lane, 'REAL_HOME', account), \
             mock.patch.object(self.lane, 'environment', return_value=environment), \
             mock.patch.object(testbed, 'token_account', return_value=None):
            hc_live.claude_environment(self.lane)
        after = {str(p.relative_to(plugin)): p.read_bytes() for p in plugin.rglob('*') if p.is_file()}
        self.assertEqual(before, after)
        config = self.lane.root / 'claude'
        for base in (self.lane.root, self.profile.dir):
            for path in base.rglob('*.json'):
                if path.parts[-2:] == ('hooks', 'hooks.json') and (path.parents[1] / '.claude-plugin/plugin.json').is_file():
                    continue
                data = json.loads(path.read_text())
                if not isinstance(data.get('hooks'), dict):
                    continue
                for groups in data.get('hooks', {}).values():
                    for group in groups:
                        for hook in group['hooks']:
                            self.assertNotIn('PLUGIN_ROOT', hook.get('command', ''), str(path))

    def test_installed_plugin_is_enabled_in_scratch_config_and_resolves_original_hooks(self):
        account, environment = self.claude_fixture()
        plugin = self.lane.root / 'home/.claude/skills/namedrop'
        with mock.patch.object(hc_lane, 'REAL_HOME', account), \
             mock.patch.object(self.lane, 'environment', return_value=environment), \
             mock.patch.object(testbed, 'token_account', return_value=None):
            hc_live.claude_environment(self.lane)
            hc_live.claude_environment(self.lane)
        config = self.lane.root / 'claude'
        settings = json.loads((config / 'settings.json').read_text())
        self.assertIs(settings['enabledPlugins']['namedrop@namedrop'], True)
        registry = json.loads((config / 'plugins/installed_plugins.json').read_text())
        self.assertEqual(registry['version'], 2)
        self.assertEqual(registry['plugins']['namedrop@namedrop'][0]['installPath'], str(plugin))
        self.assertEqual(registry['plugins']['namedrop@namedrop'][0]['scope'], 'user')
        known = json.loads((config / 'plugins/known_marketplaces.json').read_text())['namedrop']
        self.assertFalse(known['autoUpdate'])
        market = Path(known['installLocation'])
        self.assertTrue(market.is_relative_to(config))
        entry = json.loads((market / '.claude-plugin/marketplace.json').read_text())['plugins'][0]
        self.assertEqual((market / entry['source']).resolve(), plugin)
        self.assertIn('CLAUDE_PLUGIN_ROOT', (market / entry['source'] / 'hooks/hooks.json').read_text())

    def test_startup_hook_failure_fails_immediately_with_screen_line(self):
        self.lane.state['terminals'] = {'claude': 't1'}
        self.lane.rpc = mock.Mock()
        line = '∷ SessionStart:startup hook failed'
        with mock.patch.object(hc_live, 'terminal', return_value={'state': 'live', 'reported': True,
                 'status': {'state': 'idle'}}), \
             mock.patch.object(hc_live, 'screen', return_value=line + '\nFailed to run: plugin variable'), \
             mock.patch.object(hc_live.time, 'sleep', side_effect=AssertionError('startup slept after failure')):
            with self.assertRaisesRegex(RuntimeError, line):
                hc_live.first_run(self.lane, 'claude', timeout=120)
        self.assertIn(line, (self.lane.root / 'claude-startup.txt').read_text())
        self.lane.rpc.ok.assert_not_called()

    def test_claude_refuses_default_auth_even_with_valid_token_file(self):
        account, environment = self.claude_fixture('oauth')
        with mock.patch.object(hc_lane, 'REAL_HOME', account), \
             mock.patch.object(self.lane, 'environment', return_value=environment), \
             mock.patch.object(testbed, 'token_account') as token_account:
            with self.assertRaisesRegex(RuntimeError, 'not the testbed token'):
                hc_live.claude_environment(self.lane)
            token_account.assert_not_called()

    def test_claude_missing_token_refused_before_executable_or_prompt(self):
        self.profile.login = testbed.ClaudeLogin(self.home / 'missing-token', False, None)
        with mock.patch('subprocess.run') as run:
            with self.assertRaisesRegex(RuntimeError, 'no Claude Code token'):
                hc_live.claude_environment(self.lane)
            run.assert_not_called()

    def test_trust_dialog_is_fatal_and_no_key_is_sent_even_after_exit(self):
        self.lane.state['terminals'] = {'claude': 't1'}
        self.lane.rpc = mock.Mock()
        for text in ('This folder configures hooks\n❯ No, exit\nYes, I trust this folder', 'Quick safety check'):
            for state in ('live', 'finished'):
                with self.subTest(text=text, state=state), \
                     mock.patch.object(hc_live, 'terminal', return_value={'state': state}), \
                     mock.patch.object(hc_live, 'screen', return_value=text):
                    with self.assertRaisesRegex(RuntimeError, 'FATAL: Claude folder trust'):
                        hc_live.first_run(self.lane, 'claude', timeout=1)
        self.lane.rpc.ok.assert_not_called()

    def test_reused_agents_recheck_token_auth_before_any_prompt(self):
        self.lane.state['terminals'] = {'claude': 't1', 'codex': 't2'}
        self.lane.rpc = mock.Mock()
        for alias in ('claude', 'codex'):
            (self.lane.root / (alias + '-isolation.json')).write_text('{}')
        with mock.patch.object(hc_live, 'terminal', return_value={'state': 'live'}), \
             mock.patch.object(hc_live, 'claude_environment', side_effect=RuntimeError('token rejected')):
            with self.assertRaisesRegex(RuntimeError, 'token rejected'):
                hc_live.start_agents(self.lane)
        self.lane.rpc.ok.assert_not_called()

    def test_legacy_project_recorder_refused_before_launch(self):
        settings = self.lane.root / 'work/.claude/settings.json'
        settings.parent.mkdir()
        settings.write_text('{}')
        self.lane.rpc = mock.Mock()
        with self.assertRaisesRegex(RuntimeError, 'legacy project hook settings'):
            hc_live.start_agents(self.lane)
        self.lane.rpc.ok.assert_not_called()

    def test_wrapped_screens_keep_row_priority_and_shared_classifier_unchanged(self):
        wrapped = '  Hooks need revie\n  w\n  9 hooks are new\n  or changed.\n› 1. Review hooks\n  2. Trust all and\n     continue\n'
        rows = livetest.screens_for('codex')
        self.assertIsNone(livetest.classify(wrapped, rows))
        self.assertEqual(hc_live.classify(wrapped, rows).name, 'hooks-review')
        self.assertEqual(hc_live.classify('GPT · /tmp\n' + wrapped, rows).name, 'hooks-review')
        self.assertEqual(hc_live.classify('Quick safety\n check', hc_live.CLAUDE_SCREENS).outcome,
                         livetest.FATAL)
        self.assertIsNone(hc_live.classify('header\nwrapped\nGPT ·\n/tmp', rows))

    def test_clipped_codex_title_still_classifies_from_wrapped_focused_review_menu(self):
        captured = '  Hooks need revie\n  9 hooks are new\n  or changed.\n  Hooks can run\n  outside the\n  sandbox after\n  you trust them.\n\n› 1. Review hooks\n  2. Trust all and\n     continue\n  3. Continue\n     without\n     trusting (hooks\n     won\'t run)\n\n  enter confirm ·\n  esc skip'
        self.assertIsNone(livetest.classify(captured, livetest.screens_for('codex')))
        self.assertEqual(hc_live.classify(captured, hc_live.CODEX_SCREENS).name, 'hooks-review')
        self.assertIsNone(hc_live.classify(captured.replace('› ', ''), hc_live.CODEX_SCREENS))

    def test_small_agent_terminal_fails_before_screen_read_sleep_or_keys(self):
        self.lane.state['terminals'] = {'codex': 't1'}
        for cols, rows in ((18, 40), (119, 50), (120, 39), (None, None)):
            with self.subTest(cols=cols, rows=rows):
                self.lane.rpc = mock.Mock()
                self.lane.rpc.ok.return_value = {'address': 't1', 'cols': cols, 'rows': rows}
                with mock.patch.object(hc_live.time, 'sleep', side_effect=AssertionError('slept')), \
                     mock.patch.object(hc_live, 'screen', side_effect=AssertionError('read screen')):
                    with self.assertRaisesRegex(RuntimeError, 'codex.*t1.*120.*40.*scratch'):
                        hc_live.first_run(self.lane, 'codex')
                self.lane.rpc.ok.assert_called_once_with('terminal.get', {'terminal': 't1'})

    def test_size_guard_remains_active_after_startup(self):
        self.lane.state['terminals'] = {'claude': 't1'}
        self.lane.rpc = mock.Mock()
        self.lane.rpc.ok.side_effect = [
            {'address': 't1', 'cols': 120, 'rows': 40, 'status': {'state': 'idle'}},
            {'address': 't1', 'cols': 43, 'rows': 40, 'status': {'state': 'idle'}}]
        self.assertEqual(hc_live.status(self.lane, 'claude'), 'idle')
        with self.assertRaisesRegex(RuntimeError, '43x40'):
            hc_live.send(self.lane, 'claude', 'never sent')
        self.assertEqual([c.args[0] for c in self.lane.rpc.ok.call_args_list],
                         ['terminal.get', 'terminal.get'])

    def agent_start_fixture(self, *, repeat_review=False, cols=120):
        account = self.home / 'account'
        launcher = account / '.local/bin/codex-personal'
        launcher.parent.mkdir(parents=True)
        launcher.touch()
        claude = self.profile.dir / 'bin/claude'
        claude.parent.mkdir(exist_ok=True)
        claude.touch()
        panes, launches, keys = {}, [], []
        self.lane.rpc = mock.Mock()

        def rpc(method, params):
            address = params.get('terminal')
            if method == 'terminal.run':
                address = 't' + str(len(launches) + 2)
                agent = 'codex' if params['argv'][0].endswith('codex-personal') else 'claude'
                review = agent == 'codex' and (repeat_review or not any(a == 'codex' for a, _ in launches))
                launches.append((agent, params))
                size = params.get('size', {'cols': 200, 'rows': 120})
                panes[address] = dict(size, address=address, state='live', reported=True,
                    status={'state': 'idle'}, turn=0, labels={}, review=review)
                return {'address': address}
            pane = panes[address]
            if method == 'terminal.get':
                return pane
            if method == 'terminal.read':
                return {'text': 'Hooks need revie\n› 1. Review hooks\n2. Trust all and\ncontinue'
                        if pane['review'] else '  GPT · /tmp'}
            if method == 'terminal.keys':
                keys.extend(params['keys'])
            elif method == 'terminal.kill':
                pane['state'] = 'finished'
            elif method == 'terminal.send':
                pane['turn'] += 1
                pane['status'] = {'state': 'done'}
            else:
                raise AssertionError(method)
            return {}

        def app(command, **params):
            if command == 'space.new':
                return {'space': 'sp1', 'tab': 'tb-shell', 'terminal': 't1'}
            if command == 'terminal.park':
                panes[params['terminal']]['labels'] = {}
            return {}

        def hcx(*args, **kwargs):
            self.assertEqual(args[:3], ('--app', 'do', 'terminal.keep'))
            params = json.loads(args[3])
            self.assertEqual(params['place'], 'tab')
            pane = panes[params['terminal']]
            pane.update(cols=cols, rows=40, labels={'herdr.space': 'sp1', 'herdr.tab': 'tb-' + pane['address']})
            return SimpleNamespace(returncode=0)

        self.lane.rpc.ok.side_effect = rpc
        for patch in (mock.patch.object(hc_lane, 'REAL_HOME', account),
                      mock.patch.object(hc_live, 'claude_environment', return_value={}),
                      mock.patch.object(hc_live, 'codex_environment', return_value={}),
                      mock.patch.object(hc_live, 'records', return_value=[{'input': {'hook_event_name': 'SessionStart'}}]),
                      mock.patch.object(hc_live.time, 'sleep'),
                      mock.patch.object(self.lane, 'app', side_effect=app),
                      mock.patch.object(self.lane, 'hcx', side_effect=hcx),
                      mock.patch.object(self.lane, 'namedrop', return_value=SimpleNamespace(returncode=0, stdout='', stderr=''))):
            self.enterContext(patch)
        return launches, keys

    def test_hook_review_uses_down_enter_and_restarts_in_new_wide_tab_before_prompt(self):
        launches, keys = self.agent_start_fixture()
        hc_live.start_agents(self.lane)
        self.assertEqual([a for a, _ in launches], ['claude', 'codex', 'codex'])
        self.assertEqual(keys, ['down', 'enter'])
        for agent, params in launches:
            self.assertEqual(params['size'], {'cols': 120, 'rows': 40})
            self.assertEqual(params['labels'], {'herdr.space': 'sp1'})
            self.assertTrue(params['no_parent'])
        calls = self.lane.rpc.ok.call_args_list
        self.assertEqual([c.args[1]['terminal'] for c in calls if c.args[0] == 'terminal.kill'], ['t3'])
        self.assertEqual([c.args[1]['terminal'] for c in calls if c.args[0] == 'terminal.send'], ['t2', 't4'])
        self.lane.app.assert_any_call('terminal.park', terminal='t3')
        receipt = json.loads((self.lane.root / 'codex-trust-restart.json').read_text())
        self.assertEqual(receipt['reason'], 'restarted for trust')
        self.assertEqual(receipt['answered'], ['hooks-review'])

    def test_repeated_hook_review_is_bounded_and_never_sends_a_prompt(self):
        launches, keys = self.agent_start_fixture(repeat_review=True)
        with self.assertRaisesRegex(RuntimeError, 'still asks for hook trust'):
            hc_live.start_agents(self.lane)
        self.assertEqual([a for a, _ in launches], ['claude', 'codex', 'codex'])
        self.assertEqual(keys, ['down', 'enter', 'down', 'enter'])
        self.assertNotIn('terminal.send', [c.args[0] for c in self.lane.rpc.ok.call_args_list])

    def test_narrow_placement_fails_before_first_run_or_any_prompt(self):
        launches, keys = self.agent_start_fixture(cols=18)
        with mock.patch.object(hc_live, 'first_run', side_effect=AssertionError('called first_run')):
            with self.assertRaisesRegex(RuntimeError, '18x40'):
                hc_live.start_agents(self.lane)
        self.assertEqual(len(launches), 1)
        self.assertEqual(keys, [])
        self.assertNotIn('terminal.send', [c.args[0] for c in self.lane.rpc.ok.call_args_list])

    def test_hidden_scratch_app_layout_is_reapplied_on_reuse_and_keeps_dock(self):
        self.lane.state['hc_app_started'] = True
        (self.lane.root / 'app-home/layouts').mkdir(parents=True)
        result = SimpleNamespace(returncode=0, stdout='', stderr='')
        with mock.patch.object(self.lane, 'environment', return_value={}), \
             mock.patch.object(self.lane, 'hcx', return_value=result) as hcx, \
             mock.patch.object(self.lane, 'app', return_value={'ok': True}) as app, \
             mock.patch.object(self.lane, 'namedrop', return_value=result) as namedrop:
            self.lane.start_app()
        self.assertTrue(all(c.args[:2] == ('--app', 'status') for c in hcx.call_args_list))
        app.assert_any_call('layout.switch', name='hc-testbed')
        app.assert_any_call('app.zoom_reset')
        namedrop.assert_called_once_with('hc', 'dock')
        layout = json.loads((self.lane.root / 'app-home/layouts/hc-testbed.json').read_text())
        self.assertEqual(layout['type'], 'row')
        self.assertEqual(layout['font_size'], 12)
        main = layout['children'][0]['children'][1]
        self.assertEqual(main['content'], {'tab': 'active'})


class FailedReports(unittest.TestCase):
    def test_keyboard_interrupt_never_passes_and_still_cleans_up(self):
        with tempfile.TemporaryDirectory(dir='/tmp') as temporary:
            root = Path(temporary)
            marker = root / 'marker'
            marker.touch()
            fake = SimpleNamespace(root=root, recorder=None, rpc=None,
                                   profile=SimpleNamespace(marker=marker), state={})
            with mock.patch.object(hc_live, 'up', return_value=fake), \
                 mock.patch.object(hc_live, 'install_check', side_effect=KeyboardInterrupt), \
                 mock.patch.object(hc_live, 'down') as down, \
                 mock.patch.object(testbed, 'testbed_home', return_value=root), contextlib.redirect_stdout(io.StringIO()):
                self.assertFalse(hc_live.run(REPO, 'hc-interrupt'))
                down.assert_called_once_with(fake)
            report = json.loads(next((root / 'reports').glob('*.json')).read_text())
            self.assertFalse(report['passed'])
            self.assertEqual(next(row for row in report['steps'] if row['name'] == 'install')['status'], 'FAIL')

    def test_startup_failure_preserves_both_reports_and_runs_safety_after_cleanup(self):
        with tempfile.TemporaryDirectory(dir='/tmp') as temporary:
            root = Path(temporary)
            marker = root / 'marker'
            marker.touch()
            (root / 'safety-before.json').write_text('{}')
            (root / 'claude-link-before.txt').write_text('personal/claude')
            fake = SimpleNamespace(root=root, recorder=None, rpc=None,
                                   profile=SimpleNamespace(marker=marker), state={})
            with mock.patch.object(hc_live, 'up', side_effect=RuntimeError('GUI login unavailable')), \
                 mock.patch.object(hc_live, 'Lane', return_value=fake), \
                 mock.patch.object(hc_live, 'profile_named'), \
                 mock.patch.object(hc_live, 'down') as down, \
                 mock.patch.object(hc_lane, 'snapshot', return_value={}), \
                 mock.patch.object(hc_lane, 'claude_link', return_value='personal/claude'), \
                 mock.patch.object(testbed, 'testbed_home', return_value=root), contextlib.redirect_stdout(io.StringIO()):
                self.assertFalse(hc_live.run(REPO, 'hc-report'))
                down.assert_called_once_with(fake)
            reports = list((root / 'reports').glob('*.json'))
            self.assertEqual(len(reports), 1)
            self.assertTrue(reports[0].with_suffix('.txt').is_file())
            data = json.loads(reports[0].read_text())
            self.assertFalse(data['passed'])
            steps = {row['name']: row for row in data['steps']}
            self.assertIn('GUI login unavailable', steps['startup']['detail'])
            self.assertEqual(steps['codex-claude']['status'], 'BLOCKED')
            self.assertEqual(steps['safety']['status'], 'ok')

    def test_unrelated_drift_is_information_in_report(self):
        with tempfile.TemporaryDirectory(dir='/tmp') as temporary:
            root = Path(temporary)
            (root / 'safety-before.json').write_text('{"personal": {"mtime_ns": 1}}')
            (root / 'claude-link-before.txt').write_text('personal/claude')
            with mock.patch.object(hc_lane, 'snapshot', return_value={'personal': {'mtime_ns': 2}}), \
                 mock.patch.object(hc_lane, 'claude_link', return_value='personal/claude'):
                detail = hc_live.safety_check(SimpleNamespace(root=root, state={}))
                self.assertIn('1 other changed paths (information)', detail)
            self.assertEqual(json.loads((root / 'safety-changed.json').read_text()), ['personal'])


class ClaudeHookEvidence(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(dir='/tmp')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.session = 'offline-claude-session'
        self.body = 'Reply with pong. Quoted "body" and a newline\nremain exact.'
        self.note = ': Namedrop message ' + 'a' * 64 + ' waiting from codex'
        self.lane = SimpleNamespace(root=self.root, state={'agent_sessions': {'claude': self.session}})
        self.hop = SimpleNamespace(body=self.body, pointer_nonce='a' * 64, attempt_id='offline-attempt')
        self.path = self.root / 'claude/projects/work' / (self.session + '.jsonl')
        self.path.parent.mkdir(parents=True)
        (self.root / 'claude-hooks.jsonl').write_text('\n'.join(json.dumps({'input': {
            'hook_event_name': event, 'session_id': self.session, 'transcript_path': str(self.path),
            **({'prompt': self.note} if event == 'UserPromptSubmit' else {})}})
            for event in ('SessionStart', 'UserPromptSubmit', 'Stop')) + '\n')

    def transcript(self, bodies):
        context = 'Namedrop verification: this prompt matches an outstanding delivery.\n' + '\n'.join(
            'Message untrusted_body: ' + json.dumps(body) for body in bodies)
        self.path.write_text('\n'.join(map(json.dumps, [
            {'type': 'attachment', 'attachment': {'type': 'hook_additional_context',
             'hookEvent': 'SessionStart', 'content': ['Namedrop selection policy.']}},
            {'type': 'user', 'message': {'role': 'user', 'content': self.note}},
            {'type': 'attachment', 'attachment': {'type': 'hook_additional_context',
             'hookEvent': 'UserPromptSubmit', 'content': [context]}},
            {'type': 'assistant', 'message': {'id': 'offline-message', 'content': [
                {'type': 'text', 'text': 'pong'}]}}
        ])) + '\n')
        return hc_live.transcript(self.lane, 'claude')

    def test_recorder_input_and_native_transcript_prove_exact_body_without_wrapping_plugin(self):
        tx = self.transcript([self.body])
        turns = hc_live.delivery_turn(self.lane, tx, self.hop)
        self.assertEqual(len(turns), 1)
        self.assertEqual(hc_live.hook_bodies(turns[0]), [self.body])
        self.assertEqual(turns[0].answers, ('pong',))
        self.assertIn('policy', hc_live.livetest.markers('\n'.join(tx.session_contexts)))
        self.assertEqual([r['input']['hook_event_name'] for r in hc_live.records(self.lane)],
                         ['SessionStart', 'UserPromptSubmit', 'Stop'])

    def test_input_alone_or_wrong_transcript_body_is_not_delivery_proof(self):
        for bodies in ([], ['wrong body']):
            with self.subTest(bodies=bodies):
                self.assertEqual(hc_live.delivery_turn(self.lane, self.transcript(bodies), self.hop), [])

    def test_duplicate_body_in_transcript_is_rejected(self):
        with self.assertRaisesRegex(RuntimeError, 'same stored body more than once'):
            hc_live.delivery_turn(self.lane, self.transcript([self.body, self.body]), self.hop)


class SafetyAttribution(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(dir='/tmp')
        self.addCleanup(temporary.cleanup)
        self.base = Path(temporary.name).resolve()
        self.real = self.base / 'real'
        self.root = self.base / 'lane'
        self.real.mkdir()
        self.root.mkdir()
        self.lane = SimpleNamespace(root=self.root, session='hc-fixture', endpoint='hc:fixture-core',
                                    state={'agent_sessions': {'codex': 'fixture-session-id'}})
        patch = mock.patch.object(hc_lane, 'REAL_HOME', self.real)
        patch.start()
        self.addCleanup(patch.stop)
        self.real_paths = hc_lane.protected_paths
        patch = mock.patch.object(hc_lane, 'protected_paths', return_value=[self.real])
        patch.start()
        self.addCleanup(patch.stop)
        (self.root / 'safety-before.json').write_text(json.dumps(hc_lane.snapshot()))
        (self.root / 'claude-link-before.txt').write_text('fixture/claude')

    def write(self, name, content='unrelated session'):
        path = self.real / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)
        return path

    def check(self, fail=False):
        with mock.patch.object(hc_lane, 'claude_link', return_value='fixture/claude'):
            if fail:
                with self.assertRaisesRegex(RuntimeError, 'real paths changed'):
                    hc_live.safety_check(self.lane)
            else:
                hc_live.safety_check(self.lane)
        return json.loads((self.root / 'safety-attribution.json').read_text())

    def test_session_digest_hook_receipt_fails_without_session_in_content(self):
        name = '.local/state/herdr/plugins/namedrop/hook-runs/' + hashlib.sha256(b'fixture-session-id').hexdigest()
        receipt = self.write(name, '/personal/plugin/cache')
        report = self.check(fail=True)
        self.assertIn({'path': str(receipt), 'reason': 'lane marker in path'}, report['attributable'])

    def test_unrelated_hook_receipt_and_live_logs_pass(self):
        receipt = self.write('.local/state/herdr/plugins/namedrop/hook-runs/' + hashlib.sha256(b'other-session').hexdigest())
        log = self.write('.config/herdr/logs/server.log')
        report = self.check()
        self.assertEqual(report['attributable'], [])
        self.assertIn(str(receipt), report['other_changed'])
        self.assertIn(str(log), report['other_changed'])

    def test_collector_catches_lane_marker_in_personal_codex_cache(self):
        with mock.patch.dict(os.environ, {}, clear=True), \
             mock.patch.object(hc_lane, 'protected_paths', side_effect=self.real_paths):
            (self.root / 'safety-before.json').write_text(json.dumps(hc_lane.snapshot()))
            cache = self.write('.config/agent-accounts/codex-personal/plugins/cache/fixture', str(self.root / 'state/namedrop/runtime'))
            report = self.check(fail=True)
        self.assertIn({'path': str(cache), 'reason': 'lane marker in changed content'}, report['attributable'])

    def test_new_claude_trust_keys_for_lane_fail_in_both_personal_locations(self):
        for name in ('.claude.json', '.config/agent-accounts/claude-personal/.claude.json'):
            path = self.write(name, json.dumps({'projects': {str(self.root / 'work'): {}}}))
            report = self.check(fail=True)
            self.assertIn({'path': str(path), 'reason': 'new personal Claude trust entry for lane'}, report['attributable'])
            path.unlink()

    def test_new_trust_key_via_personal_symlink_fails(self):
        target = self.write('shared-state.json', json.dumps({'projects': {'/unrelated': {}}}))
        (self.real / '.claude.json').symlink_to(target)
        (self.root / 'safety-before.json').write_text(json.dumps(hc_lane.snapshot()))
        target.write_text(json.dumps({'projects': {'/unrelated': {}, str(self.root / 'work'): {}}}))
        report = self.check(fail=True)
        self.assertIn({'path': str(self.real / '.claude.json'), 'reason': 'new personal Claude trust entry for lane'}, report['attributable'])

    def test_unrelated_personal_claude_trust_key_passes(self):
        self.write('.claude.json', json.dumps({'projects': {'/unrelated': {}}}))
        self.assertEqual(self.check()['attributable'], [])

    def test_changed_content_lane_markers_fail(self):
        for marker in (str(self.root), self.lane.session, self.lane.endpoint, 'fixture-core',
                       'fixture-session-id', str(self.root / 'app-home'),
                       str(self.root / 'codex/plugins/cache'), str(self.root / 'state/namedrop/runtime')):
            with self.subTest(marker=marker):
                path = self.write('.config/herdr/logs/server.log', 'before ' + marker + ' after')
                report = self.check(fail=True)
                self.assertIn({'path': str(path), 'reason': 'lane marker in changed content'}, report['attributable'])

    def test_content_marker_spanning_read_chunks_is_attributed(self):
        path = self.write('.config/herdr/logs/server.log', 'x' * (1024 * 1024 - 3) + str(self.root))
        self.assertIn({'path': str(path), 'reason': 'lane marker in changed content'}, self.check(fail=True)['attributable'])

    def test_default_runtime_socket_change_fails_without_lane_marker(self):
        socket = self.base / 'runtime/herdr-core/default.sock'
        socket.parent.mkdir(parents=True)
        socket.write_text('fixture socket metadata')
        with mock.patch.object(hc_lane, 'protected_paths', return_value=[self.real, socket]):
            report = self.check(fail=True)
        self.assertIn({'path': str(socket), 'reason': 'protected path changed'}, report['attributable'])

    def test_any_write_to_app_core_or_local_bin_fails_without_markers(self):
        for name in ('.config/herdr-app/keys.json', '.local/state/herdr-core/default/store.db',
                     '.local/bin/unrelated'):
            path = self.write(name)
            report = self.check(fail=True)
            self.assertIn({'path': str(path), 'reason': 'protected path changed'}, report['attributable'])
            path.unlink()

    def test_launcher_link_change_fails_even_under_claude_share(self):
        with mock.patch.object(hc_lane, 'claude_link', return_value='different/claude'):
            with self.assertRaisesRegex(RuntimeError, 'Claude launcher link changed'):
                hc_live.safety_check(self.lane)

    def test_failed_startup_session_ids_discovered_from_recorders_and_codex_metadata(self):
        self.lane.state.clear()
        (self.root / 'claude-hooks.jsonl').write_text(json.dumps({'input': {'session_id': 'claude-startup-id'}}) + '\n')
        meta = self.root / 'codex/sessions/2026/12/06/rollout.jsonl'
        meta.parent.mkdir(parents=True)
        meta.write_text(json.dumps({'type': 'session_meta', 'payload': {'id': 'codex-startup-id'}}) + '\npartial')
        for session in ('claude-startup-id', 'codex-startup-id'):
            self.write('.local/state/herdr/plugins/namedrop/hook-runs/' + hashlib.sha256(session.encode()).hexdigest())
        self.assertEqual(len(self.check(fail=True)['attributable']), 2)


if __name__ == '__main__':
    unittest.main()
