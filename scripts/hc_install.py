"""Herdr app frontend to the shared runtime publisher. Never invokes hc."""
import json
import os
from pathlib import Path
import subprocess
import sys


def main(root, yes):
    from update import require
    home = Path(os.environ['HOME'])
    require(home.is_absolute(), 'Namedrop install needs an absolute HOME.')
    app = Path(os.environ.get('HERDR_APP_HOME') or str(Path(os.environ.get('XDG_CONFIG_HOME') or str(home / '.config')) / 'herdr-app'))
    require(app.is_absolute(), 'HERDR_APP_HOME must be absolute.')
    record = home / '.config/namedrop/state-directory'
    state = Path(os.environ.get('NAMEDROP_STATE_DIR') or
                 str(Path(os.environ.get('XDG_STATE_HOME') or str(home / '.local/state')) / 'namedrop'))
    if not os.environ.get('NAMEDROP_STATE_DIR') and record.is_file():
        recorded = Path(record.read_text().rstrip('\n'))
        if recorded.is_absolute() and (recorded / 'runtime/namedrop').is_file():
            state = recorded
    require(state.is_absolute(), 'Namedrop install needs an absolute state directory.')
    from runtime_install import HcInstall, installed_hosts
    policy = HcInstall(root, state, None)
    policy.check_owner()
    require((root / 'integrations/herdr-app/mods/namedrop/main.js').is_file(), 'The release is missing the Namedrop mod.')
    print(f'Namedrop Herdr app install (beta)\nState directory: {state}\nLauncher: {state}/runtime/namedrop\nMod: {app}/mods/namedrop\nKeys: {app}/keys.json')
    print('Installs shared Claude Code and Codex hooks. Existing personal key bindings are preserved.')
    if 'rex' in installed_hosts(state):
        print('Existing Rex support in this state directory will also be repaired.')
    if not yes:
        print('Install Namedrop for Herdr app? [y/N] ', end='', flush=True)
        if sys.stdin.readline().strip().lower() not in ('y', 'yes'):
            print('Installation cancelled; no files changed.')
            return 0
    state.mkdir(parents=True, exist_ok=True)
    result = subprocess.run([sys.executable, str(root / 'scripts/runtime.py'), str(root),
                             '--state-dir', str(state), '--verify', 'install', '--host', 'hc'],
                            stdout=subprocess.PIPE, text=True)
    if result.returncode:
        print(result.stdout, file=sys.stderr)
        return result.returncode
    report = json.loads(result.stdout)
    data = report['data']
    for key in data.get('keys', []):
        if key['status'] == 'shadowed':
            print(f"Key refused: {key['key']} already runs {key['effective_action']}; {key['action']} was not bound.")
    print(json.dumps(data.get('agent_integration_hook_activation', {}), indent=2))
    hint = 'Open Namedrop from the command palette and click Dock on the right, or run namedrop hc dock.'
    try:
        dock = subprocess.run([str(state / 'runtime/namedrop'), '--json', 'hc', 'dock', '--personal-only'],
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        if dock.returncode == 0:
            result = json.loads(dock.stdout)
            result = result.get('data', result)
            if result.get('docked'):
                print(f"Namedrop is docked in layout {result['layout']}. To undock, run namedrop hc dock --undock.")
            else:
                print(result.get('hint', hint))
        else:
            print(hint)
    except (OSError, ValueError, TypeError):
        print(hint)
    print('Namedrop is installed for Herdr app. Run Activate Namedrop, then Name this pane. Start fresh agent sessions. See docs/herdr-app.md.')
    return 0


if __name__ == '__main__':
    try:
        sys.path.insert(0, str(Path(__file__).resolve().parent))
        sys.exit(main(Path(sys.argv[1]), sys.argv[2] == 'yes'))
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        print(f'Herdr app installation stopped: {error}', file=sys.stderr)
        sys.exit(2)
