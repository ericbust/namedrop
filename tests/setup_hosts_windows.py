"""Exercise the wizard adapters against disposable real Rex and Herdr servers."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from unittest.mock import patch

import herdr_windows_live as live
from rex_windows_install import WindowsRexInstallFixture

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "windows/setup"))
import hosts


def rex(dest):
    with WindowsRexInstallFixture("setup", dest / "bin/namedrop.exe", Path(shutil.which("rex"))) as f:
        with patch.dict(os.environ, f.env, clear=True):
            hosts.register("rex", dest)
            assert Path(f.about()["launcher"]).samefile(dest / "bin/namedrop.exe")
            hosts.remove("rex", dest)
            assert not f.module.exists()
    print("Rex registration and removal passed")


def desktop(dest, root):
    core = shutil.which("herdr-core")
    env = dict(live.environment(root), HC_SOCKET=r"\\.\pipe\herdr-core-" + root.name + ".sock",
               HC_SESSION=root.name, HERDR_APP_BIN_PATH=shutil.which("herdr-app"))
    try:
        live.run(root, env, core, "server", "start")
        with patch.dict(os.environ, env, clear=True):
            record = root / "HOME/.config/namedrop/hc.json"
            hosts.register("desktop", dest)
            assert record.exists()
            hosts.remove("desktop", dest)
            assert not record.exists()
    finally:
        live.run(root, env, core, "server", "stop")
    print("Desktop registration and removal passed")


def tui(dest, root):
    exe = shutil.which("herdr")
    socket = str(root / "herdr.sock")
    env = dict(live.environment(root), HERDR_SOCKET_PATH=socket, HERDR_BIN_PATH=exe)
    with subprocess.Popen([exe, "server"], cwd=root, env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                          creationflags=subprocess.CREATE_NO_WINDOW) as server:
        try:
            live.wait_for(server, lambda: socket in os.listdir(r"\\.\pipe"))
            def linked():
                return json.loads(live.run(root, env, exe, "plugin", "list", "--json"))["result"]["plugins"]
            with patch.dict(os.environ, env, clear=True):
                hosts.register("tui", dest)
                assert linked()
                hosts.remove("tui", dest)
                assert not linked()
        finally:
            if server.poll() is None:
                try:
                    live.run(root, env, exe, "server", "stop")
                    server.wait(5)
                finally:
                    if server.poll() is None:
                        server.kill()
    print("TUI registration and removal passed")


if __name__ == "__main__":
    dest = Path(sys.argv[1]).resolve(strict=True)
    rex(dest)
    for check in (desktop, tui):
        with tempfile.TemporaryDirectory(prefix="nd-wiz-") as tmp:
            check(dest, Path(tmp))
