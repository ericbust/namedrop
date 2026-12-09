#!/usr/bin/env python3
"""Exercise every Namedrop popup on a dedicated hc_live scratch lane.

Importing this module starts nothing. run(lane) retains screens and a JSON report
under lane.root/popups, including failed cases, then raises if any case failed.
"""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import re
import sys
import time

REPO = Path(__file__).resolve().parents[1]
# enum variant, action, text belonging to the first real screen (not an error card).
SCREENS = (
    ('Name', 'name', ('Name this pane', 'mention name')),
    ('Manage', 'manage', ('Namedrop', 'Names', 'esc close')),
    ('Doctor', 'doctor', ('Doctor', 'agents', 'r refresh')),
    ('Status', 'status', ('facts ', 'elsewhere in', 'esc close')),
    ('Tour', 'tour', ('Welcome to Namedrop', '1 / 4', 'esc close')),
)


# Longer than the bridge's 8 s first-view deadline: a popup the person is
# looking at must outlive it.
POPUP_HOLD = 10


def assert_exhaustive(repo=REPO):
    """Fail when the Rust enum or adapter gains a screen absent from this test."""
    effect = (repo / 'src/mux/effect.rs').read_text()
    match = re.search(r'pub enum PopupScreen\s*\{([^}]+)\}', effect)
    if match is None:
        raise AssertionError('cannot locate PopupScreen enum')
    variants = set(re.findall(r'^\s*(\w+)\s*,', match.group(1), re.M))
    actions = (repo / 'src/mux/hc/act.rs').read_text()
    mappings = dict(re.findall(r'PopupScreen::(\w+)\s*=>\s*"([^"]+)"', actions))
    expected = {variant: action for variant, action, _ in SCREENS}
    if variants != set(expected) or mappings != expected:
        raise AssertionError({'enum': sorted(variants), 'adapter': mappings, 'tested': expected})
    popup = actions.split('fn popup_with(', 1)[1].split('fn new_pane(', 1)[0]
    if '"rm":true' not in re.sub(r'\s+', '', popup):
        raise AssertionError('popup adapter no longer requests rm:true')
    return expected


def wait_for(fetch, accepts, description, timeout=25):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            last = fetch()
            if accepts(last):
                return last
        except (OSError, RuntimeError, AssertionError, ValueError) as error:
            last = repr(error)
        time.sleep(.1)
    raise AssertionError(f'{description}: {last!r}')


def assert_popup_size(terminal):
    cols, rows = terminal['cols'], terminal['rows']
    if not (80 <= cols <= 100 and 24 <= rows <= 40):
        raise AssertionError(f'popup dialog size outside expected range: {cols}x{rows}')


def assert_popup_view(lane, popup):
    return wait_for(lambda: lane.app('terminal.scroll', terminal=popup['address'], lines=0),
                    lambda result: result.get('ok'), 'popup terminal has no app view')


def close_popup(lane, popup, baseline):
    # The app attaches a dialog terminal's input a moment after its view.
    def escape():
        try:
            return lane.app('terminal.send_key', terminal=popup['address'], keys='escape')
        except RuntimeError as error:
            if 'no attached input channel' not in str(error):
                raise
            return {'error': str(error)}
    result = wait_for(escape, lambda result: result.get('ok'), 'popup Escape accepted', timeout=5)
    if not result.get('ok'):
        raise AssertionError(f'popup Escape refused: {result}')
    wait_for(lambda: lane.rpc.ok('terminal.list', {'all': True})['terminals'],
             lambda rows: all(t['address'] != popup['address'] for t in rows),
             'Escape removes exact popup record')
    wait_for(lane.app_status, lambda status: status['overlays'].count('layout') == baseline,
             'popup restores run overlay baseline')


def alive(pid):
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False


def run(lane):
    """Use rpc.ok, app, app_status, namedrop, root and state from hc_live.Lane.

    Returns the persisted report on success; raises AssertionError after all
    feasible cases on failure. Cleanup failures remain separate case evidence.
    """
    output = Path(lane.root) / 'popups'
    output.mkdir(parents=True, exist_ok=True)
    report = {'endpoint': lane.endpoint, 'binary': str(lane.binary), 'cases': []}

    def save():
        (output / 'evidence.json').write_text(json.dumps(report, indent=2) + '\n')

    def terminals():
        return lane.rpc.ok('terminal.list', {'all': True})['terminals']

    def retire(popup, evidence):
        wait_for(terminals, lambda rows: all(t['address'] != popup['address'] for t in rows),
                 'rm:true removes popup record')
        evidence['record_removed'] = True
        wait_for(lambda: alive(popup['pid']), lambda value: not value, 'popup process ends')
        evidence['pid_alive'] = False

    try:
        report['coverage'] = assert_exhaustive(lane.link)
        baseline = lane.app_status()['overlays'].count('layout')
        report['layout_baseline'] = baseline
        target = lane.state['terminals']['claude']
        for variant, action, needles in SCREENS:
            case = {'screen': variant, 'action': action, 'target': target, 'passed': False}
            report['cases'].append(case)
            popup = None
            before = {t['address'] for t in terminals()}
            try:
                wait_for(lane.app_status, lambda status: status['overlays'].count('layout') == baseline,
                         action + ' starts at run overlay baseline')
                lane.app('pane.focus', terminal=target)
                result = lane.app('mod.open', name='namedrop-' + action)
                case['command'] = {'command': 'mod.open', 'name': 'namedrop-' + action, 'response': result}
                if not result.get('ok'):
                    raise AssertionError(f'{action} launcher refused: {result}')
                def candidates():
                    return [t for t in terminals() if t['address'] not in before
                            and t.get('labels', {}).get('namedrop.popup') == 'true']
                opened = wait_for(candidates, bool, action + ' creates popup terminal')
                if len(opened) != 1:
                    raise AssertionError({'unexpected_popup_count': opened})
                popup = opened[0]
                case['terminal'] = popup
                if popup.get('parent') is not None:
                    raise AssertionError({'popup_has_parent': popup})
                if popup.get('argv', [])[-3:] != ['ui', 'run', action]:
                    raise AssertionError({'unexpected_popup_argv': popup})
                case['overlay'] = wait_for(lane.app_status,
                    lambda status: status['overlays'].count('layout') > baseline, action + ' opens overlay')
                case['view'] = assert_popup_view(lane, popup)
                def screen():
                    text = lane.rpc.ok('terminal.read', {'terminal': popup['address']})['text']
                    (output / (action + '.txt')).write_text(text)
                    return text
                text = wait_for(screen, lambda text: all(needle in text for needle in needles),
                                action + ' renders its first screen')
                if any(refusal in text for refusal in ('any key close', 'Press any key to close', 'Namedrop: ')):
                    raise AssertionError('popup rendered refusal/error card: ' + text)
                case['screen_file'] = action + '.txt'
                case['no_parent'] = True
                case['popup_label'] = True
                case['rm_requested'] = True
                time.sleep(POPUP_HOLD)
                if not alive(popup['pid']) or all(t['address'] != popup['address'] for t in terminals()):
                    raise AssertionError(f'popup ended while shown for {POPUP_HOLD}s')
                if lane.app_status()['overlays'].count('layout') <= baseline:
                    raise AssertionError(f'popup overlay closed while shown for {POPUP_HOLD}s')
                case['held_seconds'] = POPUP_HOLD
                size = lane.rpc.ok('terminal.get', {'terminal': popup['address']})
                assert_popup_size(size)
                case['size'] = {'cols': size['cols'], 'rows': size['rows']}
                case['held_view'] = assert_popup_view(lane, popup)
                close_popup(lane, popup, baseline)
                retire(popup, case)
                case['passed'] = True
            except Exception as error:
                case['error'] = f'{type(error).__name__}: {error}'
            finally:
                # An action may create a terminal and then fail before returning it.
                # Only close/kill newly created, explicitly labelled popup helpers.
                try:
                    pending = [t for t in terminals() if t['address'] not in before
                               and t.get('labels', {}).get('namedrop.popup') == 'true']
                    if pending:
                        lane.app('overlay.close')
                    for orphan in pending:
                        cleanup = {'terminal': orphan['address']}
                        case.setdefault('cleanup', []).append(cleanup)
                        try:
                            retire(orphan, cleanup)
                        except Exception as error:
                            cleanup['error'] = f'{type(error).__name__}: {error}'
                            case['passed'] = False
                            lane.rpc.ok('terminal.kill', {'terminal': orphan['address']})
                except Exception as error:
                    case['cleanup_error'] = f'{type(error).__name__}: {error}'
                    case['passed'] = False
                save()
        launchers(lane, report, save, baseline)
    except Exception as error:
        report['error'] = f'{type(error).__name__}: {error}'
    finally:
        save()
    failed = [case['action'] for case in report['cases'] if not case['passed']]
    if report.get('error') or failed:
        raise AssertionError(f'popup checks failed: {failed or report["error"]}; evidence: {output}')
    print(f'PASS {len(SCREENS)} hc popup screens and 3 launcher actions; evidence: {output}')
    return report


def launchers(lane, report, save, baseline):
    """Pause and resume through the launcher mods, as the palette and keys do, then run activate.

    Activate runs on the already active space and opens Doctor, which must close with Escape.
    """
    target = lane.state['terminals']['claude']

    def codes(name):
        issues = lane.pane_command(['doctor'], name).get('data', {}).get('issues', [])
        return {issue.get('code') for issue in issues}

    for action, paused in (('pause', True), ('resume', False), ('activate', False)):
        case = {'screen': None, 'action': action, 'target': target, 'passed': False}
        report['cases'].append(case)
        before = {t['address'] for t in lane.rpc.ok('terminal.list', {'all': True})['terminals']}
        try:
            wait_for(lane.app_status, lambda status: status['overlays'].count('layout') == baseline,
                     action + ' starts at run overlay baseline')
            lane.app('pane.focus', terminal=target)
            result = lane.app('mod.open', name='namedrop-' + action)
            case['command'] = {'command': 'mod.open', 'name': 'namedrop-' + action, 'response': result}
            if not result.get('ok'):
                raise AssertionError(f'{action} launcher refused: {result}')
            seen = wait_for(lambda: codes('doctor-' + action),
                            lambda found: ('ND-SPACE-001' in found) == paused, action + ' takes effect')
            case['doctor_codes'] = sorted(code for code in seen if code)
            if action == 'activate':
                opened = wait_for(lambda: [t for t in lane.rpc.ok('terminal.list', {'all': True})['terminals']
                    if t['address'] not in before and t.get('labels', {}).get('namedrop.popup') == 'true'],
                    bool, 'active-space activate opens Doctor popup')
                if len(opened) != 1 or opened[0].get('argv', [])[-3:] != ['ui', 'run', 'doctor']:
                    raise AssertionError({'unexpected_activate_popup': opened})
                popup = opened[0]
                case['terminal'] = popup
                case['view'] = assert_popup_view(lane, popup)
                assert_popup_size(lane.rpc.ok('terminal.get', {'terminal': popup['address']}))
                close_popup(lane, popup, baseline)
                wait_for(lambda: alive(popup['pid']), lambda value: not value, 'activate popup process ends')
                case['record_removed'] = True
            wait_for(lane.app_status, lambda status: status['overlays'].count('layout') == baseline,
                     action + ' restores run overlay baseline')
            status = wait_for(lane.app_status, lambda status: 'mod-namedrop-' + action not in status['overlays'],
                              action + ' launcher closes')
            if status.get('errors'):
                raise AssertionError({'app_errors': status['errors']})
            case['passed'] = True
        except Exception as error:
            case['error'] = f'{type(error).__name__}: {error}'
        finally:
            try:
                pending = [t for t in lane.rpc.ok('terminal.list', {'all': True})['terminals']
                           if t['address'] not in before and t.get('labels', {}).get('namedrop.popup') == 'true']
                if pending:
                    lane.app('overlay.close')
                for popup in pending:
                    lane.rpc.ok('terminal.kill', {'terminal': popup['address']})
            except Exception as error:
                case['cleanup_error'] = f'{type(error).__name__}: {error}'
                case['passed'] = False
            save()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--link', type=Path, default=REPO, help='Namedrop checkout to build/run')
    parser.add_argument('--profile', default='hc-popups')
    parser.add_argument('--fresh', action='store_true')
    parser.add_argument('--yes', action='store_true')
    args = parser.parse_args(argv)
    # Lazy loading avoids setup and live calls when a test runner imports us.
    path = REPO / 'testbed/lib/hc_live.py'
    spec = importlib.util.spec_from_file_location('hc_live', path)
    hc_live = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = hc_live
    spec.loader.exec_module(hc_live)
    lane = hc_live.up(link=args.link, profile=args.profile, fresh=args.fresh, yes=args.yes)
    try:
        run(lane)
    finally:
        try:
            hc_live.down(lane)
        except Exception as error:
            evidence = Path(lane.root) / 'popups/evidence.json'
            report = json.loads(evidence.read_text()) if evidence.exists() else {}
            report['lane_cleanup_error'] = f'{type(error).__name__}: {error}'
            evidence.parent.mkdir(parents=True, exist_ok=True)
            evidence.write_text(json.dumps(report, indent=2) + '\n')
            raise


if __name__ == '__main__':
    main()
