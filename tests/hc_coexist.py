"""Same-state Rex and Herdr app removal through the actual installed binary."""
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

REPO = Path(__file__).resolve().parent.parent
BINARY = Path(sys.argv[1]).resolve()
spec = importlib.util.spec_from_file_location('scripted_rex', REPO / 'tests/support/scripted_rex.py')
scripted_rex = importlib.util.module_from_spec(spec)
spec.loader.exec_module(scripted_rex)

with tempfile.TemporaryDirectory(prefix='nd-coexist-', dir='/tmp') as folder:
    root = Path(folder)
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

        def command(args, *, ok=True, shell=None):
            argv = ['sh', str(release / 'scripts/install.sh'), '--host', shell, '--yes'] if shell else [str(launcher), *args]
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
            command([], shell='hc')
            install('hc')
            rex_record = place / 'home/.config/namedrop/rex.json'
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
            install(first, remove=True)
            assert not marker.exists(), 'removing one same-state host retired the survivor'
            assert survivor.read_bytes() == before
            assert (place / 'home/.agents/skills/namedrop/SKILL.md').is_file(), 'survivor lost shared agent package'
            install(last)
            if last == 'rex':
                command([], shell='rex')
                assert not marker.exists(), 'Rex shell repair retired the runtime'
                assert not (place / 'app/mods/namedrop').exists(), 'Rex repair resurrected the removed host'
            runtime = place / 'state/runtime'
            pending = runtime / ('removing-' + last + '.json')
            pending.write_bytes(survivor.read_bytes())
            survivor.unlink()
            runtime.chmod(0o500)
            args = ['install'] if last == 'rex' else ['hc', 'install']
            failed = command([*args, '--remove', '--json', '--input-json', '{"confirmed":true}'], ok=False)
            assert failed.returncode != 69 and not marker.exists(), failed
            assert survivor.exists(), 'failed final retirement lost the retry record'
            runtime.chmod(0o700)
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
            assert f'--host {last}' in message, message
            reinstall = 'namedrop hc install' if last == 'hc' else 'namedrop install'
            assert reinstall + " --input-json '{\"confirmed\":true}'" in message, message
            assert config.read_text() == '-- personal Rex config\n'
        finally:
            server.close()
print('same-state binary installs, both removal orders, Rex shell repair, and final-host retirement passed')
