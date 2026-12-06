#!/usr/bin/env python3
"""Exercise the real MuxInput adapter against an isolated core and claude-personal.

Retains the scratch root on failure. A done-gate blocker is a failed acceptance
check, even when the refusal and shell-safety checks pass.
"""
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

REPO = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("hc_probe", REPO / "experimental/hc/spike/probe.py")
p = importlib.util.module_from_spec(spec)
spec.loader.exec_module(p)


def main():
    root = Path(tempfile.mkdtemp(prefix="ndhd-", dir="/tmp")).resolve()
    os.environ["ND_HC_ROOT"] = str(root)
    os.environ["ND_HC_SESSION"] = p.SESSION
    recorder = p.Recorder(root / "delivery.jsonl")
    app = None
    rpc = None
    failed = True
    try:
        p.setup([])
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
        marker = "HC_DELIVERY_IDLE_ONCE"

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

        deliver(f"Reply exactly {marker}.", "accepted")
        p.wait_for(lambda: poll.ok("terminal.get", {"terminal": address}), lambda t: (t.get("status") or {}).get("state") == "done", 90)
        text = p.screen(poll, address)
        assert text.count(f"Reply exactly {marker}.") == 1, text
        print("idle prompt delivered once", flush=True)
        done_marker = "HC_DELIVERY_DONE_ONCE"
        done_result = deliver(f"Reply exactly {done_marker}.", "safe")
        assert done_marker not in p.screen(poll, address), "refused done input was typed"
        print("done input refused without typing", flush=True)
        rpc.ok("terminal.send", {"terminal": address, "text": "/exit"})
        p.wait_for(lambda: poll.ok("terminal.get", {"terminal": address}), lambda t: t.get("state") == "live" and t.get("status") is None and (t.get("foreground") or {}).get("pid") != (terminal.get("foreground") or {}).get("pid"), 60)
        sentinel = root / "UNSAFE_SHELL_INPUT"
        deliver(f"touch {sentinel}", "safe")
        time.sleep(1)
        assert not sentinel.exists(), "agent prompt ran in the login shell"
        assert str(sentinel) not in p.screen(poll, address), "agent prompt was pasted into the login shell"
        print("exited-agent input never typed into shell", flush=True)
        if "Delivered" not in done_result:
            print("BLOCKED: hc 0.1.23 has no atomic done/program guard or draft query; prompt-to-done acceptance is unsatisfied", file=sys.stderr, flush=True)
            return 1
        failed = False
        return 0
    finally:
        recorder.save()
        if app is not None:
            p.app("do", "app.quit", "{}", timeout=10)
        if rpc is not None:
            for terminal in rpc.ok("terminal.list", {})["terminals"]:
                rpc.call("terminal.kill", {"terminal": terminal["address"]})
            p.hcx("server", "stop", check=False)
        link = Path(p.REAL_HOME) / ".local/bin/claude"
        target = os.readlink(link)
        print("claude symlink " + target, flush=True)
        assert target.startswith(str(Path(p.REAL_HOME) / ".local/share/claude/")), target
        print("live evidence " + str(root), flush=True)
        if not failed:
            shutil.rmtree(root)


if __name__ == "__main__":
    sys.exit(main())
