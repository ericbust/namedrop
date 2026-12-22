"""Exercise the actual setup EXE without touching user installations or host settings."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def verify(setup, root):
    env = os.environ.copy()
    env["PATH"] = os.pathsep.join([env["SYSTEMROOT"], str(Path(env["SYSTEMROOT"]) / "System32")])
    for key in ("HOME", "PYTHONHOME", "PYTHONPATH", "REX_SERVER"):
        env.pop(key, None)

    def run(action, program=setup, expect=True, extra=()):
        log = root / (action + ".log")
        log.unlink(missing_ok=True)
        result = subprocess.run([program, "--silent", "--" + action, "--test-root", root,
                                 "--log", log, *extra], cwd=root, env=env, timeout=120)
        message = log.read_text(encoding="utf-8-sig") if log.exists() else ""
        assert (result.returncode == 0) == expect, (action, result.returncode, message)
        print(action, "OK" if expect else "refused as expected", flush=True)

    run("detect")
    registry = root / "registry.json"
    registry.write_text('{"InstallLocation":"someone-else"}')
    run("install", expect=False)
    assert json.loads(registry.read_text())["InstallLocation"] == "someone-else"
    registry.unlink()
    run("install", expect=False, extra=("--hosts", "rex"))
    run("install")
    binary, = root.rglob("bin/namedrop.exe")
    dest = binary.parents[1]
    maintenance = dest / "Namedrop-Setup.exe"
    assert maintenance.is_file()
    entry = json.loads(registry.read_text())
    assert entry["InstallLocation"] == str(dest)
    assert entry["UninstallString"] == f'"{maintenance}" --uninstall'
    assert entry["ModifyPath"] == f'"{maintenance}" --repair'
    run("update")
    assert maintenance.is_file()
    python = dest / "python/python.exe"
    assert python.is_file()
    assert '"./python/python.exe"' in (dest / "herdr-plugin.toml").read_text(encoding="utf-8")
    original = hashlib.sha256(binary.read_bytes()).digest()
    sentinel = dest / "state" / "keep.txt"
    sentinel.parent.mkdir(exist_ok=True)
    sentinel.write_text("keep")
    other = dest / "unrelated.txt"
    other.write_text("untouched")
    binary.unlink()
    run("repair", maintenance)
    assert hashlib.sha256(binary.read_bytes()).digest() == original
    cmd = [python, "-I", "-B", dest / "scripts/run.py", "--version"]
    print(subprocess.check_output(cmd, cwd=root, env=env, text=True, timeout=15).strip())
    run("uninstall", maintenance)
    assert not registry.exists()
    assert not binary.exists() and not python.exists()
    assert sentinel.read_text() == "keep" and other.read_text() == "untouched"
    import time
    for _ in range(100):
        if not maintenance.exists():
            break
        time.sleep(.1)
    assert not maintenance.exists(), "maintenance executable was not retired"
    print("Verified repair, private interpreter, removal and state preservation")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="Namedrop setup & test ") as tmp:
        verify(Path(sys.argv[1]).resolve(strict=True), Path(tmp))
