"""Exercise the Windows Rex event reader and bridge on a private server."""

import json
import os
import shutil
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import uuid
from contextlib import contextmanager


def build(*args):
    output = subprocess.check_output(
        ["cargo", *args, "--locked", "--message-format=json-render-diagnostics"], text=True
    )
    artifacts = [json.loads(line) for line in output.splitlines()]
    return next(item["executable"] for item in artifacts if item.get("executable"))


@contextmanager
def running(command, env, root):
    with subprocess.Popen(command, cwd=root, env=env, stdin=subprocess.DEVNULL) as child:
        try:
            yield child
        finally:
            if child.poll() is None:
                child.terminate()
            child.wait(timeout=10)


def wait_for(child, probe):
    deadline = time.monotonic() + 10
    while child.poll() is None and time.monotonic() < deadline:
        if value := probe():
            return value
        time.sleep(0.05)
    raise RuntimeError(f"Fixture never became ready: {child.args}")


def verify_prompts(binary, tests):
    from rex_windows_install import WindowsRexInstallFixture

    with WindowsRexInstallFixture("prompts", Path(binary), Path(shutil.which("rex"))) as f:
        f.install(confirmed=True, check=True)
        root, state = f.root, f.state
        for runtime, package in (("claude-code", ".claude"), ("codex", ".agents")):
            wrapper = f.home / package / "skills/namedrop/scripts/session-start.ps1"
            assert wrapper.is_file(), wrapper
            ready = root / (runtime + ".json")
            session = f.rex(
                "session", "new", "--shell=none", "--env", "REX_SERVER=" + f.pipe,
                "--", sys.executable, "-I", str(Path(__file__).resolve()), "--standin",
                str(wrapper), str(state), runtime,
            ).stdout.strip()
            wait_for(f.server_proc, ready.exists)
            block = json.loads(ready.read_bytes())["block"]
            binding = state / "rex/sessions" / (block.removeprefix("block:") + ".json")
            assert binding.exists(), [p.read_text() for p in (state / "rex/refusals").glob("*.json")]
            result = subprocess.run(
                [tests, "--ignored", "--exact", "mux::rex::channel::tests::windows_live_prompt"],
                env=dict(f.env, NAMEDROP_REX_LIVE=f.pipe, NAMEDROP_TEST_BLOCK=block,
                         NAMEDROP_TEST_RUNTIME=runtime),
                cwd=root, check=True, timeout=20, stdout=subprocess.PIPE, text=True,
            )
            print(runtime, result.stdout)
            assert "windows_live_prompt ... ok" in result.stdout
            assert (root / (runtime + ".txt")).read_text() == "hello world"
            f.rex("session", "kill", session)
    print("Verified installed PowerShell hooks and prompt delivery to both stand-ins")


def verify(root, binary, tests):
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("REX_", "NAMEDROP_", "HERDR_", "HC_", "XDG_", "CODEX_", "CLAUDE_"))}
    for key in ("HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "TEMP", "TMP",
                "CODEX_HOME", "CLAUDE_CONFIG_DIR"):
        env[key] = str(root)
    pipe = rf"\\.\pipe\namedrop-test-{uuid.uuid4().hex}"
    config = root / "init.lua"
    config.touch()
    server = ["rex", "server", "run", "--listen", pipe, "--restore=false",
              "--state-dir", root / "rex", "--config", config, "--no-fs"]

    def status():
        result = subprocess.run(
            ["rex", "--autostart=false", "-S", pipe, "server", "status", "--json"],
            cwd=root, env=env, capture_output=True, timeout=5,
        )
        if result.returncode == 0:
            return json.loads(result.stdout)

    with running(server, env, root) as rex:
        info = wait_for(rex, status)
        assert info["pid"] == rex.pid and info["session_count"] == 0
        cli = ["rex", "--autostart=false", "-S", pipe, "session"]
        state = root / "state"
        state.mkdir()
        bridge = [binary, "rex", "bridge", "--endpoint", "rex:" + pipe]
        env["NAMEDROP_STATE_DIR"] = str(state)
        with running(bridge, env, root) as first:
            def recorded_host():
                for record in (state / "rex/servers").glob("*.json"):
                    try:
                        return json.loads(record.read_bytes())["host_id"]
                    except json.JSONDecodeError:
                        pass  # The bridge may still be writing the record.

            assert wait_for(first, recorded_host) == info["host_id"]
            # The bridge checks the authenticated requester before the host ID.
            # A mismatched host proves admission without starting a relay worker.
            args = {"op": "collect", "expect_host_id": "other", "from": {}}
            reply = json.loads(subprocess.check_output(
                ["rex", "--autostart=false", "-S", pipe, "-C", "namedrop", "do",
                 "namedrop.relay", "--args", json.dumps(args), "--json"],
                cwd=root, env=env, timeout=10,
            ))
            assert reply["host_id"] == info["host_id"], reply
            assert reply["result"]["status"] == "refused", reply
            assert reply["result"]["reason"] == "wrong_host", reply
            subprocess.run(bridge, cwd=root, env=env, check=True, timeout=5)
            assert first.poll() is None
            # Wake the bridge after replacing its lock. It must leave the
            # replacement alone and exit without waiting for the idle timer.
            lock, = (state / "rex-bridge").glob("*.lock")
            lock.rename(lock.with_suffix(".old"))
            lock.write_bytes(b"replacement")
            session = subprocess.check_output(
                [*cli, "new", "--shell=none", "--", "cmd.exe", "/d", "/q"],
                cwd=root, env=env, text=True, timeout=5,
            ).strip()
            assert session.startswith("session:")
            subprocess.run([*cli, "kill", session], cwd=root, env=env, check=True, timeout=5)
            assert first.wait(timeout=5) == 0
            assert lock.read_bytes() == b"replacement"
        result = subprocess.run(
            [tests, "--ignored", "--exact", "mux::rex::events::windows_live_rex_events"],
            env=dict(env, NAMEDROP_REX_LIVE=pipe), cwd=root, check=True, timeout=30,
            stdout=subprocess.PIPE, text=True,
        )
        print(result.stdout)
        assert "windows_live_rex_events ... ok" in result.stdout
        report = root / "home.json"
        session = subprocess.check_output(
            [*cli, "new", "--shell=none", "--env", "REX_SERVER=" + info["endpoint"],
             "--", sys.executable, "-I", str(Path(__file__).resolve()), "--probe",
             binary, str(report)],
            cwd=root, env=env, text=True, timeout=5,
        ).strip()
        wait_for(rex, lambda: report.exists() and report.stat().st_size)
        home = json.loads(report.read_bytes())
        assert session.startswith("session:") and home["block"].startswith("block:"), home
        assert "inside Rex" in home["help"] and home["status"] == 0, home
        subprocess.run(
            ["rex", "--autostart=false", "-S", pipe, "server", "stop"],
            cwd=root, env=env, check=True, timeout=10,
        )
        rex.wait(timeout=10)
        print(f"Verified Rex {info['rex_version']} events, pane and host identity, relay admission and bridge lock")
    verify_prompts(binary, tests)


if __name__ == "__main__":
    if os.name != "nt":
        raise SystemExit("This test needs Windows and rex.exe on PATH")
    if sys.argv[1:2] == ["--standin"]:
        root = Path(sys.argv[3]).parent
        runtime = sys.argv[4]
        print(f"\x1b]7501;state=idle:app={runtime}\x07", flush=True)
        subprocess.run(
            ["powershell.exe", "-NoLogo", "-NoProfile", "-NonInteractive",
             "-ExecutionPolicy", "Bypass", "-File", sys.argv[2]],
            input=json.dumps({"session_id": "session-1"}), text=True, check=True, timeout=7,
        )
        (root / "ready.tmp").write_text(json.dumps({"block": os.environ["REX_BLOCK"]}))
        (root / "ready.tmp").rename(root / (runtime + ".json"))
        (root / (runtime + ".txt")).write_text(input())
        print(f"\x1b]7501;state=working:app={runtime}\x07", flush=True)
        time.sleep(30)
        sys.exit(0)
    if sys.argv[1:2] == ["--probe"]:
        # Only the actual Namedrop entry point may read the inherited host.
        result = subprocess.run([sys.argv[2], "--help"], capture_output=True, text=True, timeout=8)
        with Path(sys.argv[3]).open("x", encoding="utf8") as report:
            json.dump({"block": os.environ["REX_BLOCK"], "status": result.returncode,
                       "help": result.stdout, "error": result.stderr}, report)
        sys.exit(0)
    binary = build("build", "--bin", "namedrop")
    tests = build("test", "--lib", "--no-run")
    fixture = tempfile.TemporaryDirectory()
    try:
        verify(Path(fixture.name), binary, tests)
    finally:
        # A Windows terminal host can retain its working directory briefly.
        for attempt in range(51):
            try:
                fixture.cleanup()
                break
            except PermissionError:
                if attempt == 50:
                    raise
                time.sleep(0.1)
