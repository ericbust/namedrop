"""Same-state Rex and Herdr app removal through the actual installed binary."""
import fcntl
import errno
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

REPO = Path(__file__).resolve().parent.parent
BINARY = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else REPO / 'target/debug/namedrop'
spec = importlib.util.spec_from_file_location('scripted_rex', REPO / 'tests/support/scripted_rex.py')
scripted_rex = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scripted_rex)

with tempfile.TemporaryDirectory(prefix='nd-coexist-', dir='/tmp') as folder:
    root = Path(folder).resolve()
    release = root / 'release'
    release.mkdir()
    for name in ('scripts', 'integrations'):
        shutil.copytree(REPO / name, release / name)
    for name in ('runtime.json', 'herdr-plugin.toml'):
        shutil.copyfile(REPO / name, release / name)
    (release / 'bin').mkdir()
    shutil.copyfile(BINARY, release / 'bin/namedrop')
    (release / 'bin/namedrop').chmod(0o700)
    tools = root / 'tools'
    tools.mkdir()
    (tools / 'rex').write_text('#!/bin/sh\nexit 99\n')
    (tools / 'rex').chmod(0o700)
    # The installer supports native Apple silicon. CI's Intel Mac runs the
    # same binary locally while exercising the supported archive path.
    (tools / 'uname').write_text('#!/bin/sh\ncase "$1" in -s) echo Linux;; -m) echo x86_64;; esac\n')
    (tools / 'uname').chmod(0o700)
    (tools / 'python3').symlink_to(sys.executable)
    for setting in ('HERDR_APP_HOME', 'XDG_CONFIG_HOME', 'cleanup-fails', 'mod-cleanup-fails'):
        place = root / setting
        home, old, new = place / 'home', place / 'A', place / 'B'
        home.mkdir(parents=True)
        variable = 'XDG_CONFIG_HOME' if setting == 'XDG_CONFIG_HOME' else 'HERDR_APP_HOME'
        app_a = old / 'herdr-app' if variable == 'XDG_CONFIG_HOME' else old
        app_b = new / 'herdr-app' if variable == 'XDG_CONFIG_HOME' else new
        env = dict(HOME=str(home), PATH=f'{tools}:/usr/bin:/bin', SHELL='/bin/none',
                   NAMEDROP_STATE_DIR=str(place / 'state'), **{variable: str(old)})

        def move_install():
            result = subprocess.run(['sh', str(release / 'scripts/install.sh'), '--host', 'hc', '--yes'],
                                    env=env, cwd=release, capture_output=True, timeout=45)
            assert result.returncode == 0, (result.stdout, result.stderr)
            return result

        move_install()
        keys_a = app_a / 'keys.json'
        bindings = json.loads(keys_a.read_text())['global']
        assert len(bindings) == 5, bindings
        personal = {'ctrl-k': 'person.keep', 'alt-shift-i': 'person.replacement'}
        keys_a.write_text(json.dumps({'global': dict(bindings, **personal)}))
        env[variable] = str(new)
        if setting == 'cleanup-fails':
            app_a.chmod(0o500)
        if setting == 'mod-cleanup-fails':
            (app_a / 'mods').chmod(0o000)
        try:
            result = move_install()
        finally:
            app_a.chmod(0o700)
            (app_a / 'mods').chmod(0o700)
        assert json.loads((app_b / 'keys.json').read_text())['global'] == bindings, 'moved home lost shortcuts'
        record = json.loads((home / '.config/namedrop/hc.json').read_text())
        assert record['module'] == str(app_b / 'mods/namedrop'), record
        assert record['inserted_keys'] == bindings, record
        if setting in ('cleanup-fails', 'mod-cleanup-fails'):
            assert str(app_a).encode() in result.stderr and b'Warning:' in result.stderr, result.stderr
        else:
            assert not (app_a / 'mods/namedrop').exists(), 'move orphaned old mod'
            assert json.loads(keys_a.read_text())['global'] == personal, 'move changed personal keys or left owned keys'
        removed = subprocess.run([str(place / 'state/runtime/namedrop'), 'hc', 'install', '--remove',
                                  '--json', '--input-json', '{"confirmed":true}'],
                                 env=env, cwd=release, capture_output=True, timeout=45)
        assert removed.returncode == 0, (removed.stdout, removed.stderr)
        assert not (app_b / 'mods/namedrop').exists()
        assert json.loads((app_b / 'keys.json').read_text())['global'] == {}
        assert not (home / '.config/namedrop/hc.json').exists()
    place = root / 'alias'
    home, real = place / 'home', place / 'app'
    home.mkdir(parents=True)
    real.mkdir()
    (place / 'via').symlink_to(place, target_is_directory=True)
    env = dict(HOME=str(home), PATH=f'{tools}:/usr/bin:/bin', SHELL='/bin/none',
               NAMEDROP_STATE_DIR=str(place / 'state'), HERDR_APP_HOME=str(real))
    # Install, reinstall through an alias, reinstall after the mod folder was deleted,
    # then reinstall through the alias after the whole app home was deleted.
    for step, app_home in enumerate((real, place / 'via/app', real, place / 'via/app')):
        env['HERDR_APP_HOME'] = str(app_home)
        if step == 2:
            shutil.rmtree(real / 'mods/namedrop')
        if step == 3:
            shutil.rmtree(real)
        result = subprocess.run(['sh', str(release / 'scripts/install.sh'), '--host', 'hc', '--yes'],
                                env=env, cwd=release, capture_output=True, timeout=45)
        assert result.returncode == 0, (result.stdout, result.stderr)
        assert b'Warning:' not in result.stderr, result.stderr
        assert (real / 'mods/namedrop/main.js').is_file(), 'an alias of the app home removed the new mod'
        assert len(json.loads((real / 'keys.json').read_text())['global']) == 5, 'an alias of the app home lost shortcuts'
    for last in ('rex', 'hc'):
        place = root / last
        (place / 'home').mkdir(parents=True)
        (place / 'app').mkdir()
        config = place / 'home/.config/rex/init.lua'
        config.parent.mkdir(parents=True)
        config.write_text('-- personal Rex config\n')
        server = scripted_rex.InstallServer(place, config)
        env = dict(HOME=str(place / 'home'), PATH=f'{tools}:/usr/bin:/bin',
                   NAMEDROP_STATE_DIR=str(place / 'state'), HERDR_APP_HOME=str(place / 'app'),
                   REX_SERVER='unix://' + str(server.socket), SHELL='/bin/none')
        launcher = place / 'state/runtime/namedrop'
        marker = place / 'state/runtime/retired.json'
        bridge = None
        bridge_server = None

        def command(args, *, ok=True, shell=None):
            argv = (['sh', str(release / 'scripts/install.sh'), '--yes',
                     *([] if shell == 'auto' else ['--host', shell])] if shell else [str(launcher), *args])
            result = subprocess.run(argv, env=env, cwd=release, input=b'', capture_output=True, timeout=45)
            assert (result.returncode == 0) == ok, (argv, result.returncode, result.stdout, result.stderr)
            return result

        def install(host, remove=False):
            args = ['install'] if host == 'rex' else ['hc', 'install']
            result = command([*args, '--json', *(['--remove'] if remove else []), '--input-json', '{"confirmed":true}'])
            report = json.loads(result.stdout)
            assert report['status'] == 'ok', report
            return report['data']

        try:
            command([], shell='rex')
            assert (place / 'state/runtime/owner').read_text() == 'standalone\n'
            assert not (place / 'state/runtime/host').exists()
            assert install('hc', remove=True)['removed'] is False
            assert not marker.exists()
            install('rex')
            skill = place / 'home/.agents/skills/namedrop/SKILL.md'
            rex_skill = skill.read_bytes()
            (place / 'app/mods').mkdir()
            (place / 'app').chmod(0o500)
            try:
                command([], shell='hc', ok=False)
                assert not (place / 'home/.config/namedrop/hc.json').exists(), 'failed first app install left a member'
            finally:
                (place / 'app').chmod(0o700)
            command([], shell='auto')
            assert not (place / 'home/.config/namedrop/hc.json').exists(), 'automatic Rex repair retried a failed app install'
            rex_module = config.with_name('namedrop.lua')
            rex_bytes = rex_module.read_bytes()
            rex_module.write_bytes(rex_bytes + b'\n-- stale managed copy\n')
            rex_record = place / 'home/.config/namedrop/rex.json'
            before_rex = rex_record.read_bytes(), rex_module.read_bytes(), config.read_bytes()
            server.fail_at = server.reloads + 2
            repaired = command([], shell='hc')
            assert b'Run sh scripts/install.sh --host rex' in repaired.stderr, repaired.stderr
            assert (rex_record.read_bytes(), rex_module.read_bytes(), config.read_bytes()) == before_rex, 'failed secondary Rex repair changed Rex'
            assert (place / 'home/.config/namedrop/hc.json').is_file(), 'secondary failure undid the first app install'
            assert not marker.exists()
            server.fail_at = None
            command([], shell='hc')
            assert rex_module.read_bytes() == rex_bytes, 'app install did not refresh the installed Rex module'
            install('hc')
            app_record = place / 'home/.config/namedrop/hc.json'
            keys = place / 'app/keys.json'
            app_module = place / 'app/mods/namedrop'
            app_main = app_module / 'main.js'
            app_main.write_bytes(app_main.read_bytes() + b'\n// stale managed copy\n')
            before_app = app_record.read_bytes(), keys.read_bytes(), app_main.read_bytes()
            app_module.chmod(0o500)
            try:
                repaired = command([], shell='rex')
                assert b'Run sh scripts/install.sh --host hc' in repaired.stderr, repaired.stderr
                assert (app_record.read_bytes(), keys.read_bytes(), app_main.read_bytes()) == before_app, 'failed secondary app repair changed its record, keys or mod'
                assert rex_record.is_file() and not marker.exists()
            finally:
                app_module.chmod(0o700)
            before_rex = rex_record.read_bytes(), rex_module.read_bytes(), config.read_bytes()
            server.close()
            repaired = command([], shell='hc')
            expected = (f'Warning: Rex repair did not complete: Start Rex, or set REX_SERVER to its Unix socket, '
                        f'then run namedrop install again. could not reach Rex at {server.socket}: '
                        f'{os.strerror(errno.ECONNREFUSED)} (os error {errno.ECONNREFUSED}) '
                        'Run sh scripts/install.sh --host rex to repair it. '
                        'The requested installation and new runtime remain installed.\n')
            assert repaired.stderr.decode() == expected, repaired.stderr
            assert (rex_record.read_bytes(), rex_module.read_bytes(), config.read_bytes()) == before_rex
            server.socket.unlink()
            server = scripted_rex.InstallServer(place, config)
            original_rex = rex_record.read_bytes()
            foreign = json.loads(original_rex)
            foreign['state'] = str(place / 'foreign')
            rex_record.write_text(json.dumps(foreign))
            foreign_bytes = rex_record.read_bytes()
            config_before = config.read_bytes()
            assert install('rex', remove=True)['removed'] is False
            assert rex_record.read_bytes() == foreign_bytes
            assert config.read_bytes() == config_before
            assert not marker.exists()
            rex_record.write_bytes(original_rex)
            first = 'hc' if last == 'rex' else 'rex'
            survivor = place / ('home/.config/namedrop/rex.json' if last == 'rex' else 'home/.config/namedrop/hc.json')
            before = survivor.read_bytes()
            hook = place / 'home/.agents/skills/namedrop/scripts/session-start'
            hook_bytes, hook_mode = hook.read_bytes(), hook.stat().st_mode
            hook.unlink()
            hook.mkdir()
            args = ['install'] if first == 'rex' else ['hc', 'install']
            failed = command([*args, '--remove', '--json', '--input-json', '{"confirmed":true}'], ok=False)
            assert failed.returncode != 69 and not marker.exists(), failed
            removed_record = place / ('home/.config/namedrop/' + first + '.json')
            assert removed_record.exists(), 'failed survivor refresh lost the retry record'
            hook.rmdir()
            hook.write_bytes(hook_bytes)
            hook.chmod(hook_mode)
            if first == 'rex':
                socket = place / 'bridge.sock'
                def bridge_reply(method):
                    if method == 'server.status':
                        return dict(pid=os.getpid(), listeners=[dict(primary=True, transport='unix', addresses=[str(socket)])])
                    if method == 'session.attach_all':
                        return dict(sessions=[])
                    assert method in ('client.set_label', 'client.keymap'), method
                    return {}
                bridge_server = scripted_rex.Server(socket, bridge_reply)
                (place / 'home/.config/namedrop/settings.json').write_text('{"check_for_updates":false}')
                endpoint = 'rex:' + str(socket)
                bridge = subprocess.Popen([str((place / 'state/runtime/current/namedrop').resolve()),
                    '--plugin-state', str(place / 'state'), '--endpoint', endpoint, 'rex', 'bridge'],
                    env=env, cwd=release, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                bridge_lock = place / 'state/rex-bridge' / (hashlib.sha256(endpoint.encode()).hexdigest() + '.lock')
                deadline = time.monotonic() + 8
                held = False
                while not held and bridge.poll() is None and time.monotonic() < deadline:
                    if bridge_lock.exists():
                        with bridge_lock.open() as lock:
                            try:
                                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                                fcntl.flock(lock, fcntl.LOCK_UN)
                            except BlockingIOError:
                                held = True
                    if not held:
                        time.sleep(.01)
                if not held:
                    if bridge.poll() is None:
                        bridge.kill()
                    output, error = bridge.communicate()
                    raise AssertionError(('scratch Rex bridge never acquired its helper lock', bridge.returncode, output, error))
            install(first, remove=True)
            if bridge is not None:
                bridge.communicate(timeout=8)
                assert bridge.returncode is not None, 'Rex removal left its bridge running'
            assert not marker.exists(), 'removing one same-state host retired the survivor'
            assert survivor.read_bytes() == before
            if last == 'rex':
                assert skill.read_bytes() == rex_skill, 'removing Herdr app did not restore exact Rex skill'
            assert (place / 'home/.agents/skills/namedrop/SKILL.md').is_file(), 'survivor lost shared agent package'
            install(last)
            if last == 'rex':
                command([], shell='rex')
                assert not marker.exists(), 'Rex shell repair retired the runtime'
                assert not (place / 'app/mods/namedrop').exists(), 'Rex repair resurrected the removed host'
            runtime = place / 'state/runtime'
            pending = runtime / ('removing-' + last + '.json')
            args = ['install'] if last == 'rex' else ['hc', 'install']
            with (runtime / 'packages.lock').open('a+') as package_gate:
                fcntl.flock(package_gate, fcntl.LOCK_EX)
                child = subprocess.Popen([str(launcher), *args, '--remove', '--json', '--input-json', '{"confirmed":true}'],
                                         env=env, cwd=release, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                try:
                    deadline = time.monotonic() + 8
                    while not pending.exists() and child.poll() is None and time.monotonic() < deadline:
                        time.sleep(.01)
                    assert pending.exists(), 'removal did not publish its journal before package cleanup'
                    runtime.chmod(0o500)
                    fcntl.flock(package_gate, fcntl.LOCK_UN)
                    stdout, stderr = child.communicate(timeout=45)
                    assert child.returncode not in (0, 69) and not marker.exists(), (stdout, stderr)
                    assert not skill.exists(), 'failure happened before final package removal'
                    assert pending.exists(), 'failed retirement discarded the retry journal'
                    assert survivor.exists(), 'failed final retirement lost the retry record'
                    assert survivor.read_bytes() == before, 'failed retirement changed the restored record'
                finally:
                    runtime.chmod(0o700)
                    fcntl.flock(package_gate, fcntl.LOCK_UN)
                    if child.poll() is None:
                        child.kill()
                        child.communicate()
            install(last, remove=True)
            assert marker.exists(), 'final host removal did not retire the runtime'
            assert not pending.exists(), 'successful retirement left pending removal work'
            assert json.loads(marker.read_text())['host'] == last
            assert install(last, remove=True)['removed'] is (last == 'rex')
            assert not (place / 'home/.agents/skills/namedrop').exists(), 'final removal left shared package installed'
            refused = command(['hc', 'install', '--json', '--input-json', '{"confirmed":true}'], ok=False)
            assert refused.returncode == 69 and not refused.stdout, refused
            message = refused.stderr.decode()
            assert ('removed from Rex' if last == 'rex' else 'removed from the Herdr app') in message, message
            if last == 'rex':
                assert message.strip() == 'Namedrop was removed from Rex. Run sh scripts/install.sh to install it again.', message
            else:
                assert '--host hc' in message, message
                assert "namedrop hc install --input-json '{\"confirmed\":true}'" in message, message
            assert config.read_text() == '-- personal Rex config\n'
            command([], shell=last)
            assert not marker.exists(), 'shell reinstall left the state retired'
            assert survivor.exists(), 'shell reinstall did not restore host registration'
            assert skill.is_file(), 'shell reinstall did not restore agent package'
            install(last)
        finally:
            if bridge is not None and bridge.poll() is None:
                bridge.kill()
                bridge.communicate()
            if bridge_server is not None:
                bridge_server.close()
            server.close()
print('same-state binary installs, both removal orders, Rex shell repair, and final-host retirement passed')
