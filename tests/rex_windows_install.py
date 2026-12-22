"""Verify Windows standalone Rex registration on isolated private Rex servers.

Exercises `namedrop --install-preview`, `namedrop install`, `rex config reload`,
`namedrop_about` readback, idempotence, Windows `.cmd` launcher execution,
`--print-config` / manual line preservation, refusal/rollback on invalid config
or unowned modules, `namedrop install --remove`, and state preservation.

Usage:
    python tests/rex_windows_install.py --binary PATH_TO_NAMEDROP_EXE
    python tests/rex_windows_install.py PATH_TO_NAMEDROP_EXE [--rex PATH_TO_REX_EXE]

Safety guarantees:
    - Runs against the explicitly provided `namedrop.exe` binary path (never runs cargo).
    - Isolates HOME, USERPROFILE, APPDATA, LOCALAPPDATA, CODEX_HOME,
      CLAUDE_CONFIG_DIR, XDG_*, TEMP, TMP, NAMEDROP_STATE_DIR, and REX_SERVER
      inside disposable temporary directories.
    - Starts a private Rex server per scenario on a unique local named pipe
      (`\\\\.\\pipe\\namedrop-win-install-<uuid>`) with `--restore=false --no-fs`.
    - Passes `--autostart=false -S <pipe>` on every Rex CLI invocation and never
      contacts any default server or live user configuration.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

sys.dont_write_bytecode = True

CONFIG_LINE = 'pcall(require, "namedrop");'
MANAGED_LINE = (
    "-- Managed by Namedrop. `namedrop install` rewrites this file, so edits here are lost."
)
CONFIRMED_JSON = '{"confirmed":true}'
EXPECTED_ACTIONS = frozenset(
    {
        "namedrop_activate",
        "namedrop_name",
        "namedrop_manage",
        "namedrop_doctor",
        "namedrop_status",
        "namedrop_tour",
        "namedrop_channels",
        "namedrop_pause",
        "namedrop_resume",
        "namedrop_deactivate",
        "namedrop_about",
    }
)
STRIPPED_ENV_PREFIXES = (
    "REX_",
    "NAMEDROP_",
    "HERDR_",
    "HC_",
    "XDG_",
    "CODEX_",
    "CLAUDE_",
    "ZDOTDIR",
    "SHELL",
)
ALL_SCENARIOS = (
    "palette_popups",
    "full_lifecycle",
    "print_config_and_manual_line",
    "refusal_and_rollback",
    "pipe_endpoints_and_unreachable",
)


def norm_path(path: str | os.PathLike[str]) -> str:
    """Normalize a Windows path for equality across case, slashes, and short names."""
    return os.path.normcase(os.path.realpath(os.fspath(path)))


def same_path(left: str | os.PathLike[str], right: str | os.PathLike[str]) -> bool:
    return norm_path(left) == norm_path(right)


def cleanup_tempdir(tempdir: tempfile.TemporaryDirectory[str]) -> None:
    """Retry cleanup briefly: Windows console/background hosts can retain cwd handles."""
    for attempt in range(51):
        try:
            tempdir.cleanup()
            return
        except OSError as error:
            # Workers can finish a write between directory enumeration and removal.
            if attempt == 50 or (not isinstance(error, PermissionError) and error.winerror != 145):
                raise
            time.sleep(0.1)


def wait_for(predicate, description: str, timeout: float = 15.0, interval: float = 0.05):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        last = predicate()
        if last:
            return last
        time.sleep(interval)
    raise RuntimeError(f"Timed out waiting for {description}: last={last!r}")


class WindowsRexInstallFixture:
    """Reusable isolated fixture for Windows standalone Rex registration tests."""

    def __init__(
        self,
        name: str,
        binary: Path,
        rex_bin: Path,
        *,
        initial_config: bytes | None = b"-- initial Windows Rex config\r\n",
        keep_temp: bool = False,
        start: bool = True,
    ) -> None:
        self.name = name
        self.binary = binary.resolve()
        self.rex_bin = rex_bin.resolve()
        self.keep_temp = keep_temp
        self._tempdir = tempfile.TemporaryDirectory(
            prefix=f"namedrop-rex-win-{name}-"
        )
        self.root = Path(os.path.realpath(self._tempdir.name))

        # Isolated user, package, config, and state roots.
        self.home = self.root / "home"
        self.state = self.root / "state"
        self.rex_state = self.root / "rex-state"
        self.rex_cfg_dir = self.root / "rex-config"
        self.config = self.rex_cfg_dir / "init.lua"
        self.module = self.rex_cfg_dir / "namedrop.lua"
        self.appdata = self.root / "appdata" / "roaming"
        self.localappdata = self.root / "appdata" / "local"
        self.codex_home = self.root / "codex-home"
        self.claude_config = self.root / "claude-config"
        self.xdg_config = self.root / "xdg" / "config"
        self.xdg_state = self.root / "xdg" / "state"
        self.xdg_data = self.root / "xdg" / "data"
        self.xdg_cache = self.root / "xdg" / "cache"
        self.xdg_runtime = self.root / "xdg" / "runtime"
        self.tmp_dir = self.root / "tmp"

        for directory in (
            self.home,
            self.rex_state,
            self.rex_cfg_dir,
            self.appdata,
            self.localappdata,
            self.codex_home,
            self.claude_config,
            self.xdg_config,
            self.xdg_state,
            self.xdg_data,
            self.xdg_cache,
            self.xdg_runtime,
            self.tmp_dir,
            self.home / ".config" / "namedrop",
        ):
            directory.mkdir(parents=True, exist_ok=True)

        # Keep update checks strictly offline/disabled inside test fixtures.
        (self.home / ".config" / "namedrop" / "settings.json").write_text(
            '{"check_for_updates": false}\n', encoding="utf-8"
        )

        if initial_config is not None:
            self.config.write_bytes(initial_config)

        # Unique private named pipe; never touch a default server.
        self.pipe = rf"\\.\pipe\namedrop-win-install-{uuid.uuid4().hex}"
        self.env = self._build_isolated_env(rex_server=self.pipe)
        self.server_proc: subprocess.Popen[str] | None = None
        self.server_info: dict | None = None
        self._server_log_path = self.root / "rex-server.log"
        self._server_log = None

        if start:
            self.start_server()

    def _build_isolated_env(self, *, rex_server: str) -> dict[str, str]:
        env = {
            k: v
            for k, v in os.environ.items()
            if not k.upper().startswith(STRIPPED_ENV_PREFIXES)
        }
        env.update(
            {
                "HOME": str(self.home),
                "USERPROFILE": str(self.home),
                "APPDATA": str(self.appdata),
                "LOCALAPPDATA": str(self.localappdata),
                "CODEX_HOME": str(self.codex_home),
                "CLAUDE_CONFIG_DIR": str(self.claude_config),
                "XDG_CONFIG_HOME": str(self.xdg_config),
                "XDG_STATE_HOME": str(self.xdg_state),
                "XDG_DATA_HOME": str(self.xdg_data),
                "XDG_CACHE_HOME": str(self.xdg_cache),
                "XDG_RUNTIME_DIR": str(self.xdg_runtime),
                "TEMP": str(self.tmp_dir),
                "TMP": str(self.tmp_dir),
                "NAMEDROP_STATE_DIR": str(self.state),
                "REX_SERVER": rex_server,
                "GIT_ALLOW_PROTOCOL": "file",
            }
        )
        return env

    def __enter__(self) -> WindowsRexInstallFixture:
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self.close()

    def start_server(self) -> dict:
        if self.server_proc is not None and self.server_proc.poll() is None:
            raise RuntimeError("Private Rex server is already running")
        self._server_log = self._server_log_path.open("a", encoding="utf-8")
        command = [
            str(self.rex_bin),
            "server",
            "run",
            "--listen",
            self.pipe,
            "--restore=false",
            "--state-dir",
            str(self.rex_state),
            "--config",
            str(self.config),
            "--no-fs",
        ]
        # The server itself starts without a parent exporting its own address.
        # CLI requests still always select this fixture's private pipe explicitly.
        server_env = dict(self.env)
        server_env.pop("REX_SERVER", None)
        self.server_proc = subprocess.Popen(
            command,
            cwd=self.root,
            env=server_env,
            stdin=subprocess.DEVNULL,
            stdout=self._server_log,
            stderr=subprocess.STDOUT,
            text=True,
        )

        def ready():
            if self.server_proc.poll() is not None:
                log_text = self._read_server_log()
                raise RuntimeError(
                    f"Private Rex server exited early (code={self.server_proc.returncode}):\n{log_text}"
                )
            result = self.rex("server", "status", "--json", check=False, timeout=5)
            if result.returncode == 0 and result.stdout.strip():
                return json.loads(result.stdout)
            return None

        info = wait_for(ready, f"private Rex server on {self.pipe}", timeout=15.0)
        assert info["pid"] == self.server_proc.pid, (info, self.server_proc.pid)
        assert info["session_count"] == 0, info
        listeners = info.get("listeners") or []
        assert any(
            l.get("primary") is True and l.get("transport") == "named_pipe"
            for l in listeners
        ), f"Expected primary named_pipe listener in server.status: {info}"
        self.server_info = info
        # Align client REX_SERVER with the exact endpoint Rex reports (e.g. npipe://...).
        if info.get("endpoint"):
            self.env["REX_SERVER"] = info["endpoint"]
        return info

    def _read_server_log(self) -> str:
        if self._server_log is not None:
            self._server_log.flush()
        if self._server_log_path.is_file():
            return self._server_log_path.read_text(encoding="utf-8", errors="replace")
        return ""

    def stop_server(self) -> None:
        if self.server_proc is not None and self.server_proc.poll() is None:
            try:
                self.rex("server", "stop", check=False, timeout=10)
            except subprocess.TimeoutExpired:
                pass
            try:
                self.server_proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.server_proc.terminate()
                try:
                    self.server_proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    self.server_proc.kill()
                    self.server_proc.wait(timeout=5)
        if self._server_log is not None:
            self._server_log.close()
            self._server_log = None

    def close(self) -> None:
        try:
            self.stop_server()
        finally:
            if not self.keep_temp:
                cleanup_tempdir(self._tempdir)

    def rex(
        self, *args: str, check: bool = True, timeout: float = 20.0
    ) -> subprocess.CompletedProcess[str]:
        """Run a Rex CLI command strictly against this fixture's private pipe."""
        cmd = [str(self.rex_bin), "--autostart=false", "-S", self.pipe, *args]
        result = subprocess.run(
            cmd,
            cwd=self.root,
            env=self.env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
        if check and result.returncode != 0:
            raise AssertionError(
                f"rex {args!r} failed (rc={result.returncode}):\n"
                f"stdout={result.stdout}\nstderr={result.stderr}\n"
                f"server_log={self._read_server_log()}"
            )
        return result

    def api(self, method: str, payload: dict | None = None) -> dict:
        body = json.dumps(payload if payload is not None else {})
        result = self.rex("api", "call", method, body, check=True)
        return json.loads(result.stdout)

    def about(self) -> dict:
        reply = self.api("client.action", {"action": "namedrop_about"})
        return reply.get("result", reply)

    def keymap(self) -> dict:
        return self.api("client.keymap", {})

    def namedrop(
        self,
        *args: str,
        env_overrides: dict[str, str | None] | None = None,
        check: bool | None = True,
        timeout: float = 30.0,
    ) -> subprocess.CompletedProcess[str]:
        env = dict(self.env)
        if env_overrides:
            for key, value in env_overrides.items():
                if value is None:
                    env.pop(key, None)
                else:
                    env[key] = value
        result = subprocess.run(
            [str(self.binary), *args],
            cwd=self.root,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
        if check is True and result.returncode != 0:
            raise AssertionError(
                f"namedrop {args!r} failed (rc={result.returncode}):\n"
                f"stdout={result.stdout}\nstderr={result.stderr}\n"
                f"server_log={self._read_server_log()}"
            )
        if check is False and result.returncode == 0:
            raise AssertionError(
                f"namedrop {args!r} unexpectedly succeeded:\n"
                f"stdout={result.stdout}\nstderr={result.stderr}"
            )
        return result

    def install_preview(
        self, *, rex_server: str | None = None, check: bool | None = True
    ) -> subprocess.CompletedProcess[str]:
        overrides = {"REX_SERVER": rex_server} if rex_server is not None else None
        return self.namedrop("--install-preview", env_overrides=overrides, check=check)

    def install(
        self,
        *extra_args: str,
        confirmed: bool = True,
        check: bool | None = True,
    ) -> subprocess.CompletedProcess[str]:
        args = ["--json", "install", *extra_args]
        if confirmed:
            args.extend(["--input-json", CONFIRMED_JSON])
        return self.namedrop(*args, check=check)

    def remove(
        self, *, confirmed: bool = True, check: bool | None = True
    ) -> subprocess.CompletedProcess[str]:
        args = ["--json", "install", "--remove"]
        if confirmed:
            args.extend(["--input-json", CONFIRMED_JSON])
        return self.namedrop(*args, check=check)

    def registration(self) -> dict:
        return json.loads(
            (self.home / ".config" / "namedrop" / "rex.json").read_text(
                encoding="utf-8"
            )
        )

    def backups(self) -> list[Path]:
        return sorted(self.rex_cfg_dir.glob(f"{self.config.name}.namedrop-*.bak"))

    def snapshot_files(self, *roots: Path) -> dict[str, bytes]:
        selected = roots or (
            self.home,
            self.rex_cfg_dir,
            self.codex_home,
            self.claude_config,
        )
        found: dict[str, bytes] = {}
        for base in selected:
            if not base.exists():
                continue
            for path in sorted(base.rglob("*")):
                if path.is_file():
                    found[str(path.relative_to(self.root))] = path.read_bytes()
        return found


def scenario_full_lifecycle(binary: Path, rex_bin: Path, *, keep_temp: bool) -> None:
    original_config = b"-- personal Windows rex config\r\nlocal user_marker = 42\r\n"
    with WindowsRexInstallFixture(
        "lifecycle",
        binary,
        rex_bin,
        initial_config=original_config,
        keep_temp=keep_temp,
    ) as f:
        # Seed state directory before install to prove state preservation across install/uninstall.
        f.state.mkdir(parents=True, exist_ok=True)
        sentinel_before = f.state / "sentinel-before.txt"
        sentinel_before.write_bytes(b"preserve-before-install\r\n")

        # 1. Read-only --install-preview must report targets and write nothing.
        before_preview = f.snapshot_files()
        preview_res = f.install_preview()
        assert f.snapshot_files() == before_preview, "preview modified files"
        preview = json.loads(preview_res.stdout)
        assert preview["server"].startswith("rex:"), preview
        assert same_path(preview["config"], f.config), preview
        assert same_path(preview["module"], f.module), preview
        preview_targets = [(t["what"], norm_path(t["path"])) for t in preview["targets"]]
        assert any(
            what == "Windows shell command"
            and path == norm_path(f.home / ".local" / "bin" / "namedrop.cmd")
            for what, path in preview_targets
        ), preview_targets

        # 2. Unconfirmed install must be refused without touching files.
        unconfirmed = f.install(confirmed=False, check=False)
        assert "confirmation" in (unconfirmed.stdout + unconfirmed.stderr).lower(), unconfirmed
        assert f.snapshot_files() == before_preview, "unconfirmed install modified files"

        # 3. Confirmed install: writes module, edits init.lua (preserving CRLF), reloads Rex, confirms readback.
        install_res = f.install(confirmed=True, check=True)
        payload = json.loads(install_res.stdout)
        assert payload["status"] == "ok" and payload["operation"] == "install", payload
        data = payload["data"]
        assert data["confirmed"] is True, data
        assert data["line"] == "inserted", data
        assert data["manual_config"] is False, data
        assert data["config_line"] == CONFIG_LINE, data
        assert same_path(data["config"], f.config), data
        assert same_path(data["module"], f.module), data
        assert [
            (t["what"], norm_path(t["path"])) for t in data["targets"]
        ] == preview_targets, (data["targets"], preview_targets)

        # Verify namedrop.lua uses Windows named_pipe transport and starts with MANAGED_LINE.
        assert f.module.is_file()
        module_text = f.module.read_text(encoding="utf-8")
        assert module_text.splitlines()[0] == MANAGED_LINE, module_text[:200]
        assert 'listener.transport == "named_pipe"' in module_text, module_text
        assert 'listener.transport == "unix"' not in module_text, module_text

        # Verify init.lua prepended line with CRLF and kept one exact backup.
        expected_edited = f"{CONFIG_LINE}\r\n".encode("utf-8") + original_config
        assert f.config.read_bytes() == expected_edited, f.config.read_bytes()
        backups = f.backups()
        assert len(backups) == 1 and backups[0].read_bytes() == original_config, backups

        # Verify registration, install record, standalone owner, Windows hooks, permissions, and shell commands.
        reg = f.registration()
        assert reg["line"] == "inserted", reg
        assert same_path(reg["config"], f.config), reg
        assert same_path(reg["module"], f.module), reg
        assert same_path(reg["launcher"], binary), reg
        assert same_path(reg["state"], f.state), reg

        state_record = f.home / ".config" / "namedrop" / "state-directory"
        assert same_path(state_record.read_text(encoding="utf-8").strip(), f.state)
        assert (f.state / "runtime" / "owner").read_text(encoding="utf-8") == "standalone\n"

        for pkg_root in (
            f.home / ".agents" / "skills" / "namedrop",
            f.home / ".claude" / "skills" / "namedrop",
        ):
            assert (pkg_root / "hooks" / "hooks.json").is_file(), pkg_root
            for script in (
                "user-prompt-submit.ps1",
                "session-start.ps1",
                "subagent.ps1",
                "stop.ps1",
            ):
                assert (pkg_root / "scripts" / script).is_file(), (pkg_root, script)

        assert (f.codex_home / "rules" / "namedrop.rules").is_file()
        codex_toml = (f.codex_home / "config.toml").read_text(encoding="utf-8")
        assert "deferred-commands" in codex_toml, codex_toml
        claude_settings = (f.claude_config / "settings.json").read_text(encoding="utf-8")
        assert "Bash(" in claude_settings, claude_settings

        unix_cmd = f.home / ".local" / "bin" / "namedrop"
        win_cmd = f.home / ".local" / "bin" / "namedrop.cmd"
        assert unix_cmd.is_file() and win_cmd.is_file()
        assert same_path(data["shell_command"]["path"], win_cmd), data["shell_command"]

        # Verify the generated Windows .cmd wrapper actually executes namedrop.exe.
        cmd_run = subprocess.run(
            ["cmd.exe", "/d", "/c", str(win_cmd), "--version"],
            cwd=f.root,
            env=f.env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=15,
        )
        assert cmd_run.returncode == 0 and cmd_run.stdout.startswith("namedrop "), cmd_run

        # 4. Verify live Rex server state: 11 actions, 5 keys, namedrop_about, and explicit reload.
        def bridge_reported_host():
            for path in (f.state / "rex/servers").glob("*.json"):
                try:
                    if json.loads(path.read_bytes()).get("host_id") == f.server_info["host_id"]:
                        return True
                except json.JSONDecodeError:
                    continue
            return False

        wait_for(bridge_reported_host, "bridge startup after config reload")
        km = f.keymap()
        action_names = {
            a["name"]
            for a in (km.get("actions") or [])
            if isinstance(a, dict) and str(a.get("name", "")).startswith("namedrop_")
        }
        assert action_names == EXPECTED_ACTIONS, (action_names, EXPECTED_ACTIONS)
        about = f.about()
        assert same_path(about["module"].lstrip("@"), f.module), about
        assert same_path(about["launcher"], binary), about
        assert same_path(about["state"], f.state), about
        assert len(data["keys"]) == 5 and all(
            k["status"] == "in_effect" for k in data["keys"]
        ), data["keys"]

        # Explicit reload via private server API and Rex CLI.
        reload_reply = f.api("server.config_reload", {})
        reload_errors = [
            d
            for d in (reload_reply.get("diagnostics") or [])
            if d.get("severity") == "error"
        ]
        assert not reload_errors, reload_reply
        f.rex("config", "reload", check=True)
        about_after_reload = f.about()
        assert same_path(about_after_reload["module"].lstrip("@"), f.module), about_after_reload
        assert same_path(about_after_reload["launcher"], binary), about_after_reload
        assert same_path(about_after_reload["state"], f.state), about_after_reload

        # 5. Idempotence: second install changes no file in home, config dir, codex, or claude.
        before_second = f.snapshot_files()
        second = json.loads(f.install(confirmed=True, check=True).stdout)["data"]
        assert second["confirmed"] is True and second["line"] == "inserted", second
        assert f.snapshot_files() == before_second, "second install changed files"

        # 6. Unconfirmed removal must be refused without changing anything.
        unconfirmed_rm = f.remove(confirmed=False, check=False)
        assert "confirmation" in (unconfirmed_rm.stdout + unconfirmed_rm.stderr).lower()
        assert f.snapshot_files() == before_second, "unconfirmed removal modified files"

        # Add a second sentinel file to state to verify full state preservation across uninstall.
        sentinel_runtime = f.state / "sentinel-runtime.txt"
        sentinel_runtime.write_bytes(b"preserve-after-uninstall\n")

        # 7. Confirmed removal: restores init.lua, removes module/packages/commands, preserves state.
        remove_res = f.remove(confirmed=True, check=True)
        remove_data = json.loads(remove_res.stdout)["data"]
        assert remove_data["removed"] is True, remove_data
        assert remove_data["state_preserved"] is True, remove_data
        assert remove_data["packages_removed"] is True, remove_data

        assert f.config.read_bytes() == original_config, f.config.read_bytes()
        backups_after = f.backups()
        assert len(backups_after) == 1 and backups_after[0].read_bytes() == expected_edited, backups_after
        assert not f.module.exists()
        assert not (f.home / ".config" / "namedrop" / "rex.json").exists()
        assert not state_record.exists()
        assert not (f.home / ".agents" / "skills" / "namedrop").exists()
        assert not (f.home / ".claude" / "skills" / "namedrop").exists()
        assert not unix_cmd.exists()
        assert not win_cmd.exists()
        assert not (f.codex_home / "rules" / "namedrop.rules").exists()
        assert "deferred-commands" not in (f.codex_home / "config.toml").read_text(
            encoding="utf-8"
        )
        assert "Bash(" not in (f.claude_config / "settings.json").read_text(
            encoding="utf-8"
        )

        # Live Rex server no longer exposes namedrop_* actions after removal reload.
        km_after = f.keymap()
        remaining_actions = [
            a["name"]
            for a in (km_after.get("actions") or [])
            if isinstance(a, dict) and str(a.get("name", "")).startswith("namedrop_")
        ]
        assert not remaining_actions, remaining_actions

        # State directory and user data are preserved, and retired.json marks removal.
        assert f.state.is_dir()
        assert sentinel_before.read_bytes() == b"preserve-before-install\r\n"
        assert sentinel_runtime.read_bytes() == b"preserve-after-uninstall\n"
        retired = json.loads(
            (f.state / "runtime" / "retired.json").read_text(encoding="utf-8")
        )
        assert retired["reason"] == "removed" and retired["host"] == "rex", retired

        refused = f.namedrop("doctor", check=False)
        assert refused.returncode == 69, refused
        assert "Namedrop was removed from Rex." in refused.stderr, refused

    print("[PASS] full_lifecycle: preview, install, reload, idempotence, cmd, uninstall, state preserved")


def scenario_print_config_and_manual_line(
    binary: Path, rex_bin: Path, *, keep_temp: bool
) -> None:
    original = b"-- manual init.lua\n"
    with WindowsRexInstallFixture(
        "print-config",
        binary,
        rex_bin,
        initial_config=original,
        keep_temp=keep_temp,
    ) as f:
        f.state.mkdir(parents=True, exist_ok=True)
        sentinel = f.state / "keep.txt"
        sentinel.write_text("keep\n", encoding="utf-8")

        printed = json.loads(
            f.install("--print-config", confirmed=True, check=True).stdout
        )["data"]
        assert printed["line"] == "printed" and printed["manual_config"] is True, printed
        assert f.config.read_bytes() == original
        assert f.module.is_file()
        assert f.registration()["line"] == "printed"

        # User manually adds the require line; next install recognizes `present`.
        manual_config = f"{CONFIG_LINE}\n".encode("utf-8") + original
        f.config.write_bytes(manual_config)
        present = json.loads(f.install(confirmed=True, check=True).stdout)["data"]
        assert present["line"] == "present" and present["confirmed"] is True, present
        assert f.registration()["line"] == "present"

        # Removal preserves a user-owned `present` line while removing module & packages.
        removed = json.loads(f.remove(confirmed=True, check=True).stdout)["data"]
        assert removed["removed"] is True and removed["packages_removed"] is True, removed
        assert f.config.read_bytes() == manual_config
        assert not f.module.exists()
        assert not (f.home / ".local" / "bin" / "namedrop.cmd").exists()
        assert sentinel.read_text(encoding="utf-8") == "keep\n"

    print("[PASS] print_config_and_manual_line: --print-config and user-owned present line preserved")


def scenario_refusal_and_rollback(
    binary: Path, rex_bin: Path, *, keep_temp: bool
) -> None:
    # 1. Broken Lua syntax in init.lua is refused before any edit.
    with WindowsRexInstallFixture(
        "broken-syntax",
        binary,
        rex_bin,
        initial_config=b"-- valid startup\n",
        keep_temp=keep_temp,
    ) as f:
        broken = b"local = 1\n"
        f.config.write_bytes(broken)
        res = f.install(confirmed=True, check=False)
        assert res.returncode != 0, res
        assert f.config.read_bytes() == broken
        assert not f.module.exists()
        assert not (f.home / ".config" / "namedrop" / "rex.json").exists()
        assert not (f.home / ".local" / "bin" / "namedrop.cmd").exists()

    # 2. Unowned namedrop.lua is refused before any edit.
    with WindowsRexInstallFixture(
        "unowned-module",
        binary,
        rex_bin,
        initial_config=b"-- valid config\n",
        keep_temp=keep_temp,
    ) as f:
        f.module.write_text("-- personal module not owned by Namedrop\n", encoding="utf-8")
        res = f.install(confirmed=True, check=False)
        assert res.returncode != 0 and "not managed" in (res.stdout + res.stderr), res
        assert f.config.read_bytes() == b"-- valid config\n"
        assert (
            f.module.read_text(encoding="utf-8")
            == "-- personal module not owned by Namedrop\n"
        )
        assert not (f.home / ".config" / "namedrop" / "rex.json").exists()

    print("[PASS] refusal_and_rollback: broken config and unowned module refused cleanly")


def scenario_pipe_endpoints_and_unreachable(
    binary: Path, rex_bin: Path, *, keep_temp: bool
) -> None:
    with WindowsRexInstallFixture(
        "endpoints",
        binary,
        rex_bin,
        initial_config=b"-- endpoint probe\n",
        keep_temp=keep_temp,
    ) as f:
        # Both bare named pipe and server-reported npipe:// endpoint must work.
        candidates = [f.pipe]
        if f.server_info and f.server_info.get("endpoint"):
            candidates.append(f.server_info["endpoint"])
        for candidate in dict.fromkeys(candidates):
            res = f.install_preview(rex_server=candidate, check=True)
            preview = json.loads(res.stdout)
            assert same_path(preview["config"], f.config), (candidate, preview)

        # Unreachable private pipe must fail cleanly with exit 69 and write nothing.
        missing_pipe = rf"\\.\pipe\namedrop-missing-{uuid.uuid4().hex}"
        before = f.snapshot_files()
        res = f.install_preview(rex_server=missing_pipe, check=False)
        assert res.returncode == 69 and not res.stdout.strip(), res
        assert "Start Rex" in res.stderr and "named pipe" in res.stderr, res.stderr
        assert f.snapshot_files() == before

    print("[PASS] pipe_endpoints_and_unreachable: bare pipe, npipe:// URL, and missing pipe refusal")


def scenario_palette_popups(binary: Path, rex_bin: Path, *, keep_temp: bool) -> None:
    """Run real Lua actions and check rendered ConPTY screens, not just the keymap."""
    with WindowsRexInstallFixture("palette", binary, rex_bin, keep_temp=keep_temp) as f:
        f.install(confirmed=True, check=True)
        info = json.loads(f.rex("session", "new", "--shell=none", "--json", "--",
                                "cmd.exe", "/d", "/q").stdout)
        session = info["session_id"]
        target = info["initial_windows"][0]["block_ids"][0]
        seen = {target}
        for action, title in (("activate", "Doctor"), ("name", "Name this pane"),
                              ("doctor", "Doctor"), ("manage", "Names"),
                              ("status", "Agent status"), ("tour", "Tour")):
            request = json.dumps({"action": "namedrop_" + action, "block_id": target})
            f.rex("api", "call", "-s", session, "client.action", request)

            def screen():
                view = json.loads(f.rex("api", "call", "-s", session, "session.view").stdout)
                window = view["windows"][0]
                current = window["focused_block_id"]
                if current in seen:
                    return None
                result = f.rex("block", "capture", "-s", session, "-b", current, check=False)
                return current if result.returncode == 0 and title in result.stdout else None

            seen.add(wait_for(screen, f"Rex to display {title} in a fresh popup"))
        # Release the popup processes before cleaning up the private server.
        f.rex("session", "kill", session)
    print("[PASS] palette_popups: activation and all five Namedrop screens")


SCENARIO_FUNCS = {
    "palette_popups": scenario_palette_popups,
    "full_lifecycle": scenario_full_lifecycle,
    "print_config_and_manual_line": scenario_print_config_and_manual_line,
    "refusal_and_rollback": scenario_refusal_and_rollback,
    "pipe_endpoints_and_unreachable": scenario_pipe_endpoints_and_unreachable,
}


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Verify Windows standalone Rex registration on isolated private Rex servers."
    )
    parser.add_argument(
        "positional_binary",
        nargs="?",
        help="Explicit path to namedrop.exe (alternative to --binary).",
    )
    parser.add_argument(
        "--binary",
        dest="flag_binary",
        help="Explicit path to namedrop.exe.",
    )
    parser.add_argument(
        "--rex",
        dest="rex_bin",
        help="Explicit path to rex.exe (defaults to `rex` on PATH).",
    )
    parser.add_argument(
        "--scenario",
        action="append",
        choices=ALL_SCENARIOS,
        help="Run only the named scenario (repeatable). Defaults to all scenarios.",
    )
    parser.add_argument(
        "--keep-temp",
        action="store_true",
        help="Preserve temporary fixture directories on exit for inspection.",
    )
    args = parser.parse_args(argv)
    chosen_binary = args.flag_binary or args.positional_binary
    if not chosen_binary:
        parser.error("An explicit path to namedrop.exe is required (pass --binary PATH or PATH).")
    if args.flag_binary and args.positional_binary:
        parser.error("Pass namedrop.exe either positionally or with --binary, not both.")
    args.binary = Path(chosen_binary).resolve()
    if not args.binary.is_file():
        parser.error(f"namedrop binary does not exist or is not a file: {args.binary}")
    resolved_rex = args.rex_bin or shutil.which("rex")
    if not resolved_rex:
        parser.error("rex.exe was not found on PATH; pass --rex PATH.")
    args.rex_bin = Path(resolved_rex).resolve()
    if not args.rex_bin.is_file():
        parser.error(f"rex binary does not exist or is not a file: {args.rex_bin}")
    return args


def main(argv: list[str] | None = None) -> int:
    if os.name != "nt":
        raise SystemExit("This test requires Windows and rex.exe.")
    args = parse_args(sys.argv[1:] if argv is None else argv)
    selected = args.scenario or list(ALL_SCENARIOS)
    for name in selected:
        SCENARIO_FUNCS[name](args.binary, args.rex_bin, keep_temp=args.keep_temp)
    print(f"Verified Windows standalone Rex registration ({len(selected)} scenarios passed).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
