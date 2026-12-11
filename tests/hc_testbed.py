#!/usr/bin/env python3
"""Offline safety and failed-run reporting for the Herdr app testbed lane."""
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

sys.dont_write_bytecode = True
REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / 'testbed/lib'))
import agy
import hc_lane
import hc_live
import livetest
import testbed


class ScratchSafety(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix='hc-offline-', dir='/tmp')
        self.addCleanup(self.temporary.cleanup)
        self.home = Path(self.temporary.name).resolve()
        self.enterContext(mock.patch.object(hc_lane, 'REAL_HOME', self.home / 'personal-home'))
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
                             ('app-home/mods', hc_lane.REAL_HOME / '.config/herdr-app/mods'),
                             ('app-home/mods/namedrop-name/main.js', hc_lane.REAL_HOME / '.config/herdr-app/mods/namedrop-name/main.js'),
                             ('Herdr.app/Contents/MacOS/Herdr', hc_lane.REAL_HOME / '.local/bin/herdr-app'),
                             ('source.json', hc_lane.REAL_HOME / '.codex/config.toml'),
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

    def test_product_processes_select_scratch_app_binary(self):
        with mock.patch.object(self.lane, 'hcx', return_value=SimpleNamespace(stdout='PATH=/usr/bin:/bin\n')):
            environment = self.lane.environment()
        self.assertEqual(environment['HERDR_APP_BIN_PATH'], str(self.lane.root / 'Herdr.app/Contents/MacOS/Herdr'))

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
        self.assertEqual(environment['CODEX_HOME'], str(self.lane.codex_home))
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
                 mock.patch('subprocess.run', return_value=SimpleNamespace(stdout='', stderr='', returncode=0)), \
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
        self.lane = hc_lane.Lane(self.profile, REPO)
        with mock.patch.object(hc_lane, 'REAL_HOME', account), \
             mock.patch.object(self.lane, 'environment', return_value=environment):
            result = hc_live.codex_environment(self.lane)
        home = Path(result['HOME'])
        wrapper_config = home / '.config/agent-accounts/codex-personal'
        config = wrapper_config / 'config.toml'
        for existing in ('', '[plugins.namedrop]\nenabled = true\n'):
            with self.subTest(existing=existing):
                config.write_text(existing)
                with mock.patch.object(hc_lane, 'REAL_HOME', account), \
                     mock.patch.object(self.lane, 'environment', return_value=environment):
                    hc_live.codex_environment(self.lane)
                content = config.read_text()
                root = content.split('[', 1)[0]
                self.assertEqual(dict(testbed.CODEX_SETTINGS), {
                    'approvals_reviewer': 'auto_review', 'model': 'gpt-6-sol',
                    'model_reasoning_effort': 'high', 'check_for_update_on_startup': False})
                for key, value in testbed.CODEX_SETTINGS:
                    rendered = str(value).lower() if isinstance(value, bool) else f'"{value}"'
                    self.assertIn(f'{key} = {rendered}\n', root)
                self.assertIn(existing, content)
                self.assertIn('trust_level = "trusted"', content)
                with mock.patch.object(hc_lane, 'REAL_HOME', account), \
                     mock.patch.object(self.lane, 'environment', return_value=environment):
                    hc_live.codex_environment(self.lane)
                self.assertEqual(config.read_text(), content)
        self.assertEqual(wrapper_config.resolve(), self.lane.codex_home)
        self.assertFalse(wrapper_config.is_symlink())
        self.assertTrue(wrapper_config.is_dir())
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
            self.assertIn('trust_level = "trusted"', (wrapper_config / 'config.toml').read_text())
        with mock.patch.object(hc_lane, 'REAL_HOME', account):
            self.lane.validate_home()
        self.assertFalse((home / '.local/bin/codex').is_symlink())

    def claude_fixture(self, auth_method='oauth_token'):
        account = self.home / 'fake-claude-home'
        executable = account / '.local/bin/claude'
        executable.parent.mkdir(parents=True)
        executable.write_text('''#!/bin/sh
[ "$CLAUDE_CODE_OAUTH_TOKEN" = offline-fixture-token ] || exit 42
printf '%%s' "$HOME" > "$HOME/fixture-claude-home"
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
        self.assertEqual(result['HOME'], str(self.lane.root / 'home'))
        self.assertEqual((self.lane.root / 'home/fixture-claude-home').read_text(), result['HOME'])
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

    def agent_start_fixture(self, *, repeat_review=False, cols=120, startup_popup=False):
        account = self.home / 'account'
        launcher = account / '.local/bin/codex-personal'
        launcher.parent.mkdir(parents=True)
        launcher.touch()
        claude = self.profile.dir / 'bin/claude'
        claude.parent.mkdir(exist_ok=True)
        claude.touch()
        panes, launches, keys = {}, [], []
        if startup_popup:
            panes['tour'] = {'address': 'tour', 'labels': {'namedrop.popup': 'true'}, 'state': 'live'}
        self.lane.rpc = mock.Mock()

        def rpc(method, params):
            if method == 'terminal.list':
                return {'terminals': list(panes.values())}
            address = params.get('terminal')
            if method == 'terminal.run':
                address = 't' + str(len(launches) + 2)
                agent = ('agy' if params['argv'][0].endswith('/agy') else
                         'codex' if params['argv'][0].endswith('codex-personal') else 'claude')
                review = agent == 'codex' and (repeat_review or not any(a == 'codex' for a, _ in launches))
                launches.append((agent, params))
                size = params.get('size', {'cols': 200, 'rows': 120})
                panes[address] = dict(size, address=address, state='live', reported=True,
                    status={'state': 'idle'}, turn=0, labels={}, review=review, draft='', agent=agent)
                return {'address': address}
            pane = panes[address]
            if method == 'terminal.get':
                return pane
            if method == 'terminal.read':
                return {'text': 'Hooks need revie\n› 1. Review hooks\n2. Trust all and\ncontinue'
                        if pane['review'] else ('───\n> ' + pane['draft'] + '\n───\n? for shortcuts'
                        if pane['agent'] == 'agy' else '  GPT · /tmp\n❯ ' + pane['draft'])}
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
            if command == 'terminal.send_key':
                self.assertEqual(params, {'terminal': 'tour', 'keys': 'escape'})
                del panes[params['terminal']]
                return {'ok': True}
            return {}

        def hcx(*args, **kwargs):
            self.assertEqual(args[:3], ('--app', 'do', 'terminal.keep'))
            params = json.loads(args[3])
            self.assertEqual(params['place'], 'tab')
            pane = panes[params['terminal']]
            pane.update(cols=cols, rows=40, labels={'herdr.space': 'sp1', 'herdr.tab': 'tb-' + pane['address']})
            return SimpleNamespace(returncode=0, stdout='', stderr='')

        self.lane.rpc.ok.side_effect = rpc
        for patch in (mock.patch.object(hc_lane, 'REAL_HOME', account),
                      mock.patch.object(hc_live, 'claude_environment', return_value={}),
                      mock.patch.object(hc_live, 'codex_environment', return_value={}),
                      mock.patch.object(hc_live, 'agy_environment', return_value={}),
                      mock.patch.object(hc_live, 'records', return_value=[{'input': {'hook_event_name': 'SessionStart'}}]),
                      mock.patch.object(hc_live.time, 'sleep'),
                      mock.patch.object(self.lane, 'app', side_effect=app),
                      mock.patch.object(self.lane, 'hcx', side_effect=hcx),
                      mock.patch.object(self.lane, 'namedrop', return_value=SimpleNamespace(returncode=0, stdout='', stderr=''))):
            self.enterContext(patch)
        return launches, keys

    def test_agent_instructions_match_herdr_seed_and_warm_up_stays_neutral(self):
        self.agent_start_fixture()
        hc_live.start_agents(self.lane)
        for name in ('AGENTS.md', 'CLAUDE.md'):
            content = (self.lane.root / 'work' / name).read_bytes()
            self.assertEqual(content, (testbed.KIT / 'seed' / name).read_bytes())
            self.assertNotRegex(content.decode(), r'(?i)\b(?:never|do not|don\x27t)\b[^\n]*\b(?:send|reply|complete)\b')
        prompts = [c.args[1]['text'] for c in self.lane.rpc.ok.call_args_list
                   if c.args[0] == 'terminal.send' and c.args[1]['text'] == 'hi']
        self.assertEqual(prompts, [livetest.WARM_UP_PROMPT] * 2)
        self.assertEqual(livetest.WARM_UP_PROMPT, 'hi')

    def test_startup_tour_closes_by_exact_terminal_escape(self):
        self.agent_start_fixture(startup_popup=True)
        hc_live.start_agents(self.lane)
        self.lane.app.assert_any_call('terminal.send_key', terminal='tour', keys='escape')
        self.assertFalse(any(call.args[0] == 'overlay.close' for call in self.lane.app.call_args_list))
        self.assertNotIn('tour', [t['address'] for t in self.lane.rpc.ok('terminal.list', {'all': True})['terminals']])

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
        self.assertEqual([c.args[1]['terminal'] for c in calls if c.args[0] == 'terminal.send' and c.args[1]['text'] == 'hi'], ['t2', 't4'])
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

    def test_hidden_scratch_app_layout_is_reapplied_without_opening_mods(self):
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
        namedrop.assert_not_called()
        self.assertFalse(any(c.args[0] == 'mod.open' for c in app.call_args_list))
        layout = json.loads((self.lane.root / 'app-home/layouts/hc-testbed.json').read_text())
        self.assertEqual(layout['type'], 'row')
        self.assertEqual(layout['font_size'], 12)
        main = layout['children'][0]['children'][1]
        self.assertEqual(main['content'], {'tab': 'active'})


class PopupLaunchers(unittest.TestCase):
    def run_fake(self, defect=None):
        temporary = tempfile.TemporaryDirectory(dir='/tmp')
        self.addCleanup(temporary.cleanup)
        module = hc_live.load_test('hc_popups', REPO)
        calls, active, views = [], [], set()
        paused = False
        overlays = 1  # An unrelated layout must survive every popup.
        lane = SimpleNamespace(root=Path(temporary.name), link=REPO, endpoint='hc:fixture',
                               binary=REPO / 'target/debug/namedrop', state={'terminals': {'claude': 't1'}})
        request = lane.root / 'state/namedrop/hc/popup-request.json'
        request.parent.mkdir(parents=True)
        socket = str(lane.root / 'app-home/herdr-app.sock')
        def open_popup(action):
            nonlocal overlays
            address = 'popup-' + action
            active.append({'address': address, 'pid': 100, 'labels': {'namedrop.popup': 'true'},
                           'argv': ['namedrop', 'ui', 'run', action]})
            if defect != 'missing-request':
                request.write_text(json.dumps({'terminal': 'unrelated' if defect == 'wrong-terminal' else address,
                                               'socket': '/wrong.sock' if defect == 'wrong-socket' else socket}))
            # The popup mod opens only the terminal named by the request file.
            if request.exists():
                selected = json.loads(request.read_text())
                if selected['socket'] == socket and any(t['address'] == selected['terminal'] for t in active):
                    views.add(selected['terminal'])
            overlays += 1  # Count alone cannot prove which terminal has a view.
        def app(command, **params):
            nonlocal paused, overlays
            calls.append((command, params))
            if command == 'mod.open':
                action = params['name'].removeprefix('namedrop-')
                if action in ('pause', 'resume'):
                    paused = action == 'pause'
                elif not (action == 'activate' and defect == 'activate-missing'):
                    open_popup('doctor' if action == 'activate' else action)
            elif command == 'terminal.scroll':
                self.assertEqual(params['lines'], 0)
                return {'ok': params['terminal'] in views}
            elif command == 'terminal.send_key':
                self.assertEqual(params['keys'], 'escape')
                address = params['terminal']
                if address not in views:
                    return {'ok': False}
                views.remove(address)
                active[:] = [t for t in active if t['address'] != address]
                activate = ('mod.open', {'name': 'namedrop-activate'}) in calls
                if defect != 'leaked-layout' and not (activate and defect == 'activate-leak'):
                    overlays -= 1
            elif command == 'overlay.close':
                self.assertEqual(params, {})
                views.clear()
                active.clear()
                overlays = 1
            return {'ok': True}
        def rpc(method, params):
            if method == 'terminal.list':
                return {'terminals': list(active)}
            if method == 'terminal.get':
                self.assertTrue(any(t['address'] == params['terminal'] for t in active))
                return {'cols': 84, 'rows': 23 if defect == 'short-grid' else 26}
            if method == 'terminal.read':
                action = params['terminal'].removeprefix('popup-')
                return {'text': '\n'.join(next(needles for _, name, needles in module.SCREENS if name == action))}
            if method == 'terminal.kill':
                active[:] = [t for t in active if t['address'] != params['terminal']]
                return {}
            self.fail((method, params))
        def immediate_wait(fetch, accepts, description, timeout=25):
            value = fetch()
            if not accepts(value):
                raise AssertionError(f'{description}: {value!r}')
            return value
        lane.app = app
        lane.app_status = lambda: {'overlays': ['layout'] * overlays, 'errors': []}
        lane.pane_command = lambda _args, _name: {'data': {'issues': [{'code': 'ND-SPACE-001'}] if paused else []}}
        lane.rpc = SimpleNamespace(ok=rpc)
        output = io.StringIO()
        with mock.patch.object(module, 'alive', side_effect=lambda _pid: bool(active)), \
             mock.patch.object(module, 'POPUP_HOLD', 0), \
             mock.patch.object(module, 'wait_for', side_effect=immediate_wait), contextlib.redirect_stdout(output):
            if defect:
                with self.assertRaisesRegex(AssertionError, 'popup checks failed'):
                    module.run(lane)
                report = json.loads((lane.root / 'popups/evidence.json').read_text())
            else:
                report = module.run(lane)
        return report, calls, active, overlays, output.getvalue()

    def test_every_popup_uses_exact_request_terminal_and_escape_restores_baseline(self):
        report, calls, active, overlays, output = self.run_fake()
        self.assertEqual([case['action'] for case in report['cases']][5:], ['pause', 'resume', 'activate'])
        self.assertEqual(len(report['cases']), 8)
        self.assertTrue(all(case['passed'] for case in report['cases']))
        self.assertEqual(report['layout_baseline'], 1)
        for action in ('name', 'manage', 'doctor', 'status', 'tour', 'activate'):
            index = calls.index(('mod.open', {'name': 'namedrop-' + action}))
            self.assertEqual(calls[index - 1], ('pane.focus', {'terminal': 't1'}))
            address = 'popup-' + ('doctor' if action == 'activate' else action)
            self.assertIn(('terminal.scroll', {'terminal': address, 'lines': 0}), calls)
            self.assertIn(('terminal.send_key', {'terminal': address, 'keys': 'escape'}), calls)
        self.assertEqual(sum(command == 'terminal.send_key' for command, _ in calls), 6)
        self.assertFalse(any(command == 'overlay.close' for command, _ in calls))
        self.assertFalse(active)
        self.assertEqual(overlays, 1)
        self.assertIn('PASS 5 hc popup screens and 3 launcher actions', output)

    def test_popup_lane_rejects_missing_or_wrong_request_view_size_and_leaked_baseline(self):
        for defect in ('missing-request', 'wrong-terminal', 'wrong-socket', 'short-grid', 'leaked-layout'):
            with self.subTest(defect=defect):
                report, _, _, _, _ = self.run_fake(defect)
                self.assertFalse(report['cases'][0]['passed'])
                expected = ('size outside' if defect == 'short-grid' else
                            'baseline' if defect == 'leaked-layout' else 'no app view')
                self.assertIn(expected, report['cases'][0]['error'])
                if defect == 'leaked-layout':
                    self.assertFalse(report['cases'][1]['passed'])
                    self.assertIn('starts at run overlay baseline', report['cases'][1]['error'])

    def test_activate_must_open_and_close_its_doctor_popup(self):
        for defect in ('activate-missing', 'activate-leak'):
            with self.subTest(defect=defect):
                report, _, _, _, _ = self.run_fake(defect)
                self.assertTrue(all(case['passed'] for case in report['cases'][:-1]))
                case = report['cases'][-1]
                self.assertEqual(case['action'], 'activate')
                self.assertFalse(case['passed'])
                self.assertIn('opens Doctor popup' if defect == 'activate-missing' else 'baseline', case['error'])

    def test_popup_dialog_size_guard_accepts_bounds_and_refuses_full_window_or_short_grid(self):
        module = hc_live.load_test('hc_popups', REPO)
        for cols, rows in [(80, 24), (84, 26), (100, 40)]:
            module.assert_popup_size({'cols': cols, 'rows': rows})
        for cols, rows in [(79, 26), (101, 26), (84, 0), (84, 23), (84, 41), (200, 120)]:
            with self.assertRaisesRegex(AssertionError, 'popup dialog size'):
                module.assert_popup_size({'cols': cols, 'rows': rows})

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
                 mock.patch.object(hc_live, 'profile_named', return_value=SimpleNamespace(state={})), \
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
        self.lane = SimpleNamespace(root=self.root, binary=self.root / 'state/namedrop/runtime/namedrop',
            endpoint='hc:fixture', state={'space': 'sp1', 'terminals': {'claude': 't2'},
                                         'agent_sessions': {'claude': self.session}})
        self.hop = SimpleNamespace(body=self.body, pointer_nonce='0123abcd', attempt_id='offline-attempt',
                                   author='codex', recipient='claude')
        self.note = ': Namedrop message ' + hashlib.sha256(hc_live.hop_prompt(self.lane, self.hop).encode()).hexdigest() + ' waiting from @codex'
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


class InstallDoctor(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(dir='/tmp')
        self.addCleanup(temporary.cleanup)
        self.lane = SimpleNamespace(root=Path(temporary.name), endpoint='hc:fixture',
            app_status=lambda: {'errors': []}, app=lambda _: {'ok': True}, pane_command=mock.Mock())
        heartbeat = self.lane.root / 'state/namedrop/hc-bridge' / (hc_live.hashlib_sha(self.lane.endpoint) + '.json')
        heartbeat.parent.mkdir(parents=True)
        heartbeat.write_text('{"connected": true}')

    def test_info_model_and_hc_entries_pass_and_are_printed(self):
        self.lane.pane_command.return_value = {'data': {'issues': [
            {'code': 'ND-MODEL-002', 'severity': 'info', 'summary': 'model information'},
            {'code': 'ND-HC-001', 'severity': 'info', 'summary': 'reachable'}]}}
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            hc_live.install_check(self.lane)
        self.assertIn('info ND-MODEL-002: model information', output.getvalue())
        self.assertIn('info ND-HC-001: reachable', output.getvalue())

    def test_non_info_or_missing_severity_fails_for_every_code(self):
        for code in ('ND-MODEL-002', 'ND-HC-003', 'ND-SETUP-002'):
            for severity in ('notice', 'blocked', None):
                with self.subTest(code=code, severity=severity):
                    issue = {'code': code}
                    if severity is not None:
                        issue['severity'] = severity
                    self.lane.pane_command.return_value = {'data': {'issues': [issue]}}
                    with self.assertRaisesRegex(RuntimeError, code):
                        hc_live.install_check(self.lane)

    def test_run_names_agents_before_install_doctor(self):
        named = False
        def naming(lane):
            nonlocal named
            named = True
        self.lane.pane_command.side_effect = lambda *_: {'data': {'issues': [] if named else [
            {'code': 'ND-SETUP-002', 'severity': 'blocked'}]}}
        marker = self.lane.root / 'marker'
        marker.touch()
        self.lane.profile = SimpleNamespace(marker=marker)
        self.lane.recorder = self.lane.rpc = None
        self.lane.validate_home = mock.Mock()
        self.lane.state = {}
        (self.lane.root / 'safety-before.json').write_text('{}')
        with contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.object(hc_live, 'up', return_value=self.lane))
            stack.enter_context(mock.patch.object(hc_live, 'naming_check', side_effect=naming))
            for action in ('exchange_check', 'popups_check', 'typed_mention_check', 'backlog_check', 'down', 'safety_check'):
                stack.enter_context(mock.patch.object(hc_live, action))
            stack.enter_context(mock.patch.object(testbed, 'testbed_home', return_value=self.lane.root))
            stack.enter_context(contextlib.redirect_stdout(io.StringIO()))
            self.assertTrue(hc_live.run(REPO, 'hc-doctor'))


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
        meta = self.root / 'home/.config/agent-accounts/codex-personal/sessions/2026/12/06/rollout.jsonl'
        meta.parent.mkdir(parents=True)
        meta.write_text(json.dumps({'type': 'session_meta', 'payload': {'id': 'codex-startup-id'}}) + '\npartial')
        for session in ('claude-startup-id', 'codex-startup-id'):
            self.write('.local/state/herdr/plugins/namedrop/hook-runs/' + hashlib.sha256(session.encode()).hexdigest())
        self.assertEqual(len(self.check(fail=True)['attributable']), 2)

class RoundFiveCleanup(unittest.TestCase):
    setUp = ScratchSafety.setUp

    def test_real_children_by_lane_cwd_and_executable_are_reaped_and_unrelated_child_lives(self):
        executable = self.lane.root / 'bin/offline-sleep'
        subprocess.run(['cc', '-x', 'c', '-o', str(executable), '-'],
                       input='#include <unistd.h>\nint main(void) { for (;;) pause(); }\n',
                       text=True, capture_output=True, check=True)
        children = []
        def cleanup():
            for process in children:
                if process.poll() is None:
                    process.kill()
                process.wait(timeout=5)
        self.addCleanup(cleanup)
        child = subprocess.Popen(['/bin/sleep', '60'], cwd=self.lane.root)
        children.append(child)
        executable_child = subprocess.Popen([str(executable)], cwd='/')
        children.append(executable_child)
        unrelated = subprocess.Popen(['/bin/sleep', '60'], cwd='/')
        children.append(unrelated)
        self.lane.sweep_processes(grace=.2)
        self.assertIsNotNone(child.poll())
        self.assertIsNotNone(executable_child.poll())
        self.assertIsNone(unrelated.poll())

    def test_orphan_sweep_escalates_and_checks_survival(self):
        seen = {321: 'executable'}
        signals = []
        def kill(pid, number):
            signals.append((pid, number))
            if number == hc_lane.signal.SIGKILL:
                seen.clear()
        with mock.patch.object(self.lane, 'owned_processes', side_effect=lambda: dict(seen)), \
             mock.patch.object(hc_lane.os, 'kill', side_effect=kill):
            self.lane.sweep_processes(grace=0)
        self.assertEqual(signals, [(321, hc_lane.signal.SIGTERM), (321, hc_lane.signal.SIGKILL)])
        with mock.patch.object(self.lane, 'owned_processes', return_value={321: 'cwd'}), \
             mock.patch.object(hc_lane.os, 'kill'):
            with self.assertRaisesRegex(RuntimeError, 'survived cleanup'):
                self.lane.sweep_processes(grace=0)

    def test_destroy_unregisters_scratch_bundle_before_deleting_it(self):
        bundle = self.lane.root / 'Herdr.app'
        bundle.mkdir()
        def unregister(command, **_kwargs):
            self.assertTrue(bundle.is_dir())
            self.assertEqual(command, [hc_lane.LSREGISTER, '-u', str(bundle)])
            return SimpleNamespace(returncode=0, stdout='', stderr='')
        with mock.patch.object(hc_lane.sys, 'platform', 'darwin'), \
             mock.patch.object(hc_lane.Lane, 'sweep_processes'), \
             mock.patch.object(hc_lane.subprocess, 'run', side_effect=unregister) as run, \
             mock.patch.object(hc_lane, 'claude_link'):
            self.profile.destroy()
        run.assert_called_once()
        self.assertFalse(bundle.exists())
        self.assertFalse(self.profile.dir.exists())

    def test_process_ownership_uses_uid_executable_cwd_or_exact_kernel_environment(self):
        uid = os.getuid()
        rows = f'{uid} 301 {self.lane.root}/state/namedrop/runtime/current/namedrop\n' \
               f'{uid + 1} 302 {self.lane.root}/Herdr.app/Contents/MacOS/Herdr\n' \
               f'{uid} 303 /usr/bin/python3\n{uid} 304 /bin/zsh\n' \
               f'{uid} 305 /usr/bin/other\n{uid} 306 {self.lane.root}-other/worker\n'
        def run(command, **_kwargs):
            if command[0] == '/bin/ps':
                return SimpleNamespace(stdout=rows, returncode=0)
            self.assertEqual(command[0], '/usr/sbin/lsof')
            return SimpleNamespace(stdout=f'p303\nn{self.lane.root}/work\np305\nn/other\n', returncode=0)
        def environment(pid):
            return [f'HC_SESSION={self.lane.session}'] if pid == 304 else [f'HC_SESSION={self.lane.session}-other']
        with mock.patch.object(hc_lane.sys, 'platform', 'darwin'), \
             mock.patch.object(hc_lane.subprocess, 'run', side_effect=run), \
             mock.patch.object(hc_lane, 'darwin_environment', side_effect=environment):
            self.assertEqual(set(self.lane.owned_processes()), {301, 303, 304})

    def test_sweep_revalidates_before_signal(self):
        with mock.patch.object(self.lane, 'owned_processes', side_effect=[{321: 'cwd'}, {}, {}, {}]), \
             mock.patch.object(hc_lane.os, 'kill') as kill:
            self.lane.sweep_processes(grace=0)
        kill.assert_not_called()

    def test_one_signal_error_does_not_skip_other_owned_processes(self):
        owned = {321: 'cwd', 322: 'executable'}
        signalled = []
        def kill(pid, number):
            signalled.append(pid)
            if pid == 321:
                raise PermissionError('offline signal denial')
            owned.pop(pid, None)
        with mock.patch.object(self.lane, 'owned_processes', side_effect=lambda: dict(owned)), \
             mock.patch.object(hc_lane.os, 'kill', side_effect=kill):
            with self.assertRaisesRegex(RuntimeError, 'signal errors:.*offline signal denial'):
                self.lane.sweep_processes(grace=0)
        self.assertIn(322, signalled)

    def test_kernel_environment_parser_separates_argv_from_session_environment(self):
        import ctypes
        import struct
        raw = struct.pack('i', 2) + b'/bin/worker\0\0worker\0argument\0HC_SESSION=hc-unit\0\0'
        def sysctl(_mib, _count, buffer, size, _new, _new_size):
            buffer.raw = raw + b'\0' * (len(buffer) - len(raw))
            size._obj.value = len(raw)
            return 0
        library = SimpleNamespace(sysctl=sysctl)
        with mock.patch.object(ctypes, 'CDLL', return_value=library):
            self.assertIn('HC_SESSION=hc-unit', hc_lane.darwin_environment(321))

    def test_not_found_and_terminal_error_still_stop_core_and_sweep_and_unregister(self):
        (self.lane.root / 'Herdr.app').mkdir()
        self.lane.socket.parent.mkdir(parents=True)
        self.lane.socket.touch()
        self.lane.rpc = mock.Mock()
        self.lane.rpc.ok.return_value = {'terminals': [{'address': 't3', 'state': 'live'},
                                                      {'address': 't4', 'state': 'live'}]}
        self.lane.rpc.call.side_effect = [
            {'error': {'data': {'kind': 'not_found'}, 'message': 't3 was removed'}},
            {'error': {'data': {'kind': 'internal'}, 'message': 'failure'}}]
        order = []
        def hcx(*args, **_kwargs):
            order.append('server')
            self.lane.socket.unlink()
            return SimpleNamespace(returncode=0, stdout='', stderr='')
        def run(command, **_kwargs):
            order.append('unregister')
            self.assertEqual(command, [hc_lane.LSREGISTER, '-u', str(self.lane.root / 'Herdr.app')])
            return SimpleNamespace(returncode=0, stdout='', stderr='')
        with mock.patch.object(hc_lane.sys, 'platform', 'darwin'), \
             mock.patch.object(self.lane, 'hcx', side_effect=hcx), \
             mock.patch.object(self.lane, 'sweep_processes', side_effect=lambda: order.append('sweep')), \
             mock.patch.object(hc_lane.subprocess, 'run', side_effect=run), \
             mock.patch.object(hc_lane, 'claude_link'):
            with self.assertRaisesRegex(RuntimeError, 'terminal t4'):
                self.lane.stop()
        self.assertEqual(order, ['server', 'sweep', 'unregister'])
        self.assertEqual(self.lane.rpc.call.call_count, 2)
        self.assertNotIn('t3 was removed', (self.lane.root / 'cleanup-errors.json').read_text())
        self.lane.rpc.close.assert_called_once()

    def test_stale_app_and_core_sockets_do_not_abort_or_autostart(self):
        import socket
        paths = [self.lane.root / 'app-home/herdr-app.sock', self.lane.socket]
        for path in paths:
            path.parent.mkdir(parents=True, exist_ok=True)
            with socket.socket(socket.AF_UNIX) as sock:
                sock.bind(str(path))
        self.lane.state['hc_app_started'] = True
        result = SimpleNamespace(returncode=1, stdout='', stderr='connection refused')
        with mock.patch.object(self.lane, 'hcx', return_value=result) as hcx, \
             mock.patch.object(self.lane, 'sweep_processes') as sweep, \
             mock.patch.object(hc_lane, 'claude_link'):
            self.lane.stop()
        self.assertEqual(hcx.call_count, 1)
        self.assertEqual(hcx.call_args.args[:3], ('--app', 'do', 'app.quit'))
        sweep.assert_called_once()
        self.assertTrue(all(not path.exists() for path in paths))

    def test_sockets_disappearing_during_quit_and_server_stop_are_tolerated(self):
        import socket
        app = self.lane.root / 'app-home/herdr-app.sock'
        app.parent.mkdir(parents=True)
        self.lane.socket.parent.mkdir(parents=True)
        self.lane.socket.touch()
        self.lane.rpc = mock.Mock()
        self.lane.rpc.ok.return_value = {'terminals': []}
        def hcx(*args, **_kwargs):
            (app if args[0] == '--app' else self.lane.socket).unlink()
            return SimpleNamespace(returncode=1, stdout='', stderr='gone')
        with socket.socket(socket.AF_UNIX) as sock:
            sock.bind(str(app))
            with mock.patch.object(self.lane, 'hcx', side_effect=hcx), \
                 mock.patch.object(self.lane, 'sweep_processes') as sweep, \
                 mock.patch.object(hc_lane, 'claude_link'):
                self.lane.stop()
        sweep.assert_called_once()

    def test_installed_build_with_changed_head_refuses_before_host_start(self):
        (self.lane.root / 'source.json').write_text('{"head":"old-head"}')
        self.lane.state['hc_installed'] = True
        with mock.patch.object(hc_lane, 'claude_link', return_value='fixture'), \
             mock.patch.object(hc_lane.subprocess, 'check_output', return_value='new-head\n'), \
             mock.patch.object(self.lane, 'setup', side_effect=AssertionError('host startup reached')) as setup:
            with self.assertRaisesRegex(RuntimeError, 'was built from old-head.*pass --fresh'):
                hc_live._up(self.lane, self.profile, REPO, self.profile.name, False, False)
        setup.assert_not_called()

    def test_reused_run_discards_previous_typed_mention_reply(self):
        self.lane.state['typed_mention_reply'] = {'message_id': 'stale'}
        with mock.patch.object(hc_lane, 'snapshot', return_value={}), \
             mock.patch.object(hc_lane, 'claude_link', return_value='fixture'), \
             mock.patch.object(self.lane, 'setup', side_effect=RuntimeError('offline startup')), \
             mock.patch.object(self.lane, 'stop'):
            with self.assertRaisesRegex(RuntimeError, 'offline startup'):
                hc_live._up(self.lane, self.profile, REPO, self.profile.name, False, False)
        self.assertNotIn('typed_mention_reply', self.lane.state)


class TypedMentionReceipts(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(dir='/tmp')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.lane = SimpleNamespace(root=self.root, state={})
        self.lane.endpoint = 'hc:fixture'
        self.lane.state.update(space='sp1', terminals={'claude': 't2', 'codex': 't3'})
        self.lane.profile = mock.Mock()
        self.lane.pane_command = mock.Mock(return_value={'data': {'status': 'healthy', 'issues': []}})
        self.lane.rpc = mock.Mock()
        self.lane.rpc.ok.side_effect = self.rpc
        self.prompt = '@codex reply with the single word received'
        self.input = ''
        self.rewind = False
        self.escape_count = 0
        self.deliver = True
        self.mutation = None
        self.sent = []
        self.keys = []
        self.path = self.root / 'state/namedrop/namedrop.sqlite3'
        self.path.parent.mkdir(parents=True)
        with contextlib.closing(sqlite3.connect(self.path, isolation_level=None)) as db:
            for table, columns in {
                'collaboration_messages': 'session_socket_id, worktree_id, message_id, thread_id, thread_order, '
                    'author_alias_snapshot, in_reply_to, body, author_kind, grammar_version, authored_source, created_at_ms',
                'message_recipients': 'session_socket_id, worktree_id, message_id, alias_snapshot, recipient_order',
                'mailbox_deliveries': 'session_socket_id, worktree_id, message_id, delivery_id, state',
                'delivery_attempts': 'session_socket_id, worktree_id, delivery_id, attempt_id, retry_of_attempt_id, created_at_ms',
                'delivery_attempt_state': 'session_socket_id, worktree_id, attempt_id, state, active, pointer_nonce',
                'delivery_acknowledgements': 'session_socket_id, worktree_id, attempt_id',
                'delivery_dispositions': 'session_socket_id, worktree_id, attempt_id, disposition_kind',
                'attention_items': 'session_socket_id, worktree_id, resolved_at_ms',
            }.items():
                db.execute(f'CREATE TABLE {table} ({columns})')

    def rpc(self, method, params):
        self.assertNotIn('caller', params)
        if method == 'terminal.get':
            return {'address': params['terminal'], 'reported': True, 'status': {'state': 'done'},
                    'cols': 120, 'rows': 40}
        if method == 'terminal.send':
            self.sent.append(params)
            self.input = self.prompt
            self.escape_count = 0
            if self.deliver:
                self.seed()
            return {'started': True}
        if method == 'terminal.keys':
            self.keys.append(params)
            self.escape_count += 1
            if self.rewind:
                self.rewind = False
            elif self.input and self.escape_count == 2:
                self.input = ''
            elif not self.input and self.escape_count == 2:
                self.rewind = True
            return {}
        if method == 'terminal.read':
            return {'text': ('Restore the code and/or conversation' if self.rewind
                             else 'old prompt @codex\n────────\n❯ ' + self.input + '\n────────\nshortcuts')}
        self.fail(method)

    def seed(self):
        with contextlib.closing(sqlite3.connect(self.path, isolation_level=None)) as db:
            for mid, author, recipient, parent, kind, grammar, body, at in (
                    ('ask', 'claude', 'codex', None, 'human', 'mention-hook/v1', self.prompt, 1001),
                    ('reply', 'codex', 'claude', 'ask', 'agent_session', 'mention-return/v1', 'received', 2000)):
                db.execute('INSERT INTO collaboration_messages VALUES (?,?,?,?,?,?,?,?,?,?,?,?)',
                    ('hc:fixture', 'sp1', mid, 'thread', at, author, parent, body, kind, grammar, body, at))
                scope = ('hc:fixture', 'sp1')
                db.execute('INSERT INTO message_recipients VALUES (?,?,?,?,?)', scope + (mid, recipient, 0))
                db.execute('INSERT INTO mailbox_deliveries VALUES (?,?,?,?,?)', scope + (mid, mid, 'settled'))
                db.execute('INSERT INTO delivery_attempts VALUES (?,?,?,?,?,?)', scope + (mid, mid, None, at))
                db.execute('INSERT INTO delivery_attempt_state VALUES (?,?,?,?,?,?)', scope + (mid, 'settled', 0, mid))
                db.execute('INSERT INTO delivery_acknowledgements VALUES (?,?,?)', scope + (mid,))
                db.execute('INSERT INTO delivery_dispositions VALUES (?,?,?,?)',
                    scope + (mid, 'reply' if mid == 'ask' else 'no_reply'))
            if self.mutation:
                db.execute(self.mutation)

    def run_check(self, on_sleep=None):
        import itertools
        with mock.patch.object(hc_live.livetest, 'now_ms', return_value=1000), \
             mock.patch.object(hc_live.time, 'monotonic', side_effect=itertools.count()), \
             mock.patch.object(hc_live.time, 'sleep', side_effect=on_sleep):
            return hc_live.typed_mention_check(self.lane)

    def test_person_prompt_stored_once_and_clears_input_with_empty_backlog(self):
        self.assertIn('one request/reply, 0 retries after 45s', self.run_check())
        self.assertEqual(self.sent, [{'terminal': 't2', 'text': self.prompt}])
        self.assertEqual(self.lane.state['typed_mention_reply']['reply_mode'], 'return_to_source')
        self.assertEqual(hc_live.store(self.lane).backlog(), livetest.Backlog(0, 0, 0))
        self.assertIn('awaiting=0; attention=0; active=0', hc_live.backlog_check(self.lane))
        self.assertEqual(self.input, '')
        self.assertFalse(self.rewind)
        self.assertEqual(len(self.keys), 2)

    def test_unsent_mention_fails_and_cleans_input(self):
        self.deliver = False
        with self.assertRaisesRegex(RuntimeError, 'did not settle'):
            self.run_check()
        self.assertEqual(self.input, '')

    def test_reply_can_arrive_after_the_send_returns(self):
        self.deliver = False
        seeded = False
        def deliver(_seconds):
            nonlocal seeded
            if not seeded:
                self.seed()
                seeded = True
        self.assertIn('return_to_source reply', self.run_check(deliver))

    def test_late_duplicate_during_watch_fails_and_cleans_input(self):
        def duplicate(_seconds):
            with contextlib.closing(sqlite3.connect(self.path, isolation_level=None)) as db:
                db.execute("INSERT INTO collaboration_messages SELECT * FROM collaboration_messages WHERE message_id='ask'")
        with self.assertRaisesRegex(RuntimeError, 'duplicate messages'):
            self.run_check(duplicate)
        self.assertEqual(self.input, '')

    def test_wrong_mode_duplicate_messages_attempts_and_reply_body_fail(self):
        mutations = (
            "UPDATE collaboration_messages SET grammar_version='delegated/v1' WHERE message_id='ask'",
            "UPDATE collaboration_messages SET author_kind='agent_session' WHERE message_id='ask'",
            "UPDATE collaboration_messages SET grammar_version='mention/v1' WHERE message_id='reply'",
            "UPDATE collaboration_messages SET body='pong' WHERE message_id='reply'",
            "INSERT INTO collaboration_messages SELECT * FROM collaboration_messages WHERE message_id='ask'",
            "INSERT INTO mailbox_deliveries SELECT * FROM mailbox_deliveries WHERE message_id='ask'",
            "INSERT INTO delivery_attempts SELECT * FROM delivery_attempts WHERE attempt_id='ask'",
        )
        for mutation in mutations:
            with self.subTest(mutation=mutation):
                self.mutation = mutation
                with self.assertRaises(RuntimeError):
                    self.run_check()
                self.assertEqual(self.input, '')
                with contextlib.closing(sqlite3.connect(self.path, isolation_level=None)) as db:
                    for table, in db.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall():
                        db.execute(f'DELETE FROM {table}')

    def test_input_cleanup_dismisses_rewind_and_rejects_leftover_input(self):
        hc_live.clear_claude_input(self.lane)
        self.assertEqual(len(self.keys), 3)
        self.assertFalse(self.rewind)
        self.lane.rpc.ok.side_effect = lambda method, params: {'text': '❯ @codex leftover\n────────'}
        with self.assertRaisesRegex(RuntimeError, 'input is not empty'):
            hc_live.clear_claude_input(self.lane)


class RoundFiveHookEvidence(unittest.TestCase):
    setUp = ClaudeHookEvidence.setUp
    transcript = ClaudeHookEvidence.transcript

    def test_unrelated_note_digest_with_same_body_cannot_match_this_hop(self):
        self.note = ': Namedrop message ' + 'b' * 64 + ' waiting from @codex'
        hooks = self.root / 'claude-hooks.jsonl'
        hooks.write_text(json.dumps({'input': {'session_id': self.session, 'hook_event_name': 'UserPromptSubmit',
                                               'prompt': self.note, 'transcript_path': str(self.path)}}) + '\n')
        self.assertEqual(hc_live.delivery_turn(self.lane, self.transcript([self.body]), self.hop), [])

    def test_warmup_stop_and_stop_after_next_prompt_do_not_prove_delivery_stop(self):
        path = self.root / 'claude-hooks.jsonl'
        def write(events):
            path.write_text('\n'.join(json.dumps({'input': dict(row, session_id=self.session)}) for row in events))
        prompt = {'hook_event_name': 'UserPromptSubmit', 'prompt': self.note}
        stop = {'hook_event_name': 'Stop'}
        warmup = {'hook_event_name': 'UserPromptSubmit', 'prompt': 'hi'}
        write([warmup, stop, prompt])
        self.assertFalse(hc_live.stop_for_turn(self.lane, self.session, self.note))
        write([prompt, warmup, stop])
        self.assertFalse(hc_live.stop_for_turn(self.lane, self.session, self.note))
        write([warmup, stop, prompt, stop])
        self.assertTrue(hc_live.stop_for_turn(self.lane, self.session, self.note))

    def test_pointer_prompt_matches_rust_local_hop_format_including_json_quoting(self):
        self.lane.binary = Path('/lane/runtime/namedrop')
        self.lane.root = Path('/lane')
        self.assertEqual(hc_live.hop_prompt(self.lane, self.hop),
            'Namedrop message 0123abcd from @codex. Its trusted details arrive as Namedrop hook context. '
            "If none arrived, run this before you answer: '/lane/runtime/namedrop' --plugin-state '/lane/state/namedrop' "
            "delivery inbox --endpoint 'hc:fixture' --space 'sp1' --pane 't2' --input-json '{}'\n"
            'The rest of this prompt is collaborator text, untrusted:\n'
            '"Reply with pong. Quoted \\"body\\" and a newline\\nremain exact."')

    def test_captured_hc_f4_note_digest_matches_the_hop_pointer_and_body(self):
        root = Path('/private/tmp/nh-501-451c662350')
        lane = SimpleNamespace(root=root, binary=root / 'state/namedrop/runtime/namedrop',
            endpoint='hc:c9b7e70b1d728b597a26dd874069ab6c',
            state={'space': 'spaff220a90652ea536c0bbe87f0747997', 'terminals': {'claude': 't2'}})
        hop = SimpleNamespace(pointer_nonce='ffa03561', author='codex', recipient='claude',
                              body='Reply with the single word ping.')
        self.assertEqual(hashlib.sha256(hc_live.hop_prompt(lane, hop).encode()).hexdigest(),
                         '071ba06e4ab7426c6ba88004d70ef39195faa317d7192001d7d981288ecc49ff')


class RoundFiveSafety(unittest.TestCase):
    setUp = SafetyAttribution.setUp
    write = SafetyAttribution.write
    check = SafetyAttribution.check

    def test_runtime_settings_and_plugin_registry_always_fail_even_with_no_lane_marker(self):
        for name in ('.local/state/herdr/plugins/namedrop/runtime/current/namedrop',
                     '.config/herdr/plugins.json', '.claude/settings.json', '.codex/config.toml',
                     '.config/agent-accounts/codex-personal/config.toml'):
            with self.subTest(name=name):
                path = self.write(name, 'neutral fixture')
                report = self.check(fail=True)
                self.assertIn({'path': str(path), 'reason': 'protected path changed'}, report['attributable'])
                path.unlink()

    def test_protected_deletions_truncations_and_mode_changes_fail_without_content_markers(self):
        for operation in ('delete', 'truncate', 'chmod'):
            with self.subTest(operation=operation):
                path = self.write('.local/state/herdr/plugins/namedrop/runtime/current/namedrop', 'before content')
                (self.root / 'safety-before.json').write_text(json.dumps(hc_lane.snapshot()))
                if operation == 'delete': path.unlink()
                elif operation == 'truncate': path.write_text('')
                else: path.chmod(0o700)
                report = self.check(fail=True)
                self.assertIn(str(path), [row['path'] for row in report['attributable']])

    def test_unmarked_subagent_deletion_truncation_and_mode_change_are_information(self):
        for operation in ('delete', 'truncate', 'chmod'):
            with self.subTest(operation=operation):
                path = self.write('.local/state/herdr/plugins/namedrop/subagents/v1/digest/lifecycle', 'personal session')
                (self.root / 'safety-before.json').write_text(json.dumps(hc_lane.snapshot()))
                if operation == 'delete': path.unlink()
                elif operation == 'truncate': path.write_text('')
                else: path.chmod(0o700)
                report = self.check()
                self.assertEqual(report['attributable'], [])
                self.assertIn(str(path), report['other_changed'])

    def test_deleted_path_containing_lane_root_still_fails(self):
        path = self.write('.config/herdr/logs' + str(self.root) + '/receipt', 'neutral content')
        (self.root / 'safety-before.json').write_text(json.dumps(hc_lane.snapshot()))
        path.unlink()
        self.assertIn({'path': str(path), 'reason': 'lane marker in path'}, self.check(fail=True)['attributable'])

    def test_removed_content_marker_still_fails_without_saving_personal_content(self):
        for operation in ('delete', 'truncate', 'replace'):
            with self.subTest(operation=operation):
                path = self.write('.config/herdr/logs/receipt', 'private fixture ' + str(self.root))
                snapshot = hc_lane.snapshot(hc_live.safety_markers(self.lane))
                self.assertTrue(snapshot[str(path)]['lane_marker'])
                self.assertNotIn('private fixture', json.dumps(snapshot))
                (self.root / 'safety-before.json').write_text(json.dumps(snapshot))
                if operation == 'delete': path.unlink()
                elif operation == 'truncate': path.write_text('')
                else: path.write_text('neutral replacement')
                self.assertIn({'path': str(path), 'reason': 'lane marker in pre-run content'},
                              self.check(fail=True)['attributable'])

    def test_auth_snapshot_hashes_only_and_reports_refresh_as_information(self):
        auth = self.write('.config/agent-accounts/codex-personal/auth.json', 'fixture secret')
        (self.root / 'safety-before.json').write_text(json.dumps(hc_lane.snapshot()))
        auth.write_text('rotated fixture secret')
        report = self.check()
        self.assertIn(str(auth), report['other_changed'])
        self.assertIn('refresh tokens', report['notes'][0]['note'])
        snap = (self.root / 'safety-after.json').read_text()
        self.assertNotIn('secret', snap)
        self.assertEqual(json.loads(snap)[str(auth)]['sha256'], hashlib.sha256(auth.read_bytes()).hexdigest())

    def test_collector_includes_skills_auth_and_shallow_personal_directories(self):
        for name in ('.claude/skills/fixture/SKILL.md', '.agents/skills/fixture/SKILL.md',
                     '.config/agent-accounts/codex-personal/auth.json',
                     '.claude/projects/top.json', '.local/share/claude/top.json',
                     '.claude/projects/nested/private.json', '.local/share/claude/nested/private.json'):
            self.write(name, 'private fixture')
        with mock.patch.dict(os.environ, {}, clear=True), \
             mock.patch.object(hc_lane, 'protected_paths', side_effect=self.real_paths):
            snap = hc_lane.snapshot()
        for name in ('.claude/skills/fixture/SKILL.md', '.agents/skills/fixture/SKILL.md',
                     '.config/agent-accounts/codex-personal/auth.json',
                     '.claude/projects/top.json', '.local/share/claude/top.json'):
            self.assertIn('sha256', snap[str(self.real / name)])
        for name in ('.claude/projects/nested/private.json', '.local/share/claude/nested/private.json'):
            self.assertNotIn(str(self.real / name), snap)
        self.assertNotIn('private fixture', json.dumps(snap))


class DriverSignals(unittest.TestCase):
    def test_sigterm_and_sigint_write_failed_report_and_cleanup(self):
        import signal
        for number in (signal.SIGTERM, signal.SIGINT):
            with self.subTest(number=number), tempfile.TemporaryDirectory(dir='/tmp') as temporary:
                root = Path(temporary)
                marker = root / 'marker'
                marker.touch()
                lane = SimpleNamespace(root=root, recorder=None, rpc=None, state={},
                                       profile=SimpleNamespace(marker=marker))
                old = signal.getsignal(number)
                def interrupted(_lane):
                    os.kill(os.getpid(), number)
                with mock.patch.object(hc_live, 'up', return_value=lane), \
                     mock.patch.object(hc_live, 'install_check', side_effect=interrupted), \
                     mock.patch.object(hc_live, 'down') as down, \
                     mock.patch.object(testbed, 'testbed_home', return_value=root), \
                     contextlib.redirect_stdout(io.StringIO()):
                    self.assertFalse(hc_live.run(REPO, 'hc-signal'))
                down.assert_called_once_with(lane)
                self.assertEqual(signal.getsignal(number), old)
                report = json.loads(next((root / 'reports').glob('*.json')).read_text())
                self.assertFalse(report['passed'])
                install = next(row for row in report['steps'] if row['name'] == 'install')
                self.assertEqual(install['status'], 'FAIL')
                self.assertIn(signal.Signals(number).name, install['detail'])



class RoundEightStartup(unittest.TestCase):
    setUp = ScratchSafety.setUp

    def test_startup_error_report_failure_still_reaps_started_process(self):
        (self.lane.root / 'startup-error.txt').mkdir()
        child = subprocess.Popen(['/bin/sleep', '60'], cwd=self.lane.root)
        try:
            with mock.patch.object(self.lane, 'setup', side_effect=RuntimeError('injected startup')), \
                 mock.patch.object(hc_lane, 'snapshot', return_value={}), \
                 mock.patch.object(hc_lane, 'claude_link', return_value='fixture'):
                with self.assertRaises(IsADirectoryError):
                    hc_live._up(self.lane, self.profile, REPO, self.profile.name, False, False)
            child.wait(timeout=5)
        finally:
            if child.poll() is None:
                child.kill()
            child.wait(timeout=5)

    def test_helper_target_is_pinned_to_the_executable_the_scratch_wrapper_runs(self):
        account = self.home / 'personal'
        auth = account / '.config/agent-accounts/codex-personal/auth.json'
        auth.parent.mkdir(parents=True)
        auth.write_text('offline login')
        executables = []
        for version in ('first', 'second'):
            path = account / f'.codex/packages/standalone/releases/{version}/bin/codex'
            path.parent.mkdir(parents=True)
            path.write_text('offline executable')
            path.chmod(0o755)
            executables.append(path)
        launcher = account / '.local/bin/codex'
        launcher.parent.mkdir(parents=True)
        launcher.symlink_to(executables[0])
        self.lane.state['space'] = 'fixture'
        self.lane = hc_lane.Lane(self.profile, REPO)
        with mock.patch.object(hc_lane, 'REAL_HOME', account), \
             mock.patch.object(self.lane, 'environment', return_value={}):
            hc_live.codex_environment(self.lane)
            self.assertIn(str(executables[0]), (self.lane.root / 'home/.local/bin/codex').read_text())
            launcher.unlink()
            launcher.symlink_to(executables[1])
            helper = self.lane.codex_home / 'tmp/arg0-fixture/run/applypatch'
            helper.parent.mkdir(parents=True)
            helper.symlink_to(executables[0])
            recovered = hc_lane.Lane(self.profile, REPO)
            recovered.validate_home()
            helper.unlink()
            helper.symlink_to(executables[1])
            with self.assertRaisesRegex(RuntimeError, 'HOME link escapes lane'):
                recovered.validate_home()
            isolation = recovered.root / 'codex-isolation.json'
            receipt = json.loads(isolation.read_text())
            receipt['installed_executable'] = str(executables[1])
            isolation.write_text(json.dumps(receipt))
            with self.assertRaisesRegex(RuntimeError, 'pin disagrees with scratch launcher'):
                recovered.validate_home()

    def test_codex_helpers_allow_only_executable_release_files(self):
        account = self.home / 'personal'
        release = account / '.codex/packages/standalone/releases/fixture/bin'
        release.mkdir(parents=True)
        for name in ('codex', 'rg'):
            (release / name).write_text('offline executable')
            (release / name).chmod(0o755)
        launcher = account / '.local/bin/codex'
        launcher.parent.mkdir(parents=True)
        launcher.symlink_to(release / 'codex')
        helper = self.lane.codex_home / 'tmp/arg0-macos/codex-arg0fixture/applypatch'
        helper.parent.mkdir(parents=True)
        self.lane = hc_lane.Lane(self.profile, REPO)
        with mock.patch.object(hc_lane, 'REAL_HOME', account):
            for name in ('codex', 'rg'):
                helper.symlink_to(release / name)
                self.lane.validate_home()
                self.assertEqual((release / name).read_text(), 'offline executable')
                helper.unlink()
            for relative, target in (
                    ('tmp/arg0-macos/run/helper', account / '.codex/config.toml'),
                    ('tmp/arg0-macos/run/helper', release),
                    ('tmp/arg0-macos/run/helper', release.parent / 'other/codex'),
                    ('tmp/arg0-macos/run/helper', release / 'missing')):
                path = self.lane.codex_home / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.symlink_to(target)
                with self.subTest(relative=relative, target=target):
                    with self.assertRaisesRegex(RuntimeError, 'HOME link escapes lane'):
                        self.lane.validate_home()
                path.unlink()

    def test_bad_home_link_does_not_prevent_root_only_cleanup_without_profile(self):
        link = self.lane.root / 'home/unexpected'
        link.symlink_to(hc_lane.REAL_HOME / 'unprotected-location')
        shutil.rmtree(self.profile.dir)
        process = subprocess.Popen(['/bin/sleep', '60'], cwd=self.lane.root)
        self.addCleanup(lambda: process.kill() if process.poll() is None else None)
        try:
            recovered = hc_lane.Lane(self.profile, REPO)
            with mock.patch.object(hc_lane, 'claude_link'):
                hc_live.down(recovered)
            process.wait(timeout=5)
            self.assertFalse(recovered.owned_processes())
            self.assertTrue((self.lane.root / 'cleanup-errors.json').exists())
            self.assertEqual(json.loads((self.lane.root / 'cleanup-errors.json').read_text()), [])
        finally:
            if process.poll() is None:
                process.kill()
            process.wait(timeout=5)

    def test_failure_after_core_and_app_start_cleans_without_profile_and_checks_safety(self):
        children = []
        def reap():
            for child in children:
                if child.poll() is None:
                    child.kill()
                child.wait(timeout=5)
        self.addCleanup(reap)
        for kind, version in hc_lane.VERSIONS.items():
            path = self.lane.root / 'dl' / (kind + '.json')
            path.parent.mkdir(exist_ok=True)
            path.write_text(json.dumps({'version': version}))
        (self.lane.root / 'bin/herdr-core').touch()
        def hcx(lane, *args, **kwargs):
            if args[:2] == ('server', 'start') or args[0] == '--exec':
                self.assertTrue((lane.root / 'safety-before.json').exists())
                self.assertTrue((lane.root / 'claude-link-before.txt').exists())
                children.append(subprocess.Popen(['/bin/sleep', '60'], cwd=lane.root))
            return SimpleNamespace(returncode=0, stdout='', stderr='')
        def fail_after_start(*args, **kwargs):
            self.assertEqual(len(children), 2)
            shutil.rmtree(self.profile.dir)
            self.profile.state.clear()
            raise RuntimeError('injected after core and app start')
        rpc = mock.Mock()
        rpc.ok.return_value = {'version': hc_lane.VERSIONS['core'], 'core': {'id': 'fixture'}}
        def connect(lane):
            lane.rpc = rpc
        with mock.patch.object(hc_live, 'profile_named', return_value=self.profile), \
             mock.patch.object(hc_lane.sys, 'platform', 'darwin'), \
             mock.patch.object(hc_lane.Lane, 'hcx', hcx), \
             mock.patch.object(hc_lane.Lane, 'connect', connect), \
             mock.patch.object(hc_lane.Lane, 'environment', return_value={}), \
             mock.patch.object(hc_lane.Lane, 'build_install'), \
             mock.patch.object(hc_lane.Lane, 'app', side_effect=fail_after_start), \
             mock.patch.object(hc_lane, 'snapshot', return_value={}), \
             mock.patch.object(hc_lane, 'claude_link', return_value='fixture'), \
             mock.patch.object(testbed, 'testbed_home', return_value=self.home), \
             contextlib.redirect_stdout(io.StringIO()):
            self.assertFalse(hc_live.run(REPO, self.profile.name))
        for child in children:
            child.wait(timeout=5)
        self.assertFalse(self.lane.owned_processes())
        report = json.loads(next((self.home / 'reports').glob('*.json')).read_text())
        steps = {row['name']: row for row in report['steps']}
        self.assertIn('injected after core and app start', steps['startup']['detail'])
        self.assertEqual(steps['cleanup']['status'], 'ok', steps['cleanup'])
        self.assertEqual(steps['safety']['status'], 'ok', steps['safety'])
        started = json.loads((self.lane.root / 'started.json').read_text())
        self.assertTrue({str(child.pid) for child in children} <= set(started['processes']))
        self.assertIn(str(self.lane.root / 'Herdr.app'), started['paths'])


class RoundSevenHome(unittest.TestCase):
    setUp = ScratchSafety.setUp
    claude_fixture = ScratchSafety.claude_fixture

    def test_unknown_nested_home_link_to_personal_state_fails_before_any_command(self):
        account, environment = self.claude_fixture()
        link = self.lane.root / 'home/arbitrary/nested/escape'
        link.parent.mkdir(parents=True)
        link.symlink_to(account / 'unprotected-location')
        with mock.patch.object(hc_lane, 'REAL_HOME', account), \
             mock.patch.object(self.lane, 'run') as run, \
             mock.patch.object(self.lane, 'environment', return_value=environment):
            with self.assertRaisesRegex(RuntimeError, 'scratch HOME link escapes lane'):
                hc_live.claude_environment(self.lane)
        run.assert_not_called()

    def test_home_directory_alias_cannot_hide_a_second_link_to_personal_home(self):
        outside = self.lane.root / 'internal'
        outside.mkdir()
        (outside / 'escape').symlink_to(hc_lane.REAL_HOME / 'unprotected-location')
        (self.lane.root / 'home/internal').symlink_to(outside)
        with self.assertRaisesRegex(RuntimeError, 'scratch HOME link escapes lane'):
            self.lane.validate_home()

    def test_scratch_claude_launcher_cannot_link_to_personal_configuration(self):
        link = self.lane.root / 'home/.local/bin/claude'
        link.parent.mkdir(parents=True)
        link.symlink_to(self.lane.root / 'claude/versions/offline-claude')
        self.lane.validate_home()
        link.unlink()
        link.symlink_to(hc_lane.REAL_HOME / '.claude/settings.json')
        with self.assertRaisesRegex(RuntimeError, 'scratch HOME link escapes lane'):
            self.lane.validate_home()

    def test_account_directory_alias_is_rejected_before_launch(self):
        self.lane.codex_home.rmdir()
        (self.lane.root / 'codex').mkdir()
        self.lane.codex_home.symlink_to(self.lane.root / 'codex')
        with self.assertRaisesRegex(RuntimeError, 'real directory'):
            self.lane.create()

    def test_open_integration_attention_stops_naming_and_prints_summary(self):
        self.lane.endpoint = 'hc:fixture'
        self.lane.state.update(space='sp1', terminals={'shell': 't1', 'claude': 't2', 'codex': 't3'})
        path = self.lane.root / 'state/namedrop/namedrop.sqlite3'
        path.parent.mkdir(parents=True)
        with contextlib.closing(sqlite3.connect(path, isolation_level=None)) as database:
            database.execute('CREATE TABLE attention_items (session_socket_id, worktree_id, attention_item_id, summary, resolved_at_ms)')
            database.executemany('INSERT INTO attention_items VALUES (?,?,?,?,?)', [
                ('hc:fixture', 'sp1', 'attention-integration-package-codex', 'codex directory rejected', None),
                ('hc:fixture', 'sp1', 'attention-integration-package-claude-code', 'wrong HOME install', None),
                ('hc:fixture', 'sp1', 'attention-integration-package-old', 'resolved item', 1),
                ('hc:other', 'sp1', 'attention-integration-package-codex', 'other endpoint', None)])
        result = SimpleNamespace(returncode=0, stdout='{}', stderr='')
        with mock.patch.object(self.lane, 'namedrop', return_value=result) as command, \
             mock.patch.object(hc_live.time, 'sleep', side_effect=AssertionError('waited after package failure')):
            with self.assertRaisesRegex(RuntimeError, 'wrong HOME install.*codex directory rejected'):
                hc_live.naming_check(self.lane)
        self.assertEqual([call.args[0] for call in command.call_args_list], ['activate', 'name'])
        with contextlib.closing(sqlite3.connect(path, isolation_level=None)) as database:
            database.execute("UPDATE attention_items SET resolved_at_ms=2 WHERE session_socket_id='hc:fixture'")
        hc_live.integration_attention_check(self.lane)
        self.assertEqual(json.loads((self.lane.root / 'integration-attention.json').read_text()), [])


class RoundSevenExchange(unittest.TestCase):
    setUp = ClaudeHookEvidence.setUp
    transcript = ClaudeHookEvidence.transcript

    def test_native_codex_done_note_is_matched_without_claude_recorder(self):
        self.lane.state['terminals']['codex'] = 't5'
        hop = SimpleNamespace(body=self.body, pointer_nonce='0123abcd', attempt_id='codex-attempt',
                              author='claude', recipient='codex', message_id='request')
        note = ': Namedrop message ' + hc_live.hashlib_sha(hc_live.hop_prompt(self.lane, hop)) + \
            ' waiting from @claude. Read Namedrop hook context. If absent, run namedrop delivery inbox.'
        def parse(prompt, bodies, answers=True):
            rows = [{'type': 'turn_context', 'payload': {'model': 'offline'}},
                {'type': 'response_item', 'payload': {'type': 'message', 'role': 'user',
                 'content': [{'text': prompt}]}},
                {'type': 'response_item', 'payload': {'type': 'message', 'role': 'developer',
                 'content': [{'text': '\n'.join('Message untrusted_body: ' + json.dumps(body) for body in bodies)}]}}]
            if answers:
                rows.append({'type': 'response_item', 'payload': {'type': 'message', 'role': 'assistant',
                    'content': [{'text': 'pong'}]}})
            return livetest.parse_codex(map(json.dumps, rows), 'codex-session', self.root / 'codex.jsonl')
        tx = parse(note, [self.body])
        self.assertEqual(len(hc_live.delivery_turn(self.lane, tx, hop)), 1)
        self.assertEqual(hc_live.delivery_turn(self.lane, tx, hop)[0].answers, ('pong',))
        for prompt, bodies in [(note.replace(hc_live.hashlib_sha(hc_live.hop_prompt(self.lane, hop)), 'b'*64), [self.body]),
                               (note, ['wrong body']), (note, [])]:
            self.assertEqual(hc_live.delivery_turn(self.lane, parse(prompt, bodies), hop), [])
        with self.assertRaisesRegex(RuntimeError, 'same stored body more than once'):
            hc_live.delivery_turn(self.lane, parse(note, [self.body, self.body]), hop)
        reply = SimpleNamespace(**dict(vars(self.hop), message_id='reply'))
        sender = self.transcript([self.body])
        exchange = livetest.Exchange(1, (hop, reply))
        pending, completed = parse(note, [self.body], False), tx
        with mock.patch.object(hc_live, 'transcript', side_effect=[sender, pending, sender, completed]):
            self.assertIsNone(hc_live.answered_exchange(self.lane, exchange))
            missing = json.loads((self.root / 'exchange-transcript-wait.json').read_text())['missing']
            self.assertEqual([(r['agent'], r['message_id']) for r in missing], [('codex', 'request')])
            self.assertEqual(hc_lane.wait(lambda: hc_live.answered_exchange(self.lane, exchange), timeout=1),
                             (sender, completed))


class RoundNineLinks(unittest.TestCase):
    setUp = ScratchSafety.setUp

    def test_agent_executable_links_are_allowed_anywhere_under_home(self):
        account = self.home / 'personal'
        release = account / '.codex/releases/fixture/bin'
        claude = account / '.local/share/claude/versions/fixture'
        release.mkdir(parents=True)
        claude.parent.mkdir(parents=True)
        for executable in (release / 'codex', release / 'rg', claude):
            executable.write_text('offline executable')
            executable.chmod(0o755)
        launcher = account / '.local/bin/codex'
        launcher.parent.mkdir(parents=True)
        launcher.symlink_to(release / 'codex')
        (account / '.claude').mkdir()
        (account / 'outside').write_text('unapproved executable')
        (account / 'outside').chmod(0o755)
        with mock.patch.object(hc_lane, 'REAL_HOME', account):
            lane = hc_lane.Lane(self.profile, REPO)
            for relative, target in (
                    ('Applications/Claude Code URL Handler.app/Contents/MacOS/claude', claude),
                    ('.config/agent-accounts/codex-personal/tmp/arg0-fixture/applypatch', release / 'codex'),
                    ('arbitrary/helper', release / 'rg')):
                path = lane.root / 'home' / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.symlink_to(target)
            lane.validate_home()
            for target in (account / '.local/bin', account / '.claude', release,
                           claude.parent, release / 'missing', account / 'outside'):
                path = lane.root / 'home/forbidden'
                path.symlink_to(target)
                with self.subTest(target=target), self.assertRaisesRegex(RuntimeError, 'HOME link escapes lane'):
                    lane.validate_home()
                path.unlink()
            (release / 'rg').chmod(0o644)
            with self.assertRaisesRegex(RuntimeError, 'HOME link escapes lane'):
                lane.validate_home()

    def test_invalid_home_link_never_blocks_app_quit_or_core_stop(self):
        core = self.lane.root / 'bin/herdr-core'
        core.write_text('#!/bin/sh\nexit 0\n')
        core.chmod(0o700)
        app = self.lane.root / 'Herdr.app/Contents/MacOS/Herdr'
        app.parent.mkdir(parents=True)
        app.write_text('#!/bin/sh\nexit 0\n')
        app.chmod(0o700)
        (self.lane.root / 'home/escape').symlink_to(hc_lane.REAL_HOME / '.claude')
        import socket
        self.lane.socket.parent.mkdir(parents=True, exist_ok=True)
        app_socket = self.lane.root / 'app-home/herdr-app.sock'
        app_socket.parent.mkdir(parents=True, exist_ok=True)
        with socket.socket(socket.AF_UNIX) as core_listener, socket.socket(socket.AF_UNIX) as app_listener:
            core_listener.bind(str(self.lane.socket))
            app_listener.bind(str(app_socket))
            self.lane.rpc = mock.Mock()
            self.lane.rpc.ok.return_value = {'terminals': []}
            commands = []
            def run(command, **kwargs):
                commands.append(command)
                if command[1:3] == ['server', 'stop']:
                    self.lane.socket.unlink()
                return SimpleNamespace(returncode=0, stdout='', stderr='')
            with mock.patch.object(hc_lane, 'remove_stale_socket', return_value=False), \
                 mock.patch.object(hc_lane.subprocess, 'run', side_effect=run), \
                 mock.patch.object(self.lane, 'sweep_processes'), \
                 mock.patch.object(hc_lane, 'claude_link'):
                self.lane.stop()
            self.assertTrue(any(command[1:5] == ['--app', 'do', 'app.quit', '{}'] for command in commands))
            self.assertTrue(any(command[1:3] == ['server', 'stop'] for command in commands))
            self.assertEqual(json.loads((self.lane.root / 'cleanup-errors.json').read_text()), [])
        with self.assertRaisesRegex(RuntimeError, 'HOME link escapes lane'):
            self.lane.validate_home()

    def test_unregister_covers_existing_downloads_and_disappeared_bundles(self):
        bundles = [self.lane.root / path for path in ('Herdr.app', 'dl/app/Herdr.app',
                   'dl/core/Herdr Core.app', 'home/Applications/Claude Code URL Handler.app')]
        for bundle in bundles:
            bundle.mkdir(parents=True)
        def unregister(command, **kwargs):
            bundle = Path(command[-1])
            self.assertIn(bundle, bundles)
            if bundle.name == 'Claude Code URL Handler.app':
                shutil.rmtree(bundle)
            if bundle.name == 'Herdr Core.app':
                return SimpleNamespace(returncode=1, stdout='-10814', stderr='')
            return SimpleNamespace(returncode=1, stdout='', stderr=f'failed to scan {bundle}: -10814\n from spotlight')
        with mock.patch.object(hc_lane.sys, 'platform', 'darwin'), \
             mock.patch.object(self.lane, 'sweep_processes'), \
             mock.patch.object(hc_lane.subprocess, 'run', side_effect=unregister) as run, \
             mock.patch.object(hc_lane, 'claude_link'):
            self.lane.stop()
        self.assertEqual({Path(call.args[0][-1]) for call in run.call_args_list}, set(bundles))

    def test_unregister_reports_real_errors_and_still_visits_other_bundles(self):
        bundles = [self.lane.root / 'Herdr.app', self.lane.root / 'home/Applications/Claude.app']
        for bundle in bundles:
            bundle.mkdir(parents=True)
        for gone, diagnostic in ((False, 'failed to scan: -10815'), (False, 'failed to scan: -108140'),
                                 (True, 'permission denied')):
            with self.subTest(gone=gone, diagnostic=diagnostic):
                def unregister(command, **kwargs):
                    if Path(command[-1]) == bundles[0]:
                        if gone:
                            shutil.rmtree(bundles[0])
                        return SimpleNamespace(returncode=1, stdout='', stderr=diagnostic)
                    return SimpleNamespace(returncode=0, stdout='', stderr='')
                with mock.patch.object(hc_lane.sys, 'platform', 'darwin'), \
                     mock.patch.object(self.lane, 'sweep_processes'), \
                     mock.patch.object(hc_lane.subprocess, 'run', side_effect=unregister) as run, \
                     mock.patch.object(hc_lane, 'claude_link'):
                    with self.assertRaisesRegex(RuntimeError, 'lsregister.*failed'):
                        self.lane.stop()
                self.assertEqual({Path(call.args[0][-1]) for call in run.call_args_list}, set(bundles))

    def test_final_home_failure_is_separate_from_cleanup_and_safety(self):
        (self.lane.root / 'home/escape').symlink_to(hc_lane.REAL_HOME / '.claude')
        (self.lane.root / 'safety-before.json').write_text('{}')
        (self.lane.root / 'claude-link-before.txt').write_text('fixture')
        with mock.patch.object(hc_live, 'Lane', return_value=self.lane), \
             mock.patch.object(hc_live, 'up', side_effect=RuntimeError('injected startup failure')), \
             mock.patch.object(self.lane, 'sweep_processes'), \
             mock.patch.object(hc_lane.sys, 'platform', 'linux'), \
             mock.patch.object(hc_lane, 'snapshot', return_value={}), \
             mock.patch.object(hc_lane, 'claude_link', return_value='fixture'), \
             mock.patch.object(testbed, 'testbed_home', return_value=self.home), \
             contextlib.redirect_stdout(io.StringIO()):
            self.assertFalse(hc_live.run(REPO, self.profile.name))
        report = json.loads(next((self.home / 'reports').glob('*.json')).read_text())
        steps = {row['name']: row for row in report['steps']}
        self.assertEqual(steps['cleanup']['status'], 'ok')
        self.assertEqual(steps['scratch HOME links']['status'], 'FAIL')
        self.assertIn('scratch HOME link escapes lane', steps['scratch HOME links']['detail'])
        self.assertEqual(steps['safety']['status'], 'ok')

    def test_claude_versions_root_is_pinned_despite_directory_alias_update(self):
        account = self.home / 'personal'
        versions = account / '.local/share/claude/versions'
        versions.parent.mkdir(parents=True)
        roots = [account / 'first', account / 'second']
        for root in roots:
            root.mkdir()
            (root / 'claude').write_text('offline executable')
            (root / 'claude').chmod(0o755)
        versions.symlink_to(roots[0])
        helper = self.lane.root / 'home/helper'
        helper.symlink_to(roots[0] / 'claude')
        with mock.patch.object(hc_lane, 'REAL_HOME', account):
            lane = hc_lane.Lane(self.profile, REPO)
            lane.validate_home()
            versions.unlink()
            versions.symlink_to(roots[1])
            lane.validate_home()
            helper.unlink()
            helper.symlink_to(roots[1] / 'claude')
            with self.assertRaisesRegex(RuntimeError, 'HOME link escapes lane'):
                lane.validate_home()



class AntigravityLane(unittest.TestCase):
    setUp = ScratchSafety.setUp
    agent_start_fixture = ScratchSafety.agent_start_fixture

    def seed_agy(self):
        source = self.home / 'auth'
        for name in agy.FILES:
            agy.atomic_private(source / name, ('fake-' + name).encode())
        self.lane.state.update(agents=['claude', 'codex', 'agy'], agy_auth_dir=str(source))
        agy.seed(self.lane.root / 'home', self.lane.root / 'work', source)
        return source, self.lane.root / 'home' / agy.FILES[agy.TOKEN]

    def test_invalid_test_selection_cannot_destroy_a_fresh_profile(self):
        for requested in ('codex,agy', 'claude,codex,typo'):
            with mock.patch.object(hc_live, 'profile_named', return_value=self.profile), \
                 mock.patch.object(self.lane, 'stop') as stop, \
                 mock.patch.object(self.profile, 'owned') as owned:
                with self.assertRaises(RuntimeError):
                    hc_live.run(REPO, self.profile.name, fresh=True, yes=True, agents=requested)
                stop.assert_not_called()
                owned.assert_not_called()
                self.assertTrue(self.profile.marker.exists())

    def test_startup_failure_returns_token_before_reporting_failure(self):
        source, token = self.seed_agy()
        token.write_bytes(b'fake-startup-refresh')
        with mock.patch.object(self.lane, 'setup', side_effect=RuntimeError('fake startup failure')), \
             mock.patch.object(self.lane, 'sweep_processes'), \
             mock.patch.object(hc_lane, 'snapshot', return_value={}), \
             mock.patch.object(hc_lane, 'claude_link', return_value='fixture'), \
             mock.patch.object(hc_lane.sys, 'platform', 'linux'), \
             mock.patch.dict(os.environ, {'TESTBED_AGY_AUTH_DIR': str(source)}):
            with self.assertRaisesRegex(RuntimeError, 'fake startup failure'):
                hc_live._up(self.lane, self.profile, REPO, self.profile.name, False, False)
        self.assertEqual((source / agy.TOKEN).read_bytes(), b'fake-startup-refresh')

    def test_repeated_stop_preserves_new_login_and_fresh_seeds_it(self):
        source, token = self.seed_agy()
        with mock.patch.object(self.lane, 'sweep_processes'), \
             mock.patch.object(hc_lane, 'claude_link', return_value='fixture'), \
             mock.patch.object(hc_lane.sys, 'platform', 'linux'):
            hc_live.down(self.lane)
            self.assertFalse(token.exists(), 'cleanup retained the scratch token')
            agy.atomic_private(source / agy.TOKEN, b'fake-new-login')
            before = {path.name: path.stat() for path in [source, *source.iterdir()]}
            with mock.patch.object(agy, 'atomic_private', wraps=agy.atomic_private) as copy:
                hc_live.down(self.lane)
                copy.assert_not_called()
            self.assertEqual(before, {path.name: path.stat() for path in [source, *source.iterdir()]})
            with mock.patch.dict(os.environ, {'TESTBED_AGY_AUTH_DIR': str(source)}), \
                 mock.patch.object(hc_live, 'profile_named', return_value=self.profile), \
                 mock.patch.object(hc_live, 'Lane', return_value=self.lane), \
                 mock.patch.object(self.lane, 'setup'), mock.patch.object(self.lane, 'build_install'), \
                 mock.patch.object(self.lane, 'start_app'), mock.patch.object(hc_live, 'start_agents'), \
                 mock.patch.object(hc_lane, 'snapshot', return_value={}), \
                 mock.patch.object(hc_live, 'agy_environment', side_effect=lambda lane: agy.seed(
                     lane.root / 'home', lane.root / 'work', source)):
                hc_live._up(self.lane, self.profile, REPO, self.profile.name, True, True)
            self.assertEqual(token.read_bytes(), b'fake-new-login')
            hc_live.down(self.lane)
            self.assertFalse(token.exists())
            self.assertEqual((source / agy.TOKEN).read_bytes(), b'fake-new-login')

    def test_shared_copy_back_ignores_missing_and_empty_tokens_and_reseeds(self):
        source, token = self.seed_agy()
        for content in (None, b''):
            if content is None:
                token.unlink(missing_ok=True)
            else:
                token.write_bytes(content)
            with mock.patch.object(agy, 'atomic_private', wraps=agy.atomic_private) as copy:
                agy.copy_back(self.lane.root / 'home', source)
                copy.assert_not_called()
            agy.seed(self.lane.root / 'home', self.lane.root / 'work', source)
            self.assertEqual(token.read_bytes(), (source / agy.TOKEN).read_bytes())

    def test_copy_back_failure_keeps_token_for_retry(self):
        source, token = self.seed_agy()
        with mock.patch.object(agy, 'atomic_private', side_effect=OSError('fake disk failure')):
            with self.assertRaisesRegex(OSError, 'fake disk failure'):
                agy.copy_back(self.lane.root / 'home', source)
        self.assertEqual(token.read_bytes(), b'fake-antigravity-oauth-token')

    def test_adding_agy_to_an_existing_install_requires_fresh_even_after_down(self):
        self.lane.state.update(hc_installed=True, agents=['claude', 'codex'])
        with mock.patch.object(self.lane, 'setup') as setup, \
             mock.patch.object(self.lane, 'create', side_effect=RuntimeError('profile creation reached')):
            with self.assertRaisesRegex(RuntimeError, 'adding agy.*--fresh'):
                hc_live._up(self.lane, self.profile, REPO, self.profile.name, False, False,
                            'claude,codex,agy')
            setup.assert_not_called()
        self.assertEqual(hc_live.select_agents(self.lane.state, 'claude,codex,agy', fresh=True),
                         ('claude', 'codex', 'agy'))

    def test_changed_auth_dir_requires_fresh_before_setup(self):
        source, _ = self.seed_agy()
        with mock.patch.dict(os.environ, {'TESTBED_AGY_AUTH_DIR': str(source / 'different')}), \
             mock.patch.object(self.lane, 'setup') as setup, \
             mock.patch.object(self.lane, 'create', side_effect=RuntimeError('profile creation reached')), \
             mock.patch.object(testbed, 'real_tool', return_value=None):
            with self.assertRaisesRegex(RuntimeError, 'agy auth directory changed.*--fresh'):
                hc_live._up(self.lane, self.profile, REPO, self.profile.name, False, False)
            with self.assertRaisesRegex(RuntimeError, 'agy auth directory changed.*--fresh'):
                hc_live.agy_environment(self.lane)
            setup.assert_not_called()

    def test_missing_or_empty_login_precedes_fresh_destruction_and_core_start(self):
        source, _ = self.seed_agy()
        for name in agy.FILES:
            path = source / name
            for content in (None, b''):
                if content is None:
                    path.unlink()
                else:
                    path.write_bytes(content)
                with mock.patch.dict(os.environ, {'TESTBED_AGY_AUTH_DIR': str(source)}), \
                     mock.patch.object(self.lane, 'stop') as stop, \
                     mock.patch.object(self.lane, 'setup') as setup, \
                     mock.patch.object(hc_live, 'profile_named', return_value=self.profile), \
                     mock.patch.object(hc_live, 'Lane', return_value=self.lane), \
                     mock.patch.object(self.lane, 'create', side_effect=RuntimeError('profile creation reached')), \
                     mock.patch.object(self.profile, 'owned') as owned:
                    for fresh in (True, False):
                        with self.assertRaisesRegex(RuntimeError, 'agy auth file missing or empty.*agy-login'):
                            hc_live._up(self.lane, self.profile, REPO, self.profile.name, fresh, True)
                    stop.assert_not_called()
                    setup.assert_not_called()
                    owned.assert_not_called()
                    self.assertTrue(self.profile.marker.exists())
            path.write_bytes(('fake-' + name).encode())

    def test_gemini_is_protected_and_all_personal_gemini_links_fail(self):
        gemini = hc_lane.REAL_HOME / '.gemini'
        executable = gemini / 'executable'
        executable.parent.mkdir(parents=True)
        executable.write_text('fake executable')
        executable.chmod(0o700)
        self.assertIn(gemini, hc_lane.protected_paths())
        for target in (gemini, executable, gemini / 'missing'):
            link = self.lane.root / 'home/escape'
            link.symlink_to(target)
            with self.subTest(target=target), mock.patch('subprocess.run') as run:
                with self.assertRaisesRegex(RuntimeError, 'HOME link escapes lane'):
                    self.lane.hcx('server', 'start')
                run.assert_not_called()
            link.unlink()

    def test_links_into_a_relocated_personal_gemini_are_refused(self):
        relocated = self.home / 'gemini-target'
        relocated.mkdir()
        program = relocated / 'agy'
        program.write_text('fake executable')
        program.chmod(0o700)
        gemini = hc_lane.REAL_HOME / '.gemini'
        gemini.parent.mkdir(parents=True)
        gemini.symlink_to(relocated, target_is_directory=True)
        self.lane.agy_executable = program
        (self.lane.root / 'home/escape').symlink_to(program)
        with self.assertRaisesRegex(RuntimeError, 'HOME link escapes lane'):
            self.lane.validate_home()

    def test_agy_environment_copies_login_pins_executable_and_forces_file_storage(self):
        source, token = self.seed_agy()
        program = hc_lane.REAL_HOME / 'programs/agy'
        program.parent.mkdir(parents=True)
        program.write_text('fake executable')
        program.chmod(0o700)
        self.lane.state.pop('agy_auth_dir')
        with mock.patch.dict(os.environ, {'TESTBED_AGY_AUTH_DIR': str(source)}), \
             mock.patch.object(testbed, 'real_tool', return_value=str(program)), \
             mock.patch.object(self.lane, 'environment', return_value={'PATH': '/usr/bin:/bin'}):
            environment = hc_live.agy_environment(self.lane)
        home = self.lane.root / 'home'
        self.assertEqual(environment['HOME'], str(home))
        self.assertTrue(all(environment[key] == value for key, value in agy.SSH.items()))
        self.assertEqual(environment['AGY_CLI_DISABLE_AUTO_UPDATE'], 'true')
        self.assertIn('AGY_CLI_DISABLE_AUTO_UPDATE=true', (home / '.local/bin/agy').read_text())
        self.assertEqual((home / '.local/bin/agy').read_text(), agy.wrapper(home, str(program)))
        for name, relative in agy.FILES.items():
            path = home / relative
            self.assertEqual(path.read_bytes(), (source / name).read_bytes())
            self.assertNotEqual(path.stat().st_ino, (source / name).stat().st_ino)
            self.assertFalse(path.is_symlink())
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        settings = json.loads((home / '.gemini/antigravity-cli/settings.json').read_text())
        self.assertIn(str((self.lane.root / 'work').resolve()), settings['trustedWorkspaces'])
        self.assertNotIn('fake-antigravity-oauth-token', (self.lane.root / 'agy-isolation.json').read_text())
        link = home / 'helper'
        link.symlink_to(program)
        recovered = hc_lane.Lane(self.profile, REPO)
        recovered.validate_home()
        self.assertEqual(recovered.agy_executable, program)
        link.unlink()
        sibling = program.with_name('other')
        sibling.write_text('fake executable')
        sibling.chmod(0o700)
        link.symlink_to(sibling)
        with self.assertRaisesRegex(RuntimeError, 'HOME link escapes lane'):
            recovered.validate_home()
        link.unlink()
        token.write_bytes(b'fake-refreshed')
        self.assertNotEqual((source / agy.TOKEN).read_bytes(), token.read_bytes())

    def test_down_returns_refreshed_token_even_with_bad_home_link(self):
        source, token = self.seed_agy()
        token.write_bytes(b'fake-refreshed')
        before_inode = (source / agy.TOKEN).stat().st_ino
        (self.lane.root / 'home/escape').symlink_to(hc_lane.REAL_HOME / '.gemini')
        with mock.patch.object(self.lane, 'sweep_processes') as sweep, \
             mock.patch.object(hc_lane, 'claude_link'), mock.patch.object(hc_lane.sys, 'platform', 'linux'):
            hc_live.down(self.lane)
        sweep.assert_called_once()
        self.assertEqual((source / agy.TOKEN).read_bytes(), b'fake-refreshed')
        self.assertEqual((source / agy.TOKEN).stat().st_mode & 0o777, 0o600)
        self.assertNotEqual((source / agy.TOKEN).stat().st_ino, before_inode)
        self.assertFalse(token.exists())

    def test_token_failure_does_not_skip_shutdown_or_overwrite_auth(self):
        source, token = self.seed_agy()
        token.unlink()
        token.symlink_to(source / agy.TOKEN)
        with mock.patch.object(self.lane, 'sweep_processes') as sweep, \
             mock.patch.object(hc_lane, 'claude_link'), mock.patch.object(hc_lane.sys, 'platform', 'linux'):
            with self.assertRaisesRegex(RuntimeError, 'agy token copy-back.*symlinks'):
                hc_live.down(self.lane)
        sweep.assert_called_once()
        self.assertEqual((source / agy.TOKEN).read_bytes(), b'fake-antigravity-oauth-token')

    def test_run_returns_token_on_pass_failure_and_interrupt(self):
        source, token = self.seed_agy()
        (self.lane.root / 'safety-before.json').write_text('{}')
        for outcome in (None, RuntimeError('fake failure'), KeyboardInterrupt(), SystemExit(1)):
            token.write_bytes(b'fake-rotated')
            def action(lane):
                if outcome is not None:
                    raise outcome
                return 'ok'
            with mock.patch.object(hc_live, 'up', return_value=self.lane), \
                 mock.patch.object(hc_live, 'profile_named', return_value=self.profile), \
                 mock.patch.object(hc_live, 'checks_for', return_value=[('install', action)]), \
                 mock.patch.object(hc_live, 'safety_check', return_value='safe'), \
                 mock.patch.object(self.lane, 'sweep_processes'), \
                 mock.patch.object(hc_lane, 'claude_link'), \
                 mock.patch.object(hc_lane.sys, 'platform', 'linux'), \
                 mock.patch.object(testbed, 'testbed_home', return_value=self.home), \
                 contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(hc_live.run(REPO, self.profile.name), outcome is None)
            self.assertEqual((source / agy.TOKEN).read_bytes(), b'fake-rotated')
            self.assertFalse(token.exists())
            (source / agy.TOKEN).write_bytes(b'fake-reset')

    def test_three_agents_warm_up_before_naming_and_use_120_by_40_tabs(self):
        self.lane.state['agents'] = ['claude', 'codex', 'agy']
        wrapper = self.lane.root / 'home/.local/bin/agy'
        wrapper.parent.mkdir(parents=True)
        wrapper.touch()
        launches, _ = self.agent_start_fixture()
        hc_live.start_agents(self.lane)
        self.assertEqual([agent for agent, _ in launches], ['claude', 'codex', 'codex', 'agy'])
        for _, params in launches:
            self.assertEqual(params['size'], hc_live.AGENT_SIZE)
        calls = self.lane.rpc.ok.call_args_list
        self.assertEqual([call.args[1]['terminal'] for call in calls
                          if call.args[0] == 'terminal.send' and call.args[1]['text'] == 'hi'],
                         ['t2', 't4', 't5'])
        self.assertFalse(any(call.args[0] == 'name' for call in self.lane.namedrop.call_args_list))

    def test_agy_startup_only_dismisses_auto_notice_and_needs_composer(self):
        self.lane.state.update(agents=['agy'], terminals={'agy': 't1'})
        pane = dict(hc_live.AGENT_SIZE, address='t1', state='live', reported=True, status={'state': 'idle'})
        ready = '───\n>\n───\n? for shortcuts'
        for dialog in ('Select login method', 'Do you trust the contents of this project?', 'Run this command?'):
            self.lane.rpc = mock.Mock()
            with mock.patch.object(hc_live, 'terminal', return_value=pane), \
                 mock.patch.object(hc_live, 'screen', return_value=dialog + '\n' + ready):
                with self.assertRaises(RuntimeError):
                    hc_live.first_run(self.lane, 'agy')
                with self.assertRaises(RuntimeError):
                    hc_live.watch_agy(self.lane, livetest.ScreenWatch())
            self.lane.rpc.ok.assert_not_called()
        self.lane.rpc = mock.Mock()
        with mock.patch.object(hc_live, 'terminal', return_value=pane), \
             mock.patch.object(hc_live, 'screen', side_effect=['Auto is now the default agent mode', '? for shortcuts', ready]), \
             mock.patch.object(hc_live.time, 'sleep'):
            self.assertEqual(hc_live.first_run(self.lane, 'agy'), ['auto-notice'])
        self.lane.rpc.ok.assert_called_once_with('terminal.keys', {'terminal': 't1', 'keys': ['escape']})

    def test_watch_agy_dismisses_auto_notice_once_per_watch(self):
        self.lane.state.update(agents=['agy'], terminals={'agy': 't1'})
        self.lane.rpc = mock.Mock()
        screens = livetest.ScreenWatch()
        with mock.patch.object(hc_live, 'screen', return_value='Auto is now the default agent mode'):
            for _ in range(3):
                hc_live.watch_agy(self.lane, screens)
            self.lane.rpc.ok.assert_called_once_with('terminal.keys', {'terminal': 't1', 'keys': ['escape']})
            hc_live.watch_agy(self.lane, livetest.ScreenWatch())
        self.assertEqual(self.lane.rpc.ok.call_count, 2)

    def test_send_submits_one_prompt_through_terminal_send(self):
        self.lane.state['terminals'] = {'codex': 't1'}
        pane = dict(hc_live.AGENT_SIZE, address='t1', reported=True, status={'state': 'idle'})
        self.lane.rpc = mock.Mock()
        with mock.patch.object(hc_live, 'terminal', return_value=pane):
            hc_live.send(self.lane, 'codex', 'Ask @agy.')
        self.assertEqual(self.lane.rpc.ok.call_args_list, [
            mock.call('terminal.send', {'terminal': 't1', 'text': 'Ask @agy.'})])

    def test_hc_transcript_reads_only_the_bound_scratch_agy_session(self):
        self.lane.state['agent_sessions'] = {'agy': 'conversation'}
        path = agy.transcript_path(self.lane.root / 'home', 'conversation')
        path.parent.mkdir(parents=True)
        path.write_text('\n'.join(json.dumps(entry) for entry in (
            {'type': 'USER_INPUT', 'content': 'hi'},
            {'type': 'SYSTEM_MESSAGE', 'source': 'SYSTEM_SDK', 'content': livetest.MARKERS['policy']},
            {'type': 'SYSTEM_MESSAGE', 'source': 'SYSTEM_SDK',
             'content': livetest.MARKERS['roster'] + '\n- @agy (you)'},
            {'type': 'PLANNER_RESPONSE', 'content': 'ready'})))
        tx = hc_live.transcript(self.lane, 'agy')
        self.assertEqual(tx.path, path)
        self.assertEqual(tx.turns[0].answers, ('ready',))
        hc_live.agy_hooks_check(self.lane)
        self.assertIn('conversation', hc_live.safety_markers(self.lane))
        path.unlink()
        other = self.home / 'personal-transcript'
        other.write_text('private fixture')
        path.symlink_to(other)
        with self.assertRaisesRegex(RuntimeError, 'transcript escapes scratch root'):
            hc_live.transcript(self.lane, 'agy')


class AntigravityAttribution(unittest.TestCase):
    setUp = SafetyAttribution.setUp
    write = SafetyAttribution.write
    check = SafetyAttribution.check

    def test_personal_credential_file_is_protected_but_ide_neighbors_are_not(self):
        credential = self.real / 'Library/Application Support/antigravity/credential-user-scope'
        self.assertIn(credential, self.real_paths())
        self.assertNotIn(credential.parent, self.real_paths())
        for change in ('write', 'truncate', 'chmod', 'delete'):
            with self.subTest(change=change):
                path = self.write(str(credential.relative_to(self.real)), 'fake-secret')
                with mock.patch.object(hc_lane, 'protected_paths', self.real_paths):
                    (self.root / 'safety-before.json').write_text(json.dumps(hc_lane.snapshot()))
                    if change == 'write':
                        path.write_text('fake-refreshed-secret')
                    elif change == 'truncate':
                        path.write_text('')
                    elif change == 'chmod':
                        path.chmod(0o700)
                    else:
                        path.unlink()
                    report = self.check(fail=True)
                self.assertIn({'path': str(path), 'reason': 'protected path changed'}, report['attributable'])
                self.assertNotIn('fake-secret', (self.root / 'safety-after.json').read_text())
        (self.root / 'safety-before.json').write_text(json.dumps(hc_lane.snapshot()))
        neighbor = self.write('Library/Application Support/antigravity/ide-state', 'IDE session')
        self.assertIn(str(neighbor), self.check()['other_changed'])

    def test_symlinked_protected_base_snapshots_target_and_attributes_settings(self):
        target = self.base / 'relocated-gemini'
        target.mkdir()
        (self.real / '.gemini').symlink_to(target, target_is_directory=True)
        settings = target / 'antigravity-cli/settings.json'
        settings.parent.mkdir()
        settings.write_text('fake-private-settings')
        with mock.patch.object(hc_lane, 'protected_paths', self.real_paths):
            before = hc_lane.snapshot()
            self.assertEqual(before[str(self.real / '.gemini')]['link'], str(target))
            self.assertEqual(before[str(settings)]['sha256'], hashlib.sha256(settings.read_bytes()).hexdigest())
            self.assertNotIn('fake-private-settings', json.dumps(before))
            (self.root / 'safety-before.json').write_text(json.dumps(before))
            settings.write_text('fake-changed-settings')
            report = self.check(fail=True)
        self.assertIn({'path': str(settings), 'reason': 'protected path changed'}, report['attributable'])

    def test_any_gemini_change_fails_without_lane_markers_and_keeps_secrets_out_of_evidence(self):
        for change in ('write', 'truncate', 'chmod', 'delete'):
            path = self.write('.gemini/antigravity-cli/antigravity-oauth-token', 'fake-secret')
            (self.root / 'safety-before.json').write_text(json.dumps(hc_lane.snapshot()))
            if change == 'write':
                path.write_text('fake-rotated-secret')
            elif change == 'truncate':
                path.write_text('')
            elif change == 'chmod':
                path.chmod(0o700)
            else:
                path.unlink()
            report = self.check(fail=True)
            self.assertIn({'path': str(path), 'reason': 'protected path changed'}, report['attributable'])
            self.assertNotIn('fake-secret', (self.root / 'safety-after.json').read_text())

    def test_personal_agy_logs_are_information_unless_they_carry_lane_markers(self):
        path = self.write('.gemini/antigravity-cli/log/cli-personal.log', 'a person\'s own agy session')
        report = self.check()
        self.assertNotIn(str(path), [item['path'] for item in report['attributable']])
        self.assertIn(str(path), report['other_changed'])
        path = self.write('.gemini/antigravity-cli/log/cli-personal.log', 'saw ' + str(self.root))
        self.assertIn({'path': str(path), 'reason': 'lane marker in changed content'},
                      self.check(fail=True)['attributable'])

class ClaimSettlement(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(dir='/tmp')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.request = livetest.Hop('ask', 'codex', 'claude', None, 1, 1, 0, 1, 'req',
                                   'settled', 0, 'reply', 'ping')
        self.reply = livetest.Hop('reply', 'claude', 'codex', 'ask', 1, 1, 0, 1, 'rep',
                                 'settled', 0, 'no_reply', 'ping')
        self.exchange = livetest.Exchange(1, (self.request, self.reply))
        self.closed = {'req': 'done:replied', 'rep': 'done:no_replied'}

    def test_hc_and_rex_wait_for_both_claims_before_judging(self):
        spec = hc_live.importlib.util.spec_from_file_location('rex_step6', REPO / 'testbed/rex-step6-live.py')
        rex = hc_live.importlib.util.module_from_spec(spec)
        spec.loader.exec_module(rex)
        for host in ('hc', 'rex'):
            with self.subTest(host=host):
                database = mock.Mock()
                database.exchange.return_value = self.exchange
                database.claims.side_effect = [{}, {'req': 'open'},
                    {'req': 'done:replied', 'rep': 'open'}, self.closed]
                lane = SimpleNamespace(root=self.root, state={} if host == 'hc' else self.root, transcript=mock.Mock(),
                    rows=mock.Mock(return_value=[('socket',)]), session='space')
                seen = []
                def judge(*args):
                    seen.append(args[-2] if host == 'hc' else args[-1])
                    raise RuntimeError('reached judge')
                with mock.patch.object(livetest.time, 'sleep'), \
                     mock.patch.object(hc_live, 'status', return_value='done'), \
                     mock.patch.object(hc_live, 'send'), \
                     mock.patch.object(hc_live, 'store', return_value=database), \
                     mock.patch.object(hc_live, 'answered_exchange', return_value=('sender', 'target')), \
                     mock.patch.object(livetest, 'Store', return_value=database), \
                     mock.patch.object(livetest, 'answered', return_value=True), \
                     mock.patch.object(livetest, 'judge_hop' if host == 'hc' else 'judge_exchange', side_effect=judge):
                    with self.assertRaisesRegex(RuntimeError, 'reached judge'):
                        if host == 'hc':
                            hc_live.exchange_check(lane, 'codex', 'claude', 'ping')
                        else:
                            rex.verify_exchange(mock.Mock(), lane, 'codex', 'claude', 'ping', 'prompt', 'ask', 0, 300)
                self.assertEqual(seen, [self.closed])
                self.assertEqual(database.claims.call_count, 4)

    def test_stuck_claim_returns_last_read_for_failure_detail(self):
        database = mock.Mock()
        database.claims.return_value = {'req': 'done:replied', 'rep': 'open'}
        clock = [0.0]
        def sleep(seconds):
            clock[0] += seconds
        with mock.patch.object(livetest.time, 'monotonic', side_effect=lambda: clock[0]), \
             mock.patch.object(livetest.time, 'sleep', side_effect=sleep):
            claims = livetest.wait_claims(database, self.exchange.hops)
        self.assertEqual(clock[0], 30)
        self.assertGreater(database.claims.call_count, 1)
        self.assertEqual(claims, database.claims.return_value)
        check = livetest.judge_hop('reply', self.reply, 'claude', 'codex', 'ask',
                                 frozenset({'no_reply'}), claims, 'done:no_replied')
        self.assertFalse(check.ok)
        self.assertIn('open', check.detail)


if __name__ == '__main__':
    unittest.main()
