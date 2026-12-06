#!/usr/bin/env python3
"""Live bridge and popup contract on an isolated hcx core and app."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import queue
import shutil
import signal
import sys
import subprocess
import tempfile
import threading
import time

REPO = Path(__file__).resolve().parents[1]
BINARY = Path(os.environ.get('NAMEDROP_TEST_BINARY', REPO / 'target/debug/namedrop')).resolve()
ROOT = Path(os.environ.get('ND_HC_ROOT') or tempfile.mkdtemp(prefix='nde-', dir='/tmp')).resolve()
if not str(ROOT).startswith('/private/tmp/'):
    raise SystemExit('ND_HC_ROOT must be a dedicated scratch root under /tmp')
os.environ['ND_HC_ROOT'] = str(ROOT)
spec = importlib.util.spec_from_file_location('hc_probe', REPO / 'experimental/hc/spike/probe.py')
probe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(probe)
ENV = dict(ND_HC_ROOT=str(ROOT), ND_HC_SESSION=probe.SESSION, PATH='/usr/bin:/bin')
HCX = str(REPO / 'experimental/hc/spike/hcx')
ROOT.mkdir(parents=True, exist_ok=True)
sys.stdout.reconfigure(line_buffering=True)
if not (ROOT / 'bin/herdr-core').exists():
    subprocess.run(['python3', '-B', str(REPO / 'experimental/hc/spike/probe.py'), 'setup'], env={**os.environ, **ENV}, check=True)


def hcx(*args, check=True, timeout=40):
    result = subprocess.run([HCX, *map(str, args)], env=ENV, capture_output=True, text=True, timeout=timeout)
    if check and result.returncode:
        raise AssertionError((args, result.returncode, result.stdout, result.stderr))
    return result


def app(command, **params):
    result = hcx('--app', 'do', command, json.dumps(params))
    return json.loads(result.stdout)


def wait(fetch, predicate, label, timeout=30):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            last = fetch()
            if predicate(last):
                return last
        except (OSError, RuntimeError, AssertionError, json.JSONDecodeError) as error:
            last = str(error)
        time.sleep(.1)
    raise AssertionError((label, last))


def bridge_check(result):
    payload = json.loads(result.stdout)
    def visit(value):
        if isinstance(value, dict):
            if value.get('code') == 'ND-HC-007':
                return value
            for child in value.values():
                found = visit(child)
                if found:
                    return found
        elif isinstance(value, list):
            for child in value:
                found = visit(child)
                if found:
                    return found
    found = visit(payload)
    assert found, payload
    return found


def cua(tool, params):
    result = subprocess.run(['cua-driver', tool, json.dumps(params)], capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, (tool, result.returncode, result.stderr)
    reply = json.loads(result.stdout)
    (ROOT / ('cua-' + tool + '.json')).write_text(json.dumps(reply, indent=2))
    return reply.get('structuredContent', reply)


def dismiss_with_x(pid):
    windows = cua('list_windows', {'pid': pid})
    if isinstance(windows, dict):
        windows = windows.get('windows', [])
    windows = [window for window in windows if window.get('title') == 'Herdr' and window['bounds']['height'] > 100]
    assert len(windows) == 1, windows
    window = windows[0]
    target = {'pid': pid, 'window_id': window['window_id']}
    snapshot = cua('get_window_state', {**target, 'screenshot_out_file': str(ROOT / 'popup-cua.png')})
    matches = [element for element in snapshot.get('elements', []) if element.get('label') in ['✕', 'Close', 'Close overlay']]
    if len(matches) == 1:
        cua('click', {**target, 'element_token': matches[0]['element_token']})
    else:
        assert snapshot['screenshot_frame_valid'], snapshot
        # The pinned app's 80% peek has a 34-point header and its close button 26 points from the right.
        width, height = snapshot['window_bounds']['width'], snapshot['window_bounds']['height']
        x = (.9 * width - 26) * snapshot['screenshot_width'] / width
        y = (.1 * height + 17) * snapshot['screenshot_height'] / height
        cua('click', {**target, 'x': x, 'y': y, 'debug_image_out': str(ROOT / 'popup-x-click.png')})
    cua('get_window_state', {**target, 'screenshot_out_file': str(ROOT / 'popup-dismissed-cua.png')})


received = queue.Queue()
observed = []


def event(kind, after=0, predicate=lambda payload: True):
    def find():
        while True:
            try:
                observed.append(received.get_nowait())
            except queue.Empty:
                break
        for item in observed[after:]:
            if isinstance(item, dict) and kind in item and predicate(item[kind]):
                return item
    return wait(find, bool, kind)


def read_events(process):
    for line in process.stdout:
        try:
            received.put(json.loads(line))
        except ValueError:
            received.put({'non_json': line})


bridge = app_process = rpc = raw_events = None
frozen_core = startup_bridge = None
recorder = probe.Recorder(ROOT / 'rpc-live.jsonl')
log = (ROOT / 'app.log').open('w')
try:
    hcx('server', 'status')
    rpc = probe.Rpc(recorder)
    raw_events = probe.Events(recorder, {})
    endpoint = 'hc:' + rpc.ok('server.status')['core']['id']
    state = ROOT / 'namedrop'
    module = ROOT / 'app-home/mods/namedrop'
    shutil.copytree(REPO / 'integrations/herdr-app/mods/namedrop', module, dirs_exist_ok=True)
    (module / 'config.json').write_text(json.dumps({'namedrop': str(BINARY)}))
    app_process = subprocess.Popen([HCX, '--app'], env=ENV, stdout=log, stderr=log, start_new_session=True)
    wait(lambda: hcx('--app', 'status', check=False).returncode, lambda rc: rc == 0, 'scratch app ready', 60)
    first = app('space.new', name='bridge-test', folder=str(ROOT / 'work'), tab='one')
    second = app('tab.new', space=first['space'], name='two', folder=str(ROOT / 'work'))
    args = [str(BINARY), '--plugin-state', str(state), '--endpoint', endpoint]
    resolved = probe.socket_path()
    startup_args = [str(BINARY), '--plugin-state', str(ROOT / 'ensure-state'), '--endpoint', endpoint]
    explicit_env = ['/usr/bin/env', 'HC_SOCKET=' + str(ROOT / 'wrong.sock'), 'HC_TERMINAL_SOCKET=' + resolved]
    hcx('--exec', *explicit_env, *startup_args, 'hc', 'ensure')
    digest = hashlib.sha256(endpoint.encode()).hexdigest()
    startup_file = ROOT / 'ensure-state/hc-bridge' / (digest + '.json')
    startup_bridge = json.loads(startup_file.read_text())['pid']
    initial_check = bridge_check(hcx('--exec', *explicit_env, *startup_args, '--space', first['space'], 'doctor', check=False))
    assert initial_check['severity'] == 'info', initial_check
    (ROOT / 'doctor-startup.json').write_text(json.dumps(initial_check, indent=2))
    os.kill(startup_bridge, signal.SIGTERM)
    wait(startup_file.exists, lambda exists: not exists, 'startup bridge exits')
    startup_bridge = None
    print('PASS ensure uses HC_TERMINAL_SOCKET despite wrong HC_SOCKET; immediate Doctor reports bridge alive')
    bridge = subprocess.Popen([HCX, '--exec', *args, 'hc', 'bridge'], env=ENV, stdout=subprocess.PIPE, stderr=(ROOT / 'bridge.err').open('w'), text=True)
    threading.Thread(target=read_events, args=(bridge,), daemon=True).start()
    event('resync', predicate=lambda payload: payload == first['space'])

    doc = rpc.ok('doc.get', {'name': 'herdr-app'})
    space = next(space for space in doc['value']['spaces'] if space['id'] == first['space'])
    one, two = (next(tab for tab in space['tabs'] if tab['id'] == item['tab']) for item in [first, second])
    node = one['root']['children'].pop(0)
    two['root']['children'].append(node)
    rpc.ok('doc.set', {'name': 'herdr-app', 'version': doc['version'], 'value': doc['value']})
    rpc.ok('terminal.label', {'terminal': first['terminal'], 'labels': {'herdr.tab': second['tab']}})
    event('pane_moved', predicate=lambda payload: payload['from']['pane'] == first['terminal'] and payload['to']['tab'] == second['tab'])
    wait(lambda: json.loads(hcx('--app', 'ls').stdout),
         lambda layout: any(tab['id'] == second['tab'] and any(pane.get('terminal') == first['terminal'] for pane in tab.get('terminals', []))
                            for space in layout['spaces'] for tab in space['tabs']), 'app observed pane move')
    print('PASS pane moved between tabs from label membership')

    after = len(observed)
    app('terminal.park', terminal=first['terminal'])
    event('resync', after, lambda payload: payload == first['space'])
    parked = rpc.ok('terminal.get', {'terminal': first['terminal']})
    assert parked['state'] == 'live' and 'herdr.space' not in parked['labels'], parked
    print('PASS parked terminal stays live and leaves its space')

    app('tab.close', id=second['tab'], confirmed=True)
    event('tab_closed', predicate=lambda payload: payload['tab'] == second['tab'])
    print('PASS tab close reaches lifecycle event stream')

    before = rpc.ok('server.status')['core']['id']
    after = len(observed)
    try:
        rpc.call('server.restart', {})
    except (OSError, RuntimeError):
        pass
    rpc.close()
    def reconnected():
        candidate = probe.Rpc(recorder)
        try:
            status = candidate.ok('server.status')
            assert status['core']['id'] == before
            return candidate
        except Exception:
            candidate.close()
            raise
    rpc = wait(reconnected, bool, 'core restarted with same id')
    event('resync', after, lambda payload: payload == first['space'])
    print('PASS EOF reconnect with same core id and reset sequence resyncs')

    target = wait(lambda: app('tab.new', space=first['space'], name='popup', folder=str(ROOT / 'work')), bool, 'app reconnected after core restart')
    app('mod.open', name='namedrop')
    wait(lambda: app('namedrop.ping'), lambda reply: reply.get('ok'), 'Namedrop mod ready')
    local_cli = ROOT / 'home/.local/bin/herdr-app'
    local_cli.parent.mkdir(parents=True, exist_ok=True)
    local_cli.unlink(missing_ok=True)
    local_cli.symlink_to(ROOT / 'Herdr.app/Contents/MacOS/Herdr')
    action_env = dict(line.split('=', 1) for line in hcx('--env').stdout.splitlines() if '=' in line)
    assert 'HERDR_APP_BIN_PATH' not in action_env, action_env
    assert str(local_cli.parent) not in action_env['PATH'].split(os.pathsep), action_env['PATH']
    (ROOT / 'app-lookup.json').write_text(json.dumps({'override': action_env.get('HERDR_APP_BIN_PATH'), 'PATH': action_env['PATH'], 'fallback': str(local_cli)}, indent=2))
    before_popup = json.loads(hcx('--app', 'status').stdout)
    process_evidence = []

    def popup_processes():
        output = subprocess.run(['/bin/ps', '-axo', 'pid=,command='], capture_output=True, text=True, check=True).stdout
        return [line.strip() for line in output.splitlines() if str(BINARY) in line and endpoint in line and ' ui run ' in line]

    def open_popup():
        hcx('--exec', *args, 'hc', 'action', 'doctor', '--terminal', target['terminal'])
        terminals = rpc.ok('terminal.list', {'all': False})['terminals']
        popups = [terminal for terminal in terminals if terminal.get('argv', [])[-3:] == ['ui', 'run', 'doctor']]
        popup = popups[-1]
        assert popup.get('parent') is None, popup
        assert popup['labels']['namedrop.popup'] == 'true', popup
        status = json.loads(hcx('--app', 'status').stdout)
        assert status['overlays'].count('layout') > before_popup['overlays'].count('layout'), status
        rendered = wait(lambda: rpc.ok('terminal.read', {'terminal': popup['address']})['text'],
                        lambda text: 'Doctor' in text or 'doctor' in text, 'Doctor popup rendered')
        assert any(str(popup['pid']) == line.split()[0] for line in popup_processes()), popup
        return popup, rendered

    def retired(popup, label):
        wait(lambda: rpc.ok('terminal.list', {'all': True})['terminals'],
             lambda terminals: all(terminal['address'] != popup['address'] for terminal in terminals), label + ' removes record')
        def exists():
            try:
                os.kill(popup['pid'], 0)
                return True
            except ProcessLookupError:
                return False
        wait(exists, lambda live: not live, label + ' ends process')
        process_evidence.append({'case': label, 'terminal': popup['address'], 'pid': popup['pid'], 'record_removed': True,
                                 'pid_alive': False, 'remaining_popup_processes': popup_processes()})
        (ROOT / 'popup-processes.json').write_text(json.dumps(process_evidence, indent=2))

    popup, rendered = open_popup()
    (ROOT / 'popup-screen.txt').write_text(rendered)
    (ROOT / 'popup-status.json').write_text(hcx('--app', 'status').stdout)
    hcx('--app', 'shot', str(ROOT / 'popup.png'))
    print('PASS popup opens without HERDR_APP_BIN_PATH and with ~/.local/bin off PATH')
    dismiss_with_x(app_process.pid)
    retired(popup, 'real X click')
    closed = json.loads(hcx('--app', 'status').stdout)
    assert closed['overlays'].count('layout') == before_popup['overlays'].count('layout'), closed
    assert popup_processes() == [], popup_processes()
    print('PASS real X click removes popup record and leaves no namedrop ui run process')

    popup, _ = open_popup()
    app('overlay.close', id='terminal-peek')
    retired(popup, 'overlay.close')
    assert popup_processes() == [], popup_processes()
    print('PASS overlay.close removes popup record and process')

    popup, _ = open_popup()
    app('terminal.peek', terminal=target['terminal'])
    retired(popup, 'second terminal.peek')
    assert rpc.ok('terminal.get', {'terminal': target['terminal']})['state'] == 'live'
    assert popup_processes() == [], popup_processes()
    app('overlay.close', id='terminal-peek')
    print('PASS second terminal.peek retires popup and preserves the ordinary terminal')

    popup, _ = open_popup()
    rpc.ok('terminal.keys', {'terminal': popup['address'], 'keys': ['esc']})
    retired(popup, 'normal Escape exit')
    app('overlay.close', id='terminal-peek')
    assert popup_processes() == [], popup_processes()
    print('PASS rm:true removes a normally finished popup')
    app('namedrop.toast:' + json.dumps({'title': 'Lane E reply toast', 'body': 'Bridge live check'}))
    wait(lambda: json.loads(hcx('--app', 'status').stdout), lambda reply: 'toast' in reply['overlays'], 'reply toast shown')
    hcx('--app', 'shot', str(ROOT / 'toast.png'))
    print('PASS reply toast reaches the shown Namedrop mod command surface')
    heartbeat = ROOT / 'namedrop/hc-bridge' / (digest + '.json')
    wait(lambda: json.loads(heartbeat.read_text()), lambda value: value['connected'], 'bridge heartbeat')
    frozen_core = rpc.ok('server.status')['pid']
    os.kill(frozen_core, signal.SIGSTOP)
    before_hang = heartbeat.stat().st_mtime_ns
    time.sleep(2)
    assert heartbeat.stat().st_mtime_ns == before_hang, 'local timeout rewrote the core heartbeat'
    wait(heartbeat.exists, lambda exists: not exists, 'hung core expires bridge heartbeat', timeout=40)
    hung_check = bridge_check(hcx('--exec', *args, '--space', first['space'], 'doctor', check=False))
    assert hung_check['severity'] == 'notice', hung_check
    (ROOT / 'doctor-hung-core.json').write_text(json.dumps(hung_check, indent=2))
    os.kill(frozen_core, signal.SIGCONT)
    frozen_core = None
    print('PASS stopped core expires liveness; local read timeouts do not refresh it; Doctor reports ND-HC-007 notice')
    (ROOT / 'bridge-events.json').write_text(json.dumps(observed, indent=2))
    assert bridge.poll() is None, (bridge.returncode, (ROOT / 'bridge.err').read_text())
    print(f'EVIDENCE {ROOT}')
finally:
    if frozen_core is not None:
        os.kill(frozen_core, signal.SIGCONT)
    if startup_bridge is not None:
        try:
            os.kill(startup_bridge, signal.SIGTERM)
        except ProcessLookupError:
            pass
    (ROOT / 'bridge-events.json').write_text(json.dumps(observed, indent=2))
    if bridge is not None and bridge.poll() is None:
        bridge.terminate()
        bridge.wait(timeout=10)
    if app_process is not None:
        hcx('--app', 'do', 'app.quit', '{}', check=False)
        try:
            app_process.wait(timeout=15)
        except subprocess.TimeoutExpired:
            app_process.terminate()
            app_process.wait(timeout=10)
    if rpc is not None:
        rpc.close()
    if raw_events is not None:
        raw_events.close()
    recorder.save()
    hcx('server', 'stop', check=False)
    log.close()
    claude = Path.home() / '.local/bin/claude'
    link = os.readlink(claude)
    assert str((claude.parent / link).resolve()).startswith(str(Path.home() / '.local/share/claude/')), link
    print('PASS real Claude launcher still points under ~/.local/share/claude/')
