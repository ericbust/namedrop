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

    mod = ROOT / "app-home/mods/namedrop"
    mod.mkdir(parents=True, exist_ok=True)
    for name in ("main.js", "model.js", "mod.json", "keys.json"):
        shutil.copyfile(REPO / "integrations/herdr-app/mods/namedrop" / name, mod / name)
    stub = ROOT / "bin/namedrop-stub"
    argv_log = ROOT / "argv.jsonl"
    stub.write_text('#!/usr/bin/python3\nimport json,sys\nfrom pathlib import Path\np=Path("/tmp/ndhc-b/argv.jsonl")\nwith p.open("a") as f: f.write(json.dumps(sys.argv[1:])+"\\n")\nif sys.argv[1:3]==["address","list"]: print(json.dumps({"status":"ok","operation":"address.list","data":[]}))\nelif "doctor" in sys.argv: print("stub doctor refusal",file=sys.stderr); sys.exit(65)\n')
    stub.chmod(0o755)
    argv_log.write_text("")
    (mod / "config.json").write_text(json.dumps({"namedrop": str(stub)}))
    core_started = False
    process = None
    rpc = None
    app_log = None
    try:
        command("--app", "check", str(mod))
        command("server", "start")
        core_started = True
        spec = importlib.util.spec_from_file_location("hc_probe", SPIKE / "probe.py")
        probe = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(probe)
        rpc = probe.Rpc()
        endpoint = "hc:" + rpc.ok("server.status")["core"]["id"]
        (mod / "config.json").write_text(json.dumps({"namedrop": str(stub), "endpoint": endpoint}))
        app_log = open(OUT / "app.log", "w")
        process = subprocess.Popen([str(SPIKE / "hcx"), "--app"], env=env, stdout=app_log, stderr=app_log)
        deadline = time.monotonic() + 15
        while command("--app", "status", check=False).returncode:
            if time.monotonic() > deadline:
                raise RuntimeError("scratch app did not open")
            time.sleep(0.2)
        keys_path = ROOT / "app-home/keys.json"
        keys = json.loads(keys_path.read_text())
        keys.setdefault("global", {}).update(json.loads((mod / "keys.json").read_text())["global"])
        keys_path.write_text(json.dumps(keys, indent=2))
        space = app("space.new", {"name": "Namedrop Lane B", "folder": str(ROOT / "work")})
        target = space["terminal"]
        terminals_by_status = {}
        for index, status in enumerate(("working", "blocked", "done", "idle", "empty", "error", "unknown")):
            terminal = target if index == 0 else app("tab.new", {"space": space["space"], "name": status})["terminal"]
            terminals_by_status[status] = terminal
            rpc.ok("terminal.label", {"terminal": terminal, "labels": {"namedrop.name": status, "namedrop.status": status, "namedrop.endpoint": endpoint}})
        layout_path = ROOT / "app-home/layouts/nd-live.json"
        if not layout_path.exists():
            app("layout.clone", {"name": "main", "as": "nd-live"})
        layout = json.loads(layout_path.read_text())
        if not any(child.get("content", {}).get("mod") == "namedrop" for child in layout["children"]):
            layout["children"].append({"id": "namedrop", "type": "block", "size": {"px": 240}, "content": {"mod": "namedrop"}})
            layout_path.write_text(json.dumps(layout, indent=2))
            time.sleep(1.5)
        app("layout.switch", {"name": "nd-live"})
        app("overlay.close", {"id": "frame-welcome"})
        app("pane.focus", {"terminal": target})
        time.sleep(1)
        command("--app", "shot", str(OUT / "roster.png"))
        app("overlay.close", {"id": "toast"})
        before_notice = json.loads(command("--app", "status").stdout)
        if "toast" in before_notice.get("overlays", []):
            raise AssertionError("toast overlay remained before the needs-you transition")
        rpc.ok("terminal.label", {"terminal": terminals_by_status["idle"], "labels": {"namedrop.status": "blocked"}})
        time.sleep(1)
        command("--app", "shot", str(OUT / "needs-you-toast.png"))
        notice_status = json.loads(command("--app", "status").stdout)
        (OUT / "needs-you-status.json").write_text(json.dumps(notice_status, indent=2))
        if notice_status.get("errors"):
            raise AssertionError(notice_status["errors"])
        if "toast" not in notice_status.get("overlays", []):
            raise AssertionError("idle-to-blocked transition did not show a toast overlay")
        bindings = json.loads((mod / "keys.json").read_text())["global"]
        for name in bindings.values():
            app(name)
        deadline = time.monotonic() + 5
        while True:
            logged = [json.loads(line) for line in argv_log.read_text().splitlines()]
            expected = [["hc", "action", name.split(".")[1], "--terminal", target] for name in bindings.values()]
            if all(args in logged for args in expected):
                break
            if time.monotonic() > deadline:
                raise AssertionError(f"missing action argv: {expected!r}, got {logged!r}")
            time.sleep(0.1)
        shutil.copyfile(argv_log, OUT / "argv.jsonl")
        time.sleep(1)
        command("--app", "shot", str(OUT / "error-toast.png"))
        status = json.loads(command("--app", "status").stdout)
        (OUT / "status.json").write_text(json.dumps(status, indent=2))
        if status.get("errors"):
            raise AssertionError(status["errors"])
        print("App commands reached the stub with the focused terminal; idle-to-blocked showed a toast overlay. Inspect roster.png, needs-you-toast.png and error-toast.png. Physical shortcut dispatch still requires a keypress in the scratch window.")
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
