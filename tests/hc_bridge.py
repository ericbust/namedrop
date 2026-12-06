#!/usr/bin/env python3
"""Live bridge and popup contract on an isolated hcx core and app."""
import importlib.util
import json
import os
from pathlib import Path
import queue
import shutil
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
    before_popup = json.loads(hcx('--app', 'status').stdout)
    result = hcx('--exec', '/usr/bin/env', 'HERDR_APP_BIN_PATH=' + str(ROOT / 'Herdr.app/Contents/MacOS/Herdr'), *args, 'hc', 'action', 'doctor', '--terminal', target['terminal'])
    assert result.returncode == 0, result
    terminals = rpc.ok('terminal.list', {'all': False})['terminals']
    popups = [terminal for terminal in terminals if terminal.get('argv', [])[-3:] == ['ui', 'run', 'doctor']]
    assert len(popups) == 1, terminals
    popup = popups[0]
    assert popup.get('parent') is None, popup
    status = json.loads(hcx('--app', 'status').stdout)
    (ROOT / 'popup-status.json').write_text(json.dumps(status, indent=2))
    assert status['overlays'].count('layout') > before_popup['overlays'].count('layout'), status
    rendered = wait(lambda: rpc.ok('terminal.read', {'terminal': popup['address']})['text'], lambda text: 'Doctor' in text or 'doctor' in text, 'Doctor popup rendered')
    (ROOT / 'popup-screen.txt').write_text(rendered)
    hcx('--app', 'shot', str(ROOT / 'popup.png'))
    rpc.ok('terminal.keys', {'terminal': popup['address'], 'keys': ['esc']})
    wait(lambda: rpc.ok('terminal.get', {'terminal': popup['address']})['state'], lambda state: state == 'finished', 'popup closes after Esc')
    app('overlay.close')
    closed = json.loads(hcx('--app', 'status').stdout)
    assert closed['overlays'].count('layout') == before_popup['overlays'].count('layout'), closed
    print('PASS Namedrop Doctor TUI shows as overlay and closes')
    app('mod.open', name='namedrop')
    wait(lambda: app('namedrop.ping'), lambda reply: reply.get('ok'), 'Namedrop mod ready')
    app('namedrop.toast:' + json.dumps({'title': 'Lane E reply toast', 'body': 'Bridge live check'}))
    wait(lambda: json.loads(hcx('--app', 'status').stdout), lambda reply: 'toast' in reply['overlays'], 'reply toast shown')
    hcx('--app', 'shot', str(ROOT / 'toast.png'))
    print('PASS reply toast reaches the shown Namedrop mod command surface')
    (ROOT / 'bridge-events.json').write_text(json.dumps(observed, indent=2))
    assert bridge.poll() is None, (bridge.returncode, (ROOT / 'bridge.err').read_text())
    print(f'EVIDENCE {ROOT}')
finally:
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
