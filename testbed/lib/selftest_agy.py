"""Offline agy coverage. All credentials and executables are fake."""

import contextlib
import io
import importlib.util
import json
import os
from pathlib import Path
import shlex
import subprocess
from types import SimpleNamespace
from unittest.mock import patch

import agy
import livetest as live
import rex_live
import testbed


def bundle(source):
    for name in agy.FILES:
        agy.atomic_private(source / name, ("fake-" + name).encode())


def refused(action, text):
    try:
        action()
    except RuntimeError as error:
        assert text in str(error), error
    else:
        raise AssertionError("expected refusal: " + text)


def check_auth(scratch):
    root = scratch.resolve() / "agy-auth"
    source, home, workspace = root / "auth", root / "profile/home", root / "profile/repo"
    bundle(source)
    settings = home / ".gemini/antigravity-cli/settings.json"
    agy.atomic_private(settings, b'{"permissions":{"allow":["command(keep)"]},"model":"keep"}')
    agy.seed(home, workspace, source)
    config = json.loads(settings.read_text())
    assert config["trustedWorkspaces"] == [str(workspace.resolve())]
    assert config["permissions"]["allow"] == ["command(keep)"] and config["model"] == "keep"
    assert (home / ".gemini/config").is_dir()
    for name, relative in agy.FILES.items():
        target = home / relative
        assert target.read_bytes() == (source / name).read_bytes()
        assert not target.is_symlink() and target.stat().st_ino != (source / name).stat().st_ino
        assert target.stat().st_mode & 0o777 == 0o600
    token = home / agy.FILES[agy.TOKEN]
    token.write_bytes(b"fake-refreshed")
    agy.seed(home, workspace, source)
    assert token.read_bytes() == b"fake-refreshed", "resuming must keep the refreshed token"
    assert (source / agy.TOKEN).read_bytes() != b"fake-refreshed"
    (source / agy.TOKEN).chmod(0o644)
    inode = (source / agy.TOKEN).stat().st_ino
    agy.copy_back(home, source)
    assert (source / agy.TOKEN).read_bytes() == b"fake-refreshed"
    assert (source / agy.TOKEN).stat().st_mode & 0o777 == 0o600
    assert (source / agy.TOKEN).stat().st_ino != inode
    assert not token.exists(), "copy-back must remove the scratch token"
    agy.atomic_private(source / agy.TOKEN, b"fake-new-login")
    agy.copy_back(home, source)
    assert (source / agy.TOKEN).read_bytes() == b"fake-new-login"
    agy.seed(home, workspace, source)
    assert token.read_bytes() == b"fake-new-login"
    assert sorted(p.name for p in source.iterdir()) == sorted(agy.FILES)
    empty = root / "missing"
    refused(lambda: agy.seed(empty, workspace, root / "absent"), "agy-login")
    assert not empty.exists(), "validate all source files before writing the profile"
    linked = root / "linked"
    linked.symlink_to(source, target_is_directory=True)
    refused(lambda: agy.seed(home, workspace, linked), "symlinks")
    token.unlink()
    token.symlink_to(source / agy.TOKEN)
    refused(lambda: agy.seed(home, workspace, source), "symlinks")
    refused(lambda: agy.copy_back(home, source), "symlinks")
    refused(lambda: agy.private_path(Path.home() / ".gemini/antigravity-cli/settings.json"), "real configuration")
    refused(lambda: agy.private_path(Path.home() / "Code/../.gemini/antigravity-cli/settings.json"), "real configuration")
    with patch.dict(os.environ, {"TESTBED_AGY_AUTH_DIR": str(source)}):
        assert agy.auth_dir(root) == source
    return "agy auth: copies the full bundle, preserves settings and refreshed tokens, atomically returns and removes the scratch token, preserves newer logins, refuses missing files and links"


def check_login(scratch):
    root = scratch.resolve() / "agy-login"
    seen = []

    def login(command, cwd, check):
        env = dict(item.split("=", 1) for item in command[2:-1])
        assert command[:2] == ["env", "-i"] and command[-1] == "/fake/agy"
        assert all(env[key] == value for key, value in agy.SSH.items())
        home = Path(env["HOME"])
        assert root in home.parents and home != Path.home()
        assert not (home / "Library/Keychains").exists()
        assert str(Path(cwd).resolve()) in json.loads(
            (home / ".gemini/antigravity-cli/settings.json").read_text())["trustedWorkspaces"]
        for name, relative in agy.FILES.items():
            agy.atomic_private(home / relative, ("fake-login-" + name).encode())
        seen.append(home)
        return SimpleNamespace(returncode=0)

    with patch.dict(os.environ, {"TESTBED_HOME": str(root), "TESTBED_AGY_AUTH_DIR": str(root / "auth")}), \
            patch.object(testbed, "real_tool", return_value="/fake/agy"), \
            patch.object(subprocess, "run", login), contextlib.redirect_stdout(io.StringIO()) as output:
        testbed.cmd_agy_login(SimpleNamespace())
    assert seen and not seen[0].exists(), "temporary login HOME removed"
    for name in agy.FILES:
        path = root / "auth" / name
        assert path.read_bytes() == ("fake-login-" + name).encode()
        assert path.stat().st_mode & 0o777 == 0o600
        assert "fake-login-" not in output.getvalue()
    return "agy-login: env -i, isolated HOME, SSH file storage, all three files saved privately, no secret output"


def check_profile(scratch):
    root = scratch.resolve() / "agy-profile"
    source = root / "auth"
    bundle(source)
    fake = root / "fake-agy"
    fake.write_text('#!/bin/sh\nprintf "%s\\n" "$HOME" "$SSH_CONNECTION" "$SSH_CLIENT" "$SSH_TTY" "$AGY_CLI_DISABLE_AUTO_UPDATE" "$@"\n')
    fake.chmod(0o700)
    tools = {name: str(fake) for name in ("agy", "claude", "codex", "herdr", "git", "cargo")}
    with patch.dict(os.environ, {"TESTBED_HOME": str(root), "TESTBED_AGY_AUTH_DIR": str(source)}), \
            patch.object(testbed, "host_tools", side_effect=lambda *args: dict(tools)), \
            patch.object(testbed.Profile, "auth_links"):
        rejected = testbed.Profile("test-agy-default-login")
        rejected.create()
        with patch.object(testbed, "claude_auth", return_value="default"):
            refused(lambda: rejected.prepare(("claude", "agy")), "keychain")
        profile = testbed.Profile("test-agy")
        profile.create()
        profile.prepare(("agy",))
        profile.state.update(workspace="w", panes={"agy": "p"})
        commands = []
        with patch.object(profile, "herdr", return_value={"panes": [{"pane_id": "p"}]}), \
                patch.object(profile, "type_line", lambda pane, command: commands.append(command)):
            profile.launch("agy", "agy --model 'fake model'")
            refused(lambda: profile.launch("agy", "env agy"), "must start with agy")
        argv = shlex.split(commands[0])
        assert argv == [str(profile.dir / "bin/agy"), "--model", "fake model"]
        result = subprocess.run(argv, env={"PATH": "/usr/bin:/bin", "HOME": "/wrong"},
                                capture_output=True, text=True, check=True)
        assert result.stdout.splitlines() == [str(profile.dir / "home"), agy.SSH["SSH_CONNECTION"],
            agy.SSH["SSH_CLIENT"], agy.SSH["SSH_TTY"], "true", "--model", "fake model"]
        assert all(profile.env[key] == value for key, value in agy.SSH.items())
        assert profile.env["AGY_CLI_DISABLE_AUTO_UPDATE"] == "true"
        installs = []
        with patch.object(profile, "run", lambda command, **kw: installs.append(command)):
            profile.install_integrations(("agy",))
        assert installs == [["herdr", "integration", "install", "antigravity-cli"]]
        profile.sync_agy_auth()
        with patch.dict(os.environ, {"TESTBED_AGY_CMD": "agy --model fake"}):
            assert rex_live.agent_command(profile, "agy") == (str(profile.dir / "bin/agy"), "--model", "fake")
        with patch.object(profile, "running", return_value=True):
            refused(lambda: profile.prepare(("codex",)), "stop the profile before removing agy")
        with patch.object(profile, "running", return_value=False):
            profile.prepare(("codex",))
        assert "agy_auth_dir" not in profile.state and not (profile.dir / "bin/agy").exists()
    assert testbed.chosen_agents(None, None) == ("claude", "codex")
    assert testbed.chosen_agents("claude,codex,agy", None) == ("claude", "codex", "agy")
    return "agy profile: opt-in only, full-path wrapper pins HOME and SSH, Herdr installs antigravity-cli, Rex uses the wrapper"


def check_screens():
    ready = "─" * 40 + "\n>\n" + "─" * 40 + "\n? for shortcuts   auto · Gemini\n"
    transient = "Welcome to the Antigravity CLI. You are currently not signed in.\n⣯ Signing in...\n"
    cases = [(ready, "ready"), ("? for shortcuts", None), ("Working…\n>", None),
             (transient, None), (transient + ready, None),
             (transient + "Select login method", "login"),
             (transient + "Run this command?", "permission"),
             (transient + "Do you trust the contents of this project?", "folder-trust"),
             (ready + "You are currently not signed in", "login"),
             (ready + "Select login method", "login"),
             (ready + "Auto is now the default agent mode … esc to dismiss", "auto-notice"),
             (" ┃ Auto is now the\n ┃ default agent mode\n ┃ esc to dismiss\n" + ready, "auto-notice"),
             (ready + "Do you trust the contents of this project?", "folder-trust"),
             (ready + "Yes, I trust this folder", "folder-trust"),
             (ready + "Run this command?", "permission"),
             (ready + "Allow access to this URL?", "permission"),
             (ready + "Allow calling this tool?", "permission"),
             ("[testbed test-agy] /repo $", "exited")]
    for text, wanted in cases:
        row = live.classify(text, live.screens_for("agy"))
        assert (row.name if row else None) == wanted, (text, row)
    screens = live.ScreenWatch()
    rows = live.screens_for("agy")
    for now, text, wanted in [(0, transient, None), (2.9, transient, None),
                              (3, transient, "login"), (4, ready, "ready"),
                              (5, transient, None), (8, transient, "login")]:
        with patch.object(live.time, "monotonic", return_value=now):
            row = screens.classify(text, rows)
        assert (row.name if row else None) == wanted, (now, text, row)
    return "agy screens: transient sign-in is not fatal, persistent sign-in is fatal after 3s, recovery resets the timer; login choices, trust and permission fail immediately; only the auto notice gets Esc"


def check_screen_waits():
    transient = "You are currently not signed in.\n⣯ Signing in...\n"
    ready = "───\n>\n───\n? for shortcuts\n"
    for recover in (True, False):
        clock = [0.0]
        def sleep(seconds):
            clock[0] += seconds
        driver = SimpleNamespace(budget=lambda seconds: seconds,
            wait_text=lambda *args: True,
            text=lambda alias: ready if recover and clock[0] >= 0.5 else transient,
            panes=lambda: {"agy": SimpleNamespace(agent="agy", status="idle")},
            profile=SimpleNamespace(name="fake", state={"agents": ["agy"]}))
        with patch.object(live.time, "monotonic", lambda: clock[0]), \
                patch.object(live.time, "sleep", sleep):
            if recover:
                assert live.Run.settle_screens(driver, "agy").ready_row == "ready"
                clock[0] = 0
                assert live.Run.settle(driver, lambda: clock[0], lambda value: value >= 1,
                                       5, watch=("agy",)) == 1
            else:
                for action in (lambda: live.Run.settle_screens(driver, "agy"),
                               lambda: live.Run.settle(driver, lambda: None, bool, 5, watch=("agy",))):
                    clock[0] = 0
                    try:
                        action()
                    except live.StepFailed:
                        assert clock[0] == 3
                    else:
                        raise AssertionError("persistent login did not fail")
    return "agy screen waits: Herdr startup and fatal watch survive transient login and reject persistent login at 3s"


def check_transcript():
    policy, roster = live.MARKERS["policy"], live.MARKERS["roster"] + "\n- @agy (you)"
    entries = [
        {"type": "USER_INPUT", "content": "<USER_REQUEST>reply ready</USER_REQUEST>"},
        {"type": "SYSTEM_MESSAGE", "source": "SYSTEM_SDK", "content": policy},
        {"type": "SYSTEM_MESSAGE", "source": "SYSTEM_SDK", "content": roster},
        {"type": "GENERIC", "content": policy},
        {"type": "PLANNER_RESPONSE", "step_index": 3, "model": "fake-model", "content": "tool request",
         "tool_calls": [{"arguments": {"CommandLine": "namedrop address list", "BypassSandbox": True}}]},
        {"type": "PLANNER_RESPONSE", "step_index": 4, "content": "ready", "tool_calls": []},
        {"type": "PLANNER_RESPONSE", "step_index": 5, "content": "last ready"},
    ]
    parse = lambda rows: agy.parse([json.dumps(row) for row in rows], "fake-session", Path("/fake"))
    tx = parse(entries)
    assert live.last_answer(tx) == "last ready"
    assert tx.turns[0].prompt == "reply ready" and tx.turns[0].answers == ("ready", "last ready")
    assert tx.models == {"fake-model"} and tx.turns[0].calls == 3
    assert tx.turns[0].commands == ("namedrop address list",)
    assert all(check.ok for check in live.judge_hooks("agy", tx))
    assert not all(check.ok for check in live.judge_hooks("agy", parse(entries + [entries[1]])))
    no_sdk = [dict(row, source="USER_EXPLICIT") if row["type"] == "SYSTEM_MESSAGE" else row
              for row in entries]
    assert not all(check.ok for check in live.judge_hooks("agy", parse(no_sdk)))
    fixture = testbed.KIT.parent / "experimental/agy/fixtures/transcript.jsonl"
    recorded = agy.parse(fixture.read_text().splitlines(), "fixture", fixture)
    assert recorded.turns[0].answers == ("MAPLE-42 AZURE-17",)
    refused(lambda: agy.transcript_path(Path("/fake"), "../escape"), "conversation id")
    return "agy transcripts: recorded JSONL, only SYSTEM_SDK hook proof, once-only policy, final tool-free replies and command evidence"


def check_gates(scratch):
    mode = live.MODES["no-daemon"]
    original, enabled = live.plan(mode), live.plan(mode, with_agy=True)
    assert not any(step.key.startswith("agy") for step in original)
    assert {"agy-ready", "agy-hooks", "agy-to-claude", "claude-to-agy"} <= {s.key for s in enabled}
    assert [s.key for s in enabled].index("agy-ready") < [s.key for s in enabled].index("names")
    runner = SimpleNamespace(profile=SimpleNamespace(state={}))
    class PromptReached(Exception):
        pass
    def prompt(*args):
        raise PromptReached()
    runner.prompt = prompt
    for mention in live.AGY_MENTIONS:
        try:
            live.step_mention(mention)(runner)
            raise AssertionError("agy round trip did not reach prompt")
        except PromptReached:
            pass
    events = []
    profile = SimpleNamespace(state={}, launch=lambda *args: events.append("launch"), save=lambda: None)
    def name(*args):
        assert events[-1] == "first prompt"
        events.append("name")
        return SimpleNamespace(returncode=0, stdout="named @agy")
    profile.namedrop = name
    ready = SimpleNamespace(profile=profile, mode=mode,
        settle_screens=lambda alias: live.FirstRun(alias, (), "ready", False),
        warm_up=lambda alias: events.append("first prompt") or "session",
        wait_agent=lambda *args: True,
        pane=lambda alias: "pane", save=lambda *args: None,
        prompt=lambda *args: events.append("second prompt"),
        transcript=lambda alias: live.Transcript("agy", "session", Path("/fake"), (),
            (live.Turn("warm-up", (), ("@agy",)),), frozenset()))
    assert all(check.ok for check in live.step_agy_ready(ready))
    named_wrong = ready.transcript
    ready.transcript = lambda alias: named_wrong(alias)._replace(turns=(live.Turn("warm-up", (), ("ready",)),))
    events.clear()
    assert not all(check.ok for check in live.step_agy_ready(ready))
    assert events == ["launch", "first prompt", "name", "second prompt"]
    return "agy gates: default plan unchanged, both round trips reach the driver"


def check_cleanup(scratch):
    root = scratch.resolve() / "agy-cleanup"
    source, home = root / "auth", root / "profile/home"
    bundle(source)
    agy.seed(home, root / "repo", source)
    marker = root / "profile/marker"
    marker.write_text("fake")
    profile = SimpleNamespace(marker=marker, state={},
        sync_agy_auth=lambda: agy.copy_back(home, source))
    for result in (True, False):
        (home / agy.FILES[agy.TOKEN]).write_bytes(str(result).encode())
        assert testbed.run_test(profile, lambda: result) == result
        assert (source / agy.TOKEN).read_bytes() == str(result).encode()
    def failed():
        (home / agy.FILES[agy.TOKEN]).write_bytes(b"exception-refresh")
        raise RuntimeError("fake run failure")
    refused(lambda: testbed.run_test(profile, failed), "fake run failure")
    assert (source / agy.TOKEN).read_bytes() == b"exception-refresh"
    profile.state["inside_rex"] = True
    cleaned = []
    with patch.object(testbed, "discard_failed", lambda p: cleaned.append(p)), \
            patch.object(profile, "sync_agy_auth", side_effect=RuntimeError("fake copy-back failure")):
        refused(lambda: testbed.run_test(profile, lambda: False), "copy-back failure")
    assert cleaned == [profile], "copy-back failure must not skip server cleanup"
    return "agy cleanup: successful, failed and interrupted runs save refreshed tokens; a save failure cannot bypass inside-Rex cleanup"


def check_rex_drivers(scratch):
    spec = importlib.util.spec_from_file_location("rex_cross_selftest",
                                                 testbed.KIT / "rex-cross-session-live.py")
    cross = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(cross)
    step6 = cross.step6
    pair, trio = ("claude", "codex"), ("claude", "codex", "agy")
    assert step6.agents_from_state({}) == pair
    assert step6.agents_from_state({"agents": list(pair)}) == pair
    assert step6.agents_from_state({"agents": ["agy", "codex", "claude"]}) == trio
    for agents in ([], ["claude", "agy"], ["claude", "codex", "unknown"]):
        try:
            step6.agents_from_state({"agents": agents})
        except step6.Failed:
            pass
        else:
            raise AssertionError("invalid saved agents accepted: " + repr(agents))
    assert step6.routes(pair) == (("claude", "codex", "pong"), ("codex", "claude", "ping"))
    assert step6.routes(trio) == step6.routes(pair) + (
        ("agy", "claude", "pong"), ("claude", "agy", "ping"))
    assert step6.RUNTIMES == {
        "claude": "claude-code", "codex": "codex", "agy": "antigravity"}
    profile = SimpleNamespace(dir=scratch / "rex-driver-transcript")
    path = agy.transcript_path(profile.dir / "home", "conversation")
    path.parent.mkdir(parents=True)
    path.write_text("\n".join(json.dumps(entry) for entry in (
        {"type": "USER_INPUT", "content": live.WARM_UP_PROMPT},
        {"type": "PLANNER_RESPONSE", "content": "ready"})))
    assert cross.transcript_files(profile, "agy", "conversation") == [path]
    lane = object.__new__(step6.Lane)
    lane.profile, lane.session, lane.agents = profile, "A", trio
    lane.blocks = dict(zip(trio, ("claude-block", "codex-block", "agy-block")))
    lane.rows = lambda *args: [("conversation",)]
    tx = lane.transcript("agy")
    assert tx.session == "conversation" and live.last_answer(tx) == "ready"
    beta = cross.lane_for(lane, "B", {"shell": "shell", "claude": "bc", "codex": "bx"})
    assert beta.agents == pair and lane.agents == trio
    lane.rows = lambda *args: [("agent", "antigravity", "conversation")]
    lane.rex = lambda *args: None
    lane.key = lambda *args: None
    lane.screen = lambda block: "Name this pane"
    lane.every_block = lambda: {"agy-block": {"label": "@agy"}}
    lane.transcript = lambda alias: tx
    observed = []
    def check(what, ok, detail=None):
        observed.append((what, bool(ok)))
        if not ok:
            raise step6.Failed(what)
    run = SimpleNamespace(check=check, observe=lambda *args: None)
    with patch.object(step6, "palette", lambda *args: (
            SimpleNamespace(returncode=0, stderr=""), {"layer": {}}, True)), \
            patch.object(step6.time, "sleep", lambda seconds: None):
        step6.name_from_palette(run, lane, "agy")
        assert observed[-2:] == [
            ("Name this pane named the agy block @agy, bound to its agent session", True),
            ("agy bound after its first prompt", True)]
        lane.rows = lambda *args: [("agent", "codex", "conversation")]
        try:
            step6.name_from_palette(run, lane, "agy")
        except step6.Failed:
            assert observed[-1][1] is False
        else:
            raise AssertionError("agy naming accepted a Codex runtime")
    for sender, recipient in (("agy", "claude"), ("claude", "agy")):
        request = live.Hop("m1", sender, recipient, None, 1, 1, 0, 1, "a1", "settled", 0,
                           "reply", "reply pong", "12345678")
        reply = live.Hop("m2", recipient, sender, "m1", 1, 1, 0, 1, "a2", "settled", 0,
                         "no_reply", "pong", "87654321")
        found = live.Exchange(1, (request, reply))
        def transcript(agent):
            hop = request if agent == recipient else reply
            return live.Transcript(agent, agent + "-session", Path("/fake"), (), (
                live.Turn(live.hop_key(hop), (live.MARKERS["verified"],), ("pong",)),), frozenset())
        claims = {"a1": "done:replied", "a2": "done:no_replied"}
        store = SimpleNamespace(exchange=lambda *args: found, claims=lambda: claims)
        lane.state, lane.transcript = scratch, transcript
        lane.rows = lambda *args: [("socket",)]
        observed.clear()
        with patch.object(step6.livetest, "Store", return_value=store):
            step6.verify_exchange(run, lane, sender, recipient, "pong", "prompt", "m1", 0, 1)
            assert len(observed) == 7 and all(ok for _, ok in observed)
            found = found._replace(hops=(request._replace(attempts=2, retries=1), reply))
            try:
                step6.verify_exchange(run, lane, sender, recipient, "pong", "prompt", "m1", 0, 1)
            except step6.Failed:
                assert observed[-1] == ("@{} to @{}: request".format(sender, recipient), False)
            else:
                raise AssertionError("Rex accepted a retried agy exchange")
    return "Rex agy drivers: opt-in routes, runtime and first-prompt binding, scratch transcripts, two-agent beta, both exchanges reject retries"


def check_hc_logic():
    import hc_live
    pair, trio = ('claude', 'codex'), ('claude', 'codex', 'agy')
    for action in ('up', 'test'):
        parsed = []
        with patch.object(testbed, 'cmd_hc', lambda args: parsed.append(args)), \
             patch('sys.argv', ['testbed', 'hc', action, '--link', '.', '--agents', ','.join(trio)]):
            testbed.main()
        assert parsed[0].agents == ','.join(trio) and parsed[0].action == action
    assert hc_live.select_agents({}, testing=True) == pair
    assert hc_live.select_agents({}, 'agy,codex,claude,agy', testing=True) == ('agy', 'codex', 'claude')
    assert hc_live.select_agents({'agents': list(trio)}, testing=True) == trio
    assert hc_live.select_agents({}, 'agy') == ('agy',)
    refused(lambda: hc_live.select_agents({}, 'codex,agy', fresh=True, testing=True), 'test needs claude,codex')
    refused(lambda: hc_live.select_agents({}, 'claude,typo', testing=True), '--agents takes')
    state = {'agents': list(pair), 'terminals': {'claude': 't1', 'codex': 't2'}}
    refused(lambda: hc_live.select_agents(state, ','.join(trio)), 'stop the hc profile')
    assert hc_live.select_agents(state, ','.join(trio), fresh=True) == trio
    assert state['agents'] == list(pair)
    pair_plan = hc_live.checks_for(pair)
    trio_plan = hc_live.checks_for(trio)
    names = [name for name, _ in trio_plan]
    assert not any('agy' in name for name, _ in pair_plan)
    assert names.index('naming') < names.index('agy ready + first prompt') < names.index('agy hooks loaded')
    assert names.index('agy hooks loaded') < names.index('agy-claude') < names.index('claude-agy') < names.index('backlog')
    with patch.object(hc_live, 'exchange_check', lambda *args: args):
        for name, action in trio_plan:
            if name in ('agy-claude', 'claude-agy'):
                assert action('fake') == ('fake', *name.split('-'), 'pong' if name == 'agy-claude' else 'ping')
    return 'hc agy logic: opt-in and saved selections, test pair required, running-agent changes refused, naming before hook checks, both agy routes'


def checks(scratch):
    return [("agy auth", lambda: check_auth(scratch)), ("agy login", lambda: check_login(scratch)),
            ("agy profile", lambda: check_profile(scratch)), ("agy screens", check_screens),
            ("agy screen waits", check_screen_waits),
            ("agy transcripts", check_transcript), ("agy gates", lambda: check_gates(scratch)),
            ("agy cleanup", lambda: check_cleanup(scratch)),
            ("Rex agy drivers", lambda: check_rex_drivers(scratch)),
            ("hc agy logic", check_hc_logic)]
