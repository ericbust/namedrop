"""Publisher policy tests. No app/core CLI, real HOME, or real host state."""
import importlib.util
import json
import os
from pathlib import Path
import socket
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'scripts'))
import runtime
from runtime_install import HcInstall, Install

spec = importlib.util.spec_from_file_location('check_update', ROOT / 'scripts/check-update.py')
check_update = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check_update)


class AppInstall(unittest.TestCase):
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
            with self.assertRaisesRegex(RuntimeError, 'Herdr app'):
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

    def test_failed_app_publish_restores_rex_host(self):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp)
            base = state / 'runtime'
            base.mkdir()
            old = Path('releases/old')
            (base / 'current').symlink_to(old)
            (base / 'host').write_text('rex\n')
            app = HcInstall(ROOT,state,None)
            app.remember_host()
            (base / 'host').write_text('hc\n')
            app.restore_host(old)
            self.assertEqual((base / 'host').read_text(),'rex\n')
            (base / 'host').unlink()
            app.remember_host()
            (base / 'host').write_text('hc\n')
            app.restore_host(old)
            self.assertFalse((base / 'host').exists())

    def test_socket_only_checks(self):
        with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
            path = str(Path(tmp) / 'core.sock')
            self.assertEqual(HcInstall.socket_check('hc:' + path),'stopped')
            with socket.socket(socket.AF_UNIX,socket.SOCK_STREAM) as listener:
                listener.bind(path)
                listener.listen(4)
                with mock.patch('subprocess.run',side_effect=AssertionError('no CLI probe')):
                    self.assertIsNone(HcInstall.socket_check('hc:' + path))



if __name__ == '__main__':
    unittest.main()
