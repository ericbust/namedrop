#!/usr/bin/env python3
"""Exercise the real MuxInput adapter against an isolated core and claude-personal.

Retains scratch evidence on success and failure. Real session binding, hc
discovery, delivery dispatch, hook authentication, inbox and settlement are used.
"""
import hashlib
import importlib.util
import json
import os
import sqlite3
from pathlib import Path
import subprocess
import sys
import tempfile
import time

REPO = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("hc_probe", REPO / "experimental/hc/spike/probe.py")
p = importlib.util.module_from_spec(spec)
spec.loader.exec_module(p)


HOOK = r"""import json, os, pathlib, subprocess, sys
root = pathlib.Path(ROOT_PATH)
helper = HELPER_PATH
binary = BINARY_PATH
raw = sys.stdin.read()
data = json.loads(raw)
event = data.get("hook_event_name")
env = dict(os.environ)
if event == "SessionStart":
    (root / "session.json").write_text(raw)
    env["NAMEDROP_HOOK_RUNTIME"] = "claude-code"
    # The installed CLI binds from the real hook ancestry.
    source = os.open(root / "session.json", os.O_RDONLY)
    os.dup2(source, 0)
    os.close(source)
    os.execve(binary, [binary, "hook", "session-start", "--state-directory", str(root / "binding-state")], env)
elif event == "Stop" or data.get("prompt", "").startswith(("Namedrop message ", ": Namedrop message ", ": Namedrop Doctor request ")):
    env.update(json.loads((root / "hook-env.json").read_text()))
    env["ND_HC_LIVE_MODE"] = ("stop" if event == "Stop" else "doctor-hook"
                               if data.get("prompt", "").startswith(": Namedrop Doctor request ") else "hook")
else:
    print("{}")
    sys.exit(0)
result = subprocess.run([helper, "--ignored", "--exact", "live_note", "--nocapture"],
                        input=raw, capture_output=True, text=True, env=env, timeout=55)
prefix = "ND_HC_HOOK_RESULT "
outputs = [line[len(prefix):] for line in result.stdout.splitlines() if line.startswith(prefix)]
inboxes = [json.loads(line[len("ND_HC_INBOX "):]) for line in result.stdout.splitlines() if line.startswith("ND_HC_INBOX ")]
record = {"input": data, "rc": result.returncode, "stdout": result.stdout, "stderr": result.stderr}
if result.returncode == 0 and len(outputs) == 1:
    record["output"] = json.loads(outputs[0])
if inboxes:
    assert len(inboxes) == 1, record
    record["inbox"] = inboxes[0]
with (root / "hooks.jsonl").open("a") as log:
    log.write(json.dumps(record) + "\n")
if "output" not in record:
    sys.exit(1)
print(json.dumps(record["output"]))
"""


def main():
    root = Path(tempfile.mkdtemp(prefix="ndhd-", dir="/tmp")).resolve()
    os.environ["ND_HC_ROOT"] = str(root)
    os.environ["ND_HC_SESSION"] = p.SESSION
    recorder = p.Recorder(root / "delivery.jsonl")
    app = None
    rpc = None
    try:
        # Compile before starting Claude, so hook execution never waits for a build.
        build = subprocess.run(["cargo", "test", "--locked", "--test", "hc_note_live",
                                "--no-run", "--message-format=json"], cwd=REPO,
                               capture_output=True, text=True, check=True)
        artifacts = [json.loads(line) for line in build.stdout.splitlines() if line.startswith("{")]
        helper = next(item["executable"] for item in artifacts
                      if item.get("target", {}).get("name") == "hc_note_live" and item.get("executable"))
        hook = root / "hook.py"
        namedrop = str(Path(helper).parent.parent / "namedrop")
        assert Path(namedrop).is_file(), namedrop
        hook.write_text(HOOK.replace("HELPER_PATH", repr(helper)).replace("BINARY_PATH", repr(namedrop)).replace("ROOT_PATH", repr(str(root))))
        p.setup([])
        settings = root / "work/claude/.claude/settings.json"
        settings.parent.mkdir(parents=True, exist_ok=True)
        command = f"/usr/bin/python3 {hook}"
        # hc 0.1.23 reads plain screen text, so keep this fixture's empty
        # composer free of faint suggested text that loses its ANSI intensity.
        settings.write_text(json.dumps({"promptSuggestionEnabled": False, "hooks": {
            event: [{"hooks": [{"type": "command", "command": command, "timeout": 60}]}]
            for event in ("SessionStart", "UserPromptSubmit", "Stop")
        }}))
        p.hcx("server", "start")
        rpc = p.Rpc(recorder)
        poll = p.Rpc()
        log = open(root / "app.log", "w")
        app = subprocess.Popen([str(p.HCX), "--app"], env={"ND_HC_ROOT": str(root), "ND_HC_SESSION": p.SESSION, "PATH": "/usr/bin:/bin"}, stdout=log, stderr=log, start_new_session=True)
        p.wait_for(lambda: p.app("status")[0], lambda rc: rc == 0, 60)
        p.app("do", "overlay.close", "{}")
        terminal = p.run_terminal(rpc, argv=["/bin/zsh", "-f", "-i"], env={"HOME": p.REAL_HOME, "DISABLE_AUTOUPDATER": "1"}, cwd=str(root / "work/claude"), no_parent=True)
        address = terminal["address"]
        assert p.app("do", "space.new", json.dumps({"name": "Delivery probe", "folder": str(root / "work/shell")}))[0] == 0
        recorder.note("shell before keep", terminal=rpc.ok("terminal.get", {"terminal": address}))
        keep = p.wait_for(lambda: p.app("do", "terminal.keep", json.dumps({"terminal": address, "place": "tab"})), lambda reply: reply[0] == 0, 15)
        recorder.note("app terminal keep", reply=keep)
        p.wait_for(lambda: poll.ok("terminal.get", {"terminal": address}), lambda t: "herdr.space" in t["labels"], 15)
        rpc.ok("terminal.send", {"terminal": address, "text": f"{p.REAL_HOME}/.local/bin/claude-personal --setting-sources project,local --permission-mode default"})
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            terminal = poll.ok("terminal.get", {"terminal": address})
            status = terminal.get("status") or {}
            if status.get("state") == "idle":
                break
            if status.get("state") == "blocked":
                text = p.screen(poll, address)
                assert "trust this folder" in status.get("msg", "") or "Yes, I trust this folder" in text, text
                rpc.ok("terminal.keys", {"terminal": address, "keys": ["down", "enter"]})
            time.sleep(1)
        else:
            raise AssertionError("claude-personal never became idle: " + p.screen(poll, address))
        terminal = rpc.ok("terminal.get", {"terminal": address})
        assert terminal["reported"] and terminal["status"]["app"] == "claude-code"
        session_data = p.wait_for(lambda: json.loads((root / "session.json").read_text())
                             if (root / "session.json").exists() else {},
                             lambda item: bool(item.get("session_id")), 30)
        session = session_data["session_id"]
        terminal = p.wait_for(lambda: rpc.ok("terminal.get", {"terminal": address}),
                              lambda item: "namedrop.session" in item["labels"], 30)
        binding = json.loads(terminal["labels"]["namedrop.session"])
        assert binding["session"] == session, binding
        (root / "binding.json").write_text(json.dumps(binding, indent=2))
        base_env = dict(os.environ)
        base_env.update(ND_HC_LIVE_ROOT=str(root), ND_HC_LIVE_ENDPOINT="hc:" + p.socket_path(),
                        ND_HC_LIVE_SESSION=session, ND_HC_TEST_TERMINAL=address,
                        ND_HC_LIVE_SPACE=terminal["labels"]["herdr.space"], ND_HC_LIVE_REAL="1")
        marker = "HC_DELIVERY_IDLE_ONCE"

        def fixture(request, body):
            env = dict(base_env)
            path = root / (request + ".prompt")
            env.update(ND_HC_LIVE_MODE="dispatch", ND_HC_LIVE_REQUEST=request,
                       ND_HC_LIVE_STATE=str(root / (request + "-state")),
                       ND_HC_LIVE_BODY=body, ND_HC_LIVE_PROMPT=str(path))
            # Hooks are ready before delivery can start the real agent's turn.
            hook_env = {key: value for key, value in env.items() if key.startswith("ND_HC_")}
            hook_env["ND_HC_LIVE_MODE"] = "hook"
            (root / "hook-env.json").write_text(json.dumps(hook_env))
            result = subprocess.run([helper, "--ignored", "--exact", "live_note", "--nocapture"],
                                    env=env, cwd=REPO, capture_output=True, text=True, timeout=90)
            recorder.note("real durable dispatch", request=request, rc=result.returncode,
                          stdout=result.stdout, stderr=result.stderr)
            print(result.stdout, end="", flush=True)
            assert result.returncode == 0, result.stdout + result.stderr
            assert result.stdout.count("ND_HC_INPUT_OUTCOME Delivered") == 1, result.stdout
            return path.read_text()

        def rows(request):
            with sqlite3.connect(root / (request + "-state") / "namedrop.sqlite3") as db:
                db.row_factory = sqlite3.Row
                return [dict(row) for row in db.execute(
                    "SELECT s.attempt_id, s.state, s.pointer_presented_at_ms, "
                    "d.disposition_kind FROM delivery_attempt_state s "
                    "LEFT JOIN delivery_dispositions d USING(session_socket_id,worktree_id,attempt_id)")]

        def settled(request, marker):
            result = p.wait_for(lambda: rows(request), lambda items: len(items) == 1
                                and items[0]["state"] == "settled"
                                and items[0]["disposition_kind"] is not None, 60)
            assert result[0]["pointer_presented_at_ms"] is not None, result
            owners = list((root / (request + "-state") / "pane-effects").glob("*.json"))
            # Keep the exact ownership record proving the real delivery path.
            owner_records = [json.loads(path.read_text()) for path in owners]
            assert any(record.get("Delivery", {}).get("attempt_id") == result[0]["attempt_id"]
                       for record in owner_records), owner_records
            with (root / "settled.jsonl").open("a") as log:
                log.write(json.dumps({"request": request, "rows": result, "owners": owner_records,
                                      "reply": marker}) + "\n")
            return result[0]["attempt_id"]

        def hook_records():
            path = root / "hooks.jsonl"
            return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

        def replies():
            transcript = Path(session_data["transcript_path"])
            if not transcript.exists():
                return []
            answers = []
            for line in transcript.read_text().splitlines():
                try:
                    item = json.loads(line)
                except json.JSONDecodeError:
                    continue
                message = item.get("message", {})
                if item.get("type") == "assistant" and message.get("role") == "assistant":
                    answers.extend(part["text"].strip() for part in message.get("content", [])
                                   if isinstance(part, dict) and part.get("type") == "text")
            return answers

        def deliver(text, outcome):
            env = dict(os.environ)
            env.pop("CODEX_HOME", None)
            env.pop("CLAUDE_CONFIG_DIR", None)
            env.update(ND_HC_TEST_SOCKET=p.socket_path(), ND_HC_TEST_TERMINAL=address,
                       ND_HC_TEST_EXPECT=json.dumps(terminal), ND_HC_TEST_TEXT=text,
                       ND_HC_TEST_OUTCOME=outcome)
            env["PATH"] = "/tmp/nd-test-platform-copy-bin:" + env.get("PATH", "")
            result = subprocess.run(["cargo", "test", "--locked", "--lib", "mux::hc::input::tests::live_input", "--", "--ignored", "--exact", "--nocapture"], cwd=REPO, env=env, capture_output=True, text=True, timeout=180)
            recorder.note("adapter delivery", text=text, expected=outcome, rc=result.returncode, stdout=result.stdout, stderr=result.stderr)
            print(result.stdout, end="", flush=True)
            assert result.returncode == 0, result.stderr
            return result.stdout

        (root / "idle.before.screen").write_text(p.screen(poll, address))
        idle_prompt = fixture("idle", f"Reply with precisely this text and no punctuation or other content: {marker}")
        p.wait_for(lambda: poll.ok("terminal.get", {"terminal": address}), lambda t: (t.get("status") or {}).get("state") == "done", 90)
        idle_hooks = [item for item in hook_records() if item["input"].get("prompt") == idle_prompt]
        assert len(idle_hooks) == 1, idle_hooks
        p.wait_for(replies, lambda answers: marker in answers, 90)
        assert replies().count(marker) == 1, replies()
        (root / "idle.screen").write_text(p.screen(poll, address))
        idle_context = idle_hooks[0]["output"].get("hookSpecificOutput", {}).get("additionalContext", "")
        assert "matches an outstanding delivery" in idle_context, idle_context
        assert marker in json.dumps(idle_hooks[0]["inbox"]), idle_hooks
        assert "held" not in idle_hooks[0]["inbox"], idle_hooks
        settled("idle", marker)
        print("idle full pointer once, trusted hook/inbox details, exact real reply, delivery settled", flush=True)
        terminal = rpc.ok("terminal.get", {"terminal": address})
        registration_env = dict(base_env)
        registration_env.update(ND_HC_LIVE_MODE="registration", ND_HC_LIVE_STATE=str(root / "registration-state"),
                                ND_HC_LIVE_PROMPT=str(root / "registration.prompt"))
        registration = subprocess.run([helper, "--ignored", "--exact", "live_note", "--nocapture"],
                                      env=registration_env, cwd=REPO, capture_output=True, text=True, timeout=60)
        recorder.note("done custom role automatic registration", rc=registration.returncode,
                      stdout=registration.stdout, stderr=registration.stderr)
        assert registration.returncode == 0, registration.stdout + registration.stderr
        assert 'ND_HC_INPUT_OUTCOME' not in registration.stdout, registration.stdout
        report = next(json.loads(line[len("ND_HC_REGISTRATION "):]) for line in registration.stdout.splitlines()
                      if line.startswith("ND_HC_REGISTRATION "))
        assert report["registration_rows"] == 1 and report["repeated_passes"] == 3, report
        assert report["transitions"][-1] == "registered", report
        assert not (root / "registration.prompt").exists()
        print(registration.stdout, end="", flush=True)
        done_marker = "HC_DELIVERY_DONE_ONCE"
        done_prompt = fixture("done", f"Do not run commands. Reply with precisely this text and no punctuation or other content: {done_marker}")
        digest = hashlib.sha256(done_prompt.encode()).hexdigest()
        expected_note = (f": Namedrop message {digest} waiting from the person. "
                         "Read Namedrop hook context. If absent, run namedrop delivery inbox.")
        p.wait_for(lambda: hook_records(), lambda records: any(
            item["input"].get("prompt", "").startswith(": Namedrop message ") for item in records), 90)
        p.wait_for(lambda: poll.ok("terminal.get", {"terminal": address}), lambda t: (t.get("status") or {}).get("state") == "done" and done_marker in p.screen(poll, address), 90)
        p.wait_for(replies, lambda answers: done_marker in answers, 90)
        assert replies().count(done_marker) == 1, replies()
        (root / "replies.json").write_text(json.dumps(replies(), indent=2))
        done_hooks = [item for item in hook_records()
                      if item["input"].get("prompt", "").startswith(": Namedrop message ")]
        assert len(done_hooks) == 1, done_hooks
        note = done_hooks[0]["input"]["prompt"]
        assert note == expected_note, note
        assert done_marker not in note and "Do not run commands" not in note, note
        assert all(ch.isascii() and (ch.isalnum() or ch in " .,-_@:") for ch in note), note
        context = done_hooks[0]["output"].get("hookSpecificOutput", {}).get("additionalContext", "")
        assert done_marker in context, "product hook did not inject stored body"
        assert "matches an outstanding delivery" in context, context
        assert done_marker in json.dumps(done_hooks[0]["inbox"]), done_hooks
        assert "held" not in done_hooks[0]["inbox"], done_hooks
        settled("done", done_marker)
        env = dict(base_env)
        env.update(json.loads((root / "hook-env.json").read_text()))
        probe = subprocess.run([helper, "--ignored", "--exact", "live_note", "--nocapture"],
                               input=json.dumps({"hook_event_name": "UserPromptSubmit",
                                                 "session_id": session, "prompt": note}),
                               env=env, capture_output=True, text=True, timeout=60)
        recorder.note("negative hook auth", case="replay", rc=probe.returncode,
                      stdout=probe.stdout, stderr=probe.stderr)
        assert probe.returncode == 0 and done_marker not in probe.stdout, probe.stdout + probe.stderr
        (root / "done.note").write_text(note)
        (root / "done.screen").write_text(p.screen(poll, address))
        print("done inert note once, trusted body from real hook/inbox, exact real reply, delivery settled", flush=True)
        doctor_env = dict(base_env)
        doctor_env.update(json.loads((root / "hook-env.json").read_text()))
        doctor_prompt_path = root / "doctor.prompt"
        doctor_env.update(ND_HC_LIVE_MODE="doctor", ND_HC_LIVE_PROMPT=str(doctor_prompt_path))
        doctor_hook_env = {key: value for key, value in doctor_env.items() if key.startswith("ND_HC_")}
        doctor_hook_env["ND_HC_LIVE_MODE"] = "doctor-hook"
        (root / "hook-env.json").write_text(json.dumps(doctor_hook_env))
        doctor = subprocess.run([helper, "--ignored", "--exact", "live_note", "--nocapture"],
                                env=doctor_env, cwd=REPO, capture_output=True, text=True, timeout=60)
        recorder.note("done Doctor accepted", command=[helper, "--ignored", "--exact", "live_note", "--nocapture"],
                      rc=doctor.returncode, stdout=doctor.stdout, stderr=doctor.stderr)
        assert doctor.returncode == 0, doctor.stdout + doctor.stderr
        assert doctor.stdout.count("ND_HC_INPUT_OUTCOME Delivered") == 1, doctor.stdout
        doctor_prompt = doctor_prompt_path.read_text()
        assert doctor_prompt.startswith("Namedrop Doctor assistance request for this exact pane"), doctor_prompt
        doctor_note = (f": Namedrop Doctor request {hashlib.sha256(doctor_prompt.encode()).hexdigest()} waiting. "
                       "Read Namedrop hook context. If absent, run namedrop doctor.")
        doctor_records = p.wait_for(hook_records, lambda records: any(
            item["input"].get("prompt") == doctor_note for item in records), 90)
        doctor_hooks = [item for item in doctor_records if item["input"].get("prompt") == doctor_note]
        assert len(doctor_hooks) == 1, doctor_hooks
        doctor_context = doctor_hooks[0]["output"].get("hookSpecificOutput", {}).get("additionalContext", "")
        assert doctor_prompt in doctor_context, doctor_hooks
        (root / "doctor.context").write_text(doctor_context)
        (root / "doctor.note").write_text(doctor_note)
        replay_env = dict(doctor_env, ND_HC_LIVE_MODE="doctor-replay")
        doctor_replay = subprocess.run([helper, "--ignored", "--exact", "live_note", "--nocapture"],
                                      input=json.dumps({"hook_event_name": "UserPromptSubmit", "session_id": session,
                                                        "prompt": doctor_note}),
                                      env=replay_env, cwd=REPO, capture_output=True, text=True, timeout=60)
        recorder.note("Doctor hook consumed replay", command=[helper, "--ignored", "--exact", "live_note", "--nocapture"],
                      rc=doctor_replay.returncode, stdout=doctor_replay.stdout, stderr=doctor_replay.stderr)
        assert doctor_replay.returncode == 0, doctor_replay.stdout + doctor_replay.stderr
        replay_output = next(json.loads(line[len("ND_HC_HOOK_RESULT "):]) for line in doctor_replay.stdout.splitlines()
                             if line.startswith("ND_HC_HOOK_RESULT "))
        replay_context = replay_output.get("hookSpecificOutput", {}).get("additionalContext", "")
        assert doctor_prompt not in replay_context and "Namedrop Doctor assistance request" not in replay_context, replay_output
        doctor_terminal = p.wait_for(lambda: poll.ok("terminal.get", {"terminal": address}),
                   lambda item: (item.get("status") or {}).get("state") in ("done", "blocked"), 120)
        if (doctor_terminal.get("status") or {}).get("state") == "blocked":
            recorder.note("Doctor reached a repair permission, decline in scratch test", terminal=doctor_terminal)
            rpc.ok("terminal.keys", {"terminal": address, "keys": ["esc"]})
            p.wait_for(lambda: poll.ok("terminal.get", {"terminal": address}),
                       lambda item: (item.get("status") or {}).get("state") in ("idle", "done"), 60)
        print("done Doctor accepted, full assistance context from real hook once, replay consumed", flush=True)
        terminal = rpc.ok("terminal.get", {"terminal": address})
        rpc.ok("terminal.send", {"terminal": address, "text": "/exit"})
        p.wait_for(lambda: poll.ok("terminal.get", {"terminal": address}), lambda t: t.get("state") == "live" and t.get("status") is None and (t.get("foreground") or {}).get("pid") != (terminal.get("foreground") or {}).get("pid"), 60)
        sentinel = root / "UNSAFE_SHELL_INPUT"
        deliver(f"touch {sentinel}", "safe")
        time.sleep(1)
        assert not sentinel.exists(), "agent prompt ran in the login shell"
        assert str(sentinel) not in p.screen(poll, address), "agent prompt was pasted into the login shell"
        print("exited-agent input never typed into shell", flush=True)
        return 0
    finally:
        recorder.save()
        try:
            if app is not None:
                p.app("do", "app.quit", "{}", timeout=10)
            if rpc is not None:
                for terminal in rpc.ok("terminal.list", {})["terminals"]:
                    rpc.call("terminal.kill", {"terminal": terminal["address"]})
                p.hcx("server", "stop", check=False)
        except Exception as error:
            print("scratch cleanup failed: " + str(error), file=sys.stderr, flush=True)
        link = Path(p.REAL_HOME) / ".local/bin/claude"
        target = os.readlink(link)
        (root / "claude-readlink.txt").write_text(target + "\n")
        print("claude symlink " + target, flush=True)
        assert target.startswith(str(Path(p.REAL_HOME) / ".local/share/claude/")), target
        print("live evidence " + str(root), flush=True)


if __name__ == "__main__":
    sys.exit(main())
