"""Publisher policy tests. No app/core CLI, real HOME, or real host state."""
import importlib.util
import json
import os
from pathlib import Path
import socket
import sys
import tempfile
import threading
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'scripts'))
import runtime
from runtime_install import HcInstall, Install, hc_socket, installed_hosts
from runtime_adoption import supports_hc

spec = importlib.util.spec_from_file_location('check_update', ROOT / 'scripts/check-update.py')
check_update = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check_update)


class AppInstall(unittest.TestCase):
    def test_adoption_requires_app_capability_and_published_source(self):
        from types import SimpleNamespace
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp)
            source = state / 'runtime/herdr-app/namedrop'
            source.mkdir(parents=True)
            with mock.patch('runtime_adoption.subprocess.run') as invoke:
                invoke.return_value = SimpleNamespace(returncode=0, stdout='{"rex_ui":1,"hc_ui":1}')
                self.assertFalse(supports_hc(state))
                (source / 'main.js').write_text('main')
                (source / 'mod.json').write_text('{}')
                self.assertTrue(supports_hc(state))
                for code, text in [(64, ''), (0, '{"rex_ui":1}'), (0, '{}'), (0, '[]'), (0, 'invalid')]:
                    invoke.return_value = SimpleNamespace(returncode=code, stdout=text)
                    self.assertFalse(supports_hc(state), (code, text))
                invoke.side_effect = FileNotFoundError('old launcher')
                self.assertFalse(supports_hc(state))

    def test_failed_app_reinstall_names_the_removed_host(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            marker = base / 'retired.json'
            for host, words, command in [('hc', 'the Herdr app', 'sh scripts/install.sh --host hc'),
                                         ('rex', 'Rex', 'sh scripts/install.sh')]:
                marker.write_text(json.dumps(dict(reason='removed', host=host)))
                removal = runtime.RemovedMarker(base)
                removal.set_aside()
                self.assertEqual(removal.put_back(),
                                 f'Namedrop stays removed from {words}. Run {command} to install it again.')
                removal.set_aside()
                marker.write_text(json.dumps(dict(reason='removed', host=host)))
                self.assertEqual(removal.put_back(), f'Namedrop was removed from {words} again meanwhile.')

    def test_owner_fallback_and_rex_upgrade(self):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp)
            base = state / 'runtime'
            base.mkdir()
            (base / 'owner').write_text('standalone\n')
            app = HcInstall(ROOT, state, None)
            for host in ('rex', 'hc', 'garbage'):
                (base / 'host').write_text(host)
                app.check_owner()
                self.assertTrue(runtime.standalone_owner(base))
                self.assertTrue(check_update.standalone(state))
            (base / 'host').write_bytes(b'\xff')
            Install(ROOT,state,None).check_owner()
            self.assertTrue(runtime.standalone_owner(base))
            self.assertTrue(check_update.standalone(state))
            (base / 'host').write_text('garbage')
            Install(ROOT,state,None).check_owner()
            (base / 'host').write_text('hc')
            Install(ROOT,state,None).check_owner()
            (base / 'host').unlink()
            (base / 'host').mkdir()
            Install(ROOT,state,None).check_owner()
            (base / 'owner').write_text('herdr')
            with self.assertRaisesRegex(RuntimeError, 'Herdr owns'):
                app.check_owner()

    def test_runtime_mod_copy_is_repeatable_and_does_not_touch_rex(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            root, state = base / 'source', base / 'state'
            source = root / 'integrations/herdr-app/mods/namedrop'
            source.mkdir(parents=True)
            (source / 'main.js').write_text('main')
            (source / 'mod.json').write_text('{}')
            (source / 'model.js').write_text('model')
            rex = state / 'rex-module.lua'
            state.mkdir()
            rex.write_text('person configuration')
            app = HcInstall(root,state,None)
            app.prepare_mod()
            app.prepare_mod()
            target = state / 'runtime/herdr-app/namedrop'
            self.assertEqual(sorted(p.name for p in target.iterdir()), ['main.js','mod.json','model.js'])
            self.assertEqual((target / 'main.js').read_text(),'main')
            self.assertEqual(rex.read_text(),'person configuration')
            (target / 'main.js').unlink()
            (target / 'main.js').symlink_to(rex)
            with self.assertRaisesRegex(RuntimeError,'Unexpected mod asset'):
                app.prepare_mod()
            self.assertEqual(rex.read_text(),'person configuration')

    def test_socket_resolution_precedence(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            config = root / '.config/herdr-core/config.toml'
            config.parent.mkdir(parents=True)
            config.write_text('socket = "/config.sock"\n')
            with mock.patch.dict(os.environ, dict(HOME=tmp, HC_TERMINAL_SOCKET='/terminal.sock',
                    HC_SOCKET='/socket.sock', XDG_RUNTIME_DIR='/run', HC_SESSION='test'), clear=True), \
                    mock.patch('runtime_install.sys.platform', 'darwin'):
                self.assertEqual(hc_socket(), '/terminal.sock')
                del os.environ['HC_TERMINAL_SOCKET']
                self.assertEqual(hc_socket(), '/socket.sock')
                del os.environ['HC_SOCKET']
                self.assertEqual(hc_socket(), '/config.sock')
                config.unlink()
                self.assertEqual(hc_socket(), '/run/herdr-core/test.sock')
                del os.environ['XDG_RUNTIME_DIR']
                self.assertEqual(hc_socket(), str(root / '.local/state/herdr-core/test/test.sock'))

    def test_linux_runtime_and_state_fallback_order(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with mock.patch.dict(os.environ, dict(HOME=tmp, XDG_STATE_HOME=str(root / 'state')), clear=True), \
                    mock.patch('runtime_install.sys.platform', 'linux'), \
                    mock.patch('runtime_install.os.geteuid', return_value=1234), \
                    mock.patch.object(Path, 'is_dir', return_value=True) as exists:
                self.assertEqual(hc_socket(), '/run/user/1234/herdr-core/default.sock')
                exists.assert_called_once_with()
                exists.return_value = False
                self.assertEqual(hc_socket(), str(root / 'state/herdr-core/default/default.sock'))
                del os.environ['XDG_STATE_HOME']
                self.assertEqual(hc_socket(), str(root / '.local/state/herdr-core/default/default.sock'))

    def test_socket_only_checks_core_identity(self):
        with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
            for location in ('explicit', 'state'):
                path = Path(tmp) / ('core.sock' if location == 'explicit' else 'herdr-core/default/default.sock')
                path.parent.mkdir(parents=True, exist_ok=True)
                env = dict(HOME=tmp)
                env['HC_SOCKET' if location == 'explicit' else 'XDG_STATE_HOME'] = str(path) if location == 'explicit' else tmp
                with mock.patch.dict(os.environ, env, clear=True), \
                        mock.patch('runtime_install.sys.platform', 'darwin'):
                    self.assertEqual(HcInstall.socket_check('hc:expected'), 'stopped')
                    for identity, expected in [('expected', None), ('other', 'Herdr app core identity changed')]:
                        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
                            listener.bind(str(path))
                            listener.listen(1)
                            requests = []
                            def answer():
                                connection, _ = listener.accept()
                                with connection:
                                    requests.append(json.loads(connection.recv(4096)))
                                    connection.sendall(json.dumps(dict(jsonrpc='2.0', id=1,
                                        result=dict(core=dict(id=identity)))).encode() + b'\n')
                            thread = threading.Thread(target=answer)
                            thread.start()
                            with mock.patch('subprocess.run', side_effect=AssertionError('no CLI probe')):
                                self.assertEqual(HcInstall.socket_check('hc:expected'), expected)
                            thread.join(3)
                            self.assertFalse(thread.is_alive())
                            self.assertEqual(requests[0]['method'], 'server.status')
                        path.unlink()

    def test_update_classification_accepts_each_nonempty_host_set(self):
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            state = home / 'state'
            runtime_dir = state / 'runtime'
            runtime_dir.mkdir(parents=True)
            (runtime_dir / 'host').mkdir()
            records = home / '.config/namedrop'
            records.mkdir(parents=True)
            with mock.patch.dict(os.environ, dict(HOME=tmp), clear=True):
                for hosts in (('rex',), ('hc',), ('rex', 'hc')):
                    with self.subTest(hosts=hosts):
                        for host in ('rex', 'hc'):
                            record = records / (host + '.json')
                            record.unlink(missing_ok=True)
                            if host in hosts:
                                record.write_text(json.dumps(dict(state=str(state))))
                        self.assertEqual(installed_hosts(state), list(hosts))
                        (runtime_dir / 'owner').write_text('standalone\n')
                        self.assertTrue(check_update.standalone(state))
                        self.assertTrue(runtime.standalone_owner(runtime_dir))
                        (runtime_dir / 'owner').write_text('herdr\n')
                        self.assertFalse(check_update.standalone(state))
                        self.assertFalse(runtime.standalone_owner(runtime_dir))

    def test_auto_docking_uses_shared_operation_and_reports_shipped_or_closed_hint_once(self):
        import contextlib
        import io
        import hc_install
        from types import SimpleNamespace
        for docked, exit_code, missing in [(True, 0, False), (False, 0, False), (False, 1, False), (False, 0, True)]:
            with self.subTest(docked=docked, exit_code=exit_code, missing=missing), tempfile.TemporaryDirectory() as tmp:
                state = Path(tmp) / 'state'
                report = SimpleNamespace(returncode=0, stdout=json.dumps({'data': {}}))
                def invoke(args, **kwargs):
                    if args[0] == sys.executable:
                        return report
                    self.assertEqual(args, [str(state / 'runtime/namedrop'), '--json', 'hc', 'dock', '--personal-only'])
                    if missing:
                        raise FileNotFoundError('window closed')
                    return SimpleNamespace(returncode=exit_code, stdout=json.dumps({'data': {'docked': docked, 'layout': 'my-layout'}}))
                output = io.StringIO()
                with mock.patch.dict(os.environ, dict(HOME=tmp, NAMEDROP_STATE_DIR=str(state)), clear=True), \
                        mock.patch('hc_install.subprocess.run', side_effect=invoke), contextlib.redirect_stdout(output):
                    self.assertEqual(hc_install.main(ROOT, True), 0)
                self.assertEqual(output.getvalue().count('click Dock on the right'), int(not docked or exit_code != 0 or missing))
                self.assertIn('Namedrop is installed', output.getvalue())
                if docked and exit_code == 0 and not missing:
                    self.assertEqual(output.getvalue().count('Namedrop is docked in layout my-layout. To undock, run namedrop hc dock --undock.'), 1)

    def test_stale_record_does_not_override_explicit_state(self):
        import contextlib
        import io
        import hc_install
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            record = home / '.config/namedrop/state-directory'
            record.parent.mkdir(parents=True)
            herdr = home / 'herdr'
            (herdr / 'runtime').mkdir(parents=True)
            (herdr / 'runtime/owner').write_text('herdr')
            (herdr / 'runtime/namedrop').touch()
            record.write_text(str(herdr))
            explicit = home / 'explicit'
            output = io.StringIO()
            with mock.patch.dict(os.environ, dict(HOME=tmp, NAMEDROP_STATE_DIR=str(explicit)), clear=True), \
                    mock.patch('sys.stdin.readline', return_value='n\n'), contextlib.redirect_stdout(output):
                self.assertEqual(hc_install.main(ROOT, False), 0)
            self.assertIn(f'State directory: {explicit}\n', output.getvalue())
            self.assertNotIn(f'State directory: {herdr}\n', output.getvalue())
            self.assertFalse(explicit.exists())


if __name__ == '__main__':
    unittest.main()
