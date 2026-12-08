"""Publish a compatible runtime without removing tools used by existing sessions."""

import contextlib
import ctypes
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import stat
import sqlite3
import subprocess
import sys
import tempfile
import time

from update import require, session_panes, preflight, ready, rex_notices, is_codex, built_executable

LAUNCHER = '''#!/bin/sh
# Managed by Namedrop: runtime launcher v1.
set -eu
namedrop_runtime=$(CDPATH= cd -- "${0%/*}" && pwd -P)
exec "$namedrop_runtime/current/namedrop" "$@"
'''


RELEASE = re.compile(r'[0-9a-f]{64}')


def contract(root):
    value = json.loads((root / 'runtime.json').read_text())
    require(isinstance(value, dict) and type(value.get('runtime_protocol')) is int and value['runtime_protocol'] == 1
            and type(value.get('live_upgrade_epoch')) is int and value['live_upgrade_epoch'] > 0
            and type(value.get('state_schema')) is int and value['state_schema'] > 0
            and isinstance(value.get('collaboration_protocol'), str),
            'This release does not support the installed runtime launcher.')
    require(value.get('command_gate', 0) in (0, 1)
            and type(value.get('command_gate', 0)) is int
            and isinstance(value.get('live_migrate_from', []), list)
            and all(type(schema) is int and 0 < schema < value['state_schema']
                    for schema in value.get('live_migrate_from', [])),
            'Invalid live migration compatibility declaration.')
    return value


def live_compatible(previous, incoming):
    """Only a release's explicitly supported forward migrations can run live."""
    keys = ('runtime_protocol', 'live_upgrade_epoch', 'collaboration_protocol')
    if any(previous[key] != incoming[key] for key in keys):
        return False
    return (previous['state_schema'] == incoming['state_schema']
            or incoming.get('command_gate') == 1
            and previous['state_schema'] in incoming.get('live_migrate_from', []))


def owned_directory(path):
    # The state directory is trusted; everything claimed below it must be local.
    if not path.exists():
        path.mkdir(mode=0o700)
    require(not path.is_symlink() and path.is_dir(), f'Runtime path is not a regular directory: {path}')


def current(runtime):
    link = runtime / 'current'
    if not link.is_symlink():
        require(not link.exists(), 'Runtime current pointer is not a symbolic link.')
        return None
    target = Path(os.readlink(link))
    require(len(target.parts) == 2 and target.parts[0] == 'releases' and RELEASE.fullmatch(target.parts[1]),
            'Runtime current pointer has an invalid target.')
    release = runtime / target
    require(not (runtime/'releases').is_symlink() and not release.is_symlink() and release.is_dir(), 'The active runtime is missing.')
    contract(release)
    return target


def write_owned(path, contents, mode):
    require(not path.is_symlink() and (not path.exists() or path.is_file()),
            f'Runtime file has an unexpected type: {path}')
    descriptor, temporary = tempfile.mkstemp(prefix='.write-', dir=path.parent)
    try:
        with os.fdopen(descriptor, 'w') as output:
            output.write(contents)
            os.fchmod(output.fileno(), mode)
        os.replace(temporary, path)
    finally:
        Path(temporary).unlink(missing_ok=True)


def record_legacy(runtime, *, first=False, codex_ready=False, packages_ready=False, survey=None):
    panes, unverified = (survey or session_panes)()
    sessions = [[p['_socket'], (p.get('agent_session') or {}).get('value')]
                for p in panes if (p.get('agent') or p.get('agent_session')) and (first or is_codex(p))]
    require(not unverified and all(item[1] for item in sessions),
            'Could not identify existing sessions for the one-time runtime migration. Retry activation when Herdr can report their identities.')
    path = runtime/'legacy-sessions.json'
    legacy = json.loads(path.read_text()) if path.exists() else {'sessions': []}
    legacy['sessions'] = sorted({tuple(item) for item in legacy['sessions'] + sessions})
    legacy['codex_ready'] = codex_ready
    legacy['packages_ready'] = packages_ready
    write_owned(path, json.dumps(legacy) + '\n', 0o600)


WORD = re.compile(r'[a-z][a-z0-9.-]{0,40}')


def command_words(argv):
    """What a Namedrop process is doing, from its executable name and leading
    subcommand words. Flag values can hold message text, so they are skipped and
    any word that is not a plain lowercase token ends the description."""
    words = [os.path.basename(argv[0])] if argv else []
    rest = iter(argv[1:])
    for word in rest:
        if word.startswith('--'):
            if '=' not in word:
                next(rest, None)
            continue
        if not WORD.fullmatch(word) or len(words) > 3:
            break
        words.append(word)
    return ' '.join(words) or 'unknown'


def gate_holders(path):
    """PIDs other than this one with the command lock open, and what each is."""
    target, me = os.path.realpath(path), os.getpid()
    if sys.platform == 'darwin':
        # Namedrop's own executables are asked about first, cheaply. Only when
        # none holds the lock does lsof scan every process; this is the error path.
        def listed(arguments):
            try:
                found = subprocess.run(['/usr/sbin/lsof', '-t', *arguments, '--', target],
                                       capture_output=True, text=True, timeout=20)
            except (OSError, subprocess.SubprocessError):
                return set()
            return {int(pid) for pid in found.stdout.split() if pid.isdigit()} - {me}
        try:
            executables = retained_executables(Path(path).parent)
            candidates = [pid for pid in all_pids() if pid != me
                          and process(pid, executables)]
        except (OSError, RuntimeError):
            executables, candidates = {}, []
        holding = listed(['-a', '-p', ','.join(map(str, candidates))]) if candidates else set()
        holding = holding or listed([])
        holders = []
        for pid in sorted(holding):
            found = process(pid)
            holders.append((pid, command_words(found[1]) if found and found[1] else 'unknown',
                            executables.get(os.path.realpath(found[0])) if found else None))
        return holders
    try:
        executables = retained_executables(Path(path).parent)
    except OSError:
        executables = {}
    holders = []
    for entry in os.listdir('/proc'):
        if not entry.isdigit() or int(entry) == me or not opens(int(entry), target):
            continue
        found = process(int(entry))
        if found and found[1]:
            holders.append((int(entry), command_words(found[1]), executables.get(os.path.realpath(found[0]))))
    return sorted(holders)


def standalone_owner(runtime):
    """Whether `runtime` belongs to an install outside the Herdr TUI.

    Host registration does not change runtime ownership.
    """
    try:
        return (runtime / 'owner').read_text().strip() == 'standalone'
    except (OSError, ValueError):
        return False


def busy_gate_message(path):
    """Each holder is (PID, Namedrop subcommand, whether its release holds the
    gate only per job: True, False before 1.7.0, None when not a release)."""
    screen = 'screen' if standalone_owner(path.parent) else 'popup'
    holders = gate_holders(path)
    if not holders:
        return (f'Namedrop commands are still finishing. Close any open Namedrop {screen}, such as the tour, '
                'and retry the update; agent sessions can stay open.')
    named = ' '.join(f'PID {pid} ({what}) holds the command lock.' for pid, what, _ in holders)
    popups = [pid for pid, what, _ in holders if ' ui ' in f' {what} ']
    # A status worker from before 1.7.0 holds the lock between jobs too; any
    # other holder is in the middle of a job, such as a delivery, so it is
    # waited for rather than stopped.
    old_workers = [pid for pid, what, per_job in holders
                   if pid not in popups and 'agent-status-worker' in what and per_job is False]
    # A mailbox wake waits for the status worker it started, which can retry for
    # hours, and before 1.12.0 it kept the lock while it waited. The worker
    # keeps running without it, so stopping the waiting hook loses nothing.
    wakes = [pid for pid, what, _ in holders
             if pid not in popups + old_workers and 'hook mailbox-wake' in what]
    working = [pid for pid, _, _ in holders if pid not in popups + old_workers + wakes]
    steps = []
    if popups:
        steps.append(f'close the open Namedrop {screen}, such as the tour')
    if old_workers:
        steps.append("stop the status worker from the earlier version with `kill "
                     + ' '.join(map(str, old_workers)) + '`, which loses nothing because its events stay queued')
    if wakes:
        steps.append('stop the waiting mailbox wake with `kill ' + ' '.join(map(str, wakes))
                     + '`, which loses nothing because the worker it started keeps running and the mention stays queued')
    if working:
        steps.append('wait a moment for the command that is still working to finish')
    return (f'Namedrop commands are still finishing. {named} To continue, ' + '; '.join(steps)
            + '. Then retry the update; agent sessions can stay open.')


def lock(runtime, name, timeout=None):
    descriptor = os.open(runtime / name, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    stream = os.fdopen(descriptor, 'r+')
    require(stat.S_ISREG(os.fstat(descriptor).st_mode), 'Runtime lock must be a regular file.')
    try:
        if timeout is None:
            fcntl.flock(stream, fcntl.LOCK_EX)
        else:
            deadline = time.monotonic() + timeout
            while True:
                try:
                    fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    if time.monotonic() >= deadline:
                        raise RuntimeError(busy_gate_message(runtime / name)) from None
                    time.sleep(.05)
    except BaseException:
        stream.close()
        raise
    return stream


# macOS process inspection goes through libproc and sysctl, not ps or lsof
# scans of every process, which can take seconds on a busy machine.
CTL_KERN, KERN_ARGMAX, KERN_PROCARGS2 = 1, 8, 49


def darwin_library():
    library = ctypes.CDLL('/usr/lib/libproc.dylib', use_errno=True)
    library.proc_listallpids.argtypes = [ctypes.c_void_p, ctypes.c_int]
    library.proc_listallpids.restype = ctypes.c_int
    library.proc_pidpath.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_uint32]
    library.proc_pidpath.restype = ctypes.c_int
    return library


def darwin_pids(library):
    count = library.proc_listallpids(None, 0)
    if count > 0:
        buffer = (ctypes.c_int * (count + 256))()
        count = library.proc_listallpids(buffer, ctypes.sizeof(buffer))
    if count <= 0:
        raise RuntimeError('Could not list processes to finish the update. Retry it; no agent was stopped.')
    return [pid for pid in buffer[:count] if pid > 0]


def darwin_path(library, pid):
    executable = ctypes.create_string_buffer(4096)  # PROC_PIDPATHINFO_MAXSIZE
    if library.proc_pidpath(pid, executable, len(executable)) <= 0:
        return None
    return os.fsdecode(executable.value)


def parse_procargs2(data):
    """argv and environment from macOS KERN_PROCARGS2: argc, the exec path,
    padding, then argc NUL-ended arguments and NUL-ended environment strings
    up to an empty one."""
    argc = int.from_bytes(data[:4], sys.byteorder)
    rest = data[4:]
    rest = rest[rest.index(b'\0'):].lstrip(b'\0')
    strings = rest.split(b'\0')
    argv = [os.fsdecode(item) for item in strings[:argc]]
    environment = {}
    for item in strings[argc:]:
        if not item:
            break
        name, _, value = os.fsdecode(item).partition('=')
        environment[name] = value
    return argv, environment


def darwin_arguments(pid):
    libc = ctypes.CDLL(None, use_errno=True)
    argmax = ctypes.c_int(0)
    size = ctypes.c_size_t(ctypes.sizeof(argmax))
    if libc.sysctl((ctypes.c_int * 2)(CTL_KERN, KERN_ARGMAX), 2, ctypes.byref(argmax), ctypes.byref(size),
                   None, ctypes.c_size_t(0)) != 0 or argmax.value <= 0:
        return None
    buffer = ctypes.create_string_buffer(argmax.value)
    size = ctypes.c_size_t(argmax.value)
    if libc.sysctl((ctypes.c_int * 3)(CTL_KERN, KERN_PROCARGS2, pid), 3, buffer, ctypes.byref(size),
                   None, ctypes.c_size_t(0)) != 0:
        return None
    return parse_procargs2(buffer.raw[:size.value])


def process(pid, executables=None):
    """(executable, argv, environment) of a process of this user, or None. With
    `executables`, a process running anything else is skipped before its
    arguments are read."""
    try:
        if sys.platform == 'darwin':
            executable = darwin_path(darwin_library(), pid)
            if executable is None or executables is not None and os.path.realpath(executable) not in executables:
                return None
            arguments = darwin_arguments(pid)
            return None if arguments is None else (executable, *arguments)
        executable = os.readlink(f'/proc/{pid}/exe')
        if executables is not None and os.path.realpath(executable) not in executables:
            return None
        argv = [os.fsdecode(a) for a in Path(f'/proc/{pid}/cmdline').read_bytes().split(b'\0') if a]
        environment = {}
        for item in Path(f'/proc/{pid}/environ').read_bytes().split(b'\0'):
            name, _, value = os.fsdecode(item).partition('=')
            if name:
                environment[name] = value
        return executable, argv, environment
    except (OSError, ValueError, RuntimeError, IndexError):
        return None


def all_pids():
    if sys.platform == 'darwin':
        return darwin_pids(darwin_library())
    return [int(entry) for entry in os.listdir('/proc') if entry.isdigit()]


def retained_executables(runtime):
    """Each retained release's executable, mapped to whether its helpers hold
    the command gate only while they work (`helper_gate`, from 1.7.0)."""
    found = {}
    for release in (runtime / 'releases').iterdir():
        if release.is_dir() and not release.is_symlink() and (release / 'namedrop').is_file():
            try:
                per_job = json.loads((release / 'runtime.json').read_text()).get('helper_gate') == 1
            except (OSError, ValueError, AttributeError):
                per_job = False
            found[str((release / 'namedrop').resolve())] = per_job
    return found


def helper_kind(argv, environment, state):
    """Which Namedrop background helper of `state` this is, or None."""
    rest = argv[1:]
    ours = lambda path: path is not None and os.path.realpath(path) == os.path.realpath(state)
    if rest == ['hook', 'agent-status-worker'] and ours(environment.get('HERDR_PLUGIN_STATE_DIR')):
        return 'status worker'
    if len(rest) == 3 and ours(rest[1]) and rest[0] == '--deferred-worker':
        return 'deferred worker'
    if len(rest) == 3 and ours(rest[1]) and rest[0] == 'reminder-clock':
        return 'reminder clock'
    return None


def opens(pid, path):
    try:
        return any(os.readlink(f'/proc/{pid}/fd/{fd}') == path for fd in os.listdir(f'/proc/{pid}/fd'))
    except OSError:
        return False


def gate_helpers(runtime):
    """Helpers activation may stop: status workers of this state, run by a
    retained release from before 1.7.0, that have the command lock open. Those
    hold the gate for their whole life, waiting out retries included. Every
    other helper holds it only while it works, so it is waited for, never
    stopped, and agents and every other process are never included."""
    try:
        stoppable = {path for path, per_job in retained_executables(runtime).items() if not per_job}
        if not stoppable:
            return []
        target = os.path.realpath(runtime / 'commands.lock')
        helpers = []
        for pid in all_pids():
            if pid == os.getpid():
                continue
            found = process(pid, stoppable)
            if found and helper_kind(found[1], found[2], runtime.parent) == 'status worker':
                helpers.append({'pid': pid, 'kind': 'status worker', 'executable': found[0],
                                'argv': found[1], 'environment': found[2]})
    except (OSError, RuntimeError, ValueError):
        return []
    if sys.platform != 'darwin':
        return [helper for helper in helpers if opens(helper['pid'], target)]
    if not helpers:
        return []
    try:
        listed = subprocess.run(['/usr/sbin/lsof', '-a', '-t', '-p', ','.join(str(h['pid']) for h in helpers),
                                 '--', target], capture_output=True, text=True, timeout=5)
    except (OSError, subprocess.SubprocessError):
        # Without proof that it holds the lock, a helper is left alone.
        return []
    holding = {int(pid) for pid in listed.stdout.split() if pid.isdigit()}
    return [helper for helper in helpers if helper['pid'] in holding]


def gone(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    try:
        return Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()[0] == 'Z'
    except (OSError, IndexError):
        return False


def same_helper(helper):
    """Whether the PID still runs this helper, not a process that reused it."""
    found = process(helper['pid'])
    return found is not None and found[0] == helper['executable'] and found[1] == helper['argv']


def signal_helper(helper, number):
    if not same_helper(helper):
        return False
    try:
        os.kill(helper['pid'], number)
    except ProcessLookupError:
        return False
    return True


def stop_helpers(helpers, stopped):
    """Signals each helper, recording it in `stopped` first, so an interrupt
    partway through still restarts every helper already signalled."""
    signalled = []
    for helper in helpers:
        stopped.append(helper)
        if signal_helper(helper, signal.SIGTERM):
            signalled.append(helper)
        else:
            stopped.remove(helper)
    deadline = time.monotonic() + 3
    while not all(gone(helper['pid']) for helper in signalled) and time.monotonic() < deadline:
        time.sleep(.05)
    for helper in signalled:
        if not gone(helper['pid']):
            signal_helper(helper, signal.SIGKILL)
    return signalled


def queue_wake(helper):
    """A status worker keeps its next timed retry only in memory, so its
    replacement is given a wake, which drains and schedules that retry again."""
    environment = helper['environment']
    state, socket, workspace = (environment.get(key) for key in
                                ('HERDR_PLUGIN_STATE_DIR', 'HERDR_SOCKET_PATH', 'HERDR_WORKSPACE_ID'))
    if not (state and socket and workspace):
        return
    queue = (Path(state) / 'agent-status-reconciliation'
             / hashlib.sha256(f'{socket}\0{workspace}'.encode()).hexdigest())
    queue.mkdir(parents=True, exist_ok=True, mode=0o700)
    name = f'activation-{time.time_ns()}'
    queued = queue / f'queued-{name}'
    queued.write_text(json.dumps({'operation': 'mailbox-wake'}))
    queued.chmod(0o600)
    queued.rename(queue / f'pending-{name}')


def restart_helpers(runtime, helpers):
    """Start each stopped helper again through the launcher, so it runs the
    selected runtime with the arguments and environment it had. A helper that
    can't be restarted is reported, never raised: the update itself is done,
    and the helper starts again on its next event."""
    restarted, failed = [], []
    # Process listing order differs between Linux and macOS; the report doesn't.
    for helper in sorted(helpers, key=lambda helper: (helper['kind'], helper['pid'])):
        if helper['kind'] == 'status worker':
            try:
                queue_wake(helper)
            except (OSError, ValueError) as error:
                print(f"Could not queue a wake for Namedrop's status worker (was PID {helper['pid']}): {error}. "
                      'A timed retry it was waiting on runs at its next event.', file=sys.stderr)
        try:
            subprocess.Popen([str(runtime / 'namedrop'), *helper['argv'][1:]], env=helper['environment'],
                             cwd='/', stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                             stderr=subprocess.DEVNULL, start_new_session=True, close_fds=True)
            restarted.append(helper)
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            failed.append((helper, error))
    if restarted:
        print('Restarted Namedrop helpers after the update: '
              + ', '.join(f"{helper['kind']} (was PID {helper['pid']})" for helper in restarted) + '.',
              file=sys.stderr)
    for helper, error in failed:
        print(f"Could not restart Namedrop's {helper['kind']} (was PID {helper['pid']}): {error}. "
              'It starts again on its next event.', file=sys.stderr)


@contextlib.contextmanager
def command_gate(runtime, timeout=20, grace=2):
    """The exclusive command gate. A command, popup or helper in the middle of
    its work is waited for. A status worker from before 1.7.0 still holding the
    gate after `grace` is stopped, because it holds the gate for its whole life,
    and it starts again once the gate is released."""
    descriptor = os.open(runtime / 'commands.lock', os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    stream = os.fdopen(descriptor, 'r+')
    stopped = []
    try:
        require(stat.S_ISREG(os.fstat(descriptor).st_mode), 'Runtime lock must be a regular file.')
        deadline = time.monotonic() + timeout
        check_at = time.monotonic() + grace
        while True:
            try:
                fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                now = time.monotonic()
                if now >= deadline:
                    raise RuntimeError(busy_gate_message(runtime / 'commands.lock')) from None
                if now >= check_at:
                    stop_helpers(gate_helpers(runtime), stopped)
                    check_at = time.monotonic() + grace
                time.sleep(.05)
    except BaseException:
        stream.close()
        restart_helpers(runtime, stopped)
        raise
    try:
        with stream:
            yield stream
    finally:
        restart_helpers(runtime, stopped)


def state_schema(runtime):
    path = runtime.parent / 'namedrop.sqlite3'
    with sqlite3.connect(path.as_uri() + '?mode=ro', uri=True, timeout=2) as db:
        return db.execute('PRAGMA user_version').fetchone()[0]


def drain_legacy_commands(runtime, timeout=20):
    """Bridge older releases that did not participate in the command gate.

    The new pointer is already published behind an exclusive gate. Old entrypoints
    forward to it, while old commands which passed that check may finish once.
    Only retained, exact Namedrop executable paths are observed; never stop agents.
    """
    paths = set()
    for release in (runtime / 'releases').iterdir():
        if release.is_dir() and not release.is_symlink() and contract(release).get('command_gate') != 1:
            paths.add(str((release / 'namedrop').resolve()))
    if not paths:
        return
    # Only macOS releases predate the command gate; no Linux release lacks it.
    require(sys.platform == 'darwin',
            'Found a runtime release without the command gate, which only older macOS releases have. '
            'Inspect the runtime directory; no agent was stopped.')
    # libproc reports each process's executable vnode path, not its arguments
    # and not the launch path through the switched current symlink, and needs
    # no subprocess, so a busy machine cannot time it out. No PID is killed.
    library = darwin_library()
    deadline = time.monotonic() + timeout
    while True:
        running = [str(pid) for pid in sorted(darwin_pids(library))
                   if pid != os.getpid() and darwin_path(library, pid) in paths]
        if not running:
            return
        require(time.monotonic() < deadline,
                'Older Namedrop commands are still finishing (PIDs ' + ', '.join(running)
                + '). Retry the update shortly; no agent was stopped.')
        time.sleep(.05)


def migrate_selected(runtime, target, gate):
    result = subprocess.run([str(runtime / target / 'namedrop'),
                             '--migrate-runtime-state', str(runtime.parent)],
                            capture_output=True, text=True, timeout=15,
                            env=dict(os.environ, NAMEDROP_MIGRATION_GATE_FD=str(gate.fileno())),
                            pass_fds=(gate.fileno(),))
    require(result.returncode == 0,
            'State migration did not finish: ' + result.stderr.strip())
    expected = contract(runtime / target)['state_schema']
    require(json.loads(result.stdout) == {'state_schema': expected}
            and state_schema(runtime) == expected, 'State migration was not verified.')


def migration_record(runtime):
    path = runtime / 'migration.json'
    require(not path.is_symlink() and path.is_file(), 'Invalid runtime migration record.')
    value = json.loads(path.read_text())
    require(isinstance(value, dict) and set(value) == {'previous', 'target'},
            'Invalid runtime migration record.')
    for name in ('previous', 'target'):
        if name == 'previous' and value[name] is None:
            continue
        target = Path(value[name])
        require(len(target.parts) == 2 and target.parts[0] == 'releases' and RELEASE.fullmatch(target.parts[1]),
                'Invalid runtime migration target.')
        release = runtime / target
        require(not release.is_symlink() and not (release / 'namedrop').is_symlink()
                and hashlib.sha256((release / 'namedrop').read_bytes()).hexdigest() == target.name,
                'The retained migration executable failed verification.')
        contract(release)
    return Path(value['previous']) if value['previous'] is not None else None, Path(value['target'])


def stored_schema(runtime):
    """The store's schema, or None when there is no store."""
    return state_schema(runtime) if (runtime.parent / 'namedrop.sqlite3').exists() else None


def withdraw_first_publish(runtime, found):
    """A first publish whose migration failed with the store as it found it
    selects nothing, so a later install starts again. Its record could only
    retry the same target, which cannot migrate this store."""
    try:
        unchanged = stored_schema(runtime) == found
    except (OSError, sqlite3.Error):
        return
    if unchanged:
        switch(runtime, None)
        (runtime / 'migration.json').unlink()


def recover_migration(runtime):
    """A normal activation retry repairs an interrupted switch without data rollback."""
    if not (runtime / 'migration.json').exists() and not (runtime / 'migration.json').is_symlink():
        return
    with command_gate(runtime) as gate:
        previous, target = migration_record(runtime)
        require(current(runtime) in (previous, target), 'Runtime changed during an unfinished migration.')
        if previous is None:
            found = stored_schema(runtime)
            switch(runtime, target)
            try:
                drain_legacy_commands(runtime)
                migrate_selected(runtime, target, gate)
            except BaseException:
                withdraw_first_publish(runtime, found)
                raise
            (runtime / 'migration.json').unlink()
            return
        schema = state_schema(runtime)
        if schema == contract(runtime / previous)['state_schema']:
            switch(runtime, previous)
        else:
            require(schema == contract(runtime / target)['state_schema'],
                    'Interrupted migration has an unknown database schema; no runtime was restored.')
            switch(runtime, target)
            drain_legacy_commands(runtime)
            migrate_selected(runtime, target, gate)
        (runtime / 'migration.json').unlink()


def switch_and_migrate(runtime, previous, target):
    with command_gate(runtime) as gate:
        record = runtime / 'migration.json'
        require(not record.exists() and not record.is_symlink(), 'An unfinished migration needs recovery.')
        found = stored_schema(runtime) if previous is None else None
        write_owned(record, json.dumps({'previous': str(previous) if previous is not None else None,
                                        'target': str(target)}) + '\n', 0o600)
        try:
            switch(runtime, target)
            drain_legacy_commands(runtime)
            migrate_selected(runtime, target, gate)
        except BaseException:
            # An atomic migration either left the old schema or committed the new
            # one. Never publish an old executable over newer state. Keep the
            # marker after an uncertain/committed failure for normal retry recovery.
            if previous is not None and state_schema(runtime) == contract(runtime / previous)['state_schema']:
                switch(runtime, previous)
                record.unlink()
            elif previous is None:
                withdraw_first_publish(runtime, found)
            raise
        record.unlink()


def switch(runtime, target):
    # Package refresh checks this same lock before writing shared integrations.
    with lock(runtime, 'packages.lock'):
        temporary = runtime / 'next'
        if temporary.exists() or temporary.is_symlink():
            allowed = {target, current(runtime)}
            if (runtime / 'migration.json').exists():
                allowed.update(migration_record(runtime))
            require(temporary.is_symlink() and Path(os.readlink(temporary)) in allowed,
                    'A foreign runtime publication entry needs inspection; nothing was removed.')
            temporary.unlink()
        if target is None:
            (runtime / 'current').unlink(missing_ok=True)
        else:
            temporary.symlink_to(target)
            temporary.replace(runtime / 'current')


def restore(runtime, previous, incoming):
    if previous is None:
        # First setup may already have written wrappers pointing here. Keep the
        # validated executable available for diagnostics and activation retry.
        return
    if previous is not None and contract(runtime / previous)['state_schema'] != incoming['state_schema']:
        try:
            path = runtime.parent/'namedrop.sqlite3'
            with sqlite3.connect(path.as_uri() + '?mode=ro', uri=True) as db:
                schema = db.execute('PRAGMA user_version').fetchone()[0]
            require(schema == contract(runtime / previous)['state_schema'], 'State has already migrated.')
        except (OSError, RuntimeError, sqlite3.Error):
            print('Activation failed after a possible state migration. The new runtime remains selected; inspect setup and restore a matching state backup before rolling back.', file=sys.stderr)
            return
    switch(runtime, previous)


def recorded_previous(runtime, selected):
    """The release selected before `selected`, as activation.json records it.
    Without a usable record, such as one from before 1.7.4, the newest other
    release."""
    try:
        record = json.loads((runtime / 'activation.json').read_text())
    except (OSError, ValueError):
        record = None
    name = None
    if isinstance(record, dict) and 'selected' in record:
        # A record that selected another release is from an activation that
        # then moved current without writing one, so that release came before.
        name = record.get('previous') if record['selected'] == selected else record['selected']
    on_disk = releases_on_disk(runtime)
    if isinstance(name, str) and name != selected and name in on_disk:
        return name
    others = [(info.st_mtime, name) for name, info in on_disk.items() if name != selected and info is not None]
    return max(others)[1] if others else None


# PROC_PID_INIT_INO: only the initial PID namespace sees every process.
INIT_PID_NAMESPACE = 'pid:[4026531836]'


def running_executables():
    """(st_dev, st_ino) of the executable of every process that could run a
    release. A process that exits is skipped; raises when processes can't be
    listed, when a PID namespace hides some, or when a Namedrop process of this
    user can't be inspected."""
    found = set()
    if sys.platform == 'darwin':
        library = darwin_library()
        # libproc has no path for some processes; those are skipped.
        for path in filter(None, (darwin_path(library, pid) for pid in all_pids())):
            with contextlib.suppress(OSError):
                info = os.stat(path)
                found.add((info.st_dev, info.st_ino))
        return found
    # Only a /proc that shows this process in the initial PID namespace lists
    # every process. A /proc from another namespace has no /proc/self.
    try:
        namespace = os.readlink('/proc/self/ns/pid')
    except OSError:
        namespace = None
    require(namespace == INIT_PID_NAMESPACE, 'This process runs in a PID namespace that hides other processes.')
    for pid in all_pids():
        try:
            info = os.stat(f'/proc/{pid}/exe')
        except FileNotFoundError:
            continue  # exited, a zombie, or a kernel thread
        except OSError:
            # A user can't inspect its own processes that hold extra capabilities
            # or another group, such as systemd --user. A process started from a
            # release is named namedrop, so only one with that name could be one.
            try:
                ours = (os.stat(f'/proc/{pid}').st_uid == os.getuid()
                        and Path(f'/proc/{pid}/comm').read_text() == 'namedrop\n')
            except FileNotFoundError:
                continue
            require(not ours, f'Could not inspect Namedrop process {pid}.')
            continue
        found.add((info.st_dev, info.st_ino))
    return found


def releases_on_disk(runtime):
    """Each release by name, with the lstat of its executable or None when it
    has none. Only lowercase 64-hex directories in releases/ count."""
    found = {}
    for entry in (runtime / 'releases').iterdir():
        if RELEASE.fullmatch(entry.name) and stat.S_ISDIR(entry.lstat().st_mode):
            try:
                found[entry.name] = (entry / 'namedrop').lstat()
            except FileNotFoundError:
                found[entry.name] = None
    return found


def prune_releases(runtime, keep):
    """Delete every release outside `keep` that no process runs from. Only
    lowercase 64-hex directories in releases/ count as releases. Each leaves
    releases/ in one rename into .pruning/ before it is removed, so an
    interrupted prune never leaves part of a release there, and the next prune
    removes whatever .pruning/ still holds."""
    if (runtime / 'migration.json').exists() or (runtime / 'migration.json').is_symlink():
        return
    trash = runtime / '.pruning'
    owned_directory(trash)
    for entry in trash.iterdir():
        if entry.is_dir() and not entry.is_symlink():
            shutil.rmtree(entry)
        else:
            entry.unlink()
    releases = runtime / 'releases'
    candidates = {name: info for name, info in releases_on_disk(runtime).items() if name not in keep}
    if not candidates:
        return
    running = running_executables()
    for name, info in sorted(candidates.items()):
        if info is None or (info.st_dev, info.st_ino) not in running:
            os.rename(releases / name, trash / name)
            shutil.rmtree(trash / name)


def activate_codex_plugin(payload, refresh):
    """Register the local package during explicit setup, then verify via activation.

    Only the two known installation commands are accepted. A conflicting source
    needs inspection; setup never removes a marketplace or writes hook trust.
    """
    data = payload['data']
    hook = data.get('agent_integration_hook_activation', {}).get('codex', {})
    if hook.get('cache_current') is True:
        return payload, 0
    steps = hook.get('steps', [])
    commands = [shlex.split(step) for step in steps if step.startswith('codex ')]
    if not commands:
        return payload, 0
    package = data['integration_packages']['codex'].get('path')
    allowed = [['codex', 'plugin', 'marketplace', 'add', package, '--json'],
               ['codex', 'plugin', 'add', 'namedrop@namedrop', '--json']]
    try:
        require(package and Path(package).is_absolute()
                and all(command in allowed for command in commands),
                'Codex marketplace configuration conflicts with Namedrop. Review the reported repair steps, then run setup again.')
        codex = shutil.which('codex')
        if codex is None:
            hook['status'] = 'setup_required'
            hook['steps'] = ['Codex is not on PATH. If you use Codex, install it and run Activate Namedrop again.']
            return payload, 0
        print('Installing the Namedrop Codex plugin…', file=sys.stderr)
        deadline = time.monotonic() + 30
        for command in commands:
            result = subprocess.run([codex, *command[1:]], stdin=subprocess.DEVNULL,
                                    capture_output=True, text=True,
                                    timeout=max(0.01, deadline - time.monotonic()))
            require(result.returncode == 0,
                    f'{shlex.join(command)} failed: {result.stderr.strip() or result.stdout.strip()}')
        verified = refresh()
        require(verified['data'].get('agent_integration_hook_activation', {})
                .get('codex', {}).get('cache_current') is True,
                'Codex installation finished but its installed plugin cache could not be verified.')
        # A handoff from a Rex install runs in the first activation, and its
        # report is the one place that names what it did.
        if 'handoff' in data:
            verified['data']['handoff'] = carried_handoff(data['handoff'], verified['data'].get('handoff'))
        return verified, 0
    except (OSError, RuntimeError, ValueError, KeyError, subprocess.SubprocessError) as error:
        hook['status'] = 'setup_failed'
        hook['error'] = str(error)
        hook['steps'] = [str(error), 'Resolve the issue and run Activate Namedrop again.', *steps]
        return payload, 1


def carried_handoff(first, refreshed):
    """The first activation's handoff entries, each updated field by field from
    the refreshed activation's entry for the same state, then the refreshed
    run's other entries. An unsealed entry makes the refreshed run repeat
    steps 4 to 6, so its module result is the later one, but only the first
    run read the bindings, so the unreadable ones it named are kept (the U13
    review's F5)."""
    def entries(value):
        return [entry for entry in value if isinstance(entry, dict)] if isinstance(value, list) else []

    def unreadable(entry):
        paths = entry.get('invalid_bindings')
        return paths if isinstance(paths, list) else []

    later = entries(refreshed)
    merged = []
    for entry in entries(first):
        for update in [update for update in later if update.get('state') == entry.get('state')]:
            later.remove(update)
            paths = unreadable(entry) + [path for path in unreadable(update) if path not in unreadable(entry)]
            entry = {**entry, **update, 'invalid_bindings': paths}
        merged.append(entry)
    return merged + later


MOVING_TO_HERDR = 'Namedrop is moving to Herdr. Run Activate Namedrop in Herdr again.'


def refuse_handoff(marker):
    if marker.exists():
        require(json.loads(marker.read_text()).get('reason') != 'herdr_handoff', MOVING_TO_HERDR)


def sync_directory(path):
    descriptor = os.open(path, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


@contextlib.contextmanager
def signals_as_exits():
    """SIGTERM and SIGHUP end Python without running `finally`. While an
    install may hold its state's marker aside, they exit as an exception does,
    so the marker goes back."""
    def stop(number, _frame):
        raise SystemExit(128 + number)
    # A signal the caller ignores, as `nohup` ignores SIGHUP, stays ignored.
    previous = {
        number: signal.signal(number, stop)
        for number in (signal.SIGTERM, signal.SIGHUP)
        if signal.getsignal(number) != signal.SIG_IGN
    }
    try:
        yield
    finally:
        for number, handler in previous.items():
            signal.signal(number, signal.SIG_DFL if handler is None else handler)


@contextlib.contextmanager
def signals_ignored():
    """The process is stopping, so a second signal must not cut a put-back
    short or replace the first error."""
    numbers = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)
    try:
        previous = {number: signal.signal(number, signal.SIG_IGN) for number in numbers}
    except ValueError:  # not the main thread, where no signal is delivered
        previous = {}
    try:
        yield
    finally:
        for number, handler in previous.items():
            signal.signal(number, signal.SIG_DFL if handler is None else handler)


def exclusive_within(runtime, wait):
    """The exclusive command gate, without stopping any helper, or None when it
    stays busy for `wait` seconds or cannot be opened."""
    try:
        descriptor = os.open(runtime / 'commands.lock', os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    except OSError:
        return None
    stream = os.fdopen(descriptor, 'r+')
    deadline = time.monotonic() + wait
    while True:
        try:
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return stream
        except BlockingIOError:
            if time.monotonic() < deadline:
                time.sleep(.05)
                continue
        except OSError:
            pass
        stream.close()
        return None


class RemovedMarker:
    """A reinstall into a state that `install --remove` retired. The incoming
    runtime's `rex sessions` and the launcher's `install` refuse a retired
    state, so for those steps the marker is renamed aside under the exclusive
    gate, which keeps its bytes. It goes back on every path where the install
    does not complete, unless the state was retired again meanwhile: a marker
    that a handoff or a removal wrote since always wins. One left aside by a
    process that could not put it back, after SIGKILL or a power loss, goes
    back at the start of the next runtime.py run."""

    WAIT = 5

    def __init__(self, runtime):
        self.runtime, self.marker, self.aside = runtime, runtime / 'retired.json', runtime / 'retired.aside.json'
        self.held = False
        self.host = 'rex'

    def set_aside(self):
        with command_gate(self.runtime):
            require(not self.marker.is_symlink() and self.marker.is_file(),
                    f'Runtime file has an unexpected type: {self.marker}')
            marker = json.loads(self.marker.read_text())
            reason = marker.get('reason')
            self.host = marker.get('host', 'rex')
            require(reason != 'herdr_handoff', MOVING_TO_HERDR)
            require(reason == 'removed', 'This retired state cannot be installed again.')
            with open(self.marker, 'rb') as marker:
                os.fsync(marker.fileno())
            # Held first: an interrupt before the rename finds the marker in place.
            self.held = True
            os.rename(self.marker, self.aside)
            sync_directory(self.runtime)

    def complete(self):
        self.held = False
        self.aside.unlink(missing_ok=True)
        sync_directory(self.runtime)

    def restore(self):
        """Puts the marker back unless another took its place. Returns
        'restored', 'unfenced' when the exclusive gate stayed busy for WAIT
        seconds, or 'superseded'."""
        if not self.aside.exists():
            return 'restored'  # the rename never happened
        gate = exclusive_within(self.runtime, self.WAIT)
        try:
            try:
                # A link never replaces a marker written since, gate or not.
                os.link(self.aside, self.marker)
                outcome = 'restored' if gate else 'unfenced'
            except FileExistsError:
                outcome = 'superseded'
            with contextlib.suppress(OSError):
                self.aside.unlink()  # else the next run finds both, and the marker wins
                sync_directory(self.runtime)
        finally:
            if gate:
                gate.close()
        return outcome

    def recover(self):
        if self.aside.exists() or self.aside.is_symlink():
            require(not self.aside.is_symlink() and self.aside.is_file(),
                    f'Runtime file has an unexpected type: {self.aside}')
            self.restore()

    def put_back(self):
        """What happened, for the person, once: the marker went back, or
        another marker took its place, or it could not be written."""
        if not self.held:
            return None
        self.held = False
        with signals_ignored():
            try:
                outcome = self.restore()
            except OSError as error:
                return (f'Namedrop could not mark {self.runtime.parent} as removed again ({error}), so agents whose '
                        'hooks still name it can use it. Run sh scripts/install.sh again.')
        if outcome == 'superseded':
            try:
                marker = json.loads(self.marker.read_text())
                reason = marker.get('reason')
                host = marker.get('host', 'rex')
            except (OSError, ValueError, AttributeError):
                reason = None
                host = self.host
            removed_from = 'the Herdr app' if host == 'hc' else 'Rex'
            return MOVING_TO_HERDR if reason == 'herdr_handoff' else f'Namedrop was removed from {removed_from} again meanwhile.'
        removed_from = 'the Herdr app' if self.host == 'hc' else 'Rex'
        command = 'sh scripts/install.sh --host hc' if self.host == 'hc' else 'sh scripts/install.sh'
        return (f'Namedrop stays removed from {removed_from}. '
                + ('' if outcome == 'restored' else 'A Namedrop command that started during the install may still finish. ')
                + f'Run {command} to install it again.')

    def close(self):
        note = self.put_back()
        if note:
            print(note, file=sys.stderr)


def stage(root, runtime, incoming):
    """Checks the built executable against the release's contract, and unpacks
    it as releases/<digest>, which every publish selects. Returns the digest."""
    executable = built_executable(root)
    require(executable.is_file(), 'No built Namedrop executable was found. Rebuild with scripts/build.sh, or reinstall Namedrop.')
    reported = subprocess.run([str(executable), '--runtime-info'], capture_output=True, text=True, check=True)
    require(json.loads(reported.stdout) == incoming, 'Built runtime does not match the release compatibility declaration.')
    contents = executable.read_bytes()
    digest = hashlib.sha256(contents).hexdigest()
    release = runtime / 'releases' / digest
    if release.exists():
        require(not release.is_symlink() and not (release/'namedrop').is_symlink()
                and not (release/'runtime.json').is_symlink() and contract(release) == incoming
                and hashlib.sha256((release / 'namedrop').read_bytes()).hexdigest() == digest,
                'An existing runtime snapshot is inconsistent; no files were overwritten.')
    else:
        with tempfile.TemporaryDirectory(prefix='.prepare-', dir=runtime) as temporary:
            prepared = Path(temporary) / digest
            prepared.mkdir(mode=0o700)
            (prepared/'namedrop').write_bytes(contents)
            (prepared / 'namedrop').chmod(0o700)
            (prepared / 'runtime.json').write_text(json.dumps(incoming) + '\n')
            prepared.rename(release)
    return digest


def mod_snapshot(path):
    if path.is_symlink():
        return ('link', os.readlink(path))
    if not path.exists():
        return None
    mode = path.stat().st_mode
    if path.is_file():
        return ('file', mode, path.read_bytes())
    require(path.is_dir(), f'Unexpected mod asset: {path}')
    return ('directory', mode, tuple((entry.name, mod_snapshot(entry))
                                    for entry in sorted(path.iterdir())))


def activate(root, args, *, verify='activate'):
    state = Path(os.environ['HERDR_PLUGIN_STATE_DIR'])
    require(state.is_absolute() and state.is_dir(), ('Installation' if verify == 'install' else 'Activation') + ' needs an absolute, existing state directory.')
    from runtime_install import Install, HcInstall, installed_hosts
    installation = None
    install_host = None
    repair_hosts = set(installed_hosts(state)) & {'hc'}
    if verify == 'install':
        app_install = args[:2] == ['--host', 'hc']
        install_host = 'hc' if app_install else 'rex'
        if app_install:
            args = args[2:]
        require(args in ([], ['--print-config']), 'Install verification accepts only --print-config.')
        installation = (HcInstall if app_install else Install)(root, state, built_executable(root))
        repair_hosts = set(installed_hosts(state)) | {install_host}
        os.environ['NAMEDROP_STATE_DIR'] = str(state)
        os.environ.pop('NAMEDROP_REPAIR_TRANSACTION', None)
        args = ['--plugin-state', str(state), '--json', *(['hc', 'install'] if app_install else ['install']), '--input-json', '{"confirmed":true}', *args]
    runtime = state / 'runtime'
    retired = runtime / 'retired.json'
    refuse_handoff(retired)
    if installation:
        installation.check_owner()
    owned_directory(runtime)
    owned_directory(runtime / 'releases')
    with lock(runtime, 'activation.lock'), contextlib.ExitStack() as window:
        if installation:
            window.enter_context(signals_as_exits())
        RemovedMarker(runtime).recover()
        refuse_handoff(retired)
        if installation:
            installation.check_owner()
            source = installation.source()
        recover_migration(runtime)
        previous = current(runtime)
        old = previous.name if previous is not None else None
        old_previous = recorded_previous(runtime, old) if old is not None else None
        incoming = contract(root)
        live = previous is not None and live_compatible(contract(runtime / previous), incoming)
        # Everything that needs no live state runs before a `removed` marker is
        # set aside: only the survey and the launcher's `install` need it gone.
        digest = stage(root, runtime, incoming) if installation else None
        removal = None
        if installation and retired.exists():
            removal = RemovedMarker(runtime)
            window.callback(removal.close)
            removal.set_aside()
        if previous is not None:
            if not live or contract(runtime / previous)['state_schema'] != incoming['state_schema']:
                check = installation.preflight if installation else preflight
                state_before, agents = check(live=True) if live else check()
                for notice in rex_notices(state_before):
                    print(notice, file=sys.stderr)
                require(ready(state_before, agents),
                        installation.refusal(state_before, agents) if installation else
                        'Some sessions still use pre-launcher tools or incomplete setup. Open Update Namedrop for the specific blockers; nothing was stopped.' if live else
                        'This update needs a session refresh. Open Update Namedrop to install when current work is finished; nothing was stopped.')
        if digest is None:
            digest = stage(root, runtime, incoming)
        target = Path('releases') / digest
        before = old_previous if old == digest else old
        launcher = runtime / 'namedrop'
        if launcher.exists() or launcher.is_symlink():
            require(not launcher.is_symlink() and launcher.is_file() and launcher.read_text() == LAUNCHER,
                    'Runtime launcher is not owned by this Namedrop release.')
        else:
            # Record sessions which may still cache checkout paths. Subsequent
            # activations never reclassify new sessions as legacy sessions.
            require(not (runtime/'legacy-sessions.json').exists() and not (runtime/'legacy-sessions.json').is_symlink(),
                    'An existing runtime migration record needs inspection; nothing was overwritten.')
            record_legacy(runtime, first=True, survey=installation.session_panes if installation else None)
            write_owned(launcher, LAUNCHER, 0o700)
        if installation and previous is None:
            with lock(runtime, 'packages.lock'):
                write_owned(runtime / 'owner', 'standalone\n', 0o600)
        if ((previous is not None and incoming.get('command_gate') == 1
                and contract(runtime / previous)['state_schema'] != incoming['state_schema'])
                or installation and previous is None
                and (not (state / 'namedrop.sqlite3').exists() or state_schema(runtime) != incoming['state_schema'])):
            switch_and_migrate(runtime, previous, target)
        else:
            switch(runtime, target)
        payload = None
        mod_backup = None
        mod_postimage = None
        staged_mod = runtime / 'herdr-app/namedrop'
        def restore_install():
            restore(runtime, previous, incoming)
            if mod_backup is not None and previous is not None and current(runtime) == previous:
                with lock(runtime, 'packages.lock'):
                    if mod_snapshot(staged_mod) == mod_postimage:
                        if staged_mod.exists():
                            shutil.rmtree(staged_mod)
                        if mod_backup.exists():
                            shutil.copytree(mod_backup, staged_mod, symlinks=True)
        def record_source():
            if installation and current(runtime) == target:
                with lock(runtime, 'packages.lock'):
                    write_owned(runtime / 'source.json', json.dumps(source) + '\n', 0o600)
        try:
            with lock(runtime, 'packages.lock'):
                write_owned(runtime / 'owner', 'standalone\n' if installation else 'herdr\n', 0o600)
                if not installation or install_host == 'hc':
                    try:
                        if not installation:
                            temporary = window.enter_context(tempfile.TemporaryDirectory(prefix='.app-source-', dir=runtime))
                            mod_backup = Path(temporary) / 'mod'
                            require(not staged_mod.parent.is_symlink() and not staged_mod.is_symlink(),
                                    f'Unexpected mod directory: {staged_mod}')
                            if staged_mod.exists():
                                shutil.copytree(staged_mod, mod_backup, symlinks=True)
                        try:
                            HcInstall(root, state, built_executable(root)).prepare_mod()
                        finally:
                            mod_postimage = mod_snapshot(staged_mod)
                    except (OSError, ValueError, RuntimeError) as error:
                        if installation:
                            raise
                        try:
                            if mod_backup is not None and mod_postimage is not None:
                                if mod_snapshot(staged_mod) == mod_postimage:
                                    shutil.rmtree(staged_mod)
                                    if mod_backup.exists():
                                        shutil.copytree(mod_backup, staged_mod, symlinks=True)
                        except (OSError, RuntimeError) as rollback:
                            print(f'Warning: Herdr app source could not be restored: {rollback}', file=sys.stderr)
                        mod_backup = mod_postimage = None
                        print(f'Warning: Herdr app source could not be staged: {error} '
                              'Herdr activation will continue. Update and activate Namedrop before installing it in the Herdr app.',
                              file=sys.stderr)
            result = subprocess.run([str(launcher), *args], capture_output=True, text=True)
            if result.returncode == 0:
                payload = json.loads(result.stdout)
                data = payload.get('data', {})
                packages = data.get('integration_packages', {})
                if installation:
                    installation.verify(payload)
                else:
                    require(payload.get('status') == 'ok' and payload.get('operation') == 'activate'
                        and data.get('activated') is True
                        and data.get('space_id') == os.environ['HERDR_WORKSPACE_ID']
                        and data.get('state_directory') == str(state)
                        and isinstance(packages, dict) and packages
                        and all(package.get('installed') is True for package in packages.values()),
                        'Activation did not verify this workspace, state and integration packages.')
                def refresh():
                    refreshed = subprocess.run([str(launcher), *args], capture_output=True,
                                               text=True, timeout=20, check=True)
                    value = json.loads(refreshed.stdout)
                    if installation:
                        installation.verify(value)
                    else:
                        require(value.get('status') == 'ok' and value.get('operation') == 'activate'
                            and value['data'].get('space_id') == data['space_id']
                            and value['data'].get('state_directory') == str(state)
                            and value['data'].get('activated') is True
                            and all(p.get('installed') is True for p in
                                    value['data']['integration_packages'].values()),
                            'Could not verify activation after Codex installation.')
                    return value
                payload, result.returncode = activate_codex_plugin(payload, refresh)
                data = payload['data']
                if result.returncode == 0:
                    for host in sorted(repair_hosts - {install_host}):
                        policy = (HcInstall if host == 'hc' else Install)(root, state, built_executable(root))
                        command = [str(launcher), '--plugin-state', str(state), '--json',
                                   *(['hc', 'install'] if host == 'hc' else ['install']),
                                   '--input-json', '{"confirmed":true}']
                        try:
                            environment = dict(os.environ, NAMEDROP_REPAIR_TRANSACTION='1')
                            with tempfile.TemporaryDirectory(prefix='.repair-', dir=runtime) as temporary:
                                staged = runtime / 'herdr-app/namedrop'
                                backup = Path(temporary) / 'mod'
                                if host == 'hc':
                                    record = json.loads((Path(os.environ['HOME']) / '.config/namedrop/hc.json').read_text())
                                    module = Path(record['module'])
                                    require(module.is_absolute() and module.parts[-2:] in (('mods', 'namedrop'), ('mods', 'namedrop-name')),
                                            'Invalid recorded Herdr app mod path.')
                                    app_home = module.parent.parent
                                    if not app_home.exists():
                                        print(f'Warning: Herdr app home {app_home} is gone; run sh scripts/install.sh --host hc again. '
                                              'If you moved it, set HERDR_APP_HOME to its new path before reinstalling.', file=sys.stderr)
                                        continue
                                    environment['HERDR_APP_HOME'] = str(app_home)
                                postimage = None
                                prepared = False
                                try:
                                    if host == 'hc':
                                        with lock(runtime, 'packages.lock'):
                                            require(not staged.parent.is_symlink() and not staged.is_symlink(),
                                                    f'Unexpected mod directory: {staged}')
                                            if staged.exists():
                                                shutil.copytree(staged, backup, symlinks=True)
                                            try:
                                                policy.prepare_mod()
                                            finally:
                                                postimage = mod_snapshot(staged)
                                                prepared = True
                                    repaired = subprocess.run(command, capture_output=True, text=True, env=environment)
                                    if repaired.returncode != 0:
                                        try:
                                            message = json.loads(repaired.stdout)['error']['message']
                                        except (ValueError, KeyError, TypeError):
                                            message = None
                                        require(False, message or repaired.stderr.strip()
                                                or f'Repair exited with status {repaired.returncode}.')
                                    policy.verify(json.loads(repaired.stdout))
                                except (OSError, ValueError, KeyError, TypeError, AttributeError, RuntimeError, subprocess.SubprocessError):
                                    if host == 'hc' and prepared:
                                        with lock(runtime, 'packages.lock'):
                                            if mod_snapshot(staged) == postimage:
                                                if staged.exists():
                                                    shutil.rmtree(staged)
                                                if backup.exists():
                                                    shutil.copytree(backup, staged, symlinks=True)
                                    raise
                        except (OSError, ValueError, KeyError, TypeError, AttributeError, RuntimeError, subprocess.SubprocessError) as error:
                            name = 'Herdr app' if host == 'hc' else 'Rex'
                            print(f'Warning: {name} repair did not complete: {error} '
                                  f'Run sh scripts/install.sh --host {host} to repair it. '
                                  + ('Namedrop stays installed for ' + ('the Herdr app' if install_host == 'hc' else 'Rex')
                                     + '; the updated runtime and agent packages stay installed.' if installation else
                                     'Herdr activation succeeded; the updated Namedrop runtime and agent packages stay installed.'),
                                  file=sys.stderr)
                migration = json.loads((runtime/'legacy-sessions.json').read_text())
                if result.returncode == 0 and (not migration['packages_ready'] or not migration['codex_ready']):
                    # Freeze Codex's cutoff only after its enabled host cache is
                    # verified, including sessions opened during cache refresh.
                    cache_ready = data.get('agent_integration_hook_activation', {}).get('codex', {}).get('migration_ready') is True
                    record_legacy(runtime, first=not migration['packages_ready'], codex_ready=cache_ready, packages_ready=True,
                                  survey=installation.session_panes if installation else None)
            if result.returncode:
                restore_install()
            record_source()
        except BaseException:
            restore_install()
            record_source()
            raise
        if result.returncode:
            kept = previous is not None and current(runtime) == previous
            if installation:
                note = removal.put_back() if removal else None
                print('Installation did not complete. ' + (note or (
                    'The previous runtime remains selected; existing sessions can continue.' if kept
                    else 'Inspect setup before starting sessions.')), file=sys.stderr)
            else:
                print('Activation did not complete. The previous runtime remains selected; existing sessions can continue.'
                      if kept else 'Inspect setup before starting sessions.', file=sys.stderr)
        if payload is not None:
            payload['data']['runtime'] = {'launcher': str(launcher), 'revision': digest,
                                         'live_update': live,
                                         'codex_migration_pending': not json.loads((runtime/'legacy-sessions.json').read_text())['codex_ready']}
            selected = current(runtime)
            selected = selected.name if selected is not None else None
            record = {'revision': digest, 'selected': selected,
                      'previous': before if selected == digest else old_previous if selected == old else None}
            write_owned(runtime / 'activation.json', json.dumps(record) + '\n', 0o600)
            result.stdout = json.dumps(payload) + '\n'
        if removal and result.returncode == 0:
            removal.complete()
        print(result.stdout, end='')
        print(result.stderr, end='', file=sys.stderr)
        if result.returncode == 0:
            try:
                prune_releases(runtime, {digest, before})
            except Exception as error:
                print(f'Could not remove older Namedrop releases: {str(error).rstrip(".")}. The next update tries again.', file=sys.stderr)
        return result.returncode


if __name__ == '__main__':
    verify = 'activate'
    try:
        # No argparse: macOS's system Python caches each newly imported module
        # under HOME, and Herdr's activation writes nothing new there.
        root, *arguments = sys.argv[1:]
        if arguments[:1] == ['--state-dir']:
            require(len(arguments) > 3 and arguments[1] and arguments[2] == '--verify',
                    'Usage: runtime.py ROOT [--state-dir DIR --verify activate] [ARGUMENT...]')
            require(arguments[3] in ('activate', 'install'), f'Unsupported runtime verification: {arguments[3]}')
            verify = arguments[3]
            os.environ['HERDR_PLUGIN_STATE_DIR'] = arguments[1]
            arguments = arguments[4:]
        else:
            require(arguments[:1] in (['activate'], ['--herdr-pane']),
                    'Expected activate or --herdr-pane after ROOT; explicit calls need --state-dir DIR --verify activate|install.')
        # Without them this is run.sh's `ROOT ARGUMENT...`, read as
        # `--state-dir "$HERDR_PLUGIN_STATE_DIR" --verify activate`. run.sh
        # keeps that shape because a released updater calls an update live
        # only when the new run.sh is byte for byte the installed one.
        sys.exit(activate(Path(root).resolve(), arguments, verify=verify))
    except (OSError, ValueError, KeyError, TypeError, AttributeError, RuntimeError, subprocess.SubprocessError) as error:
        action = 'installation' if verify == 'install' else 'activation'
        print(f'Namedrop runtime {action} stopped: {error}', file=sys.stderr)
        sys.exit(2)
