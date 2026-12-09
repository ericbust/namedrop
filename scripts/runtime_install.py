"""Standalone policy for the shared runtime publisher."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys

import update

from update import require, rex_session_panes, rex_server_check, preflight_panes, safe


def selected_state():
    home = Path(os.environ.get('HOME', ''))
    try:
        record = (home / '.config/namedrop/state-directory').read_text()
        state = Path(record[:-1] if record.endswith('\n') else record)
        launcher = state / 'runtime/namedrop'
        if state.is_absolute() and not launcher.is_symlink() and launcher.is_file() and os.access(launcher, os.X_OK):
            return state
    except (OSError, ValueError):
        pass
    return Path(os.environ.get('NAMEDROP_STATE_DIR') or
                str(Path(os.environ.get('XDG_STATE_HOME') or str(home / '.local/state')) / 'namedrop'))


def installed_hosts(state):
    hosts = []
    for host in ('rex', 'hc'):
        try:
            record = json.loads((Path(os.environ.get('HOME', '')) / '.config/namedrop' / (host + '.json')).read_text())
            if isinstance(record.get('state'), str) and Path(record['state']).resolve() == state.resolve():
                hosts.append(host)
        except (OSError, ValueError, AttributeError):
            pass
    return hosts


def hc_socket():
    for name in ('HC_TERMINAL_SOCKET', 'HC_SOCKET'):
        if os.environ.get(name):
            return os.environ[name]
    home = Path(os.environ['HOME'])
    config = Path(os.environ.get('XDG_CONFIG_HOME') or str(home / '.config')) / 'herdr-core/config.toml'
    try:
        text = config.read_text()
    except FileNotFoundError:
        text = None
    if text is not None:
        try:
            import tomllib
        except ImportError:
            # Older system Pythons can read the core's single-line socket setting.
            value = None
            for line in text.splitlines():
                if line.lstrip().startswith('['):
                    break
                match = re.match(r"^\s*(?:socket|\"socket\"|'socket')\s*=\s*(.*)$", line)
                if match:
                    require(value is None, 'Duplicate herdr-core socket setting')
                    literal = match[1]
                    if literal.startswith("'"):
                        end = literal.find("'", 1)
                        require(end > 0 and (not literal[end + 1:].strip() or literal[end + 1:].lstrip().startswith('#')),
                                'Invalid herdr-core socket setting')
                        value = literal[1:end]
                    else:
                        value, end = json.JSONDecoder().raw_decode(literal)
                        require(not literal[end:].strip() or literal[end:].lstrip().startswith('#'),
                                'Invalid herdr-core socket setting')
        else:
            value = tomllib.loads(text).get('socket')
        if isinstance(value, str) and value:
            return value
    session = os.environ.get('HC_SESSION') or 'default'
    require(session not in ('.', '..') and '/' not in session and '\\' not in session, 'Invalid HC_SESSION')
    if os.environ.get('XDG_RUNTIME_DIR'):
        return str(Path(os.environ['XDG_RUNTIME_DIR']) / 'herdr-core' / (session + '.sock'))
    if sys.platform == 'linux':
        runtime = Path('/run/user') / str(os.geteuid())
        if runtime.is_dir():
            return str(runtime / 'herdr-core' / (session + '.sock'))
    state = Path(os.environ.get('XDG_STATE_HOME') or str(home / '.local/state'))
    return str(state / 'herdr-core' / session / (session + '.sock'))


class Install:
    def __init__(self, root, state, executable):
        self.root, self.state, self.executable = root, state, executable

    def check_owner(self):
        runtime = self.state / 'runtime'
        owner = runtime / 'owner'
        require(not owner.is_symlink(), f'Runtime file has an unexpected type: {owner}')
        value = owner.read_text().strip() if owner.exists() else 'herdr' if (runtime / 'current').exists() else None
        require(value in (None, 'herdr', 'standalone'), f'Invalid Namedrop runtime owner in {self.state}')
        require(value != 'herdr', "ND-INSTALL-002: Namedrop's shared agent packages belong to Herdr's install in "
                f'{self.state}. Run Activate Namedrop in Herdr to update them.')

    def survey(self):
        panes, stopped, unchecked = rex_session_panes(all_endpoints=True, check_endpoint=HcInstall.socket_check)
        endpoints = {p['_socket'] for p in panes if p['_socket'].startswith('rex:')}
        record = Path(os.environ['HOME']) / '.config/namedrop/rex.json'
        if record.exists():
            server = json.loads(record.read_text()).get('server')
            if server:
                require(isinstance(server, str) and server.startswith('rex:/'), 'Invalid Rex install server.')
                endpoints.add(server)
        server = os.environ.get('REX_SERVER', '')
        if server.startswith('unix://'):
            from urllib.parse import unquote
            target = unquote(server.removeprefix('unix://'))
        elif server:
            target = server
        elif sys.platform == 'darwin':
            target = str(Path(os.environ['HOME']) / 'Library/Application Support/rex/server.sock')
        else:
            directory = os.environ.get('XDG_RUNTIME_DIR')
            target = str(Path(directory) / 'rex/server.sock') if directory else ''
        require(os.path.isabs(target), 'Start Rex, or set REX_SERVER to its Unix socket.')
        endpoints.add('rex:' + target)
        checked = {endpoint: 'stopped' for endpoint in stopped}
        checked.update(unchecked)
        for endpoint in sorted(endpoints - checked.keys()):
            checked[endpoint] = rex_server_check(endpoint)
        stopped = sorted(endpoint for endpoint, result in checked.items() if result == 'stopped')
        unchecked = sorted((endpoint, result) for endpoint, result in checked.items() if result not in (None, 'stopped'))
        known = {pane['_socket'] for pane in panes}
        self.unknown_servers = [endpoint for endpoint, _ in unchecked if endpoint not in known]
        def key(pane):
            return (pane['_socket'], pane['workspace_id'], pane['pane_id'],
                    (pane.get('agent_session') or {}).get('value'))
        observations = {key(p): p for p in panes}
        for endpoint in sorted(endpoints):
            if endpoint in stopped or endpoint in dict(unchecked):
                continue
            args = [str(self.executable), '--plugin-state', str(self.state)]
            args += ['--endpoint', endpoint]
            result = subprocess.run([*args, 'rex', 'sessions', '--json'],
                                    capture_output=True, text=True, timeout=30)
            require(result.returncode == 0,
                    'Could not survey Rex agents before installation: ' + result.stderr.strip())
            value = json.loads(result.stdout)
            data = value.get('data', {})
            require(value.get('status') == 'ok' and value.get('operation') == 'rex.sessions'
                    and isinstance(data.get('panes'), list) and isinstance(data.get('endpoint'), str)
                    and data['endpoint'].startswith('rex:/')
                    and endpoint == data['endpoint'], 'Invalid Rex agent survey.')
            for pane in data['panes']:
                require(isinstance(pane, dict) and all(isinstance(pane.get(k), str) and pane[k]
                        for k in ('endpoint', 'space', 'block')) and pane['endpoint'] == data['endpoint']
                        and all(pane.get(k) is None or isinstance(pane[k], str)
                                for k in ('agent', 'session', 'status')), 'Invalid Rex block survey.')
                observed = dict(_socket=pane['endpoint'], workspace_id=pane['space'], pane_id=pane['block'],
                                agent=pane.get('agent'), agent_session={'value': pane['session']}
                                if pane.get('session') else None, agent_status=pane.get('status'))
                if observed['agent'] or observed['agent_session']:
                    observations[key(observed)] = observed
        return list(observations.values()), stopped, unchecked

    def session_panes(self):
        """The sessions of the one-time runtime migration. Only Namedrop's
        SessionStart hook binds a Rex agent's session, so a surveyed agent with
        none never loaded a Namedrop hook and has nothing to migrate. A later
        live update still waits for it, because nothing shows when it started."""
        panes, stopped, unchecked = self.survey()
        self.notices(stopped, unchecked)
        require(not self.unknown_servers,
                'Could not check the Rex server at ' + ', '.join(map(safe, self.unknown_servers))
                + ' for sessions to record in the one-time runtime migration. Install again when it answers.')
        return [pane for pane in panes if pane.get('agent_session')], []

    @staticmethod
    def notices(stopped, unchecked):
        from update import rex_notices
        for notice in rex_notices(dict(stopped_rex_servers=stopped, unchecked_rex_servers=unchecked)):
            print(notice, file=sys.stderr)

    def preflight(self, live=False):
        panes, stopped, unchecked = self.survey()
        return preflight_panes(panes, self.unknown_servers, stopped, unchecked, live)

    @staticmethod
    def refusal(state, agents):
        """Why a reinstall waits, and each session and server it waits for."""
        if state['live_update']:
            lines = ['Some Rex sessions still use pre-launcher tools or incomplete setup. Finish their work and '
                     'restart the agents before installing again; nothing was stopped.']
        else:
            lines = ['This update needs a session refresh. Finish the work in each Rex session below and exit its '
                     'agent before installing again; nothing was stopped.']
        for pane in agents:
            name = '@' + pane['label'] if pane.get('label') else 'An agent'
            lines.append(f"- {name} ({pane.get('agent') or 'unknown kind'}, {pane.get('agent_status') or 'unknown'})"
                         f" in block {pane['pane_id']} on {pane['_socket']}")
        lines += [f'- The Rex server at {server}, which could not be checked' for server in state['other_servers']]
        if not state['live_update'] and (state['unfinished'] or state['joins']):
            lines.append(f"- {state['unfinished']} unfinished handoffs and {state['joins']} combined results pending")
        return '\n  '.join(safe(line) for line in lines)

    def verify(self, payload):
        data = payload.get('data', {})
        packages = data.get('integration_packages', {})
        require(payload.get('status') == 'ok' and payload.get('operation') == 'install'
                and data.get('state_directory') == str(self.state)
                and isinstance(packages, dict) and packages
                and all(package.get('installed') is True for package in packages.values()),
                'Installation did not verify this state and integration packages.')
        record = json.loads((Path(os.environ['HOME']) / '.config/namedrop/rex.json').read_text())
        require(record.get('state') == str(self.state)
                and isinstance(record.get('launcher'), str) and Path(record['launcher']).is_absolute()
                and Path(record['launcher']).resolve() == (self.state / 'runtime/namedrop').resolve()
                and record.get('module') == data.get('module')
                and record.get('config') == data.get('config')
                and record.get('line') == data.get('line')
                and isinstance(record.get('server'), str) and record['server'].startswith('rex:/')
                and isinstance(record.get('module'), str) and Path(record['module']).is_absolute()
                and Path(record['module']).is_file()
                and (data.get('confirmed') is True or data.get('manual_config') is True),
                'Installation did not verify the Rex registration and module.')

    def source(self):
        manifest = (self.root / 'herdr-plugin.toml').read_text()
        version = re.search(r'^version\s*=\s*"([^"]+)"', manifest, re.M)
        require(version is not None, 'Install source has no release version.')
        kind, origin = 'archive', str(self.root)
        if (self.root / '.git').exists():
            kind = 'checkout'
            result = subprocess.run(['git', '-C', str(self.root), 'remote', 'get-url', 'origin'],
                                    capture_output=True, text=True, timeout=10)
            if result.returncode == 0:
                origin = public(result.stdout.strip())
        return dict(version=version[1], kind=kind, origin=origin)


def public(origin):
    """`origin` without credentials: no password, and no user name over HTTP,
    where a token can stand in for one."""
    from urllib.parse import urlsplit, urlunsplit
    parts = urlsplit(origin)
    if '@' not in parts.netloc:
        return origin
    user, _, host = parts.netloc.rpartition('@')
    user = '' if parts.scheme in ('http', 'https') else user.partition(':')[0]
    return urlunsplit(parts._replace(netloc=user + '@' + host if user else host))


class HcInstall(Install):
    """App files use their own policy; publication and agent packages stay shared."""

    def check_owner(self):
        runtime = self.state / 'runtime'
        path = runtime / 'owner'
        require(not path.is_symlink(), f'Runtime file has an unexpected type: {path}')
        owner = path.read_text().strip() if path.exists() else 'herdr' if (runtime / 'current').exists() else None
        require(owner in (None, 'standalone'), 'Herdr owns this runtime. Use a standalone state directory for Herdr app.')

    def survey(self):
        # Only socket probes: this includes hc bindings without invoking its CLI.
        panes, stopped, unchecked = rex_session_panes(all_endpoints=True, check_endpoint=self.socket_check)
        self.unknown_servers = [endpoint for endpoint, _ in unchecked]
        return panes, stopped, unchecked

    @staticmethod
    def socket_check(endpoint):
        if not endpoint.startswith('hc:'):
            return update.rex_server_check(endpoint)
        import socket
        import time
        try:
            path = endpoint[3:] if endpoint.startswith('hc:/') else hc_socket()
            if not os.path.isabs(path):
                return 'not a Unix socket path'
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as probe:
                probe.settimeout(2)
                probe.connect(path)
                probe.sendall(b'{"jsonrpc":"2.0","id":1,"method":"server.status","params":{}}\n')
                response = b''
                deadline = time.monotonic() + 2
                while b'\n' not in response:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        return 'Herdr app status timed out'
                    probe.settimeout(remaining)
                    chunk = probe.recv(4096)
                    if not chunk:
                        return 'Herdr app closed its status connection'
                    response += chunk
                    if len(response) > 65536:
                        return 'Herdr app status exceeds size limit'
                status = json.loads(response.split(b'\n', 1)[0])
                core = status['result']['core']['id']
                if status.get('jsonrpc') != '2.0' or status.get('id') != 1 or not isinstance(core, str) or not core:
                    return 'Invalid Herdr app status'
                if not endpoint.startswith('hc:/') and endpoint != 'hc:' + core:
                    return 'Herdr app core identity changed'
                return None
        except (ConnectionRefusedError, FileNotFoundError):
            return 'stopped'
        except (OSError, ValueError, KeyError, TypeError, RuntimeError) as error:
            return str(error) or type(error).__name__

    def session_panes(self):
        panes, stopped, unchecked = self.survey()
        require(not unchecked, 'Could not check all bound sessions before Herdr app installation. Finish those agents and retry.')
        return panes, []

    @staticmethod
    def refusal(state, agents):
        return 'Finish the bound agent sessions and pending Namedrop work before installing Herdr app support again; nothing was stopped.'

    def prepare_mod(self):
        import shutil
        source = self.root / 'integrations/herdr-app/launcher'
        target = self.state / 'runtime/herdr-app/namedrop'
        require(source.is_dir() and all((source / name).is_file() for name in ('main.js', 'mod.json')),
                'The release is missing the Namedrop mod.')
        for path in (target.parent, target):
            require(not path.is_symlink(), f'Unexpected mod directory: {path}')
        target.mkdir(parents=True, exist_ok=True)
        for entry in source.iterdir():
            require(entry.is_file() and not entry.is_symlink(), f'Unexpected mod asset: {entry}')
            destination = target / entry.name
            require(not destination.is_symlink(), f'Unexpected mod asset: {destination}')
            if not destination.exists() or destination.read_bytes() != entry.read_bytes():
                shutil.copyfile(entry, destination)

    def verify(self, payload):
        data = payload.get('data', {})
        packages = data.get('integration_packages', {})
        require(payload.get('status') == 'ok' and payload.get('operation') == 'hc.install'
                and data.get('host') == 'hc' and data.get('state_directory') == str(self.state)
                and packages and all(p.get('installed') is True for p in packages.values()),
                'Herdr app installation did not verify its agent packages.')
        record = json.loads((Path(os.environ['HOME']) / '.config/namedrop/hc.json').read_text())
        popup = Path(record['module']).parent / 'namedrop-popup'
        config = (json.dumps({'request': str(self.state / 'hc/popup-request.json')},
                             ensure_ascii=False, separators=(',', ':')) + '\n').encode()
        require(record.get('state') == str(self.state)
                and self.state.is_absolute()
                and Path(record['launcher']).resolve() == (self.state / 'runtime/namedrop').resolve()
                and record.get('module') == data.get('module')
                and str(popup) in record.get('modules', [])
                and not popup.is_symlink() and popup.is_dir()
                and all(not (popup / name).is_symlink() and (popup / name).is_file()
                        for name in ('main.js', 'mod.json', 'config.json'))
                and (popup / 'config.json').read_bytes() == config
                and all(json.loads((Path(module) / 'config.json').read_text()).get('namedrop') == record['launcher']
                        for module in record['modules'] if Path(module) != popup),
                'Herdr app installation did not verify its mod and launcher.')
