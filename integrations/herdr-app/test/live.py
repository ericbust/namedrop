#!/usr/bin/env python3
"""Run only in the Lane B scratch app. Saves receipts and always closes what it starts."""
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

REPO = Path(__file__).resolve().parents[3]
ROOT = Path("/tmp/ndhc-b")
OUT = REPO / "experimental/hc/lanes/b-live"
SPIKE = REPO / "experimental/hc/spike"


def main():
    if os.environ.get("ND_HC_ROOT") != str(ROOT) or os.environ.get("ND_HC_SESSION") != "nd-b":
        sys.exit("Set ND_HC_ROOT=/tmp/ndhc-b and ND_HC_SESSION=nd-b.")
    OUT.mkdir(parents=True, exist_ok=True)
    if (ROOT / "run/herdr-core/nd-b.sock").exists() or (ROOT / "app-home/herdr-app.sock").exists():
        sys.exit("Lane B scratch socket already exists; inspect its owner before running.")
    env = {"ND_HC_ROOT": str(ROOT), "ND_HC_SESSION": "nd-b", "PATH": "/usr/bin:/bin"}
    receipts = open(OUT / "commands.jsonl", "w")

    def command(*args, check=True):
        result = subprocess.run([str(SPIKE / "hcx"), *args], env=env, capture_output=True, text=True, timeout=30)
        receipts.write(json.dumps({"args": args, "code": result.returncode, "stdout": result.stdout, "stderr": result.stderr}) + "\n")
        receipts.flush()
        if check and result.returncode:
            raise RuntimeError(f"hcx {args}: {result.returncode}: {result.stderr}")
        return result

    def app(name, args=None):
        return json.loads(command("--app", "do", name, json.dumps(args or {})).stdout)

    template = REPO / "integrations/herdr-app/launcher"
    actions = {"activate": "Activate", "name": "Name this pane", "manage": "Manage",
               "doctor": "Doctor", "status": "Agent status", "tour": "Tour",
               "channels": "Channels", "pause": "Pause", "resume": "Resume", "deactivate": "Deactivate"}
    stub = ROOT / "bin/namedrop-stub"
    argv_log = ROOT / "argv.jsonl"
    stub.parent.mkdir(parents=True, exist_ok=True)
    stub.write_text('#!/usr/bin/python3\nimport json,sys\nfrom pathlib import Path\nwith Path("/tmp/ndhc-b/argv.jsonl").open("a") as f: f.write(json.dumps(sys.argv[1:])+"\\n")\nif "doctor" in sys.argv: print("stub doctor refusal",file=sys.stderr); sys.exit(65)\n')
    stub.chmod(0o755)
    argv_log.write_text("")
    for action, title in actions.items():
        mod = ROOT / "app-home/mods" / ("namedrop-" + action)
        mod.mkdir(parents=True, exist_ok=True)
        main = (template / "main.js").read_text().replace("__ACTION__", action).replace("__TITLE__", title)
        (mod / "main.js").write_text(main)
        manifest = json.loads((template / "mod.json").read_text())
        manifest["palette"] = [{"title": "Namedrop: " + title, "command": "mod.open", "args": {"name": "namedrop-" + action}}]
        (mod / "mod.json").write_text(json.dumps(manifest))
        (mod / "config.json").write_text(json.dumps({"namedrop": str(stub)}))
    core_started = False
    process = None
    rpc = None
    app_log = None
    try:
        for action in actions:
            command("--app", "check", str(ROOT / "app-home/mods" / ("namedrop-" + action)))
        command("server", "start")
        core_started = True
        spec = importlib.util.spec_from_file_location("hc_probe", SPIKE / "probe.py")
        probe = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(probe)
        rpc = probe.Rpc()
        app_log = open(OUT / "app.log", "w")
        process = subprocess.Popen([str(SPIKE / "hcx"), "--app"], env=env, stdout=app_log, stderr=app_log)
        deadline = time.monotonic() + 15
        while command("--app", "status", check=False).returncode:
            if time.monotonic() > deadline:
                raise RuntimeError("scratch app did not open")
            time.sleep(0.2)
        space = app("space.new", {"name": "Namedrop launchers", "folder": str(ROOT / "work")})
        target = space["terminal"]
        app("overlay.close", {"id": "frame-welcome"})
        for action in actions:
            app("pane.focus", {"terminal": target})
            app("mod.open", {"name": "namedrop-" + action})
            expected = ["hc", "action", action, "--terminal", target]
            deadline = time.monotonic() + 5
            while True:
                logged = [json.loads(line) for line in argv_log.read_text().splitlines()]
                if expected in logged:
                    break
                if time.monotonic() > deadline:
                    raise AssertionError(f"launcher missing action argv: {expected!r}, got {logged!r}")
                time.sleep(.1)
        status = json.loads(command("--app", "status").stdout)
        (OUT / "status.json").write_text(json.dumps(status, indent=2))
        if status.get("errors"):
            raise AssertionError(status["errors"])
        shutil.copyfile(argv_log, OUT / "argv.jsonl")
        print("All ten mod.open launchers reached the stub with the focused terminal. Physical shortcut dispatch still requires a keypress in the scratch window.")
    finally:
        try:
            if process is not None:
                try:
                    command("--app", "do", "app.quit", "{}", check=False)
                finally:
                    try:
                        process.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        process.terminate()
                        try:
                            process.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.wait(timeout=5)
                    (ROOT / "app-home/herdr-app.sock").unlink(missing_ok=True)
        finally:
            if rpc is not None:
                rpc.close()
            try:
                if core_started:
                    command("server", "stop", check=False)
            finally:
                if app_log is not None:
                    app_log.close()
                receipts.close()


if __name__ == "__main__":
    main()
