"""Exercise Namedrop with private Windows Herdr TUI and Desktop core servers."""
import base64
import hashlib
import http.client
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
from contextlib import contextmanager

if sys.argv[1:2] != ["--standin"]:
    from rex_windows_live import build, wait_for


def environment(root):
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(
        ("HERDR", "HC_", "XDG_", "REX_", "NAMEDROP_", "CLAUDE", "CODEX", "ND_TEST_"))}
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME", "TEMP", "TMP",
                "HERDR_APP_HOME", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "NAMEDROP_STATE_DIR"):
        env[key] = str(root / key)
        Path(env[key]).mkdir()
    config = root / "HOME/.config/namedrop"
    config.mkdir(parents=True)
    (config / "settings.json").write_text('{"check_for_updates": false}\n')
    return env


def run(root, env, *cmd):
    result = subprocess.run(cmd, env=env, cwd=root, capture_output=True, text=True,
                            encoding="utf-8", timeout=35)
    if result.returncode:
        raise RuntimeError(f"{cmd}: {result.stdout}\n{result.stderr}")
    return result.stdout


def check(root, env, tests, endpoint, pane, pid, core=""):
    out = run(root, dict(env, ND_TEST_ENDPOINT=endpoint, ND_TEST_PANE=pane,
                         ND_TEST_PID=str(pid), ND_TEST_CORE=core),
              tests, "--ignored", "--exact", "mux::tests::windows_live_herdr", "--nocapture")
    assert "windows_live_herdr ... ok" in out, out


def plugin(root, env, exe, binary):
    from package_windows import filter_windows_manifest

    source = Path(__file__).resolve().parents[1]
    package = root / "Namedrop test plugin"
    (package / "bin").mkdir(parents=True)
    (package / "scripts").mkdir()
    manifest = (source / "herdr-plugin.toml").read_text(encoding="utf-8")
    (package / "herdr-plugin.toml").write_text(
        filter_windows_manifest(manifest, tomllib.loads(manifest)["version"]), encoding="utf-8")
    shutil.copy2(source / "scripts/run.py", package / "scripts/run.py")
    shutil.copy2(binary, package / "bin/namedrop.exe")
    # Copy the release metadata when testing an installed build. The
    # update action is cancelled at its first prompt and never goes online.
    installed = Path(binary).resolve().parents[1]
    if (installed / ".namedrop-install.json").is_file():
        shutil.copy2(installed / ".namedrop-install.json", package)
        shutil.copy2(installed / "herdr-plugin.toml", package)
        if (installed / "python/python.exe").is_file():
            shutil.copytree(installed / "python", package / "python")
    run(root, env, exe, "plugin", "link", package, "--enabled")


def action(root, env, exe, server, name):
    run(root, env, exe, "plugin", "action", "invoke", name, "--plugin", "namedrop")

    def activated():
        logs = json.loads(run(root, env, exe, "plugin", "log", "--plugin", "namedrop"))["result"]["logs"]
        for record in logs:
            if record.get("action_id") == name and "exit_code" in record:
                assert record["status"] == "succeeded", record
                response = json.loads(record["stdout"])
                if name in ("setup-windows", "update-windows"):
                    tab = response["result"]["plugin_pane"]
                    assert tab["entrypoint"] == name, tab
                    return tab["pane"]["pane_id"]
                data = response["data"]
                if name == "activate-windows":
                    assert data["activated"], record
                else:
                    assert data["result"]["type"] == "ok", record
                return True
        return False

    return wait_for(server, activated)


def activate(root, env, exe, server):
    action(root, env, exe, server, "activate-windows")
    def read(pane):
        return run(root, env, exe, "pane", "read", pane, "--format", "text")

    setup = action(root, env, exe, server, "setup-windows")
    wait_for(server, lambda: "Press Enter" in read(setup))
    report = read(setup)
    assert all(item in report for item in ("Setup complete", "claude-code", "codex")), report
    run(root, env, exe, "pane", "send-keys", setup, "enter")
    update = action(root, env, exe, server, "update-windows")
    manifest = root / "Namedrop test plugin/.namedrop-install.json"
    if manifest.exists():
        before = manifest.read_bytes()
        wait_for(server, lambda: "[y/N]" in read(update))
        run(root, env, exe, "pane", "send-keys", update, "enter")
        wait_for(server, lambda: "Update cancelled" in read(update))
        assert manifest.read_bytes() == before
    else:
        wait_for(server, lambda: "source checkout" in read(update))
    run(root, env, exe, "pane", "send-keys", update, "enter")
    action(root, env, exe, server, "doctor-windows")
    removed = json.loads(run(root, env, exe, "plugin", "unlink", "namedrop"))
    assert removed["result"]["removed"], removed


def observe(root, env, exe, binary, pane):
    """Receive an actual frame, close the liveness pipe, and retain the shell."""
    seen = threading.Event()
    marker = b"ND_LIVE_OBSERVER"
    with subprocess.Popen(
        [binary, "dashboard-observer-guard", pane["terminal_id"]],
        cwd=root, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    ) as guard:
        def frames():
            for line in guard.stdout:
                frame = json.loads(line)
                if frame.get("type") == "terminal.frame" and marker in base64.b64decode(frame["bytes"]):
                    seen.set()

        reader = threading.Thread(target=frames, daemon=True)
        reader.start()
        try:
            run(root, env, exe, "pane", "run", pane["pane_id"], "echo " + marker.decode())
            assert seen.wait(8), "Missing Herdr observer frame"
            assert guard.poll() is None
            guard.stdin.close()
            assert guard.wait(5) == 0
            reader.join(3)
            assert not reader.is_alive(), "Observer child still holds the pipe"
            assert marker.decode() in run(root, env, exe, "pane", "read", pane["pane_id"],
                                          "--format", "text")
        finally:
            if guard.poll() is None:
                guard.kill()


def channels_viewer(root, env, exe, binary, pane):
    state = Path(env["NAMEDROP_STATE_DIR"]) / "peek-fixture"
    key = (state / "space-key").read_text()
    dashboard = state / "dashboard"
    child_env = dict(env, NAMEDROP_STATE_DIR=str(state))
    child_env.pop("HERDR_SOCKET_PATH")
    with subprocess.Popen(
        [binary, "--plugin-state", state, "dashboard-server"], cwd=root,
        env=child_env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    ) as server:
        try:
            wait_for(server, lambda: (dashboard / "server.json").is_file())
            port = json.loads((dashboard / "server.json").read_text())["port"]
            cookie = f"namedrop_dashboard_{port}=" + (dashboard / "session").read_text().strip()
            connection = http.client.HTTPConnection("127.0.0.1", port, timeout=8)
            try:
                connection.request("GET", f"/w/{key}/participants/address-a/live",
                                   headers={"Cookie": cookie})
                response = connection.getresponse()
                assert response.status == 200, response.status
                first = json.loads(response.readline())
                assert first["kind"] == "reset" and first["continuity"], first["kind"]
                run(root, env, exe, "pane", "run", pane, "echo CHANNELS_STREAM_OK")
                for _ in range(32):
                    item = json.loads(response.readline())
                    if b"CHANNELS_STREAM_OK" in base64.b64decode(item.get("bytes", "")):
                        break
                else:
                    raise AssertionError("Missing live terminal output in Channels")
                response.close()
            finally:
                connection.close()
        finally:
            if server.poll() is None:
                server.terminate()
                server.wait(5)
    print("Verified authenticated Channels live peek with real Herdr terminal output")


def tui(root, exe, tests, binary):
    socket = str(root / "herdr.sock")
    env = dict(environment(root), HERDR_SOCKET_PATH=socket, HERDR_BIN_PATH=str(exe))
    with (root / "server.log").open("wb") as log, subprocess.Popen(
        [exe, "server"], cwd=root, env=env, stdin=subprocess.DEVNULL, stdout=log,
        stderr=log, creationflags=subprocess.CREATE_NO_WINDOW
    ) as server:
        try:
            wait_for(server, lambda: socket in os.listdir(r"\\.\pipe"))
            assert not json.loads(run(root, env, exe, "workspace", "list"))["result"]["workspaces"]
            plugin(root, env, exe, binary)
            space = json.loads(run(root, env, exe, "workspace", "create",
                                   "--cwd", root, "--label", "private"))
            pane = space["result"]["root_pane"]["pane_id"]
            check(root, env, tests, socket, pane, server.pid)
            channels_viewer(root, env, exe, binary, pane)
            observe(root, env, exe, binary, space["result"]["root_pane"])
            activate(root, env, exe, server)
            print("Verified Herdr TUI live observer, activation, setup, update guard, Doctor launch, identity, survey, process, input and screen")
        finally:
            try:
                if server.poll() is None:
                    run(root, env, exe, "server", "stop")
                    server.wait(5)
            finally:
                if server.poll() is None:
                    server.terminate()


@contextmanager
def window(root, env, core):
    app = shutil.which("herdr-app")
    if not app:
        raise SystemExit("Missing herdr-app.exe on PATH")
    home = Path(env["HERDR_APP_HOME"])
    env.update(HERDR_APP_BIN_PATH=app, HERDR_APP_ID=root.name, HERDR_APP_NO_UPDATE="1",
               HERDR_TELEMETRY="0", DO_NOT_TRACK="1", HERDR_CORE_DIRS=str(core.parent))
    (home / "settings.json").write_text(json.dumps({
        "core": str(core), "updates": "off", "telemetry": False,
    }))
    startup = subprocess.STARTUPINFO()
    startup.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    startup.wShowWindow = subprocess.SW_HIDE
    with (root / "window.log").open("wb") as log, subprocess.Popen(
        [app], env=env, cwd=root, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
        startupinfo=startup,
    ) as child:
        try:
            wait_for(child, (home / "herdr-app.sock").exists)
            assert not json.loads(run(root, env, app, "status"))["errors"]
            assert not json.loads(run(root, env, app, "ls"))["spaces"]
            yield dict(env, ND_TEST_WINDOW="1")
            assert not json.loads(run(root, env, app, "ls"))["spaces"]
        finally:
            if child.poll() is None:
                child.terminate()


@contextmanager
def bridge(root, env, binary, endpoint):
    state = Path(env["NAMEDROP_STATE_DIR"])
    base = state / "hc-bridge" / hashlib.sha256(endpoint.encode()).hexdigest()
    args = [binary, "--plugin-state", state, "--endpoint", endpoint, "hc", "bridge"]
    with (root / "bridge.log").open("wb") as log, subprocess.Popen(
        args, env=env, cwd=root, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
    ) as child:
        def ready():
            try:
                return json.loads(base.with_suffix(".json").read_bytes()) == {
                    "pid": child.pid, "connected": True}
            except (FileNotFoundError, json.JSONDecodeError):
                return False

        try:
            wait_for(child, ready)
            run(root, env, *args)
            assert child.poll() is None and ready()
            yield
            lock = base.with_suffix(".lock")
            lock.rename(base.with_suffix(".old"))
            lock.write_bytes(b"replacement")
            assert child.wait(12) == 0
            assert lock.read_bytes() == b"replacement"
        except Exception:
            print((root / "bridge.log").read_text(errors="replace")[-600:])
            raise
        finally:
            if child.poll() is None:
                child.terminate()


def popup(root, env, core, tests, status):
    app = env["HERDR_APP_BIN_PATH"]

    def action(name, /, **params):
        return json.loads(run(root, env, app, "do", name, json.dumps(params)))

    space = action("space.new", name="Doctor test", folder=str(root), machine="")
    try:
        assert action("mod.open", name="namedrop-doctor")["ok"]
        request = Path(env["NAMEDROP_STATE_DIR"]) / "hc/popup-request.json"
        deadline = time.monotonic() + 12
        while True:
            if request.exists():
                terminal = json.loads(request.read_bytes())["terminal"]
                screen = run(root, env, core, "read", terminal)
                if "Doctor" in screen:
                    assert "✕ unavailable" not in screen, screen[:300]
                    break
            assert time.monotonic() < deadline, "Doctor did not open"
            time.sleep(0.1)
        run(root, env, core, "keys", terminal, "down")
        time.sleep(0.25)
        assert "Doctor" in run(root, env, core, "read", terminal)
        run(root, env, core, "keys", terminal, "esc")
        deadline = time.monotonic() + 6
        while any(t["address"] == terminal for t in json.loads(run(root, env, core, "ls"))["terminals"]):
            assert time.monotonic() < deadline, "Escape did not close Doctor"
            time.sleep(0.1)
        delivery(root, env, core, tests, status, space)
    finally:
        action("space.close", id=space["space"], confirmed=True)


def standin(wrapper, runtime, target):
    print(f"\x1b]7501;state=idle:app={runtime}\x07", flush=True)
    subprocess.run(["powershell.exe", "-NoProfile", "-NonInteractive", "-ExecutionPolicy",
                    "Bypass", "-File", wrapper], input=json.dumps({"session_id": "private"}),
                   text=True, check=True, timeout=8)
    text = input()
    print(f"\x1b]7501;state=working:app={runtime}\x07", flush=True)
    Path(target).write_text(text, encoding="utf-8")
    time.sleep(25)


def delivery(root, env, core, tests, status, space):
    for runtime, package in (("claude-code", ".claude"), ("codex", ".agents")):
        wrapper = Path(env["HOME"]) / package / "skills/namedrop/scripts/session-start.ps1"
        assert wrapper.is_file()
        target = root / (runtime + ".txt")
        env = env.copy()
        env.pop("ND_TEST_WINDOW", None)
        # Supply argv directly so the stand-in is the foreground process.
        params = {"argv": [sys.executable, "-I", str(Path(__file__).resolve()), "--standin",
                           str(wrapper), runtime, str(target)], "cwd": str(root),
                  "labels": {"herdr.space": space["space"], "herdr.tab": space["tab"]},
                  "no_parent": True, "keep": False, "size": {"cols": 80, "rows": 24}}
        request = {"jsonrpc": "2.0", "id": 1, "method": "terminal.run", "params": params}
        with open(env["HC_SOCKET"], "r+b", buffering=0) as pipe:
            pipe.write((json.dumps(request) + "\n").encode())
            address = json.loads(pipe.readline())["result"]["address"]
        try:
            deadline = time.monotonic() + 12
            while True:
                terminal = json.loads(run(root, env, core, "get", address))
                assert terminal["state"] == "live", run(root, env, core, "read", address)
                binding = terminal["labels"].get("namedrop.session")
                if binding and terminal["reported"]:
                    break
                assert time.monotonic() < deadline, terminal
                time.sleep(0.1)
            assert json.loads(binding)["session"] == "private"
            check(root, dict(env, ND_TEST_RUNTIME=runtime), tests, "hc:" + env["HC_SOCKET"],
                  address, status["pid"], "hc:" + status["core"]["id"])
            while not target.exists():
                assert time.monotonic() < deadline, runtime
                time.sleep(0.05)
            assert target.read_text(encoding="utf-8") == "accepted"
        finally:
            if terminal["state"] == "live":
                run(root, env, core, "kill", address)
        print("Verified herdr-core binding and guarded prompt delivery for", runtime)


def desktop(root, exe, tests, binary):
    socket = r"\\.\pipe\herdr-core-" + root.name + ".sock"
    env = dict(environment(root), HC_SOCKET=socket, HC_SESSION=root.name)
    try:
        status = json.loads(run(root, env, exe, "server", "start"))
        assert status["live"] == 0, status
        term = json.loads(run(root, env, exe, "run", "--bg", "cmd.exe /d /q"))
        endpoint = "hc:" + status["core"]["id"]
        env["HERDR_APP_BIN_PATH"] = shutil.which("herdr-app") or ""
        install = [binary, "--json", "hc", "install", "--input-json", '{"confirmed":true}']
        for _ in range(2):
            assert json.loads(run(root, env, *install))["status"] == "ok"
        with window(root, env, exe) as active, bridge(root, active, binary, endpoint):
            check(root, active, tests, "hc:" + socket, term["address"], status["pid"],
                  "hc:" + status["core"]["id"])
            popup(root, active, exe, tests, status)
        removed = json.loads(run(root, env, *install, "--remove"))["data"]
        assert removed["removed"] and removed["state_preserved"], removed
        print("Verified Desktop registration, bridge, spaces, tabs and Doctor keyboard input")
        print("Verified herdr-core", status["version"], "identity, process, input and screen")
    finally:
        run(root, env, exe, "server", "stop")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--standin"]:
        standin(*sys.argv[2:])
        sys.exit(0)
    if os.name != "nt":
        raise SystemExit("This test needs Windows")
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
    binary = os.environ.get("NAMEDROP_TEST_BINARY") or build("build", "--bin", "namedrop", "--offline")
    tests = build("test", "--lib", "--no-run", "--offline")
    for verify, exe in [(tui, "herdr"), (desktop, "herdr-core")]:
        if len(sys.argv) > 1 and exe not in sys.argv[1:]:
            continue
        path = shutil.which(exe)
        if not path:
            raise SystemExit(f"Missing {exe}.exe on PATH")
        fixture = tempfile.TemporaryDirectory(prefix="nd-herdr-")
        try:
            verify(Path(fixture.name), Path(path).resolve(), tests, binary)
        finally:
            for attempt in range(51):
                try:
                    fixture.cleanup()
                    break
                except PermissionError:
                    if attempt == 50:
                        raise
                    time.sleep(0.1)
