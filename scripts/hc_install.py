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
    from runtime_adoption import owner, recorded_state, herdr_lists_namedrop, supports_hc
    from runtime_install import HcInstall, installed_hosts, selected_state
    record = home / '.config/namedrop/state-directory'
    recorded = recorded_state(record)
    state = recorded or selected_state()
    require(state.is_absolute(), 'Namedrop install needs an absolute state directory.')
    retired = state / 'runtime/retired.json'
    if retired.exists():
        reason = json.loads(retired.read_text()).get('reason')
        require(reason != 'herdr_handoff', 'Namedrop is moving to Herdr. Run Activate Namedrop in Herdr again.')
        require(reason == 'removed', f'Invalid Namedrop retirement marker in {state}')
    selected_owner = owner(state)
    require(recorded or selected_owner != 'herdr',
            "ND-INSTALL-002: Namedrop's shared agent packages belong to Herdr's install in "
            f'{state}. Run Activate Namedrop in Herdr to update them.')
    if not recorded:
        base = Path(os.environ.get('XDG_STATE_HOME') or '')
        herdr = (base if base.is_absolute() else home / '.local/state') / 'herdr/plugins/namedrop'
        published = any(os.path.lexists(herdr / 'runtime' / name) for name in ('owner', 'current'))
        if published and herdr_lists_namedrop(home, herdr)[0] and owner(herdr, "Herdr's Namedrop state") == 'herdr':
            step = 'Run Activate Namedrop in Herdr' if supports_hc(herdr) else 'Update Namedrop in Herdr'
            raise ValueError(f'Namedrop is already installed in Herdr ({herdr}). '
                             f'{step} first, then run sh scripts/install.sh --host hc again.')
    adopt = recorded is not None and selected_owner == 'herdr'
    if adopt:
        listed, unlisted = herdr_lists_namedrop(home, state)
        require(listed,
                f"Namedrop's install record names Herdr's Namedrop state ({state}), but {unlisted} "
                'Otherwise install Namedrop in Herdr again, or move that state directory away, '
                'then run sh scripts/install.sh --host hc again.')
        require(supports_hc(state),
                "Herdr's Namedrop runtime does not include Herdr app support and its mod source. "
                'Update Namedrop in Herdr and run Activate Namedrop first, '
                'then run sh scripts/install.sh --host hc again.')
    policy = HcInstall(root, state, None)
    if not adopt:
        policy.check_owner()
        require((root / 'integrations/herdr-app/mods/namedrop/main.js').is_file(), 'The release is missing the Namedrop mod.')
    print(f'Namedrop Herdr app install (beta)\nState directory: {state}\nLauncher: {state}/runtime/namedrop\nMod: {app}/mods/namedrop\nKeys: {app}/keys.json')
    print('Installs shared Claude Code and Codex hooks. Existing personal key bindings are preserved.')
    if adopt:
        print("Herdr keeps its runtime and updates it. This archive publishes no runtime.")
    elif 'rex' in installed_hosts(state):
        print('Existing Rex support in this state directory will also be repaired.')
    if not yes:
        print('Install Namedrop for Herdr app? [y/N] ', end='', flush=True)
        if sys.stdin.readline().strip().lower() not in ('y', 'yes'):
            print('Installation cancelled; no files changed.')
            return 0
    if adopt:
        command = [str(state / 'runtime/namedrop'), '--plugin-state', str(state), '--json',
                   'hc', 'install', '--input-json', '{"confirmed":true}']
    else:
        state.mkdir(parents=True, exist_ok=True)
        command = [sys.executable, str(root / 'scripts/runtime.py'), str(root),
                   '--state-dir', str(state), '--verify', 'install', '--host', 'hc']
    result = subprocess.run(command, stdout=subprocess.PIPE, text=True, stdin=subprocess.DEVNULL)
    if result.returncode:
        print(result.stdout, file=sys.stderr)
        return result.returncode
    report = json.loads(result.stdout)
    if adopt:
        policy.verify(report)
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
    except (OSError, ValueError, KeyError, TypeError, RuntimeError, subprocess.SubprocessError) as error:
        print(f'Herdr app installation stopped: {error}', file=sys.stderr)
        sys.exit(2)
