"""Herdr app live lane, installed archive plus real personal-account agents."""
import sys
sys.dont_write_bytecode = True

import datetime
import contextlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import subprocess
import time
import traceback

sys.path.insert(0, str(Path(__file__).resolve().parent))
import agy
import hc_lane
import livetest
import testbed

Lane = hc_lane.Lane
require, wait = hc_lane.require, hc_lane.wait

# This settings hook observes input only. Product hooks stay in their plugin.
HOOK_RECORDER = '''import json, pathlib, sys
root = pathlib.Path(sys.argv[1])
raw = sys.stdin.read()
record = {'input': json.loads(raw)}
with (root / 'claude-hooks.jsonl').open('a') as log:
    log.write(json.dumps(record) + '\\n')
'''

# The shared table answers trust dialogs in other lanes. Here trust must have
# been seeded, and no key may accept a fallback dialog.
CLAUDE_SCREENS = (livetest.Screen('claude', 'folder-trust',
    r'Quick safety check|This folder configures hooks|Yes, I trust this folder|No, exit',
    (), livetest.FATAL, None,
    'FATAL: Claude folder trust appeared despite scratch trust seeding; inspect claude/.claude.json'),
    *[row for row in livetest.screens_for('claude') if row.name != 'folder-trust'])

# At 18 columns Codex clips the title's final w, but keeps the review menu.
CODEX_SCREENS = tuple(row._replace(
    pattern=row.pattern + r'|› ?1\. Review hooks 2\. Trust all and continue')
    if row.name == 'hooks-review' else row for row in livetest.screens_for('codex'))

AGENT_SIZE = {'cols': 120, 'rows': 40}


def classify(text, rows):
    lines = text.splitlines()
    collapsed = ' '.join(text.split())
    compact = ''.join(text.split())
    # Anchored rows describe a composer or shell line, not the whole screen.
    return next((row for row in rows if any(re.search(row.pattern, line) for line in lines)
                 or (not row.pattern.startswith('^') and (
                     re.search(row.pattern, collapsed)
                     or re.search(re.sub(r' +\??', '', row.pattern), compact)))), None)


def load_test(name, repo):
    spec = importlib.util.spec_from_file_location(name, repo / 'tests' / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def records(lane):
    path = lane.root / 'claude-hooks.jsonl'
    return list(livetest.json_lines(path.read_text().splitlines())) if path.exists() else []


def screen(lane, address):
    return lane.rpc.ok('terminal.read', {'terminal': address, 'lines': 0})['text']


def terminal(lane, alias):
    pane = lane.rpc.ok('terminal.get', {'terminal': lane.state['terminals'][alias]})
    if alias in testbed.AGENTS:
        cols, rows = pane.get('cols'), pane.get('rows')
        require(isinstance(cols, int) and isinstance(rows, int)
                and cols >= AGENT_SIZE['cols'] and rows >= AGENT_SIZE['rows'],
                f'{alias} terminal {pane["address"]} is {cols}x{rows}; requires at least 120 cols x 40 rows; '
                f'inspect the scratch app layout at {lane.root}/app-home/layouts/hc-testbed.json')
        with (lane.root / 'agent-sizes.jsonl').open('a') as log:
            log.write(json.dumps({'agent': alias, 'terminal': pane['address'], 'cols': cols,
                                  'rows': rows, 'observed_at': time.time()}) + '\n')
    return pane


def status(lane, alias):
    return (terminal(lane, alias).get('status') or {}).get('state')


def send(lane, alias, text):
    pane = terminal(lane, alias)
    state = (pane.get('status') or {}).get('state')
    require(pane.get('reported') and state in ('idle', 'done'), f'{alias} is not ready: {pane}')
    # Test-driver input is a person's prompt. Product delivery has its own safe
    # idle/done gate, exercised by the mentions, not replaced here.
    watch_agy(lane, livetest.ScreenWatch())
    return lane.rpc.ok('terminal.send', {'terminal': pane['address'], 'text': text})


def first_run(lane, agent, timeout=120):
    address = lane.state['terminals'][agent]
    answered = set()
    screens = livetest.ScreenWatch()
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        pane = terminal(lane, agent)
        text = screen(lane, address)
        (lane.root / (agent + '-startup.txt')).write_text(text)
        failed = next((line for line in text.splitlines() if re.search(r'hook failed', line, re.I)), None)
        require(failed is None, f'{agent} startup: {failed}; see {lane.root}/{agent}-startup.txt')
        row = (screens.classify(text, livetest.screens_for('agy')) if agent == 'agy' else
               classify(text, CLAUDE_SCREENS if agent == 'claude' else CODEX_SCREENS))
        if row and row.outcome in (livetest.FATAL, livetest.EXITED):
            raise RuntimeError(f'{agent}: {row.message}\n{text}')
        require(pane['state'] == 'live', f'{agent} exited during startup: {text}')
        if row and row.outcome == livetest.ANSWER and row.name not in answered:
            for key in row.keys:
                lane.rpc.ok('terminal.keys', {'terminal': address,
                    'keys': [{'c-c': 'ctrl+c', 'esc': 'escape'}.get(key, key)]})
                time.sleep(.4)
            answered.add(row.name)
            time.sleep(1)
            if row.after == livetest.RESTART_CODEX:
                return sorted(answered)
            continue
        if agent == 'agy' and (not row or row.outcome != livetest.READY):
            time.sleep(.5)
            continue
        if pane.get('reported') and (pane.get('status') or {}).get('state') in ('idle', 'done'):
            if agent != 'claude' or any(r['input'].get('hook_event_name') == 'SessionStart' for r in records(lane)):
                return sorted(answered)
        time.sleep(.5)
    raise RuntimeError(f'{agent} startup did not finish in {timeout}s; see {lane.root}/{agent}-startup.txt')


def claude_environment(lane):
    """Use the shared token wrapper with the lane's HOME and scratch config."""
    lane.validate()
    profile = lane.profile
    auth = testbed.claude_auth(profile.login)
    require(auth == 'token', 'hc requires the testbed Claude token')
    program = hc_lane.REAL_HOME / '.local/bin/claude'
    require(program.is_file(), 'missing Claude Code executable ' + str(program))
    (profile.dir / 'bin').mkdir(exist_ok=True)
    testbed.link_tools(profile.dir / 'bin', {'claude': profile.claude_wrapper(str(program))})
    environment = lane.environment()
    environment.update(HOME=str(lane.root / 'home'), DISABLE_AUTOUPDATER='1',
        PATH=str(profile.dir / 'bin') + os.pathsep + environment['PATH'],
        NAMEDROP_ENDPOINT=lane.endpoint, NAMEDROP_SPACE_ID=lane.state['space'])
    wrapper = profile.dir / 'bin/claude'
    version = lane.run([wrapper, '--version'], env=environment, log='claude-version').stdout.strip().split()[0]
    config = lane.root / 'claude'
    skills = config / 'skills'
    installed = lane.root / 'home/.claude/skills'
    if not skills.exists():
        skills.symlink_to(installed, target_is_directory=True)
    require(skills.resolve() == installed.resolve(), 'Claude skills escape the scratch archive install')
    livetest.write_json(config / '.claude.json', lambda state:
        livetest.claude_state_seed(state, str((lane.root / 'work').resolve()), version))
    recorder = config / 'hook-recorder.py'
    recorder.write_text(HOOK_RECORDER)
    plugin = installed / 'namedrop'
    require(plugin.resolve().is_relative_to(lane.root), 'Claude plugin escapes the scratch archive install')
    manifest = json.loads((plugin / 'hooks/hooks.json').read_text())
    descriptor = json.loads((plugin / '.claude-plugin/plugin.json').read_text())
    require(descriptor['name'] == 'namedrop', 'installed Claude plugin is not Namedrop')
    marketplace = config / 'plugins/marketplaces/namedrop'
    (marketplace / '.claude-plugin').mkdir(parents=True, exist_ok=True)
    source = marketplace / 'namedrop'
    if not source.exists():
        source.symlink_to(plugin, target_is_directory=True)
    require(source.resolve() == plugin.resolve(), 'Claude marketplace points at another plugin')
    livetest.write_json(marketplace / '.claude-plugin/marketplace.json', lambda _: {
        'name': 'namedrop', 'owner': {'name': 'Namedrop'},
        'plugins': [{'name': 'namedrop', 'source': './namedrop', 'version': descriptor['version']}]})
    livetest.write_json(config / 'plugins/known_marketplaces.json', lambda registry: dict(registry,
        namedrop={'source': {'source': 'directory', 'path': str(marketplace)},
                  'installLocation': str(marketplace), 'autoUpdate': False,
                  'lastUpdated': datetime.datetime.now(datetime.timezone.utc).isoformat()}))
    # Register the archive's directory directly; do not copy or rewrite its hooks.
    livetest.write_json(config / 'plugins/installed_plugins.json', lambda registry: dict(registry,
        version=2, plugins=dict(registry.get('plugins', {}), **{'namedrop@namedrop': [{
            'scope': 'user', 'installPath': str(plugin), 'version': descriptor['version']}]})))
    command = shlex.join([sys.executable, '-B', str(recorder), str(lane.root)])
    hooks = {event: [{'hooks': [{'type': 'command', 'command': command, 'timeout': 5}]}]
             for event in manifest['hooks']}
    livetest.write_json(config / 'settings.json', lambda settings:
        dict(livetest.claude_settings_seed(settings), promptSuggestionEnabled=False, hooks=hooks,
             enabledPlugins=dict(settings.get('enabledPlugins', {}), **{'namedrop@namedrop': True})))
    profile.check_claude_account(auth, env=environment)
    (lane.root / 'claude-isolation.json').write_text(json.dumps({
        'HOME': environment['HOME'], 'CLAUDE_CONFIG_DIR': str(config), 'wrapper': str(wrapper),
        'account': profile.state['claude_account'], 'trust': str(config / '.claude.json'),
        'recorder_hooks': str(config / 'settings.json'), 'plugin_hooks': str(plugin / 'hooks/hooks.json'),
        'enabled_plugin': 'namedrop@namedrop', 'plugin_registry': str(config / 'plugins/installed_plugins.json'),
        'hook_outputs': str(config / 'projects')}, indent=2))
    return environment


def codex_environment(lane):
    """The personal wrapper selects its real account directory from scratch HOME.

    Its single login-file link supplies personal billing; the plugin cache,
    config, hook trust and SQLite home all remain inside the lane.
    """
    lane.validate()
    home = lane.root / 'home'
    personal = lane.codex_home
    executable = home / '.local/bin/codex'
    auth = personal / 'auth.json'
    source = hc_lane.REAL_HOME / '.config/agent-accounts/codex-personal/auth.json'
    require(source.is_file(), 'codex-personal has no login file; sign in to that account first')
    require(personal.is_dir() and not personal.is_symlink(), 'Codex account home must be a real directory; use --fresh')
    if auth.is_symlink():
        require(os.readlink(auth) == str(source), 'unexpected Codex auth link: ' + str(auth))
    else:
        require(not auth.exists(), 'refusing to replace Codex auth file: ' + str(auth))
        auth.symlink_to(source)
    executable.parent.mkdir(parents=True, exist_ok=True)
    require(not executable.is_symlink(), 'Codex launcher must be a scratch file; use --fresh')
    target = lane.codex_executable
    require(target.is_file() and os.access(target, os.X_OK), 'installed Codex executable is unavailable')
    testbed.write_if_changed(executable, '#!/bin/sh\nexec ' + shlex.quote(str(target)) + ' "$@"\n')
    executable.chmod(0o700)
    environment = lane.environment()
    environment.update(HOME=str(home), DISABLE_AUTOUPDATER='1',
                       NAMEDROP_ENDPOINT=lane.endpoint, NAMEDROP_SPACE_ID=lane.state['space'])
    require((home / '.codex').resolve().is_relative_to(lane.root), 'Codex SQLite home escapes root')
    config = personal / 'config.toml'
    testbed.ensure_codex_settings(config)
    testbed.write_if_changed(config, livetest.codex_trust_seed(
        config.read_text() if config.exists() else '', str((lane.root / 'work').resolve())))
    (lane.root / 'codex-isolation.json').write_text(json.dumps({
        'HOME': str(home), 'wrapper': str(hc_lane.REAL_HOME / '.local/bin/codex-personal'),
        'CODEX_HOME_selected_by_wrapper': str(personal), 'resolved_codex_home': str(personal.resolve()),
        'CODEX_SQLITE_HOME_selected_by_wrapper': str(home / '.codex'),
        'plugin_cache': str(personal / 'plugins'), 'hook_trust': str(personal),
        'sessions': str(personal / 'sessions'), 'config': str(config),
        'login_link_target': str(source), 'executable': str(executable),
        'installed_executable': str(target)}, indent=2))
    lane.validate_home()
    return environment


def agents(lane):
    return testbed.chosen_agents(None, lane.state.get('agents'))


def select_agents(state, requested=None, *, fresh=False, testing=False):
    selected = testbed.chosen_agents(requested, state.get('agents'))
    if testing:
        require(set(testbed.DEFAULT_AGENTS).issubset(selected),
                'test needs claude,codex; add agy with --agents claude,codex,agy')
    if not fresh and state.get('hc_installed') and 'agy' in selected:
        require('agy' in state.get('agents', ()), 'adding agy to an existing hc install requires --fresh --yes')
    if not fresh and state.get('terminals'):
        require(set(selected) == set(testbed.chosen_agents(None, state.get('agents'))), 'stop the hc profile before changing agents')
    return selected


def agy_source(lane, *, fresh=False):
    source = agy.auth_dir(testbed.testbed_home())
    previous = lane.state.get('agy_auth_dir')
    require(fresh or not previous or previous == str(source),
            'agy auth directory changed; use --fresh to select another login')
    return source


def agy_environment(lane):
    lane.validate()
    home = lane.root / 'home'
    source = agy_source(lane)
    located = lane.agy_executable or testbed.real_tool('agy', os.environ.get('PATH', ''))
    require(located is not None, 'missing agy executable on PATH')
    program = Path(located).resolve()
    require(program.is_file() and os.access(program, os.X_OK), 'missing agy executable')
    require(not program.is_relative_to((hc_lane.REAL_HOME / '.gemini').resolve()), 'agy executable is inside real ~/.gemini')
    agy.seed(home, lane.root / 'work', source)
    wrapper = home / '.local/bin/agy'
    wrapper.parent.mkdir(parents=True, exist_ok=True)
    require(not wrapper.is_symlink(), 'agy launcher must be a scratch file')
    testbed.write_if_changed(wrapper, agy.wrapper(home, str(program)))
    wrapper.chmod(0o700)
    lane.agy_executable = program
    lane.state['agy_auth_dir'] = str(source)
    lane.profile.save()
    (lane.root / 'agy-isolation.json').write_text(json.dumps({
        'HOME': str(home), 'installed_executable': str(program), 'wrapper': str(wrapper),
        'auth_dir': str(source), 'SSH': agy.SSH}, indent=2))
    environment = lane.environment()
    environment.update(agy.ENV, HOME=str(home), DISABLE_AUTOUPDATER='1',
        PATH=str(wrapper.parent) + os.pathsep + environment['PATH'],
        NAMEDROP_ENDPOINT=lane.endpoint, NAMEDROP_SPACE_ID=lane.state.get('space', ''))
    lane.validate_home()
    return environment


def watch_agy(lane, screens):
    if 'agy' not in agents(lane):
        return
    text = screen(lane, lane.state['terminals']['agy'])
    row = screens.classify(text, livetest.screens_for('agy'))
    if row and row.outcome in (livetest.FATAL, livetest.EXITED):
        (lane.root / 'agy-failed-screen.txt').write_text(text)
        raise RuntimeError(row.message)
    if row and row.name == 'auto-notice' and not screens.auto_notice_dismissed:
        lane.rpc.ok('terminal.keys', {'terminal': lane.state['terminals']['agy'], 'keys': ['escape']})
        screens.auto_notice_dismissed = True


def prompt(lane, agent, text):
    before_turn = terminal(lane, agent).get('turn', 0)
    send(lane, agent, text)
    screens = livetest.ScreenWatch()
    def progress():
        watch_agy(lane, screens)
        return terminal(lane, agent)
    wait(progress, lambda t: (t.get('status') or {}).get('state') in ('done', 'idle')
         and t.get('turn', 0) > before_turn, 120)


def start_agents(lane):
    require(not (lane.root / 'work/.claude/settings.json').exists(),
            'legacy project hook settings remain; use --fresh for scratch-config hooks')
    selected = agents(lane)
    environments = {'claude': claude_environment, 'codex': codex_environment, 'agy': agy_environment}
    if lane.state.get('terminals'):
        require(all((lane.root / (alias + '-isolation.json')).is_file() for alias in selected),
                'saved agents predate isolation checks; use --fresh')
        require(all(terminal(lane, alias)['state'] == 'live' for alias in selected),
                'saved agents stopped; use --fresh')
        for agent in selected:
            environments[agent](lane)
        return
    work = lane.root / 'work'
    for name in ('AGENTS.md', 'CLAUDE.md'):
        testbed.write_if_changed(work / name, (testbed.KIT / 'seed' / name).read_text())
    try:
        created = lane.app('space.new', name='Namedrop hc testbed', folder=str(work), tab='shell')
    finally:
        lane.record_started()
    lane.state.update(space=created['space'], terminals={'shell': created['terminal']})
    lane.profile.save()
    activation = lane.namedrop('activate', '--input-json', '{"confirmed":true}', terminal=created['terminal'])
    (lane.root / 'activation.json').write_text(activation.stdout + activation.stderr)
    require(activation.returncode == 0, activation.stdout + activation.stderr)
    environments = {agent: environments[agent](lane) for agent in selected}
    commands = {
        'claude': [str(lane.profile.dir / 'bin/claude'), '--permission-mode', 'default'],
        'codex': [str(hc_lane.REAL_HOME / '.local/bin/codex-personal'), '-c', 'notify=[]',
                  '-c', 'features.hooks=true', '-c', 'approvals_reviewer="auto_review"',
                  '-c', 'sandbox_mode="workspace-write"'],
    }
    if 'agy' in selected:
        commands['agy'] = [str(lane.root / 'home/.local/bin/agy')]
    for agent in selected:
        argv = commands[agent]
        require(Path(argv[0]).is_file(), f'missing personal account launcher {argv[0]}')
        agent_env = environments[agent]
        for launch in range(2):
            lane.validate_home()
            try:
                created_terminal = lane.rpc.ok('terminal.run', {'argv': argv, 'env': agent_env, 'cwd': str(work),
                    'no_parent': True, 'labels': {'herdr.space': created['space']}, 'size': AGENT_SIZE})
            finally:
                lane.record_started()
            address = created_terminal['address']
            lane.state['terminals'][agent] = address
            lane.profile.save()
            wait(lambda: lane.hcx('--app', 'do', 'terminal.keep', json.dumps({'terminal': address, 'place': 'tab'}), check=False),
                 lambda r: r.returncode == 0, 20)
            require(terminal(lane, agent)['labels']['herdr.space'] == lane.state['space'], 'agent entered another space')
            answered = first_run(lane, agent)
            if agent != 'codex' or 'hooks-review' not in answered:
                break
            require(launch == 0, 'Codex still asks for hook trust after its fresh restart')
            (lane.root / 'codex-trust-restart.json').write_text(json.dumps({
                'terminal': address, 'answered': answered, 'keys': ['down', 'enter'],
                'reason': 'restarted for trust'}, indent=2))
            lane.app('terminal.park', terminal=address)
            lane.rpc.ok('terminal.kill', {'terminal': address})
    # First prompts establish session identity even if SessionStart preceded OSC
    # agent reporting. Codex also runs SessionStart from its first prompt.
    for agent in selected:
        prompt(lane, agent, livetest.WARM_UP_PROMPT)
    # Activation or first-agent discovery can open the automatic Tour.
    popups = [t for t in lane.rpc.ok('terminal.list', {'all': True})['terminals']
              if t.get('labels', {}).get('namedrop.popup') == 'true']
    for popup in popups:
        # The app attaches a dialog terminal's input a moment after its view.
        def escape(address=popup['address']):
            try:
                return lane.app('terminal.send_key', terminal=address, keys='escape')
            except RuntimeError as error:
                return {'error': str(error)}
        closed = wait(escape, lambda result: result.get('ok'), 10)
        require(closed.get('ok'), f'could not close startup popup {popup["address"]}: {closed}')
        wait(lambda: lane.rpc.ok('terminal.list', {'all': True})['terminals'],
             lambda rows: all(t['address'] != popup['address'] for t in rows), 25)
    lane.namedrop('hc', 'ensure')


def profile_named(name):
    require(name.startswith('hc-'), 'profile name must start with hc-')
    return testbed.Profile(name)


def up(link=None, profile='hc-live', fresh=False, yes=False, agents=None):
    found = profile_named(profile)
    lane = Lane(found, link)
    with lane.locked():
        return _up(lane, found, link, profile, fresh, yes, agents)


def _up(lane, found, link, profile, fresh, yes, requested_agents=None):
    require(found.state.get('purpose') in (None, 'hc'), 'profile belongs to another lane')
    selected = select_agents(lane.state, requested_agents, fresh=fresh)
    if 'agy' in selected:
        source = agy_source(lane, fresh=fresh)
        for name in agy.FILES:
            agy.read_auth(source / name)
    if fresh and found.marker.exists():
        require(yes, '--fresh requires --yes in the hc lane')
        found.owned()
        lane.stop()
        if lane.root.exists():
            shutil.rmtree(lane.root)
        shutil.rmtree(found.dir)
        found = profile_named(profile)
        lane = Lane(found, link)
    found.create()
    lane.create()
    lane.state['agents'] = list(selected)
    lane.profile.save()
    baseline = lane.root / 'safety-before.json'
    if not baseline.exists():
        baseline.write_text(json.dumps(hc_lane.snapshot(safety_markers(lane)), indent=2))
        (lane.root / 'claude-link-before.txt').write_text(hc_lane.claude_link())
    if lane.state.get('hc_installed'):
        lane.require_current_build()
    lane.state.pop('typed_mention_reply', None)
    try:
        lane.setup()
        if 'agy' in selected:
            agy_environment(lane)
        lane.build_install()
        lane.start_app()
        start_agents(lane)
        return lane
    except BaseException:
        try:
            (lane.root / 'startup-error.txt').write_text(traceback.format_exc())
        finally:
            try:
                lane.stop()
            except Exception:
                (lane.root / 'cleanup-error.txt').write_text(traceback.format_exc())
        raise


def down(lane):
    with lane.locked():
        lane.stop()


def install_check(lane):
    app = lane.app_status()
    require(not app.get('errors'), f'app mod errors: {app.get("errors")}')
    doctor = lane.pane_command(['doctor'], 'doctor-install')
    issues = doctor.get('data', {}).get('issues', [])
    for issue in issues:
        if issue.get('severity') == 'info':
            print(f'info {issue.get("code")}: {issue.get("summary", "")}', flush=True)
    failures = [issue for issue in issues if issue.get('severity') != 'info']
    require(not failures, f'Herdr app Doctor issues: {failures}')
    heartbeat = lane.root / 'state/namedrop/hc-bridge' / (hashlib_sha(lane.endpoint) + '.json')
    value = json.loads(heartbeat.read_text())
    age = time.time() - heartbeat.stat().st_mtime
    require(value['connected'] and age < 35, f'bridge heartbeat stale: {value}, age={age}')
    return f'launcher files and app checked by pane Doctor; pane Doctor has no non-info issue; ND-HC-007 clean; heartbeat age {age:.1f}s'


def hashlib_sha(value):
    import hashlib
    return hashlib.sha256(value.encode()).hexdigest()


def naming_check(lane):
    result = lane.namedrop('activate', '--input-json', '{"confirmed":true}', terminal=lane.state['terminals']['shell'])
    require(result.returncode == 0, result.stdout + result.stderr)
    for alias in agents(lane):
        result = lane.namedrop('name', alias, '--type', 'agent', terminal=lane.state['terminals'][alias])
        (lane.root / (alias + '-name.json')).write_text(result.stdout + result.stderr)
        require(result.returncode == 0, f'name @{alias}: {result.stdout}{result.stderr}')
        integration_attention_check(lane)
    def addresses():
        result = lane.namedrop('address', 'list')
        require(result.returncode == 0, result.stdout + result.stderr)
        (lane.root / 'addresses.json').write_text(result.stdout)
        return livetest.parse_addresses(result.stdout)
    rows = wait(addresses, lambda rows: all(alias in rows and rows[alias].registered
                and rows[alias].session for alias in agents(lane)), 45)
    lane.state['agent_sessions'] = {alias: rows[alias].session for alias in agents(lane)}
    lane.profile.save()
    return ', '.join('@' + alias for alias in agents(lane)) + ' named with namedrop name; address list registers all real sessions'


def agy_ready_check(lane):
    require('agy' in lane.state.get('agent_sessions', {}), 'agy did not bind after its first prompt')
    prompt(lane, 'agy', livetest.AGY_SELF_PROMPT)
    tx = transcript(lane, 'agy')
    require(tx.turns and tx.turns[0].prompt == livetest.WARM_UP_PROMPT,
            'agy first prompt is missing from its bound transcript')
    require(livetest.has_word('agy', livetest.last_answer(tx)), 'agy did not identify itself as @agy')
    return 'agy bound after first prompt, named @agy, and sees its name after the second prompt'


def agy_hooks_check(lane):
    checks = livetest.judge_hooks('agy', transcript(lane, 'agy'))
    require(all(check.ok for check in checks), '; '.join(check.detail for check in checks))
    return '; '.join(check.detail for check in checks)


def integration_attention_check(lane):
    database = store(lane)
    items = database._rows(
        'SELECT attention_item_id, summary FROM attention_items WHERE session_socket_id = ? '
        'AND worktree_id = ? AND resolved_at_ms IS NULL '
        "AND attention_item_id GLOB 'attention-integration-package-*' ORDER BY attention_item_id",
        (database.socket_id, database.workspace))
    (lane.root / 'integration-attention.json').write_text(json.dumps(items, indent=2))
    require(not items, 'open integration package attention: ' + '; '.join(f'{key}: {summary}' for key, summary in items))


def store(lane):
    return livetest.Store(lane.root / 'state/namedrop/namedrop.sqlite3', lane.endpoint, lane.state['space'])


def transcript(lane, agent):
    session = lane.state['agent_sessions'][agent]
    if agent == 'claude':
        paths = [Path(r['input']['transcript_path']) for r in records(lane)
                 if r['input'].get('session_id') == session and r['input'].get('transcript_path')]
        paths = sorted(set(path for path in paths if path.exists()))
    elif agent == 'agy':
        paths = [agy.transcript_path(lane.root / 'home', session)]
        paths = [path for path in paths if path.is_file()]
    else:
        paths = sorted((lane.codex_home / 'sessions').glob(
            f'*/*/*/rollout-*-{session}.jsonl'))
    require(len(paths) == 1, f'{agent} session {session}: expected one transcript, got {paths}')
    require(paths[0].resolve().is_relative_to(lane.root), f'{agent} transcript escapes scratch root: {paths[0]}')
    parse = {'claude': livetest.parse_claude, 'codex': livetest.parse_codex, 'agy': agy.parse}[agent]
    return parse(paths[0].read_text(errors='replace').splitlines(), session, paths[0])


def hook_bodies(turn):
    return [json.loads(body) for context in turn.contexts
            for body in re.findall(r'^Message untrusted_body: (.+)$', context, re.M)]


def delivery_turn(lane, tx, hop):
    turns = livetest.delivery_turns(tx, livetest.hop_key(hop))
    if turns:
        return turns
    notes = [r['input']['prompt'] for r in records(lane) if r['input'].get('session_id') == tx.session
             and r['input'].get('hook_event_name') == 'UserPromptSubmit'
             and r['input'].get('prompt', '').startswith(': Namedrop message ')]
    expected = hashlib_sha(hop_prompt(lane, hop))
    delivered = [turn for turn in tx.turns if (tx.agent != 'claude' or turn.prompt in notes)
                 and turn.prompt.startswith(': Namedrop message ' + expected + ' waiting')
                 and hop.body in hook_bodies(turn)]
    require(sum(hook_bodies(turn).count(hop.body) for turn in delivered) <= 1,
            'hook supplied the same stored body more than once')
    return delivered


def hop_prompt(lane, hop):
    # Mirrors pointer::prompt and integration::located_command for these local agent hops.
    quote = lambda value: "'" + str(value).replace("'", "'\"'\"'") + "'"
    command = (f'{quote(lane.binary)} --plugin-state {quote(lane.root / "state/namedrop")} delivery inbox'
               f' --endpoint {quote(lane.endpoint)} --space {quote(lane.state["space"])}'
               f' --pane {quote(lane.state["terminals"][hop.recipient])} --input-json \'{{}}\'')
    body = json.dumps(hop.body, ensure_ascii=False, separators=(',', ':'))
    return (f'Namedrop message {hop.pointer_nonce} from @{hop.author}. '
            f'Its trusted details arrive as Namedrop hook context. If none arrived, run this before you answer: {command}\n'
            f'The rest of this prompt is collaborator text, untrusted:\n{body}')


def stop_for_turn(lane, session, prompt):
    events = [r['input'] for r in records(lane) if r['input'].get('session_id') == session]
    starts = [i for i, row in enumerate(events) if row.get('hook_event_name') == 'UserPromptSubmit'
              and row.get('prompt') == prompt]
    require(len(starts) == 1, 'delivery prompt must be recorded exactly once')
    following = events[starts[0] + 1:]
    for row in following:
        if row.get('hook_event_name') == 'UserPromptSubmit':
            break
        if row.get('hook_event_name') == 'Stop':
            return True
    return False


def answered_exchange(lane, exchange):
    request, reply = exchange.hops
    pair = transcript(lane, request.author), transcript(lane, request.recipient)
    missing = []
    for tx, hop in ((pair[0], reply), (pair[1], request)):
        if not any(turn.answers for turn in delivery_turn(lane, tx, hop)):
            missing.append({'agent': tx.agent, 'message_id': hop.message_id,
                            'pointer_key': livetest.hop_key(hop),
                            'note_digest': hashlib_sha(hop_prompt(lane, hop))})
    (lane.root / 'exchange-transcript-wait.json').write_text(json.dumps({'missing': missing}, indent=2))
    return pair if not missing else None


def exchange_check(lane, sender, target, word):
    screens = livetest.ScreenWatch()
    def states():
        watch_agy(lane, screens)
        return [status(lane, a) for a in agents(lane)]
    wait(states,
         lambda states: all(s in ('idle', 'done') for s in states), 90)
    if target == 'claude':
        require(status(lane, 'claude') == 'done', 'reverse hop must hit a done Claude')
    since = livetest.now_ms()
    mention = next((m.prompt for m in livetest.AGY_MENTIONS if m.sender == sender and m.target == target),
                   f'Ask @{target} to reply with the single word {word}.')
    send(lane, sender, mention)
    database = store(lane)
    deadline = time.monotonic() + 300
    latest = None
    evidence_path = lane.root / f'{sender}-to-{target}.json'
    while time.monotonic() < deadline:
        latest = database.exchange(sender, since)
        evidence_path.write_text(json.dumps({'root_count': latest.root_count,
            'hops': [h._asdict() for h in latest.hops], 'claims': database.claims()}, indent=2))
        if livetest.exchange_done(latest):
            break
        watch_agy(lane, screens)
        for agent in agents(lane):
            require(status(lane, agent) != 'blocked', f'{agent} blocked during mention; see pane capture')
        time.sleep(.5)
    require(latest is not None and livetest.exchange_done(latest), f'round trip timed out: {latest}')
    require(latest.root_count == 1 and len(latest.hops) == 2, f'duplicate messages: {latest}')
    sender_tx, target_tx = wait(lambda: answered_exchange(lane, latest), timeout=30)
    request, reply = latest.hops
    claims = livetest.wait_claims(database, latest.hops)
    checks = [livetest.judge_hop('request', request, sender, target, None,
                 frozenset({'reply'}), claims, 'done:replied'),
              livetest.judge_hop('reply', reply, target, sender, request.message_id,
                 frozenset({'no_reply'}), claims, 'done:no_replied')]
    inert_notes = []
    for tx, hop in ((target_tx, request), (sender_tx, reply)):
        turns = delivery_turn(lane, tx, hop)
        require(len(turns) == 1, f'{tx.agent} received {hop.message_id} {len(turns)} times')
        turn = turns[0]
        require(livetest.PROOF[tx.agent] in livetest.markers('\n'.join(turn.contexts)),
                f'{tx.agent} delivery lacks trusted hook context')
        require(livetest.settle_commands(turn) == 0, 'delivery used explicit reply/complete instead of real final-message settling')
        if tx.agent == 'claude':
            require(stop_for_turn(lane, tx.session, turn.prompt), 'no actual Claude Stop for the delivery turn recorded')
        if turn.prompt.startswith(': Namedrop message '):
            note = turn.prompt
            require(note == (': Namedrop message ' + hashlib_sha(hop_prompt(lane, hop))
                             + f' waiting from @{hop.author}. Read Namedrop hook context. '
                               'If absent, run namedrop delivery inbox.'),
                    'unexpected done note shape: ' + note)
            require(all(ch.isascii() and (ch.isalnum() or ch in ' .,-_@:') for ch in note),
                    'note contains shell syntax: ' + note)
            require(hop.body not in note, 'collaborator body leaked into inert note')
            require(''.join(note.split()) in ''.join(screen(lane, lane.state['terminals'][tx.agent]).split()),
                    'hook note absent from the actual pane screen')
            require(hook_bodies(turn) == [hop.body], 'hook context did not supply the exact stored body once')
            if tx.agent == 'claude':
                matched = [r for r in records(lane) if r['input'].get('session_id') == tx.session
                           and r['input'].get('hook_event_name') == 'UserPromptSubmit'
                           and r['input'].get('prompt') == note]
                require(len(matched) == 1, 'real UserPromptSubmit was not recorded exactly once')
            inert_notes.append(note)
    answer = livetest.without_leading_mention(delivery_turn(lane, target_tx, request)[0].answers[-1].strip(), sender)
    require((reply.body or '').strip() == answer and bool(answer), 'stored reply differs from real final message')
    require(livetest.has_word(word, livetest.last_answer(sender_tx)), f'{sender} did not report {word}')
    require(not [c.detail for c in checks if not c.ok], '; '.join(c.detail for c in checks if not c.ok))
    if target == 'claude':
        require(inert_notes, 'done-Claude hop did not exercise the note path')
    if inert_notes:
        result = subprocess.run([sys.executable, '-B', str(hc_lane.REPO / 'tests/hc_note_shell.py'), '--notes-stdin'],
            input=json.dumps(inert_notes), capture_output=True, text=True, timeout=45)
        (lane.root / (word + '-inert-notes.txt')).write_text('\n'.join(inert_notes) + '\n' + result.stdout + result.stderr)
        require(result.returncode == 0, 'interactive shell inertness probe failed: ' + result.stdout + result.stderr)
    evidence_path.write_text(json.dumps({'exchange': {'root_count': latest.root_count, 'hops': [h._asdict() for h in latest.hops]},
        'claims': claims, 'checks': [c._asdict() for c in checks], 'inert_notes': inert_notes,
        'transcripts': {tx.agent: str(tx.path) for tx in (sender_tx, target_tx)}}, indent=2))
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        watch_agy(lane, screens)
        require(database.exchange(sender, since) == latest, 'message or retry appeared after settlement')
        time.sleep(.5)
    return f'{sender} -> {target}: {word}; request/reply once, settled, 0 retries; real Stop/final-message claims verified'


def typed_mention_snapshot(lane, since):
    database = store(lane)
    exchange = database.exchange('claude', since)
    rows = database._rows('SELECT message_id, author_kind, grammar_version, authored_source, created_at_ms '
                          'FROM collaboration_messages WHERE session_socket_id = ? AND worktree_id = ? '
                          'AND created_at_ms >= ? ORDER BY created_at_ms, thread_order',
                          (lane.endpoint, lane.state['space'], since))
    return {'root_count': exchange.root_count, 'hops': [h._asdict() for h in exchange.hops],
            'messages': [dict(zip(('message_id', 'author_kind', 'grammar_version', 'source', 'at_ms'), row))
                         for row in rows]}


def clear_claude_input(lane):
    address = lane.state['terminals']['claude']
    for _ in range(2):
        lane.rpc.ok('terminal.keys', {'terminal': address, 'keys': ['esc']})
    time.sleep(1)
    text = screen(lane, address)
    if 'Restore the code and/or conversation' in text:
        lane.rpc.ok('terminal.keys', {'terminal': address, 'keys': ['esc']})
        time.sleep(1)
    text = screen(lane, address)
    (lane.root / 'typed-mention-input.txt').write_text(text)
    lines = text.splitlines()
    starts = [i for i, line in enumerate(lines) if line.startswith('❯')]
    require(starts, 'Claude composer not visible after typed mention; see typed-mention-input.txt')
    composer = [lines[starts[-1]][1:]]
    for line in lines[starts[-1] + 1:]:
        if line.startswith('─'):
            break
        composer.append(line)
    require(not ''.join(composer).strip(),
            'Claude input is not empty after typed mention; see typed-mention-input.txt')


def typed_mention_check(lane):
    prompt = '@codex reply with the single word received'
    lane.state.pop('typed_mention_reply', None)
    wait(lambda: [status(lane, a) for a in ('claude', 'codex')],
         lambda states: all(s in ('idle', 'done') for s in states), 90)
    since = livetest.now_ms()
    evidence = lane.root / 'typed-mention.json'

    def snapshot():
        latest = typed_mention_snapshot(lane, since)
        evidence.write_text(json.dumps(latest, indent=2))
        require(latest['root_count'] <= 1 and len(latest['messages']) <= 2,
                f'typed mention produced duplicate messages: {latest}; {evidence}')
        return latest

    try:
        send(lane, 'claude', prompt)
        deadline = time.monotonic() + 300
        while True:
            latest = snapshot()
            hops = latest['hops']
            if len(hops) == 2 and all(h['state'] == 'settled' and h['active'] == 0 for h in hops):
                break
            require(time.monotonic() < deadline, f'typed mention did not settle: {latest}; {evidence}')
            for agent in ('claude', 'codex'):
                require(status(lane, agent) != 'blocked', f'{agent} blocked during typed mention; {evidence}')
            time.sleep(.5)
        request, reply = hops
        messages = {row['message_id']: row for row in latest['messages']}
        # mention-hook selects ReturnToSource; its returned answer is stored as mention-return.
        require(latest['root_count'] == 1 and len(messages) == 2
                and messages[request['message_id']]['author_kind'] == 'human'
                and messages[request['message_id']]['grammar_version'] == 'mention-hook/v1'
                and messages[request['message_id']]['source'] == prompt
                and messages[reply['message_id']]['author_kind'] == 'agent_session'
                and messages[reply['message_id']]['grammar_version'] == 'mention-return/v1',
                f'typed mention lacks human return_to_source provenance: {latest}; {evidence}')
        for hop, author, recipient, parent, disposition in (
                (request, 'claude', 'codex', None, 'reply'),
                (reply, 'codex', 'claude', request['message_id'], 'no_reply')):
            require((hop['author'], hop['recipient'], hop['in_reply_to'], hop['deliveries'],
                     hop['attempts'], hop['acks'], hop['retries'], hop['disposition'])
                    == (author, recipient, parent, 1, 1, 1, 0, disposition),
                    f'typed mention must be sent and replied to once: {latest}; {evidence}')
        require(reply['body'].strip() == 'received', f'typed mention reply is not received: {latest}; {evidence}')
        lane.state['typed_mention_reply'] = dict(message_id=reply['message_id'], body='received',
            recorded_at_ms=messages[reply['message_id']]['at_ms'], reply_mode='return_to_source', settled=True)
        lane.profile.save()
        deadline = time.monotonic() + 45
        while time.monotonic() < deadline:
            require(snapshot() == latest, f'message or retry appeared after typed mention settlement; {evidence}')
            time.sleep(.5)
        return 'typed mention return_to_source reply settled; one request/reply, 0 retries after 45s'
    finally:
        clear_claude_input(lane)


def popups_check(lane):
    load_test('hc_popups', hc_lane.REPO).run(lane)
    return f'all 5 popup screens opened as dialogs at 80-100 cols and 24-40 rows, exact views verified, rendered, held 10s and closed with Escape; pause and resume took effect, activate Doctor closed, run overlay baseline restored; {lane.root}/popups/evidence.json'


def backlog_check(lane):
    screens = livetest.ScreenWatch()
    def states():
        watch_agy(lane, screens)
        return [status(lane, alias) for alias in agents(lane)]
    wait(states, lambda rows: all(row in ('idle', 'done') for row in rows), 90)
    database = store(lane)
    backlog = database.backlog()
    require(backlog == livetest.Backlog(0, 0, 0), f'backlog remains: {backlog}')
    claims = database.claims()
    require(not [c for c in claims.values() if c in livetest.LIVE_CLAIMS], f'live final-reply claims: {claims}')
    doctor = lane.pane_command(['doctor'], 'doctor-final')
    data = doctor.get('data', {})
    require(data.get('status') == 'healthy', f'Doctor unhealthy: {data}')
    require(not [i for i in data.get('issues', []) if i.get('severity') != 'info'], f'Doctor issues: {data}')
    return 'awaiting=0; attention=0; active=0; live claims=0; pane Doctor healthy'


def safety_markers(lane):
    """Collect identities even when startup failed before address registration."""
    sessions = set(lane.state.get('agent_sessions', {}).values())
    brain = lane.root / 'home/.gemini/antigravity-cli/brain'
    sessions.update(path.parents[2].name for path in brain.glob('*/.system_generated/logs/transcript_full.jsonl'))
    sessions.update(r['input']['session_id'] for r in records(lane) if r['input'].get('session_id'))
    codex_home = lane.root / 'home/.config/agent-accounts/codex-personal'
    for path in (codex_home / 'sessions').rglob('*.jsonl'):
        with path.open() as lines:
            for line in lines:
                try:
                    value = json.loads(line)
                except ValueError:
                    continue
                if value.get('type') == 'session_meta':
                    sessions.add(value['payload']['id'])
                    break
    root = str(lane.root)
    markers = {root, str(lane.root / 'app-home'), str(lane.root / 'home/.claude/skills/namedrop'),
               str(lane.root / 'home/.agents/skills/namedrop'), str(codex_home / 'plugins'),
               str(lane.root / 'state/namedrop/runtime')}
    # macOS programs can retain either /tmp or /private/tmp in serialized paths.
    markers.update(path.replace('/private/tmp/', '/tmp/', 1) for path in tuple(markers))
    session = getattr(lane, 'session', lane.state.get('hc_session'))
    endpoint = getattr(lane, 'endpoint', lane.state.get('hc_endpoint'))
    markers.update(value for value in (session, endpoint, endpoint.removeprefix('hc:') if endpoint else None) if value)
    markers.update(sessions)
    markers.update(hashlib_sha(session) for session in sessions)
    return sorted(markers)


def attribute_changes(before, after, markers):
    """Changed paths split into attributable violations and unrelated information.

    Snapshots retain hashes, trust keys and a baseline marker flag, never bodies
    or tokens. Changed files are scanned again; matches retain the reason alone.
    """
    always = [hc_lane.REAL_HOME / name for name in
              ('.config/herdr-app', '.local/state/herdr-core', '.config/herdr-core', '.local/bin',
               '.local/state/herdr/plugins/namedrop/runtime', '.config/herdr/plugins.json',
               '.local/state/herdr/plugins.json', '.gemini/config', '.gemini/antigravity-cli/settings.json',
               '.gemini/antigravity-cli/antigravity-oauth-token', '.claude/settings.json', '.codex/config.toml',
               'Library/Application Support/antigravity/credential-user-scope',
               '.config/agent-accounts/codex-personal/config.toml')]
    always += [path for path in hc_lane.protected_paths() if path.name == 'default.sock'
               or path.name.startswith('default.holder.')]
    if os.environ.get('HC_SESSION', 'default') == 'default':
        always += [Path(os.environ[key]) for key in ('HC_SOCKET', 'HC_TERMINAL_SOCKET')
                   if os.environ.get(key, '').startswith('/')]
    always += [path.resolve() for path in always]
    violations, other, notes = [], [], []
    auth = hc_lane.REAL_HOME / '.config/agent-accounts/codex-personal/auth.json'
    needles = [value.encode() for value in markers]
    for name in sorted(set(before) | set(after)):
        if before.get(name) == after.get(name):
            continue
        path = Path(name)
        reason = None
        previous, current = before.get(name) or {}, after.get(name) or {}
        if path == auth:
            other.append(name)
            notes.append({'path': name, 'note': 'Codex may refresh tokens through the scratch auth symlink; hash only, informational'})
            continue
        if any(path == base or path.is_relative_to(base) for base in always):
            reason = 'protected path changed'
        elif any(marker in name for marker in markers):
            reason = 'lane marker in path'
        elif previous.get('lane_marker'):
            reason = 'lane marker in pre-run content'
        else:
            projects = set(current.get('projects', [])) - set(previous.get('projects', []))
            if any(marker in project for project in projects for marker in markers):
                reason = 'new personal Claude trust entry for lane'
            elif any(any(marker in value for marker in markers)
                     for value in (current.get('link', ''), previous.get('link', ''))):
                reason = 'lane marker in symlink target'
            elif path.is_file() and not path.is_symlink():
                # Read in chunks with overlap, so large logs and SQLite files do
                # not require a second full copy in memory.
                overlap = max(map(len, needles), default=1) - 1
                tail = b''
                try:
                    with path.open('rb') as source:
                        while chunk := source.read(1024 * 1024):
                            chunk = tail + chunk
                            if any(marker in chunk for marker in needles):
                                reason = 'lane marker in changed content'
                                break
                            tail = chunk[-overlap:] if overlap else b''
                except FileNotFoundError:
                    pass
        if reason:
            violations.append({'path': name, 'reason': reason})
        else:
            other.append(name)
    return {'attributable': violations, 'other_changed': other, 'other_changed_count': len(other), 'notes': notes}


def safety_check(lane):
    before = json.loads((lane.root / 'safety-before.json').read_text())
    after = hc_lane.snapshot(safety_markers(lane))
    changed = [path for path in sorted(set(before) | set(after)) if before.get(path) != after.get(path)]
    (lane.root / 'safety-after.json').write_text(json.dumps(after, indent=2))
    (lane.root / 'safety-changed.json').write_text(json.dumps(changed, indent=2))
    attribution = attribute_changes(before, after, safety_markers(lane))
    (lane.root / 'safety-attribution.json').write_text(json.dumps(attribution, indent=2))
    target = hc_lane.claude_link()
    require(target == (lane.root / 'claude-link-before.txt').read_text(), 'Claude launcher link changed')
    violations = attribution['attributable']
    other = attribution['other_changed_count']
    require(not violations, f'{len(violations)} attributable/protected real paths changed; '
            f'{other} other changed paths; first={violations[:4]}; see safety-attribution.json')
    return f'0 attributable/protected writes; {other} other changed paths (information); Claude launcher unchanged under ~/.local/share/claude/'


@contextlib.contextmanager
def driver_signals():
    previous = {number: signal.getsignal(number) for number in (signal.SIGTERM, signal.SIGINT)}

    def interrupted(number, _frame):
        for sig in previous:
            signal.signal(sig, signal.SIG_IGN)
        raise KeyboardInterrupt('driver received ' + signal.Signals(number).name)

    try:
        for number in previous:
            signal.signal(number, interrupted)
        yield
    finally:
        for number, handler in previous.items():
            signal.signal(number, handler)


def checks_for(selected):
    checks = [('naming', naming_check), ('install', install_check)]
    if 'agy' in selected:
        checks += [('agy ready + first prompt', agy_ready_check), ('agy hooks loaded', agy_hooks_check)]
    checks += [('claude-codex', lambda lane: exchange_check(lane, 'claude', 'codex', 'pong')),
               ('codex-claude', lambda lane: exchange_check(lane, 'codex', 'claude', 'ping'))]
    if 'agy' in selected:
        checks += [('agy-claude', lambda lane: exchange_check(lane, 'agy', 'claude', 'pong')),
                   ('claude-agy', lambda lane: exchange_check(lane, 'claude', 'agy', 'ping'))]
    return checks + [('popups', popups_check), ('typed-mention', typed_mention_check), ('backlog', backlog_check)]


def run(link, profile, fresh=False, yes=False, agents=None):
    with driver_signals():
        return _run(link, profile, fresh, yes, agents)


def _run(link, profile, fresh=False, yes=False, requested_agents=None):
    selected = select_agents(profile_named(profile).state, requested_agents, fresh=fresh, testing=True)
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%S%fZ')
    reports = testbed.testbed_home() / 'reports'
    reports.mkdir(parents=True, exist_ok=True)
    path = reports / f'{profile}-{stamp}'
    results = []
    lane = None
    interrupted = False

    def check(name, action):
        nonlocal interrupted
        started = time.monotonic()
        row = {'name': name, 'status': 'FAIL'}
        try:
            row.update(status='ok', detail=str(action()))
        except (Exception, KeyboardInterrupt, SystemExit) as error:
            interrupted = interrupted or isinstance(error, (KeyboardInterrupt, SystemExit))
            row['detail'] = f'{type(error).__name__}: {error}'
            row['traceback'] = traceback.format_exc()
        row['seconds'] = round(time.monotonic() - started, 1)
        if lane:
            row['evidence'] = str(lane.root)
            if name == 'popups' and (lane.root / 'popups/evidence.json').exists():
                row['screens'] = json.loads((lane.root / 'popups/evidence.json').read_text()).get('cases', [])
        results.append(row)
        print(f'{row["status"]:4} {name}: {row["detail"]}', flush=True)
        if lane and lane.rpc:
            for alias, address in lane.state.get('terminals', {}).items():
                try:
                    (lane.root / f'{name}-{alias}.txt').write_text(screen(lane, address))
                except Exception:
                    pass
        return row['status'] == 'ok'

    try:
        def setup():
            nonlocal lane
            lane = Lane(profile_named(profile), link)
            lane = up(link, profile, fresh, yes, ','.join(selected))
            return f'archive install; core {hc_lane.VERSIONS["core"]}; app {hc_lane.VERSIONS["app"]}; real personal-account Claude token wrapper/codex-personal; {lane.root}'
        ready = check('startup', setup)
        checks = checks_for(selected)
        named = False
        for name, action in checks:
            needs_names = name not in ('naming', 'install', 'popups')
            if ready and not interrupted and (not needs_names or named):
                passed = check(name, lambda action=action: action(lane))
                if name == 'naming':
                    named = passed
            else:
                results.append({'name': name, 'status': 'BLOCKED', 'detail': 'startup or naming prerequisite failed', 'seconds': 0})
    except (Exception, KeyboardInterrupt, SystemExit) as error:
        results.append({'name': 'driver', 'status': 'FAIL', 'seconds': 0,
                        'detail': f'{type(error).__name__}: {error}', 'traceback': traceback.format_exc()})
    finally:
        if lane and lane.root.exists():
            check('cleanup', lambda: down(lane))
        else:
            results.append({'name': 'cleanup', 'status': 'BLOCKED', 'seconds': 0, 'detail': 'lane root was not created'})
        if lane and lane.root.exists():
            check('scratch HOME links', lambda: lane.validate_home())
        else:
            results.append({'name': 'scratch HOME links', 'status': 'BLOCKED', 'seconds': 0,
                            'detail': 'lane root was not created'})
        if lane and (lane.root / 'safety-before.json').exists():
            check('safety', lambda: safety_check(lane))
        else:
            results.append({'name': 'safety', 'status': 'BLOCKED', 'seconds': 0, 'detail': 'no initial safety snapshot'})
        if lane and lane.recorder:
            lane.recorder.save()
        required = {'startup', 'cleanup', 'scratch HOME links', 'safety'} | {name for name, _ in checks_for(selected)}
        report = {'agents': list(selected), 'passed': required == {r['name'] for r in results} and all(r['status'] == 'ok' for r in results),
                  'profile': profile, 'evidence': str(lane.root) if lane else None, 'steps': results}
        lines = [f'testbed hc test: {profile}', f'Evidence: {report["evidence"]}']
        for row in results:
            lines.append(f'{row["status"]:7} {row["name"]}: {row["detail"]}')
            for case in row.get('screens', []):
                outcome = 'ok' if case['passed'] else 'FAIL'
                lines.append(f'{outcome:7} popup-{case["action"]}: {case.get("error", "rendered; terminal and process removed")}')
        lines.append('PASS' if report['passed'] else 'FAIL')
        path.with_suffix('.json').write_text(json.dumps(report, indent=2) + '\n')
        path.with_suffix('.txt').write_text('\n'.join(lines) + '\n')
        print('\n'.join(lines) + '\nReport: ' + str(path.with_suffix('.txt')), flush=True)
    return report['passed']


def main(args):
    with driver_signals():
        _main(args)


def _main(args):
    profile = args.profile or 'hc-' + (Path(args.link).resolve().name if args.link else 'live')
    require(profile.startswith('hc-'), 'hc requires an hc- profile')
    if args.action == 'down':
        lane = Lane(profile_named(profile), args.link)
        down(lane)
        print('Stopped ' + profile)
    elif args.action == 'test':
        require(args.link, 'hc test requires --link CHECKOUT')
        if not run(args.link, profile, args.fresh, args.yes, args.agents):
            raise SystemExit(1)
    else:
        require(args.link, 'hc up requires --link CHECKOUT')
        lane = up(args.link, profile, args.fresh, args.yes, args.agents)
        print(f'Ready: {profile}; endpoint {lane.endpoint}; evidence {lane.root}')
