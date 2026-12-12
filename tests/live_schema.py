"""Real executable/SQLite migration races in disposable state; no agent sessions.

Gated predecessors (every Linux release, and macOS releases since the command
gate) run on every platform. Historical ungated predecessors exist only on
macOS, so their drain runs there; elsewhere they must be refused unchanged.
"""
import contextlib
import fcntl
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time

REPO = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO / 'scripts'))
import runtime


def wait_for(predicate, message):
    deadline = time.monotonic() + 8
    while not predicate():
        assert time.monotonic() < deadline, message
        time.sleep(.02)


# Stands in for an older release's command process. A gated release holds the
# shared command lock for the whole command, as installed_runtime::command_guard
# does; a historical ungated one never takes it.
SIMULATOR = '''const GATED: bool = {gated};
fn main() {{
    let _gate = GATED.then(|| {{
        let executable = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let runtime = executable.parent().unwrap().parent().unwrap().parent().unwrap();
        let lock = std::fs::OpenOptions::new().create(true).append(true)
            .open(runtime.join("commands.lock")).unwrap();
        lock.lock_shared().unwrap();
        lock
    }});
    std::io::copy(&mut std::io::stdin().lock(), &mut std::io::stdout().lock()).unwrap();
}}
'''


def simulator(base, gated, name=None):
    path = base / (name or ('gated-command' if gated else 'legacy-command'))
    # Compile an ordinary native process. Copied Apple system executables
    # can be killed by code-signing policy on another macOS release.
    subprocess.run(['rustc', '--edition', '2021', '--crate-name', path.name.replace('-', '_'),
                    '-o', str(path), '-'], input=SIMULATOR.format(gated=str(gated).lower()),
                   text=True, check=True, capture_output=True)
    return path


def contracts(gated, previous_schema=3):
    declared = json.loads((REPO / 'runtime.json').read_text())
    old = {key: declared[key] for key in ('runtime_protocol', 'live_upgrade_epoch', 'collaboration_protocol')}
    old['state_schema'] = previous_schema
    if gated:
        old['command_gate'] = 1
    return old, declared


def rows(state):
    with sqlite3.connect(state / 'namedrop.sqlite3') as db:
        tables = [r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
                  if not r[0].startswith(('coordination', 'space_envoys', 'bridged_', 'reminder'))]
        return {table: db.execute('SELECT * FROM "' + table + '" ORDER BY rowid').fetchall()
                for table in tables}


class Fixture:
    def __init__(self, base, actual, simulator, gated, previous_schema=3):
        self.state = base / 'state'
        self.rt = self.state / 'runtime'
        self.rt.mkdir(parents=True)
        self.gated = gated
        old, declared = contracts(gated, previous_schema)
        self.previous_schema = previous_schema
        self.target_schema = declared['state_schema']
        self.old = self.release(simulator, old)
        self.new = self.release(actual, declared)
        (self.rt / 'current').symlink_to(self.old)
        (self.rt / 'namedrop').write_text(runtime.LAUNCHER)
        (self.rt / 'namedrop').chmod(0o700)
        # Actual legacy table definitions; the production Rust migration adds
        # coordination tables and must preserve every existing row and pause.
        with sqlite3.connect(self.state / 'namedrop.sqlite3') as db:
            if previous_schema == 8:
                definitions = (REPO / 'src/store/schema-v8.txt').read_text().splitlines()
                for kind in ('table', 'index', 'trigger', 'view'):
                    for definition in definitions:
                        if definition.startswith(kind + ' '):
                            db.executescript(definition.split(': ', 1)[1] + ';')
            else:
                assert previous_schema == 3
                for name in ('src/store.rs', 'src/store/groups.rs', 'src/store/terminal.rs'):
                    source = (REPO / name).read_text()
                    schema = source.split('const SCHEMA: &str = r#"', 1)[1].split('"#;', 1)[0]
                    db.executescript(schema)
            db.execute("INSERT INTO worktrees VALUES ('socket', 'w', 1, 1, 0, 0)")
            legacy = ['describe', 'register', 'ack', 'send', 'reply', 'complete.no-reply',
                      'delivery.inbox', 'snapshot.publish', 'context.inspect', 'context.read',
                      'handoff.status', 'handoff.results', 'handoff.preview', 'group.list']
            for address in ('lead', 'worker'):
                db.execute("INSERT INTO pane_roles VALUES ('socket','w',?,?, '')", (address, address))
                db.execute("INSERT INTO pane_addresses (session_socket_id,worktree_id,address_id,role_id,retired,collaboration_disabled,created_at_ms) VALUES ('socket','w',?,?,0,0,0)", (address, address))
                db.execute("INSERT INTO pane_bindings VALUES ('socket','w',?,?,?,1,'tab',0,NULL)",
                           (address+'-binding', address, address+'-pane'))
                db.execute("INSERT INTO integration_registrations VALUES ('socket','w',?,?,?,'codex','collab/v1',?,1)",
                           (address+'-registration', address, address+'-session', json.dumps(legacy, separators=(',', ':'))))
            db.execute("INSERT INTO collaboration_threads VALUES ('socket','w','thread','Pending work',0)")
            for order, status in enumerate(('held', 'queued'), 1):
                db.execute("""INSERT INTO collaboration_messages VALUES
                    ('socket','w',?,'thread',?,NULL,'lead','lead','agent_session','lead-session',?,
                     'source','unfinished work','delegated/v1',0)""", (status+'-message', order, status+'-request'))
                db.execute("INSERT INTO message_recipients VALUES ('socket','w',?,1,'worker','worker','worker-session')",
                           (status+'-message',))
                db.execute("INSERT INTO mailbox_deliveries VALUES ('socket','w',?,'worker',?,?,?,0)",
                           (status+'-delivery', order, status+'-message', status))
            db.execute("INSERT INTO delivery_attempts VALUES ('socket','w','held-attempt','held-delivery','worker','worker-binding','worker-session',NULL,0)")
            db.execute("INSERT INTO delivery_attempt_state (session_socket_id,worktree_id,attempt_id,address_id,state,active) VALUES ('socket','w','held-attempt','worker','held',0)")
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
            if previous_schema == 8:
                db.execute("UPDATE delivery_attempt_state SET pointer_nonce='old-nonce', pointer_presented_at_ms=7")
                columns = [row[1] for row in db.execute('PRAGMA table_info(delivery_attempt_state)')]
                assert 'hold_cause' not in columns
            db.execute(f'PRAGMA user_version={previous_schema}')
        self.before = rows(self.state)
        self.children = []

    def release(self, source, contract):
        digest = hashlib.sha256(source.read_bytes()).hexdigest()
        target = Path('releases') / digest
        root = self.rt / target
        root.mkdir(parents=True)
        shutil.copyfile(source, root / 'namedrop')
        (root / 'namedrop').chmod(0o700)
        (root / 'runtime.json').write_text(json.dumps(contract))
        return target

    def spawn(self, args, **kwargs):
        env = {k: v for k, v in os.environ.items() if not k.startswith(('HERDR_', 'NAMEDROP_'))}
        child = subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                 env=env, **kwargs)
        self.children.append(child)
        return child

    def migration(self, timeout=20):
        # The timeout bounds both the gate wait and the legacy drain.
        code = ('import sys; from pathlib import Path; sys.path.insert(0,sys.argv[1]); import runtime; '
                'limit=float(sys.argv[5]); lock=runtime.lock; '
                'runtime.lock=lambda r,n,timeout=None: lock(r,n,None if timeout is None else min(timeout,limit)); '
                'runtime.drain_legacy_commands.__defaults__=(limit,); '
                'runtime.command_gate.__wrapped__.__defaults__=(limit, min(2, limit)); '
                'runtime.switch_and_migrate(Path(sys.argv[2]),Path(sys.argv[3]),Path(sys.argv[4])); '
                'print("migration completed")')
        return self.spawn([sys.executable, '-c', code, str(REPO / 'scripts'), str(self.rt),
                           str(self.old), str(self.new), str(timeout)])

    def command(self):
        return self.spawn([str(self.rt / 'namedrop'), '--plugin-state', str(self.state), 'describe', 'send'])

    def mark_interrupted(self):
        (self.rt / 'migration.json').write_text(json.dumps({'previous': str(self.old), 'target': str(self.new)}))
        runtime.switch(self.rt, self.new)

    def verify_rows(self, schema):
        assert runtime.state_schema(self.rt) == schema
        # Migration is additive: the same tables and rows survive with their
        # existing column values; only new trailing columns may appear.
        current = rows(self.state)
        assert set(current) == set(self.before), 'Legacy tables changed'
        for table, before in self.before.items():
            after = current[table]
            assert len(after) == len(before), f'Legacy rows changed in {table}'
            assert all(new[:len(old)] == old for old, new in zip(before, after)), \
                f'Legacy state or pause changed in {table}'
        if schema == self.target_schema:
            with sqlite3.connect(self.state / 'namedrop.sqlite3') as db:
                assert db.execute('SELECT hold_cause FROM delivery_attempt_state').fetchall() == [(None,)]

    def close(self):
        for child in self.children:
            if child.poll() is None:
                child.terminate()
            try:
                child.communicate(timeout=3)
            except subprocess.TimeoutExpired:
                child.kill()
                child.communicate(timeout=3)
        assert all(child.poll() is not None for child in self.children)


def start_old_commands(fixture):
    # Exercise the real launcher and a cached current path as well as the
    # immutable snapshot. ps comm retains the switched symlink.
    older = []
    for path in (fixture.rt / 'namedrop', fixture.rt / 'current' / 'namedrop',
                 fixture.rt / fixture.old / 'namedrop'):
        old = fixture.spawn([str(path)], stdin=subprocess.PIPE)
        old.stdin.write(b'old command alive\n')
        old.stdin.flush()
        assert old.stdout.readline() == b'old command alive\n'
        older.append(old)
    return older


def finish(old):
    old.stdin.close()
    old.stdin = None
    assert old.wait(timeout=2) == 0


def verify_completed(fixture, migration, pending):
    out, err = migration.communicate(timeout=8)
    assert migration.returncode == 0, (out, err)
    out, err = pending.communicate(timeout=8)
    assert pending.returncode == 0 and json.loads(out)['status'] == 'ok', (out, err)
    fixture.verify_rows(fixture.target_schema)
    assert runtime.current(fixture.rt) == fixture.new
    assert not (fixture.rt / 'migration.json').exists()
    assert (fixture.rt / fixture.old / 'namedrop').is_file()


def legacy_success(fixture):
    """Historical macOS release: old commands drain after the pointer moves."""
    older = start_old_commands(fixture)
    migration = fixture.migration()
    wait_for(lambda: runtime.current(fixture.rt) == fixture.new, 'New pointer was not staged')
    pending = fixture.command()
    time.sleep(.2)
    assert all(old.poll() is None for old in older) and migration.poll() is None and pending.poll() is None
    fixture.verify_rows(fixture.previous_schema)
    # Finish the direct snapshot first; both symlink-launched commands
    # must independently keep the migration waiting.
    for old in reversed(older):
        assert migration.poll() is None, 'An old command was missed after pointer replacement'
        finish(old)
        if any(other.poll() is None for other in older):
            time.sleep(.15)
            assert migration.poll() is None and pending.poll() is None
            fixture.verify_rows(fixture.previous_schema)
    verify_completed(fixture, migration, pending)


def gated_success(fixture):
    """Gated release: nothing is published until every old command releases the gate."""
    older = start_old_commands(fixture)
    migration = fixture.migration()
    # Pause the migration child after it holds the gate, so a new command can
    # be shown waiting behind it rather than racing it.
    database = sqlite3.connect(fixture.state / 'namedrop.sqlite3')
    try:
        for old in reversed(older):
            time.sleep(.15)
            assert migration.poll() is None, 'Migration ran while an old command held the gate'
            assert runtime.current(fixture.rt) == fixture.old
            assert not (fixture.rt / 'migration.json').exists()
            fixture.verify_rows(fixture.previous_schema)
            if old is older[0]:
                database.execute('BEGIN IMMEDIATE')
            finish(old)
        wait_for(lambda: runtime.current(fixture.rt) == fixture.new, 'New pointer was not published')
        pending = fixture.command()
        time.sleep(.2)
        assert migration.poll() is None and pending.poll() is None, 'A command bypassed the migration gate'
        fixture.verify_rows(fixture.previous_schema)
    finally:
        database.rollback()
        database.close()
    verify_completed(fixture, migration, pending)


def timeout(fixture):
    old = fixture.spawn([str(fixture.rt / 'namedrop')], stdin=subprocess.PIPE)
    old.stdin.write(b'busy\n'); old.stdin.flush()
    assert old.stdout.readline() == b'busy\n'
    migration = fixture.migration(timeout=.3)
    out, err = migration.communicate(timeout=8)
    assert migration.returncode != 0, (out, err)
    if fixture.gated:
        # A gated command holds the lock, so the gate wait names it.
        assert b'PID %d (namedrop) holds the command lock' % old.pid in err, err
        assert b'wait a moment' in err and b'retry the update' in err, err
        assert b'kill' not in err and b'popup' not in err, err
    else:
        # A macOS release from before the gate never takes the lock; the drain
        # after the switch finds it still running and names its PID.
        assert b'Older Namedrop commands are still finishing (PIDs %d)' % old.pid in err, err
    assert old.poll() is None, 'Updater stopped a running command'
    fixture.verify_rows(fixture.previous_schema)
    assert runtime.current(fixture.rt) == fixture.old
    assert not (fixture.rt / 'migration.json').exists()


FAKE_HERDR = """#!/bin/sh
touch "$(dirname "$0")/herdr-called"
printf '%s\\n' '{"error":{"code":"connection_refused","message":"host restarting"}}' >&2
exit 1
"""
HELPERS = (['hook', 'agent-status-worker'], ['--deferred-worker', '{state}', 'socket'],
           ['reminder-clock', '{state}', 'socket'])


def start_helper(fixture, executable, args, environment):
    helper = subprocess.Popen([str(executable), *[a.format(state=fixture.state) for a in args]],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              env=environment)
    fixture.children.append(helper)
    helper.stdin.write(b'holding the gate\n')
    helper.stdin.flush()
    assert helper.stdout.readline() == b'holding the gate\n'
    return helper


def helper_environment(fixture):
    herdr = fixture.state.parent / 'herdr'
    herdr.write_text(FAKE_HERDR)
    herdr.chmod(0o700)
    environment = {k: v for k, v in os.environ.items() if not k.startswith(('HERDR_', 'NAMEDROP_'))}
    environment.update(HERDR_PLUGIN_STATE_DIR=str(fixture.state), HERDR_SOCKET_PATH='socket',
                       HERDR_WORKSPACE_ID='w', HERDR_BIN_PATH=str(herdr))
    return environment


def stop_runtime_processes(fixture):
    executables = runtime.retained_executables(fixture.rt)
    for pid in runtime.all_pids():
        found = runtime.process(pid)
        if found and os.path.realpath(found[0]) in executables and pid not in {c.pid for c in fixture.children}:
            os.kill(pid, signal.SIGKILL)


def stuck_helpers(fixture, queued):
    """As on a Mac updating from 1.6.5: that release's status worker waits out
    retries while holding the command gate. The update stops it, migrates and
    starts it again on the new runtime, with no step for the person. Its queued
    event is kept. With no event queued, the restarted worker still runs once,
    so a timed retry it kept only in memory is scheduled again."""
    environment = helper_environment(fixture)
    queue = fixture.state / 'agent-status-reconciliation' / hashlib.sha256(b'socket\0w').hexdigest()
    marker = queue / 'pending-1'
    if queued:
        queue.mkdir(parents=True)
        marker.write_text(json.dumps({'type': 'pane_agent_status_changed', 'pane_id': 'worker-pane',
                                      'workspace_id': 'w', 'agent_status': 'idle'}))
    helper = start_helper(fixture, fixture.rt / 'namedrop', HELPERS[0], environment)
    try:
        migration = fixture.migration(timeout=10)
        out, err = migration.communicate(timeout=40)
        assert migration.returncode == 0 and b'migration completed' in out, (out, err)
        assert b'Restarted Namedrop helpers after the update: status worker (was PID %d).' % helper.pid in err, err
        assert helper.wait(timeout=5) == -signal.SIGTERM, helper.returncode
        fixture.verify_rows(fixture.target_schema)
        assert runtime.current(fixture.rt) == fixture.new
        # The restarted status worker runs the new runtime against the same queue.
        wait_for(lambda: (fixture.state.parent / 'herdr-called').exists(),
                 'The restarted status worker never ran')
        if queued:
            assert marker.exists(), 'A queued status event was lost'
        with runtime.command_gate(fixture.rt, timeout=5, grace=5):
            pass
    finally:
        stop_runtime_processes(fixture)


def fixed_helper_finishes(fixture, simulator):
    """A helper from a release whose helpers hold the gate only while they work
    is in the middle of a job, such as a paste into a pane. The update waits for
    it and never stops it."""
    fixed = fixture.release(simulator, dict(contracts(True)[0], helper_gate=1))
    assert fixed != fixture.old
    helper = start_helper(fixture, fixture.rt / fixed / 'namedrop', HELPERS[0], helper_environment(fixture))
    def end_job():
        # Closed stdin ends the simulated job; communicate() in teardown must
        # not flush it again, which Python before 3.14 does.
        helper.stdin.close()
        helper.stdin = None
    finish_job = threading.Timer(3, end_job)
    finish_job.start()
    try:
        migration = fixture.migration(timeout=10)
        out, err = migration.communicate(timeout=40)
        assert migration.returncode == 0 and b'migration completed' in out, (out, err)
        assert helper.wait(timeout=5) == 0, 'The update stopped a helper in the middle of its job'
        assert b'Restarted' not in err, err
        fixture.verify_rows(fixture.target_schema)
    finally:
        finish_job.cancel()


def foreign_holder(fixture):
    """A process with a helper's arguments that is not one of this runtime's
    executables is never stopped: the update waits, then names it."""
    # The simulator locks the commands.lock three directories above itself, so
    # this copy holds the real gate without being a retained release.
    stranger = fixture.rt / 'foreign' / 'copy' / 'namedrop'
    stranger.parent.mkdir(parents=True)
    shutil.copyfile(fixture.rt / fixture.old / 'namedrop', stranger)
    stranger.chmod(0o700)
    holder = start_helper(fixture, stranger, HELPERS[0], helper_environment(fixture))
    migration = fixture.migration(timeout=3)
    out, err = migration.communicate(timeout=20)
    assert migration.returncode != 0 and b'PID %d (namedrop hook agent-status-worker)' % holder.pid in err, (out, err)
    assert holder.poll() is None, 'The update stopped a process that is not a Namedrop helper'
    assert b'Restarted' not in err
    fixture.verify_rows(fixture.previous_schema)
    assert runtime.current(fixture.rt) == fixture.old


def interrupted_publication(fixture):
    (fixture.rt / 'migration.json').write_text(json.dumps({'previous': str(fixture.old), 'target': str(fixture.new)}))
    # Interrupt the actual two-step pointer publication before replace.
    (fixture.rt / 'next').symlink_to(fixture.new)
    runtime.recover_migration(fixture.rt)
    assert runtime.current(fixture.rt) == fixture.old
    assert not (fixture.rt / 'next').is_symlink()
    assert not (fixture.rt / 'migration.json').exists()
    fixture.verify_rows(fixture.previous_schema)
    migration = fixture.migration()
    out, err = migration.communicate(timeout=8)
    assert migration.returncode == 0, (out, err)
    fixture.verify_rows(fixture.target_schema)
    # Foreign publication entries are never removed by recovery.
    (fixture.rt / 'next').symlink_to('/foreign/runtime')
    try:
        runtime.switch(fixture.rt, fixture.new)
        raise AssertionError('Foreign publication entry accepted')
    except RuntimeError as error:
        assert 'foreign runtime publication' in str(error)
    assert os.readlink(fixture.rt / 'next') == '/foreign/runtime'


def orphaned_migration(fixture):
    # If the updater dies during the SQLite transaction, its migration child
    # must retain the exclusive lock until it exits. Waiting commands then
    # stop at the durable marker, ready for normal activation recovery.
    connection = sqlite3.connect(fixture.state / 'namedrop.sqlite3')
    connection.execute('BEGIN IMMEDIATE')
    try:
        migration = fixture.migration()
        child_pid = None
        # Launch arguments, not comm: Linux truncates comm to the file name.
        expected = f'{fixture.rt / fixture.new / "namedrop"} --migrate-runtime-state {fixture.state}'

        def migration_child():
            nonlocal child_pid
            output = subprocess.check_output(['/bin/ps', '-A', '-ww', '-o', 'pid=,ppid=,args='], text=True)
            for line in output.splitlines():
                parts = line.split(maxsplit=2)
                if len(parts) == 3 and parts[1] == str(migration.pid) and parts[2] == expected:
                    child_pid = int(parts[0])
                    return True
            return False

        wait_for(migration_child, 'Migration child was not observed')
        migration.kill()
        migration.wait(timeout=3)
        pending = fixture.command()
        time.sleep(.15)
        assert pending.poll() is None, 'Parent death released the migration lock before its child finished'
        connection.rollback()
        out, err = pending.communicate(timeout=6)
        assert pending.returncode != 0 and b'activation was interrupted' in err, (out, err)
        fixture.verify_rows(fixture.target_schema)
        runtime.recover_migration(fixture.rt)
        assert not (fixture.rt / 'migration.json').exists()
        assert runtime.current(fixture.rt) == fixture.new
        assert child_pid is not None
    finally:
        connection.close()


def interrupted(fixture, committed):
    fixture.mark_interrupted()
    direct = fixture.spawn([str(fixture.rt / fixture.new / 'namedrop'),
                            '--migrate-runtime-state', str(fixture.state)])
    out, err = direct.communicate(timeout=5)
    assert direct.returncode != 0 and b'inherited command gate' in err, (out, err)
    fixture.verify_rows(fixture.previous_schema)
    if committed:
        with runtime.lock(fixture.rt, 'commands.lock') as gate:
            runtime.migrate_selected(fixture.rt, fixture.new, gate)
    pending = fixture.command()
    out, err = pending.communicate(timeout=5)
    assert pending.returncode != 0 and b'activation was interrupted' in err, (out, err)
    fixture.verify_rows(fixture.target_schema if committed else fixture.previous_schema)
    runtime.recover_migration(fixture.rt)
    assert not (fixture.rt / 'migration.json').exists()
    assert runtime.current(fixture.rt) == (fixture.new if committed else fixture.old)
    fixture.verify_rows(fixture.target_schema if committed else fixture.previous_schema)
    if committed:
        pending = fixture.command()
        out, err = pending.communicate(timeout=5)
        assert pending.returncode == 0 and json.loads(out)['status'] == 'ok', (out, err)


def ungated_refused(fixture):
    """No Linux release predates the gate, so an ungated one is never drained."""
    old = fixture.spawn([str(fixture.rt / 'namedrop')], stdin=subprocess.PIPE)
    old.stdin.write(b'busy\n'); old.stdin.flush()
    assert old.stdout.readline() == b'busy\n'
    migration = fixture.migration()
    out, err = migration.communicate(timeout=8)
    assert migration.returncode != 0 and b'command gate' in err, (out, err)
    assert old.poll() is None, 'Updater stopped a running command'
    fixture.verify_rows(fixture.previous_schema)
    assert runtime.current(fixture.rt) == fixture.old
    assert not (fixture.rt / 'migration.json').exists()


def run(base, name, actual, simulator, gated, case, *args, previous_schema=3):
    fixture = Fixture(base / name, actual, simulator, gated, previous_schema)
    try:
        case(fixture, *args)
    finally:
        fixture.close()


def helper_identity():
    """Activation stops only these exact helper commands of its own state."""
    raw = (2).to_bytes(4, sys.byteorder) + b'/r/releases/abc/namedrop\0\0\0\0' \
        + b'/r/current/namedrop\0hook\0HERDR_SOCKET_PATH=/s.sock\0A=b=c\0\0ptr_munge=\0'
    argv, environment = runtime.parse_procargs2(raw)
    assert argv == ['/r/current/namedrop', 'hook'], argv
    assert environment == {'HERDR_SOCKET_PATH': '/s.sock', 'A': 'b=c'}, environment
    kind = runtime.helper_kind
    state = Path('/var/state')
    ours = {'HERDR_PLUGIN_STATE_DIR': '/var/state'}
    assert kind(['n', 'hook', 'agent-status-worker'], ours, state) == 'status worker'
    assert kind(['n', 'hook', 'agent-status-worker'], {'HERDR_PLUGIN_STATE_DIR': '/other'}, state) is None
    assert kind(['n', 'hook', 'agent-status-worker'], {}, state) is None
    assert kind(['n', '--deferred-worker', '/var/state', '/s.sock'], {}, state) == 'deferred worker'
    assert kind(['n', 'reminder-clock', '/var/state', '/s.sock'], {}, state) == 'reminder clock'
    for other in (['n', 'reminder-clock', '/other/state', '/s.sock'], ['n', 'hook', 'agent-status-changed'],
                  ['n', 'hook', 'agent-status-worker', 'extra'], ['n', '--deferred-execute', '/var/state', 's', 'k'],
                  ['n', 'ui', 'run', 'tour'], ['n', 'reply'], ['claude'], ['n']):
        assert kind(other, ours, state) is None, other


def stop_and_restart_guards(base):
    """Signals reach only the process that was identified, the busy message is
    built once when the wait ends, and every stopped helper restarts whatever
    fails on the way."""
    # The helper ignores SIGTERM and becomes another program before the
    # fallback: its PID no longer runs the helper, so no SIGKILL follows.
    changing = subprocess.Popen([sys.executable, '-c', 'import os, signal, time\n'
                                 'signal.signal(signal.SIGTERM, lambda *a: os.execv("/bin/sleep", ["sleep", "30"]))\n'
                                 'print("ready", flush=True)\n'
                                 'while True: time.sleep(1)'], stdout=subprocess.PIPE)
    try:
        assert changing.stdout.readline() == b'ready\n'
        found = runtime.process(changing.pid)
        helper = {'pid': changing.pid, 'kind': 'status worker', 'executable': found[0], 'argv': found[1],
                  'environment': found[2]}
        assert runtime.stop_helpers([helper], []) == [helper]
        # A SIGKILL takes a moment to show as an exit.
        time.sleep(.5)
        assert changing.poll() is None, 'SIGKILL reached a process that was no longer the helper'
        assert runtime.process(changing.pid)[1] == ['sleep', '30']
    finally:
        changing.kill()
        changing.wait()

    held = base / 'busy-gate'
    (held / 'releases').mkdir(parents=True)
    holder = open(held / 'commands.lock', 'w')
    fcntl.flock(holder, fcntl.LOCK_EX)
    built, message = [], runtime.busy_gate_message
    runtime.busy_gate_message = lambda path: built.append(path) or 'busy'
    try:
        for wait in (lambda: runtime.lock(held, 'commands.lock', timeout=.4),
                     lambda: runtime.command_gate(held, timeout=.4, grace=.1).__enter__()):
            built.clear()
            try:
                wait()
                raise AssertionError('took a held lock')
            except RuntimeError as error:
                assert str(error) == 'busy'
            assert len(built) == 1, f'the busy message was built {len(built)} times'
    finally:
        runtime.busy_gate_message = message

    names = ('gate_helpers', 'stop_helpers', 'restart_helpers')
    saved = {name: getattr(runtime, name) for name in names}
    restarted, calls = [], []
    stopped = [{'pid': 1, 'kind': 'status worker', 'argv': ['n'], 'environment': {}}]
    def helpers(rt):
        calls.append(rt)
        if len(calls) > 1:
            raise RuntimeError('inspection failed')
        return stopped
    runtime.gate_helpers, runtime.stop_helpers = helpers, lambda found, stopped: stopped.extend(found)
    runtime.restart_helpers = lambda rt, found: restarted.extend(found)
    try:
        runtime.command_gate(held, timeout=5, grace=.05).__enter__()
        raise AssertionError('took a held lock')
    except RuntimeError as error:
        assert str(error) == 'inspection failed'
    finally:
        for name, value in saved.items():
            setattr(runtime, name, value)
    assert restarted == stopped, 'a stopped helper was not restarted after an error'
    holder.close()

    # A fake helper whose restart fails: a warning, never an exception.
    popen, warned = subprocess.Popen, io.StringIO()
    subprocess.Popen = lambda *a, **k: (_ for _ in ()).throw(OSError('no launcher'))
    try:
        with contextlib.redirect_stderr(warned):
            runtime.restart_helpers(held, [{'pid': 7, 'kind': 'deferred worker', 'argv': ['n', 'x'],
                                            'environment': {}}])
    finally:
        subprocess.Popen = popen
    assert "Could not restart Namedrop's deferred worker (was PID 7): no launcher" in warned.getvalue()

    # Ctrl-C partway through stopping: a helper already signalled still restarts.
    two = [{'pid': 11, 'kind': 'status worker', 'argv': ['n'], 'environment': {}},
           {'pid': 12, 'kind': 'status worker', 'argv': ['n'], 'environment': {}}]
    saved = {name: getattr(runtime, name) for name in ('gate_helpers', 'signal_helper', 'restart_helpers')}
    restarted.clear()
    signalled = []
    def signal_once(helper, number):
        # SIGTERM has gone out when Ctrl-C arrives.
        signalled.append(helper)
        raise KeyboardInterrupt
    runtime.gate_helpers, runtime.signal_helper = (lambda rt: two), signal_once
    runtime.restart_helpers = lambda rt, found: restarted.extend(found)
    holder = open(held / 'commands.lock', 'w')
    fcntl.flock(holder, fcntl.LOCK_EX)
    try:
        runtime.command_gate(held, timeout=5, grace=.05).__enter__()
        raise AssertionError('took a held lock')
    except KeyboardInterrupt:
        pass
    finally:
        for name, value in saved.items():
            setattr(runtime, name, value)
        holder.close()
    assert signalled == [two[0]] and two[0] in restarted, 'a helper signalled before Ctrl-C was not restarted'

    # A wake that can't be queued still lets the worker restart.
    started, wake, popen, warned = [], runtime.queue_wake, subprocess.Popen, io.StringIO()
    runtime.queue_wake = lambda helper: (_ for _ in ()).throw(OSError('queue unwritable'))
    subprocess.Popen = lambda *a, **k: started.append(a)
    try:
        with contextlib.redirect_stderr(warned):
            runtime.restart_helpers(held, [{'pid': 13, 'kind': 'status worker', 'argv': ['n', 'hook', 'agent-status-worker'],
                                            'environment': {}}])
    finally:
        runtime.queue_wake, subprocess.Popen = wake, popen
    assert 'Could not queue a wake' in warned.getvalue()
    assert started, 'a failed wake kept the status worker from restarting'


def busy_gate_advice():
    """A blocked update names each holder by its subcommand words only: a flag's
    value can hold a message, so it never reaches the person's screen."""
    words = runtime.command_words
    assert words(['/r/releases/abc/namedrop', 'hook', 'agent-status-worker']) == 'namedrop hook agent-status-worker'
    assert words(['/r/namedrop', '--plugin-state', '/s', 'reply', '--herdr-socket', '/s.sock',
                  '--input-json', '{"source":"@lead secret words"}']) == 'namedrop reply'
    assert words(['/r/namedrop', '--input-json={"a":1}', 'send', 'Secret Text']) == 'namedrop send'
    assert words(['/r/namedrop', 'ui', 'run', 'tour']) == 'namedrop ui run tour'
    holders = {'worker': [(41, 'namedrop hook agent-status-worker', False)],
               'working': [(44, 'namedrop hook agent-status-worker', True)],
               'popup': [(42, 'namedrop ui run tour', True)],
               'both': [(41, 'namedrop hook agent-status-worker', False), (42, 'namedrop ui run tour', True)],
               'other': [(43, 'namedrop reply', True)],
               'wake': [(45, 'namedrop hook mailbox-wake', True)],
               'wake and worker': [(45, 'namedrop hook mailbox-wake', True),
                                   (44, 'namedrop hook agent-status-worker', True)],
               'none': []}
    found = runtime.gate_holders
    try:
        messages = {}
        for name, listed in holders.items():
            runtime.gate_holders = lambda path, listed=listed: listed
            messages[name] = runtime.busy_gate_message(Path('/unused'))
    finally:
        runtime.gate_holders = found
    # A status worker from before 1.7.0 holds the lock between jobs, and a
    # mailbox wake from before 1.12.0 holds it while it waits for its worker,
    # so only those are worth stopping by hand.
    assert 'kill 41' in messages['worker'] and 'status worker' in messages['worker'] and 'popup' not in messages['worker']
    assert 'kill' not in messages['working'] and 'PID 44' in messages['working'], messages['working']
    assert 'wait' in messages['working'], messages['working']
    assert 'popup' in messages['popup'] and 'kill' not in messages['popup']
    assert 'popup' in messages['both'] and 'kill 41' in messages['both'] and 'kill 42' not in messages['both']
    assert 'kill' not in messages['other'] and 'PID 43 (namedrop reply)' in messages['other'], messages['other']
    # A waiting mailbox wake may wait for hours on its worker, and stopping it
    # loses nothing; a worker in the middle of a job is still waited for.
    assert 'kill 45' in messages['wake'] and 'wait a moment' not in messages['wake'], messages['wake']
    both = messages['wake and worker']
    assert 'kill 45' in both and 'kill 44' not in both and 'wait a moment' in both, both
    assert 'popup' in messages['none']
    assert all('retry the update' in message for message in messages.values())


def main():
    busy_gate_advice()
    helper_identity()
    actual = Path(os.environ['NAMEDROP_TEST_BINARY']).resolve()
    with tempfile.TemporaryDirectory(prefix='namedrop-live-schema-') as directory:
        base = Path(directory)
        simulators = {gated: simulator(base, gated) for gated in (True, False)}
        fixed_simulator = simulator(base, True, 'fixed-command')
        stop_and_restart_guards(base)
        released_1_6_0 = {'runtime_protocol': 1, 'live_upgrade_epoch': 1, 'state_schema': 7,
                          'collaboration_protocol': 'collab/v1', 'command_gate': 1,
                          'live_migrate_from': [3, 4, 5, 6]}
        assert runtime.live_compatible(released_1_6_0, contracts(True)[1])
        for old, new in (contracts(True), contracts(False)):
            assert runtime.live_compatible(old, new)
            assert runtime.live_compatible(dict(new), new)
            for prior in (dict(old, state_schema=2), dict(old, state_schema=new['state_schema'] + 1),
                          dict(old, live_upgrade_epoch=2), dict(old, collaboration_protocol='unknown')):
                assert not runtime.live_compatible(prior, new)
            assert not runtime.live_compatible(old, dict(new, command_gate=0))
            assert not runtime.live_compatible(old, dict(new, live_migrate_from=[]))

        histories = {'gated': (True, 3), 'gated_schema8': (True, 8)}
        if sys.platform == 'darwin':
            histories['legacy_macos'] = (False, 3)
        for history, (gated, previous_schema) in histories.items():
            def case(name, check, *args):
                run(base, f'{history}-{name}', actual, simulators[gated], gated, check, *args,
                    previous_schema=previous_schema)
            case('success', gated_success if gated else legacy_success)
            case('timeout', timeout)
            if gated:
                case('stuck-helpers', stuck_helpers, True)
                case('stuck-helper-no-events', stuck_helpers, False)
                case('fixed-helper', fixed_helper_finishes, fixed_simulator)
                case('foreign-holder', foreign_holder)
            case('interrupted-publication', interrupted_publication)
            case('orphaned-migration', orphaned_migration)
            for committed in (False, True):
                case(f'interrupted-{committed}', interrupted, committed)
            print(f'LIVE_SCHEMA_{history.upper()}_OK')
        if sys.platform != 'darwin':
            run(base, 'ungated-refused', actual, simulators[False], False, ungated_refused)
            print('LIVE_SCHEMA_UNGATED_REFUSED_OK')
    print('LIVE_SCHEMA_PROCESS_AND_RECOVERY_OK')


if __name__ == '__main__':
    main()
