#!/usr/bin/env python3
"""Exercise the real MuxInput adapter against an isolated core and claude-personal.

Retains scratch evidence on success and failure. FakeMux seeds a durable
delivery and supplies hook discovery; delivery itself and Claude are real.
"""
import hashlib
import importlib.util
import json
import os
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
raw = sys.stdin.read()
data = json.loads(raw)
if data.get("hook_event_name") == "SessionStart":
    (root / "session.json").write_text(raw)
    print("{}")
elif data.get("prompt", "").startswith(("Namedrop message ", ": Namedrop message ")):
    env = dict(os.environ)
    env.update(json.loads((root / "hook-env.json").read_text()))
    result = subprocess.run([helper, "--ignored", "--exact", "live_note", "--nocapture"],
                            input=raw, capture_output=True, text=True, env=env, timeout=55)
    prefix = "ND_HC_HOOK_RESULT "
    outputs = [line[len(prefix):] for line in result.stdout.splitlines() if line.startswith(prefix)]
    record = {"input": data, "rc": result.returncode, "stdout": result.stdout, "stderr": result.stderr}
    if result.returncode == 0 and len(outputs) == 1:
        record["output"] = json.loads(outputs[0])
    with (root / "hooks.jsonl").open("a") as log:
        log.write(json.dumps(record) + "\n")
    if "output" not in record:
        sys.exit(1)
    print(json.dumps(record["output"]))
else:
    print("{}")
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
        hook.write_text(HOOK.replace("HELPER_PATH", repr(helper)).replace("ROOT_PATH", repr(str(root))))
        p.setup([])
        settings = root / "work/claude/.claude/settings.json"
        settings.parent.mkdir(parents=True, exist_ok=True)
        command = f"/usr/bin/python3 {hook}"
        settings.write_text(json.dumps({"hooks": {
            event: [{"hooks": [{"type": "command", "command": command, "timeout": 60}]}]
            for event in ("SessionStart", "UserPromptSubmit")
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
        base_env = dict(os.environ)
        base_env.update(ND_HC_LIVE_ROOT=str(root), ND_HC_LIVE_ENDPOINT="hc:" + p.socket_path(),
                        ND_HC_LIVE_SESSION=session, ND_HC_TEST_TERMINAL=address)
        marker = "HC_DELIVERY_IDLE_ONCE"

        def seed(request, body):
            env = dict(base_env)
            path = root / (request + ".prompt")
            env.update(ND_HC_LIVE_MODE="seed", ND_HC_LIVE_REQUEST=request,
                       ND_HC_LIVE_STATE=str(root / (request + "-state")),
                       ND_HC_LIVE_BODY=body, ND_HC_LIVE_PROMPT=str(path))
            result = subprocess.run([helper, "--ignored", "--exact", "live_note", "--nocapture"],
                                    env=env, cwd=REPO, capture_output=True, text=True, timeout=60)
            recorder.note("durable seed", request=request, rc=result.returncode,
                          stdout=result.stdout, stderr=result.stderr)
            assert result.returncode == 0, result.stdout + result.stderr
            env["ND_HC_LIVE_MODE"] = "hook"
            (root / "hook-env.json").write_text(json.dumps({key: value for key, value in env.items()
                                                           if key.startswith("ND_HC_")}))
            return path.read_text()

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

        idle_prompt = seed("idle", f"Reply exactly {marker}.")
        deliver(idle_prompt, "accepted")
        p.wait_for(lambda: poll.ok("terminal.get", {"terminal": address}), lambda t: (t.get("status") or {}).get("state") == "done", 90)
        idle_hooks = [item for item in hook_records() if item["input"].get("prompt") == idle_prompt]
        assert len(idle_hooks) == 1, idle_hooks
        p.wait_for(replies, lambda answers: marker in answers, 90)
        assert replies().count(marker) == 1, replies()
        (root / "idle.screen").write_text(p.screen(poll, address))
        print("idle full prompt submitted once and replied", flush=True)
        terminal = rpc.ok("terminal.get", {"terminal": address})
        done_marker = "HC_DELIVERY_DONE_ONCE"
        done_prompt = seed("done", f"Reply exactly {done_marker}. Do not run commands.")
        digest = hashlib.sha256(done_prompt.encode()).hexdigest()
        expected_note = (f": Namedrop message {digest} waiting from the person. "
                         "Read Namedrop hook context. If absent, run namedrop delivery inbox.")
        # Every negative sees a fresh outstanding pointer. The subsequent real
        # success also proves the probes did not consume that pointer.
        for name, submitted, submitted_session, discovery in (
            ("altered-hash", expected_note.replace(digest, ("0" if digest[0] != "0" else "1") + digest[1:]), session, None),
            ("leading-space", " " + expected_note, session, None),
            ("trailing-space", expected_note + " ", session, None),
            ("draft", "draft " + expected_note, session, None),
            ("wrong-session", expected_note, "wrong-session", None),
            ("herdr", expected_note, session, "foreign-herdr-socket"),
            ("rex", expected_note, session, "rex:foreign-rex-socket"),
        ):
            env = dict(base_env)
            env.update(json.loads((root / "hook-env.json").read_text()))
            if discovery:
                env["ND_HC_LIVE_DISCOVERY_ENDPOINT"] = discovery
            probe = subprocess.run([helper, "--ignored", "--exact", "live_note", "--nocapture"],
                                   input=json.dumps({"hook_event_name": "UserPromptSubmit",
                                                     "session_id": submitted_session, "prompt": submitted}),
                                   env=env, capture_output=True, text=True, timeout=60)
            recorder.note("negative hook auth", case=name, rc=probe.returncode,
                          stdout=probe.stdout, stderr=probe.stderr)
            assert probe.returncode == 0 and done_marker not in probe.stdout, probe.stdout + probe.stderr
        deliver(done_prompt, "accepted")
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
        assert all(ch.isascii() and (ch.isalnum() or ch in " .,-_@#:") for ch in note), note
        context = done_hooks[0]["output"].get("hookSpecificOutput", {}).get("additionalContext", "")
        assert done_marker in context, "product hook did not inject stored body"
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
        print("done inert note submitted once, durable body injected, real Claude replied", flush=True)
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
