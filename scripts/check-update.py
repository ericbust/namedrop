"""Detached, read-only GitHub version probe. Its only output is the local cache."""

import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request

if os.name == 'nt':
    import msvcrt
else:
    import fcntl

DAY_MS = 86_400_000
LIMIT = 65_536
# The first release that ships scripts/install.sh. Leave it at this value in
# every later release (docs/releasing.md). A standalone install is offered no
# older tag, because an older tag has no installer.
INSTALLER_FLOOR = '1.12.0'


def version(value):
    if not isinstance(value, str) or len(value) > 32:
        return False
    match = re.fullmatch(
        r'(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-exp\.(0|[1-9][0-9]*))?', value)
    return bool(match and all(int(part) <= 2**64 - 1
                              for part in match.groups() if part is not None))


def read_json(path):
    with path.open('rb') as stream:
        data = stream.read(LIMIT + 1)
    if len(data) > LIMIT:
        raise ValueError('JSON exceeds size limit')
    return json.loads(data)


def enabled(settings):
    try:
        value = read_json(settings)
        # Namedrop reads `claude_command` itself; here it only has to be a string.
        return (isinstance(value, dict) and set(value) <= {'check_for_updates', 'claude_command'}
                and isinstance(value.get('check_for_updates', True), bool)
                and isinstance(value.get('claude_command', ''), str)
                and value.get('check_for_updates', True))
    except FileNotFoundError:
        return True
    except (OSError, ValueError):
        return False


def source_from_registration(value):
    plugins = value['result']['plugins']
    if value['result']['type'] != 'plugin_list' or len(plugins) != 1:
        raise ValueError('Invalid Namedrop registration')
    plugin = plugins[0]
    source = plugin['source']
    if plugin['plugin_id'] != 'namedrop' or source['kind'] != 'github':
        return None
    for key in ('owner', 'repo'):
        item = source[key]
        if (not isinstance(item, str) or len(item) > 100
                or not re.fullmatch(r'[A-Za-z0-9_][A-Za-z0-9_.-]*', item)
                or item in ('.', '..')):
            raise ValueError('Invalid GitHub source')
    ref = source['requested_ref']
    if (not isinstance(ref, str) or len(ref) > 255
            or not re.fullmatch(r'[A-Za-z0-9_][A-Za-z0-9_./-]*', ref)
            or '..' in ref or '//' in ref or ref.endswith(('/', '.', '.lock'))):
        raise ValueError('Invalid installed ref')
    if re.fullmatch(r'[0-9a-fA-F]{40}|[0-9a-fA-F]{64}', ref):
        return None
    revision = source['resolved_commit']
    if not isinstance(revision, str) or not re.fullmatch(r'[0-9a-fA-F]{40}|[0-9a-fA-F]{64}', revision):
        raise ValueError('Invalid installed revision')
    root = Path(plugin['plugin_root'])
    managed = Path(source['managed_path'])
    if not root.is_absolute() or not managed.is_absolute() or not root.is_dir() or not managed.is_dir():
        raise ValueError('Invalid managed checkout')
    subdir = root.resolve().relative_to(managed.resolve()).as_posix()
    subdir = '' if subdir == '.' else subdir
    if (not re.fullmatch(r'[A-Za-z0-9_./-]*', subdir)
            or source.get('subdir') not in (None, subdir)):
        raise ValueError('Inconsistent installed subdirectory')
    return dict(owner=source['owner'], repo=source['repo'], requested_ref=ref,
                resolved_commit=revision.lower(), subdir=subdir)


def registration():
    output = run(
        [os.environ.get('HERDR_BIN_PATH', 'herdr'), 'plugin', 'list', '--plugin', 'namedrop', '--json'],
        timeout=5)
    return json.loads(output.stdout)


def standalone(state):
    """Whether `runtime/owner` names a standalone install, as
    `installed_runtime::packages::owner` reads it. Any other owner, or none,
    is checked as Herdr's, as every state was before owners existed.
    A corrupt host marker cannot change standalone ownership.
    """
    try:
        return (state / 'runtime/owner').read_text().strip() == 'standalone'
    except (OSError, ValueError):
        return False


def standalone_source(state):
    source = read_json(state / 'runtime/source.json')
    if not version(source['version']):
        raise ValueError('Invalid installed version')
    if source['kind'] == 'archive':
        owner, repo = 'ericbust', 'namedrop'
    elif source['kind'] == 'checkout':
        origin = source['origin']
        if not isinstance(origin, str):
            raise ValueError('Invalid checkout origin')
        match = re.fullmatch(
            r'(?:https://github\.com/|git@github\.com:|ssh://git@github\.com/)'
            r'([A-Za-z0-9_][A-Za-z0-9_.-]{0,99})/([A-Za-z0-9_][A-Za-z0-9_.-]{0,99}?)(?:\.git)?/?', origin)
        if not match:
            return None
        owner, repo = match.groups()
    else:
        raise ValueError('Invalid standalone source kind')
    return dict(owner=owner, repo=repo, kind=source['kind'],
                installed_version=source['version'], subdir='')


def version_key(value):
    core, separator, serial = value.partition('-exp.')
    return (*map(int, core.split('.')), not separator, int(serial) if separator else 0)


def offered(release, installed):
    """Whether a standalone install of `installed` may be offered `release`:
    one at or above the installer floor, newer than it, and on its channel.
    A stable install takes only stable releases. A pre-release takes the
    later pre-releases of its own version and newer stable releases."""
    if version_key(release) < version_key(INSTALLER_FLOOR) or version_key(release) <= version_key(installed):
        return False
    core, pre_release, _ = release.partition('-exp.')
    return not pre_release or installed.startswith(core + '-exp.')


def latest_tag(source):
    """The commit and version of the newest release `source` is offered, or
    `(None, None)` when the repository has none for it."""
    output = run(
        ['git', '-c', 'credential.helper=', '-c', 'core.hooksPath=/dev/null',
         'ls-remote', '--tags', f'https://github.com/{source["owner"]}/{source["repo"]}.git', 'v*'],
        text=True, timeout=8, env=dict(os.environ, GIT_TERMINAL_PROMPT='0'))
    tags = {}
    for line in output.stdout.splitlines():
        commit, name = line.split('\t')
        if not re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', commit):
            raise ValueError('Invalid remote commit')
        match = re.fullmatch(r'refs/tags/v(.+?)(\^\{\})?', name)
        if match and version(match[1]):
            release = match[1]
            if release not in tags or match[2]:
                tags[release] = commit
    if not tags:
        raise ValueError('No release tags were found')
    candidates = [release for release in tags if offered(release, source['installed_version'])]
    if not candidates:
        return None, None
    newest = max(candidates, key=version_key)
    return tags[newest], newest


def developer_tools_missing():
    if sys.platform != 'darwin' or shutil.which('git') != '/usr/bin/git':
        return False
    try:
        run(['xcode-select', '-p'], timeout=5)
        return False
    except (OSError, subprocess.SubprocessError):
        return True


def remote_commit(source):
    ref = source['requested_ref']
    refs = [ref] if ref.startswith('refs/') else [f'refs/heads/{ref}', f'refs/tags/{ref}']
    if ref == 'HEAD':
        refs.insert(0, 'HEAD')
    patterns = [pattern for ref in refs for pattern in (ref, ref + '^{}')]
    environment = dict(os.environ, GIT_TERMINAL_PROMPT='0')
    output = run(
        ['git', '-c', 'credential.helper=', '-c', 'core.hooksPath=/dev/null', 'ls-remote', '--exit-code',
         f'https://github.com/{source["owner"]}/{source["repo"]}.git', *patterns],
        text=True, timeout=8, env=environment)
    found = dict()
    for line in output.stdout.splitlines():
        commit, name = line.split('\t')
        if not re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', commit):
            raise ValueError('Invalid remote commit')
        found[name] = commit
    for ref in refs:
        if ref in found:
            return found.get(ref + '^{}', found[ref])
    raise ValueError('Installed ref was not found')


def run(command, timeout, **options):
    with subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, start_new_session=True, **options) as process:
        try:
            stdout, stderr = process.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.communicate()
            raise
        if process.returncode:
            raise subprocess.CalledProcessError(process.returncode, command)
        return subprocess.CompletedProcess(command, process.returncode, stdout, stderr)


def remote_version(source, commit):
    prefix = source['subdir'] + '/' if source['subdir'] else ''
    url = f'https://raw.githubusercontent.com/{source["owner"]}/{source["repo"]}/{commit}/{prefix}herdr-plugin.toml'
    def deadline(signum, frame):
        raise TimeoutError('Remote manifest timed out')
    previous_handler = signal.signal(signal.SIGALRM, deadline)
    signal.alarm(10)
    try:
        with urllib.request.urlopen(url, timeout=8) as response:
            data = response.read(LIMIT + 1)
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, previous_handler)
    if len(data) > LIMIT:
        raise ValueError('Remote manifest exceeds size limit')
    # The manifest starts with scalar plugin metadata before its TOML tables.
    # Read only a literal stable or experimental version; never evaluate downloaded content.
    header = re.split(r'(?m)^\s*\[', data.decode('utf-8'), maxsplit=1)[0]
    matches = re.findall(r'(?m)^version\s*=\s*"([^"\r\n]*)"\s*(?:#.*)?$', header)
    if len(matches) != 1 or not version(matches[0]):
        raise ValueError('Remote manifest has no valid stable or experimental version')
    return matches[0]


def atomic_write(path, value):
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(mode='w', dir=path.parent, prefix='.update-check-', delete=False) as stream:
            temporary = Path(stream.name)
            json.dump(value, stream)
            stream.write('\n')
        temporary.replace(path)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def windows_release(root):
    sys.path.insert(0, str(root / 'scripts'))
    import update_windows
    # Only offer a release whose manifest lists both Windows assets.
    result = update_windows.update_windows(dest=root, check_only=True, timeout=8)
    return result['target_version']


def check(state, settings, now=None, lookup_registration=registration,
          lookup_commit=remote_commit, lookup_version=remote_version,
          windows_root=None, lookup_windows=windows_release):
    if not enabled(settings):
        return
    now = int(time.time() * 1000) if now is None else now
    state.mkdir(parents=True, exist_ok=True)
    with (state / 'update-check.lock').open('a') as lock:
        try:
            if os.name == 'nt':
                lock.seek(0)
                msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            return
        path = state / 'update-check.json'
        try:
            previous = read_json(path)
            checked = previous['checked_at']
            if (previous.get('schema_version') == 1 and type(checked) is int
                    and 0 <= checked <= now and now - checked < DAY_MS):
                return
        except (OSError, ValueError, KeyError, TypeError, AttributeError):
            previous = {}
        cache = dict(schema_version=1, checked_at=now, source=None,
                     remote_commit=None, remote_version=None, last_success_at=None, last_error=None)
        try:
            if windows_root is not None:
                cache['source'] = {'kind': 'windows', 'root': str(windows_root)}
                if (previous.get('source') == cache['source']
                        and version(previous.get('remote_version'))
                        and type(previous.get('last_success_at')) is int):
                    for key in ('remote_version', 'last_success_at'):
                        cache[key] = previous[key]
                try:
                    available = lookup_windows(windows_root)
                    if not version(available):
                        raise ValueError('Invalid Windows release version')
                    cache.update(remote_version=available, last_success_at=now)
                except Exception as error:
                    cache['last_error'] = ''.join(c for c in str(error) if c.isprintable())[:512]
                atomic_write(path, cache)
                return
            owned = standalone(state)
            source = standalone_source(state) if owned else source_from_registration(lookup_registration())
            cache['source'] = source
            if source is not None:
                if owned and developer_tools_missing():
                    cache.update(status='skipped', reason='developer_tools_missing')
                    atomic_write(path, cache)
                    return
                if (previous.get('source') == source and version(previous.get('remote_version'))
                        and isinstance(previous.get('remote_commit'), str)
                        and re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', previous['remote_commit'])
                        and type(previous.get('last_success_at')) is int):
                    for key in ('remote_commit', 'remote_version', 'last_success_at'):
                        cache[key] = previous.get(key)
                if owned:
                    commit, available = latest_tag(source)
                else:
                    commit = lookup_commit(source)
                    available = cache['remote_version']
                    if commit != cache['remote_commit'] or not version(available):
                        available = lookup_version(source, commit)
                    if not version(available):
                        raise ValueError('Invalid remote version')
                cache.update(remote_commit=commit, remote_version=available, last_success_at=now)
        except (OSError, ValueError, KeyError, TypeError, AttributeError, subprocess.SubprocessError) as error:
            # Keep diagnostics bounded and printable; failures never reach a hook.
            cache['last_error'] = ''.join(c for c in str(error) if c.isprintable())[:512] or type(error).__name__
        atomic_write(path, cache)


if __name__ == '__main__':
    try:
        check(Path(sys.argv[1]), Path(sys.argv[2]),
              windows_root=Path(sys.argv[3]) if os.name == "nt" else None)
    except (OSError, ValueError):
        pass
