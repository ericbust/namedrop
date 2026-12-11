"""Owned scratch core/app lifecycle. No call can select a person's host."""
import sys
sys.dont_write_bytecode = True

import hashlib
import contextlib
import fcntl
import importlib.util
import json
import os
import re
from pathlib import Path
import shutil
import shlex
import signal
import socket
import subprocess
import time

import agy

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
REAL_HOME = Path.home().resolve()
VERSIONS = {'core': '0.1.23', 'app': '0.1.20'}
LSREGISTER = '/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister'


def darwin_environment(pid):
    import ctypes
    import struct
    libc = ctypes.CDLL(None, use_errno=True)
    mib = (ctypes.c_int * 3)(1, 49, pid)  # CTL_KERN, KERN_PROCARGS2.
    size = ctypes.c_size_t(1024 * 1024)
    buffer = ctypes.create_string_buffer(size.value)
    if libc.sysctl(mib, 3, buffer, ctypes.byref(size), None, 0) != 0:
        raise OSError(ctypes.get_errno(), 'process environment unavailable')
    raw = buffer.raw[:size.value]
    argc = struct.unpack_from('i', raw)[0]
    offset = raw.index(b'\0', 4)
    while offset < len(raw) and raw[offset] == 0:
        offset += 1
    for _ in range(argc):
        offset = raw.index(b'\0', offset) + 1
    return raw[offset:].decode(errors='replace').split('\0')


def remove_stale_socket(path):
    if not path.is_socket():
        return False
    with socket.socket(socket.AF_UNIX) as probe:
        probe.settimeout(1)
        try:
            probe.connect(str(path))
        except (ConnectionRefusedError, FileNotFoundError):
            path.unlink(missing_ok=True)
            return True
    return False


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
             '.local/state/namedrop', '.gemini', '.local/bin', '.config/herdr-core', '.claude.json',
             '.claude/settings.json', '.claude/plugins',
             '.config/agent-accounts/claude-personal/.claude.json',
             '.config/agent-accounts/claude-personal/settings.json',
             '.config/agent-accounts/claude-personal/plugins',
             '.codex/config.toml', '.codex/plugins',
             '.claude/skills', '.agents/skills',
             '.config/agent-accounts/codex-personal/auth.json',
             '.config/agent-accounts/codex-personal/config.toml',
             '.config/agent-accounts/codex-personal/plugins', 'Library/Application Support/rex',
             'Library/Application Support/antigravity/credential-user-scope')]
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


def snapshot(markers=()):
    result = {}
    needles = [value.encode() for value in markers]
    shallow = [REAL_HOME / name for name in ('.claude/projects', '.local/share/claude')]
    for base in protected_paths() + shallow:
        paths = [base]
        target = base.resolve()
        if target != base:
            paths.append(target)
        if target.is_dir():
            paths += sorted(target.iterdir() if base in shallow else target.rglob('*'))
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
            if path.is_file() and (not path.is_symlink() or path.name in ('.claude.json', 'auth.json',
                                                                         'settings.json', 'config.toml', 'plugins.json')):
                try:
                    content = path.read_bytes()
                except FileNotFoundError:
                    continue  # Concurrent personal sessions can retire their own files.
                entry['sha256'] = hashlib.sha256(content).hexdigest()
                if any(marker in content for marker in needles):
                    entry['lane_marker'] = True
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
        self.codex_home = self.root / 'home/.config/agent-accounts/codex-personal'
        self.endpoint = self.state.get('hc_endpoint', '')
        self.rpc = self.events = None
        self.recorder = None
        self.agent_binary_roots = None
        self.codex_executable = None
        self.agy_executable = None
        self.validate_root()

    @contextlib.contextmanager
    def locked(self):
        # Keep the lock outside directories replaced by --fresh.
        lock = self.root.with_suffix('.lock')
        descriptor = os.open(lock, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        with os.fdopen(descriptor, 'a') as handle:
            fcntl.flock(handle, fcntl.LOCK_EX)
            yield

    def validate_root(self):
        require(self.root.parent == Path('/tmp').resolve(), 'scratch root must be directly under /tmp')
        require(self.session.startswith('hc-') and self.session != 'default', 'refusing default hc session')
        require(len(os.fsencode(str(self.socket))) < 90, 'scratch socket path too long')
        require(not self.root.is_symlink(), 'scratch root must not be a symlink')
        if self.root.exists():
            marker = self.root / '.namedrop-hc'
            require(marker.is_file() and not marker.is_symlink(), 'refusing unmarked scratch root ' + str(self.root))
            require(json.loads(marker.read_text()) == {'profile': str(self.profile.dir), 'session': self.session},
                    'scratch root belongs to another profile')

    def validate(self, *, check_home=True):
        self.validate_root()
        for item in (self.root, self.socket, self.root / 'app-home',
                     self.root / 'app-home/layouts', self.root / 'app-home/layouts/hc-testbed.json',
                     self.root / 'config',
                     self.root / 'state', self.root / 'run', self.root / 'home', self.root / 'bin',
                     self.root / 'work', self.root / 'Herdr.app',
                     self.root / 'app-home/mods',
                     self.root / 'Herdr.app/Contents/MacOS/Herdr',
                     self.root / 'cleanup-errors.json', self.root / 'started.json', self.root / 'source.json',
                     self.root / 'codex-isolation.json', self.root / 'agy-isolation.json',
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
        for item in (self.root / 'app-home/mods').rglob('*'):
            actual = item.resolve()
            require(actual.is_relative_to(self.root), f'scratch path escapes root: {item} -> {actual}')
        if check_home:
            self.validate_home()

    def validate_home(self):
        home = self.root / 'home'
        auth = self.codex_home / 'auth.json'
        source = REAL_HOME / '.config/agent-accounts/codex-personal/auth.json'
        isolation = self.root / 'codex-isolation.json'
        require(not isolation.is_symlink(), 'Codex isolation record must not be a symlink')
        pinned = json.loads(isolation.read_text()).get('installed_executable') if isolation.exists() else None
        if self.agent_binary_roots is None:
            self.codex_executable = (Path(pinned) if pinned else REAL_HOME / '.local/bin/codex').resolve()
            self.agent_binary_roots = [(REAL_HOME / '.local/share/claude/versions').resolve()]
            release_bin = self.codex_executable.parent
            if (release_bin.name == 'bin' and release_bin != (REAL_HOME / '.local/bin').resolve()
                    and release_bin.is_relative_to(REAL_HOME)):
                self.agent_binary_roots.append(release_bin)
        if pinned:
            launcher = home / '.local/bin/codex'
            require(not launcher.is_symlink() and launcher.resolve().is_relative_to(self.root),
                    'Codex launcher must be a scratch file')
            require(launcher.read_text() == '#!/bin/sh\nexec ' + shlex.quote(pinned) + ' "$@"\n',
                    'Codex executable pin disagrees with scratch launcher')
            require(Path(pinned) == self.codex_executable, 'Codex executable pin changed after startup')
        isolation = self.root / 'agy-isolation.json'
        require(not isolation.is_symlink(), 'agy isolation record must not be a symlink')
        if isolation.exists():
            pinned_agy = Path(json.loads(isolation.read_text())['installed_executable'])
            require(pinned_agy.is_absolute() and pinned_agy == pinned_agy.resolve()
                    and not pinned_agy.is_relative_to((REAL_HOME / '.gemini').resolve()), 'invalid agy executable pin')
            if self.agy_executable is None:
                self.agy_executable = pinned_agy
            require(self.agy_executable == pinned_agy, 'agy executable pin changed after startup')
            wrapper = home / '.local/bin/agy'
            require(not wrapper.is_symlink() and wrapper.resolve().is_relative_to(self.root),
                    'agy launcher must be a scratch file')
            require(wrapper.read_text() == agy.wrapper(home, str(pinned_agy)),
                    'agy executable pin disagrees with scratch launcher')
        visited = set()
        for directory, directories, files in os.walk(home, followlinks=True):
            resolved = Path(directory).resolve()
            if resolved in visited:
                directories.clear()
                continue
            visited.add(resolved)
            for name in directories + files:
                path = Path(directory) / name
                if not path.is_symlink():
                    continue
                target = path.resolve()
                if path == auth and os.readlink(path) == str(source):
                    require(source.is_file(), 'Codex auth link has no personal login file')
                    continue
                require(not target.is_relative_to((REAL_HOME / '.gemini').resolve()),
                        f'scratch HOME link escapes lane: {path} -> {target}')
                if (target.is_file() and os.access(target, os.X_OK)
                        and (target == self.agy_executable or (target.is_relative_to(REAL_HOME)
                             and any(target.is_relative_to(root) for root in self.agent_binary_roots)))):
                    continue  # Executable inputs only; never copy, chmod or write through these links.
                require(target.is_relative_to(self.root) and not target.is_relative_to(REAL_HOME),
                        f'scratch HOME link escapes lane: {path} -> {target}')
        return 'only lane paths, pinned agent executables and the Codex auth link'

    def record_started(self):
        self.validate_root()
        path = self.root / 'started.json'
        require(not path.is_symlink(), 'started record must not be a symlink')
        previous = json.loads(path.read_text()) if path.exists() else {'processes': {}}
        previous['processes'].update({str(pid): proof for pid, proof in self.owned_processes().items()})
        previous['paths'] = list(map(str, (self.socket, self.root / 'app-home/herdr-app.sock',
                                          self.root / 'bin/herdr-core', self.root / 'Herdr.app',
                                          self.root / 'state/namedrop')))
        path.write_text(json.dumps(previous, indent=2))

    def create(self):
        self.validate()
        self.root.mkdir(mode=0o700, exist_ok=True)
        (self.root / '.namedrop-hc').write_text(json.dumps({'profile': str(self.profile.dir), 'session': self.session}))
        for name in ('logs', 'bin', 'work', 'home', 'claude'):
            (self.root / name).mkdir(exist_ok=True)
        require(not self.codex_home.is_symlink(), 'Codex account home must be a real directory; use --fresh')
        self.codex_home.mkdir(parents=True, exist_ok=True)
        self.state.update(purpose='hc', hc_root=str(self.root), hc_link=str(self.link), hc_session=self.session)
        self.profile.save()

    def hcx(self, *args, check=True, timeout=60, check_home=True):
        self.validate(check_home=check_home)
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
                           CLAUDE_CONFIG_DIR=str(self.root / 'claude'), CODEX_HOME=str(self.codex_home),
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
        try:
            self.hcx('server', 'start')
        finally:
            self.record_started()
        self.connect()
        status = self.rpc.ok('server.status')
        require(status['version'] == VERSIONS['core'], 'unexpected core version')
        self.endpoint = 'hc:' + status['core']['id']
        self.state['hc_endpoint'] = self.endpoint
        self.profile.save()

    def connect(self, *, check_home=True):
        self.validate(check_home=check_home)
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

    def sync_agy_auth(self):
        if self.state.get('agy_auth_dir'):
            agy.copy_back(self.root / 'home', Path(self.state['agy_auth_dir']))

    def build_install(self):
        if self.state.get('hc_installed'):
            self.require_current_build()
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
        try:
            result = self.run(['sh', package / 'scripts/install.sh', '--host', 'hc', '--yes'], log='install')
        finally:
            self.record_started()
        require(f'State directory: {self.root}/state/namedrop' in result.stdout, 'installer selected another state directory')
        record = self.root / 'home/.config/namedrop/state-directory'
        require(record.read_text().strip() == str(self.root / 'state/namedrop'),
                'scratch HOME install record selects another state directory')
        require(not shutil.which('herdr', path=self.environment()['PATH']), 'Herdr found on install PATH')
        require(not shutil.which('rex', path=self.environment()['PATH']), 'Rex found on install PATH')
        self.state.update(hc_installed=True, archive_root=str(package))
        self.profile.save()

    def require_current_build(self):
        source = self.root / 'source.json'
        built = json.loads(source.read_text()).get('head') if source.exists() else 'unknown'
        head = subprocess.check_output(['git', '-C', str(self.link), 'rev-parse', 'HEAD'], text=True).strip()
        require(built == head, f'{self.profile.name} was built from {built}; checkout is {head}; pass --fresh')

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
            try:
                self.hcx('--exec', *command)
            finally:
                self.record_started()
        wait(lambda: self.hcx('--app', 'status', check=False), lambda r: r.returncode == 0, 60)
        self.record_started()
        self.app('overlay.close')
        # The scratch layout keeps terminal tabs and removes the default sidebars.
        layout = self.root / 'app-home/layouts/hc-testbed.json'
        if not layout.exists():
            layout.write_text(json.dumps({'id': 'root', 'type': 'row', 'font_size': 12,
                'children': [{'id': 'workspace', 'type': 'column', 'children': [
                    {'id': 'tabs', 'type': 'block', 'size': {'px': 36}, 'content': {'mod': 'tabs'}},
                    {'id': 'main', 'type': 'block', 'content': {'tab': 'active'}}]}]}, indent=2))
        self.app('layout.switch', name='hc-testbed')
        self.app('app.zoom_reset')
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
        try:
            return subprocess.run(argv + list(args), env=self.environment(), cwd=self.root / 'work',
                                  capture_output=True, text=True, timeout=60)
        finally:
            self.record_started()

    def pane_command(self, args, name):
        target = self.root / (name + '.json')
        shell = self.state['terminals']['shell']
        command = self.environment()
        # terminal.run supplies identity; a short-lived child in the same space is
        # a real pane invocation, without typing shell commands into an agent.
        try:
            result = self.rpc.ok('terminal.run', {'argv': ['/bin/sh', '-c',
                '"$@" > "$0"', str(target), str(self.binary), '--json', '--plugin-state',
                str(self.root / 'state/namedrop'), '--endpoint', self.endpoint, '--space', self.state['space'],
                '--pane', shell, *args], 'env': command, 'cwd': str(self.root / 'work'),
                'no_parent': True, 'rm': True})
        finally:
            self.record_started()
        wait(lambda: target.exists() and target.stat().st_size > 0, timeout=60)
        # Wait for completion so a partially written JSON is never interpreted.
        wait(lambda: self.rpc.ok('terminal.list', {'all': True})['terminals'],
             lambda rows: all(t['address'] != result['address'] for t in rows), 60)
        return json.loads(target.read_text())

    def owned_processes(self):
        """Only kernel executable/cwd or an exact environment session proves ownership."""
        rows = subprocess.run(['/bin/ps', '-axo', 'uid=,pid=,comm='],
                              capture_output=True, text=True, check=True)
        candidates = {}
        for line in rows.stdout.splitlines():
            parts = line.split(None, 2)
            if len(parts) == 3 and int(parts[0]) == os.getuid():
                pid = int(parts[1])
                if pid != os.getpid():
                    candidates[pid] = parts[2]
        cwd = {}
        if sys.platform == 'darwin':
            result = subprocess.run(['/usr/sbin/lsof', '-a', '-u', str(os.getuid()),
                                     '-d', 'cwd', '-Fpn'], capture_output=True, text=True, timeout=15)
            require(result.returncode == 0, 'cannot inspect process working directories')
            pid = None
            for line in result.stdout.splitlines():
                if line.startswith('p'):
                    pid = int(line[1:])
                elif line.startswith('n') and pid in candidates:
                    cwd[pid] = line[1:]
        owned = {}
        for pid, executable in candidates.items():
            variables = []
            try:
                if sys.platform == 'darwin':
                    variables = darwin_environment(pid)
                else:
                    proc = Path('/proc') / str(pid)
                    if proc.stat().st_uid != os.getuid():
                        continue
                    executable = os.readlink(proc / 'exe')
                    cwd[pid] = os.readlink(proc / 'cwd')
                    variables = (proc / 'environ').read_bytes().decode(errors='replace').split('\0')
            except (OSError, ValueError):
                pass  # Executable and cwd evidence can remain readable after env access is denied.
            for label, value in (('executable', executable), ('cwd', cwd.get(pid, ''))):
                if value.startswith('/') and Path(value).resolve().is_relative_to(self.root):
                    owned[pid] = label
                    break
            if f'HC_SESSION={self.session}' in variables:
                owned[pid] = 'HC_SESSION'
        return owned

    def sweep_processes(self, grace=3):
        signalled = {}
        errors = []
        for number in (signal.SIGTERM, signal.SIGKILL):
            deadline = time.monotonic() + grace
            while True:
                owned = self.owned_processes()
                for pid in owned:
                    if signalled.get(pid) == number:
                        continue
                    # Recheck uid and root evidence immediately before signalling a PID.
                    if pid in self.owned_processes():
                        try:
                            os.kill(pid, number)
                        except ProcessLookupError:
                            pass
                        except OSError as error:
                            errors.append(f'pid {pid}, signal {number}: {error}')
                        signalled[pid] = number
                if not owned or time.monotonic() >= deadline:
                    break
                time.sleep(.1)
        remaining = self.owned_processes()
        require(not remaining and not errors, f'lane processes survived cleanup: {remaining}; signal errors: {errors}')

    def stop(self):
        self.validate_root()
        if not self.root.exists():
            return
        bundles = sorted({self.root / 'Herdr.app', *self.root.rglob('*.app')})
        errors = []

        def attempt(name, action):
            try:
                action()
            except (Exception, KeyboardInterrupt, SystemExit) as error:
                errors.append(f'{name}: {type(error).__name__}: {error}')

        def owned_path(path):
            require(path.resolve().is_relative_to(self.root), f'cleanup path escapes root: {path}')
            return path

        def quit_app():
            path = owned_path(self.root / 'app-home/herdr-app.sock')
            if path.is_socket():
                result = self.hcx('--app', 'do', 'app.quit', '{}', check=False, timeout=15, check_home=False)
                if result.returncode:
                    require(not path.exists() or remove_stale_socket(path),
                            'scratch app quit failed: ' + result.stdout + result.stderr)

        def kill_terminals():
            owned_path(self.socket)
            if not self.socket.exists() or remove_stale_socket(self.socket):
                return
            if self.rpc is None:
                self.connect(check_home=False)
            for terminal in self.rpc.ok('terminal.list', {'all': True}, timeout=15)['terminals']:
                if terminal['state'] == 'live':
                    def kill(terminal=terminal):
                        reply = self.rpc.call('terminal.kill', {'terminal': terminal['address']}, timeout=15)
                        error = reply.get('error')
                        require(not error or error.get('data', {}).get('kind') in ('not_found', 'finished'),
                                f'terminal.kill: {error}')
                    attempt('terminal ' + terminal['address'], kill)

        def stop_server():
            owned_path(self.socket)
            # A stale socket must be removed before hcx, whose CLI otherwise autostarts.
            if self.socket.exists() and not remove_stale_socket(self.socket):
                result = self.hcx('server', 'stop', check=False, timeout=15, check_home=False)
                require(result.returncode == 0 or not self.socket.exists() or remove_stale_socket(self.socket),
                        'server stop failed: ' + result.stdout + result.stderr)

        def unregister(bundle):
            owned_path(bundle)
            result = subprocess.run([LSREGISTER, '-u', str(bundle)],
                                    capture_output=True, text=True, timeout=15)
            diagnostic = result.stdout + result.stderr
            require(result.returncode == 0 or
                    re.search(r'(?<![0-9])-10814(?![0-9])', diagnostic),
                    f'lsregister -u {bundle} failed: ' + diagnostic)

        attempt('app quit', quit_app)
        attempt('terminals', kill_terminals)
        attempt('server stop', stop_server)
        attempt('process sweep', self.sweep_processes)
        attempt('agy token copy-back', self.sync_agy_auth)
        def verify_socket():
            owned_path(self.socket)
            remove_stale_socket(self.socket)
            require(not self.socket.exists(), 'scratch core socket survives cleanup')
        attempt('core socket', verify_socket)
        if sys.platform == 'darwin':
            for bundle in bundles:
                attempt('LaunchServices unregister ' + str(bundle), lambda bundle=bundle: unregister(bundle))
        for name, action in (('recorder', self.recorder.save if self.recorder else None),
                             ('events', self.events.close if self.events else None),
                             ('rpc', self.rpc.close if self.rpc else None)):
            if action:
                attempt(name, action)
        for key in ('terminals', 'space', 'hc_app_started'):
            self.state.pop(key, None)
        if self.profile.marker.exists():
            attempt('profile save', self.profile.save)
        attempt('Claude launcher', claude_link)
        path = self.root / 'cleanup-errors.json'
        require(not path.is_symlink(), 'cleanup report must not be a symlink')
        path.write_text(json.dumps(errors, indent=2))
        require(not errors, 'cleanup errors: ' + '; '.join(errors))
