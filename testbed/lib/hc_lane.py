"""Owned scratch core/app lifecycle. No call can select a person's host."""
import sys
sys.dont_write_bytecode = True

import hashlib
import contextlib
import fcntl
import importlib.util
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import time

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
REAL_HOME = Path.home().resolve()
VERSIONS = {'core': '0.1.23', 'app': '0.1.20'}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def wait(fetch, accepts=bool, timeout=30):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        last = fetch()
        if accepts(last):
            return last
        time.sleep(.25)
    raise TimeoutError(f'condition not met in {timeout}s; last={str(last)[-1500:]}')


def protected_paths():
    paths = [REAL_HOME / name for name in ('.config/herdr', '.config/herdr-app',
             '.local/state/herdr-core', '.local/state/herdr', '.config/rex', '.local/state/rex',
             '.local/state/namedrop', '.local/bin', '.config/herdr-core', '.claude.json',
             '.claude/settings.json', '.claude/plugins',
             '.config/agent-accounts/claude-personal/.claude.json',
             '.config/agent-accounts/claude-personal/settings.json',
             '.config/agent-accounts/claude-personal/plugins',
             '.codex/config.toml', '.codex/plugins',
             '.config/agent-accounts/codex-personal/config.toml',
             '.config/agent-accounts/codex-personal/plugins', 'Library/Application Support/rex')]
    runtime = Path(os.environ.get('XDG_RUNTIME_DIR', f'/run/user/{os.getuid()}')) / 'herdr-core'
    paths += [runtime / 'default.sock', *runtime.glob('default.holder.*.sock')]
    if os.environ.get('HC_SESSION', 'default') == 'default':
        paths += [Path(os.environ[key]) for key in ('HC_SOCKET', 'HC_TERMINAL_SOCKET')
                  if os.environ.get(key, '').startswith('/')]
    for key in ('HERDR_APP_HOME', 'HERDR_SOCKET_PATH', 'REX_SERVER', 'REX_HOME'):
        if os.environ.get(key):
            value = os.environ[key].removeprefix('unix://')
            if value.startswith('/'):
                paths.append(Path(value))
    return paths


def snapshot():
    result = {}
    for base in protected_paths():
        paths = [base]
        if base.is_dir() and not base.is_symlink():
            paths += sorted(base.rglob('*'))
        for path in paths:
            key = str(path)
            if not path.exists() and not path.is_symlink():
                result[key] = None
                continue
            try:
                stat = path.lstat()
            except FileNotFoundError:
                continue
            entry = {'mtime_ns': stat.st_mtime_ns, 'mode': stat.st_mode, 'size': stat.st_size}
            if path.is_symlink():
                entry['link'] = os.readlink(path)
            if path.is_file() and (not path.is_symlink() or path.name == '.claude.json'):
                try:
                    content = path.read_bytes()
                except FileNotFoundError:
                    continue  # Concurrent personal sessions can retire their own files.
                entry['sha256'] = hashlib.sha256(content).hexdigest()
                if path.name == '.claude.json':
                    try:
                        entry['projects'] = sorted(json.loads(content).get('projects', {}))
                    except (ValueError, AttributeError):
                        entry['projects'] = []
            result[key] = entry
    return result


def claude_link():
    path = REAL_HOME / '.local/bin/claude'
    target = os.readlink(path)
    require((path.parent / target).resolve().is_relative_to(REAL_HOME / '.local/share/claude'),
            f'real Claude launcher points outside ~/.local/share/claude/: {target}; do not repair automatically')
    return target


class Lane:
    def __init__(self, profile, link=None):
        self.profile = profile
        self.state = profile.state
        require(profile.name.startswith('hc-'), 'Herdr app lanes require an hc- profile')
        digest = hashlib.sha256(str(profile.dir).encode()).hexdigest()[:10]
        self.root = Path(f'/tmp/nh-{os.getuid()}-{digest}').resolve()
        self.session = 'hc-' + digest
        self.socket = self.root / 'run/herdr-core' / (self.session + '.sock')
        self.link = Path(link or self.state.get('hc_link', REPO)).expanduser().resolve()
        self.hcx_path = REPO / 'experimental/hc/spike/hcx'
        self.binary = self.root / 'state/namedrop/runtime/namedrop'
        self.endpoint = self.state.get('hc_endpoint', '')
        self.rpc = self.events = None
        self.recorder = None
        self.validate()

    @contextlib.contextmanager
    def locked(self):
        # Keep the lock outside directories replaced by --fresh.
        lock = self.root.with_suffix('.lock')
        descriptor = os.open(lock, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        with os.fdopen(descriptor, 'a') as handle:
            fcntl.flock(handle, fcntl.LOCK_EX)
            yield

    def validate(self):
        require(self.root.parent == Path('/tmp').resolve(), 'scratch root must be directly under /tmp')
        require(self.session.startswith('hc-') and self.session != 'default', 'refusing default hc session')
        require(len(os.fsencode(str(self.socket))) < 90, 'scratch socket path too long')
        for item in (self.root, self.socket, self.root / 'app-home',
                     self.root / 'app-home/layouts', self.root / 'app-home/layouts/hc-testbed.json',
                     self.root / 'config',
                     self.root / 'state', self.root / 'run', self.root / 'home', self.root / 'bin',
                     self.root / 'work', self.root / 'Herdr.app',
                     self.root / 'state/namedrop', self.root / 'home/.config',
                     self.root / 'home/.codex',
                     self.root / 'home/.codex/hooks', self.root / 'codex/plugins',
                     self.root / 'codex/sessions', self.root / 'codex/hooks',
                     self.root / 'codex/config.toml', self.root / 'claude/settings.json',
                     self.root / 'claude/.claude.json', self.root / 'claude/skills',
                     self.root / 'claude/hook-recorder.py', self.root / 'claude/plugins',
                     self.root / 'claude/plugins/installed_plugins.json',
                     self.root / 'claude/plugins/known_marketplaces.json',
                     self.root / 'claude/plugins/marketplaces/namedrop',
                     self.root / 'claude/plugins/marketplaces/namedrop/.claude-plugin/marketplace.json',
                     self.root / 'home/.config/agent-accounts/codex-personal',
                     self.root / 'claude', self.root / 'codex',
                     self.root / 'bin/herdr-core', self.root / 'app-home/herdr-app.sock'):
            actual = item.resolve()
            require(actual.is_relative_to(self.root), f'scratch path escapes root: {item} -> {actual}')
            for real in protected_paths():
                real = real.resolve()
                require(actual != real and not actual.is_relative_to(real) and not real.is_relative_to(actual),
                        f'scratch path overlaps personal host: {item} -> {real}')
        if self.root.exists():
            marker = self.root / '.namedrop-hc'
            require(marker.is_file() and not marker.is_symlink(), 'refusing unmarked scratch root ' + str(self.root))
            require(json.loads(marker.read_text()) == {'profile': str(self.profile.dir), 'session': self.session},
                    'scratch root belongs to another profile')

    def create(self):
        self.validate()
        self.root.mkdir(mode=0o700, exist_ok=True)
        (self.root / '.namedrop-hc').write_text(json.dumps({'profile': str(self.profile.dir), 'session': self.session}))
        for name in ('logs', 'bin', 'work', 'home', 'codex', 'claude'):
            (self.root / name).mkdir(exist_ok=True)
        self.state.update(purpose='hc', hc_root=str(self.root), hc_link=str(self.link), hc_session=self.session)
        self.profile.save()

    def hcx(self, *args, check=True, timeout=60):
        self.validate()
        result = subprocess.run([str(self.hcx_path), *map(str, args)], env={
            'ND_HC_ROOT': str(self.root), 'ND_HC_SESSION': self.session, 'PATH': '/usr/bin:/bin'},
            capture_output=True, text=True, timeout=timeout)
        if check:
            require(result.returncode == 0, f'hcx {args} exited {result.returncode}: {result.stdout}{result.stderr}')
        return result

    def environment(self):
        result = self.hcx('--env')
        environment = dict(line.split('=', 1) for line in result.stdout.splitlines() if '=' in line)
        environment.update(HERDR_APP_BIN_PATH=str(self.root / 'Herdr.app/Contents/MacOS/Herdr'),
                           NAMEDROP_STATE_DIR=str(self.root / 'state/namedrop'),
                           CLAUDE_CONFIG_DIR=str(self.root / 'claude'), CODEX_HOME=str(self.root / 'codex'),
                           DISABLE_AUTOUPDATER='1', XDG_CACHE_HOME=str(self.root / 'cache'),
                           XDG_CONFIG_DIRS=str(self.root / 'config-dirs'),
                           XDG_DATA_DIRS=str(self.root / 'data-dirs'))
        return environment

    def setup(self):
        require(sys.platform == 'darwin', 'hc live lane requires macOS Apple silicon and a GUI login session')
        if not (self.root / 'bin/herdr-core').exists():
            env = dict(os.environ, ND_HC_ROOT=str(self.root), ND_HC_SESSION=self.session,
                       ND_HC_CORE_VERSION=VERSIONS['core'], ND_HC_APP_VERSION=VERSIONS['app'])
            self.run([sys.executable, '-B', str(REPO / 'experimental/hc/spike/probe.py'), 'setup'],
                     env=env, log='setup', timeout=300)
        for kind, version in VERSIONS.items():
            manifest = json.loads((self.root / 'dl' / (kind + '.json')).read_text())
            require(manifest['version'] == version, f'{kind} version must be {version}, got {manifest["version"]}')
        for name in ('python3', 'git', 'codex'):
            target = str(REAL_HOME / '.local/bin/codex') if name == 'codex' else shutil.which(name)
            require(target is not None, 'missing tool ' + name)
            path = self.root / 'bin' / name
            if not path.exists():
                path.symlink_to(target)
        app = self.root / 'bin/herdr-app'
        if not app.exists():
            app.symlink_to(self.root / 'Herdr.app/Contents/MacOS/Herdr')
        self.hcx('server', 'start')
        self.connect()
        status = self.rpc.ok('server.status')
        require(status['version'] == VERSIONS['core'], 'unexpected core version')
        self.endpoint = 'hc:' + status['core']['id']
        self.state['hc_endpoint'] = self.endpoint
        self.profile.save()

    def connect(self):
        self.validate()
        os.environ.update(ND_HC_ROOT=str(self.root), ND_HC_SESSION=self.session)
        spec = importlib.util.spec_from_file_location('hc_probe', REPO / 'experimental/hc/spike/probe.py')
        self.probe = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.probe)
        self.recorder = self.probe.Recorder(self.root / 'rpc.jsonl')
        self.rpc = self.probe.Rpc(self.recorder)
        self.events = self.probe.Events(self.recorder)

    def run(self, command, *, env=None, log='command', timeout=300):
        result = subprocess.run(list(map(str, command)), env=env or self.environment(), cwd=self.link,
                                stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=timeout)
        (self.root / 'logs' / (log + '.log')).write_text(result.stdout + result.stderr)
        require(result.returncode == 0, f'{log} exited {result.returncode}; {self.root}/logs/{log}.log\n{result.stdout[-1500:]}{result.stderr[-2000:]}')
        return result

    def build_install(self):
        if self.state.get('hc_installed'):
            return
        env = dict(os.environ)
        env.pop('CODEX_HOME', None)
        env.pop('CLAUDE_CONFIG_DIR', None)
        diff = subprocess.check_output(['git', '-C', str(self.link), 'diff', 'HEAD'])
        (self.root / 'source.json').write_text(json.dumps({
            'checkout': str(self.link), 'head': subprocess.check_output(['git', '-C', str(self.link), 'rev-parse', 'HEAD'], text=True).strip(),
            'diff_sha256': hashlib.sha256(diff).hexdigest(), 'dirty': bool(diff)}, indent=2))
        result = self.run(['sh', 'scripts/package-release.sh', '--output', self.root / 'dist'],
                          env=env, log='package-release', timeout=1200)
        archive, checksum = map(Path, result.stdout.strip().splitlines()[-2:])
        expected = checksum.read_text().split()[0]
        require(hashlib.sha256(archive.read_bytes()).hexdigest() == expected, 'release archive checksum mismatch')
        unpack = self.root / 'archive'
        unpack.mkdir()
        self.run(['tar', '-xzf', archive, '-C', unpack], log='unpack')
        package = unpack / archive.name.removesuffix('.tar.gz')
        result = self.run(['sh', package / 'scripts/install.sh', '--host', 'hc', '--yes'], log='install')
        require(f'State directory: {self.root}/state/namedrop' in result.stdout, 'installer selected another state directory')
        require(not shutil.which('herdr', path=self.environment()['PATH']), 'Herdr found on install PATH')
        require(not shutil.which('rex', path=self.environment()['PATH']), 'Rex found on install PATH')
        self.state.update(hc_installed=True, archive_root=str(package))
        self.profile.save()

    def start_app(self):
        running = False
        if self.state.get('hc_app_started'):
            status = self.hcx('--app', 'status', check=False)
            running = status.returncode == 0
        # LaunchServices' -g and -j keep the scratch window hidden and unfocused.
        env = self.environment()
        command = ['/usr/bin/open', '-g', '-j', '-n', '-a', str(self.root / 'Herdr.app')]
        for key, value in env.items():
            command += ['--env', key + '=' + value]
        if not running:
            self.state['hc_app_started'] = True
            self.profile.save()
            self.hcx('--exec', *command)
        wait(lambda: self.hcx('--app', 'status', check=False), lambda r: r.returncode == 0, 60)
        self.app('overlay.close')
        # A personal layout keeps the dock but removes the default sidebars.
        layout = self.root / 'app-home/layouts/hc-testbed.json'
        if not layout.exists():
            layout.write_text(json.dumps({'id': 'root', 'type': 'row', 'font_size': 12,
                'children': [{'id': 'workspace', 'type': 'column', 'children': [
                    {'id': 'tabs', 'type': 'block', 'size': {'px': 36}, 'content': {'mod': 'tabs'}},
                    {'id': 'main', 'type': 'block', 'content': {'tab': 'active'}}]}]}, indent=2))
        self.app('layout.switch', name='hc-testbed')
        self.app('app.zoom_reset')
        self.app('mod.open', name='namedrop')
        wait(lambda: self.app('namedrop.ping'), lambda r: r.get('ok'), 30)
        dock = self.namedrop('hc', 'dock')
        (self.root / 'dock.json').write_text(dock.stdout + dock.stderr)
        require(dock.returncode == 0, 'scratch panel docking failed: ' + dock.stdout + dock.stderr)
        wait(lambda: self.app('namedrop.ping'), lambda r: r.get('ok'), 30)
        (self.root / 'app-mode.txt').write_text('GUI app launched hidden with open -g -j -n; driven through scratch herdr-app do, never focused.\n')

    def app(self, command, **params):
        return json.loads(self.hcx('--app', 'do', command, json.dumps(params)).stdout)

    def app_status(self):
        return json.loads(self.hcx('--app', 'status').stdout)

    def namedrop(self, *args, terminal=None):
        argv = [str(self.binary), '--json', '--plugin-state', str(self.root / 'state/namedrop'),
                '--endpoint', self.endpoint]
        if self.state.get('space'):
            argv += ['--space', self.state['space']]
        if terminal:
            argv += ['--pane', terminal]
        return subprocess.run(argv + list(args), env=self.environment(), cwd=self.root / 'work',
                              capture_output=True, text=True, timeout=60)

    def pane_command(self, args, name):
        target = self.root / (name + '.json')
        shell = self.state['terminals']['shell']
        command = self.environment()
        # terminal.run supplies identity; a short-lived child in the same space is
        # a real pane invocation, without typing shell commands into an agent.
        result = self.rpc.ok('terminal.run', {'argv': ['/bin/sh', '-c',
            '"$@" > "$0"', str(target), str(self.binary), '--json', '--plugin-state',
            str(self.root / 'state/namedrop'), '--endpoint', self.endpoint, '--space', self.state['space'],
            '--pane', shell, *args], 'env': command, 'cwd': str(self.root / 'work'),
            'no_parent': True, 'rm': True})
        wait(lambda: target.exists() and target.stat().st_size > 0, timeout=60)
        # Wait for completion so a partially written JSON is never interpreted.
        wait(lambda: self.rpc.ok('terminal.list', {'all': True})['terminals'],
             lambda rows: all(t['address'] != result['address'] for t in rows), 60)
        return json.loads(target.read_text())

    def stop(self):
        self.validate()
        if not self.root.exists():
            return
        if self.state.get('hc_app_started'):
            if (self.root / 'app-home/herdr-app.sock').is_socket():
                result = self.hcx('--app', 'do', 'app.quit', '{}', check=False, timeout=15)
                require(result.returncode == 0, 'scratch app quit failed: ' + result.stdout + result.stderr)
            # A launched GUI may have failed before creating its control socket.
            # Match the exclusive scratch executable, never a bare process name.
            executable = str(self.root / 'Herdr.app/Contents/MacOS/Herdr')
            def owned_app_pids():
                result = subprocess.run(['/bin/ps', '-axo', 'pid=,comm='],
                                        capture_output=True, text=True, check=True)
                return [int(parts[0]) for line in result.stdout.splitlines()
                        if len(parts := line.strip().split(None, 1)) == 2 and parts[1] == executable]
            for pid in owned_app_pids():
                try:
                    os.kill(pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
            wait(owned_app_pids, lambda pids: not pids, 15)
            self.state.pop('hc_app_started', None)
            self.profile.save()
        heartbeat = self.root / 'state/namedrop/hc-bridge' / (hashlib.sha256(self.endpoint.encode()).hexdigest() + '.json')
        if heartbeat.exists():
            pid = json.loads(heartbeat.read_text())['pid']
            command = subprocess.run(['/bin/ps', '-p', str(pid), '-o', 'command='],
                                     capture_output=True, text=True, check=False).stdout.strip()
            if command:
                require(str(self.root / 'state/namedrop') in command and ' hc bridge' in command,
                        f'bridge PID {pid} belongs to another process; refusing to signal it')
                os.kill(pid, signal.SIGTERM)
        if self.socket.exists():
            if self.rpc is None:
                self.connect()
            for terminal in self.rpc.ok('terminal.list', {'all': True})['terminals']:
                if terminal['state'] == 'live':
                    self.rpc.ok('terminal.kill', {'terminal': terminal['address']})
            self.hcx('server', 'stop')
            wait(lambda: self.socket.exists(), lambda exists: not exists, 15)
        if self.recorder:
            self.recorder.save()
        if self.events:
            self.events.close()
        if self.rpc:
            self.rpc.close()
        self.state.pop('terminals', None)
        self.state.pop('space', None)
        self.state.pop('hc_app_started', None)
        self.profile.save()
        claude_link()
