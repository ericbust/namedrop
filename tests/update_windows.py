"""Isolated offline mock tests for scripts/update_windows.py.

Uses only temporary directories, isolated environment variables, synthetic valid
Windows release archives, and offline HTTPS mocks. Enforces a global socket
guard so no real network connection can ever occur during tests.
"""

from __future__ import annotations

import contextlib
import email.message
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import socket
import sqlite3
import ssl
import struct
import subprocess
import sys
import tempfile
import unittest
from unittest import mock
import urllib.error
import urllib.request
import uuid
import zipfile

sys.dont_write_bytecode = True

REPO = Path(__file__).resolve().parents[1]
SCRIPTS = REPO / "scripts"
sys.path.insert(0, str(SCRIPTS))

import install_windows as iw  # noqa: E402
import update_windows as uw  # noqa: E402


def sanitized_env(temp_dir: Path) -> dict[str, str]:
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.upper().startswith(
            (
                "REX_",
                "NAMEDROP_",
                "HERDR_",
                "HC_",
                "XDG_",
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "NO_PROXY",
            )
        )
    }
    for key in ("HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "TEMP", "TMP"):
        env[key] = str(temp_dir)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env["PYTHONUTF8"] = "1"
    return env


def make_valid_pe32_plus(tag: bytes = b"namedrop-pe") -> bytes:
    """Build a minimal valid 64-bit x86_64 PE32+ executable header for offline tests."""
    dos = bytearray(64)
    dos[0:2] = b"MZ"
    struct.pack_into("<I", dos, 0x3C, 64)
    pe = bytearray(b"PE\x00\x00")
    pe += struct.pack(
        "<HHIIIHH",
        iw.IMAGE_FILE_MACHINE_AMD64,
        0,
        0,
        0,
        0,
        240,
        iw.IMAGE_FILE_EXECUTABLE_IMAGE,
    )
    pe += struct.pack("<H", iw.PE32_PLUS_MAGIC)
    pe += b"\x00" * 64 + tag
    return bytes(dos + pe)


def make_windows_manifest(version: str) -> str:
    return (
        'id = "namedrop"\n'
        'name = "Namedrop"\n'
        f'version = "{version}"\n'
        'min_herdr_version = "0.7.5"\n'
        'description = "Namedrop test manifest"\n'
        'platforms = ["windows"]\n\n'
        '[[startup]]\n'
        'command = ["python", "./scripts/run.py", "reconcile"]\n\n'
        '[[actions]]\n'
        'id = "activate-windows"\n'
        'title = "Activate Namedrop"\n'
        'contexts = ["workspace"]\n'
        'command = ["python", "./scripts/run.py", "activate"]\n\n'
        '[[events]]\n'
        'on = "pane.created"\n'
        'command = ["python", "./scripts/run.py", "event", "pane-lifecycle"]\n\n'
        '[[panes]]\n'
        'id = "naming-windows"\n'
        'title = "Namedrop"\n'
        'placement = "popup"\n'
        'command = ["./bin/namedrop.exe", "ui", "run"]\n'
    )


def default_runtime_contract(
    *,
    state_schema: int = 8,
    live_upgrade_epoch: int = 2,
    command_gate: int = 1,
    live_migrate_from: list[int] | None = None,
) -> dict:
    return {
        "runtime_protocol": 1,
        "live_upgrade_epoch": live_upgrade_epoch,
        "state_schema": state_schema,
        "collaboration_protocol": "collab/v1",
        "command_gate": command_gate,
        "live_migrate_from": [3, 4, 5, 6, 7] if live_migrate_from is None else live_migrate_from,
    }


def build_synthetic_release_archive(
    out_dir: Path,
    version: str,
    *,
    runtime: dict | None = None,
    archive_filename: str | None = None,
    root_version_override: str | None = None,
    extra_marker: str = "",
) -> tuple[Path, Path]:
    """Create a completely valid offline Windows release .zip + .zip.sha256 pair."""
    out_dir.mkdir(parents=True, exist_ok=True)
    inner_ver = root_version_override or version
    root_name = f"namedrop-{inner_ver}-{iw.TARGET}"
    zip_name = archive_filename or f"namedrop-{version}-{iw.TARGET}.zip"
    archive_path = out_dir / zip_name

    rt = runtime or default_runtime_contract()
    files: dict[str, bytes] = {
        "bin/namedrop.exe": make_valid_pe32_plus(f"ver={inner_ver}:{extra_marker}".encode()),
        "herdr-plugin.toml": make_windows_manifest(inner_ver).encode("utf-8"),
        "runtime.json": (json.dumps(rt, indent=2, sort_keys=True) + "\n").encode("utf-8"),
        "scripts/run.py": f"# run.py {inner_ver}\n".encode("utf-8"),
        "scripts/install_windows.py": f"# install_windows.py {inner_ver}\n".encode("utf-8"),
        "scripts/update_windows.py": f"# update_windows.py {inner_ver}\n".encode("utf-8"),
        "README.md": f"# Namedrop {inner_ver}\n".encode("utf-8"),
        "CHANGELOG.md": f"## [{inner_ver}] - 2026-12-20\n- Test release {extra_marker}\n".encode("utf-8"),
        "CONTRIBUTING.md": b"# Contributing\n",
        "LICENSE": b"MIT\n",
        "docs/windows.md": f"# Windows {inner_ver}\n".encode("utf-8"),
    }

    sum_lines = [
        f"{hashlib.sha256(content).hexdigest()}  {rel}\n"
        for rel, content in sorted(files.items())
    ]
    files["SHA256SUMS"] = "".join(sum_lines).encode("utf-8")

    with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for rel, content in sorted(files.items()):
            info = zipfile.ZipInfo(f"{root_name}/{rel}", date_time=(2020, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            mode = 0o100755 if rel.endswith((".exe", ".py")) else 0o100644
            info.external_attr = (mode & 0xFFFF) << 16
            zf.writestr(info, content)

    checksum_path = Path(str(archive_path) + ".sha256")
    checksum_path.write_bytes(
        f"{iw.sha256_file(archive_path)}  {archive_path.name}\n".encode("utf-8")
    )
    return archive_path, checksum_path


def make_github_release(
    version: str,
    *,
    archive_size: int = 1024,
    checksum_size: int = 128,
    draft: bool = False,
    prerelease: bool | None = None,
    include_archive: bool = True,
    include_checksum: bool = True,
    archive_url_override: str | None = None,
    checksum_url_override: str | None = None,
) -> dict:
    archive_name, checksum_name = uw.expected_asset_names(version)
    archive_url, checksum_url = uw.expected_asset_urls(version)
    assets = []
    if include_archive:
        assets.append(
            {
                "name": archive_name,
                "browser_download_url": archive_url_override or archive_url,
                "size": archive_size,
            }
        )
    if include_checksum:
        assets.append(
            {
                "name": checksum_name,
                "browser_download_url": checksum_url_override or checksum_url,
                "size": checksum_size,
            }
        )
    return {
        "tag_name": f"v{version}",
        "draft": draft,
        "prerelease": ("-exp." in version) if prerelease is None else prerelease,
        "published_at": "2026-12-20T00:00:00Z",
        "assets": assets,
    }


def snapshot_tree(root: Path) -> dict[str, tuple]:
    snap: dict[str, tuple] = {}
    if not os.path.lexists(root):
        return snap
    for path in sorted(root.rglob("*")):
        rel = path.relative_to(root).as_posix()
        if iw.is_reparse_or_link(path):
            snap[rel] = ("link",)
        elif path.is_dir():
            snap[rel] = ("dir",)
        else:
            snap[rel] = ("file", path.read_bytes())
    return snap


class MockHTTPSResponse:
    """In-memory urllib-compatible response for offline HTTPS testing."""

    def __init__(
        self,
        body: bytes,
        *,
        url: str,
        status: int = 200,
        headers: dict[str, str] | None = None,
    ) -> None:
        self._stream = io.BytesIO(body)
        self._url = url
        self.status = status
        self.code = status
        self.msg = "OK" if status == 200 else "Redirect"
        msg = email.message.Message()
        for k, v in (headers or {}).items():
            msg[k] = v
        self.headers = msg

    def read(self, amt: int = -1) -> bytes:
        return self._stream.read(amt)

    def geturl(self) -> str:
        return self._url

    def getcode(self) -> int:
        return self.status

    def info(self):
        return self.headers

    def close(self) -> None:
        self._stream.close()


class OfflineHTTPSServerMock:
    """Routes urllib OpenerDirector HTTPSHandler requests to an in-memory route table.

    Exercises real OpenerDirector, _SecureHTTPSRedirectHandler, HTTPErrorProcessor,
    and HTTPDefaultErrorHandler completely offline without opening any socket.
    """

    def __init__(self, routes: dict[str, object]) -> None:
        self.routes = routes
        self.requested_urls: list[str] = []

    def make_opener_factory(self):
        mock_server = self

        class _MockHTTPSHandler(urllib.request.HTTPSHandler):
            def https_open(self, req):
                url = req.full_url
                mock_server.requested_urls.append(url)
                if url not in mock_server.routes:
                    hdrs = email.message.Message()
                    return MockHTTPSResponse(b"not found", url=url, status=404, headers=dict(hdrs))
                entry = mock_server.routes[url]
                if isinstance(entry, Exception):
                    raise entry
                if callable(entry):
                    return entry(req)
                if isinstance(entry, tuple):
                    status, headers, body = entry
                    return MockHTTPSResponse(body, url=url, status=status, headers=headers)
                if isinstance(entry, bytes):
                    return MockHTTPSResponse(entry, url=url, status=200)
                raise AssertionError(f"Unsupported route entry: {entry!r}")

        def factory(*, allowed_hosts: frozenset[str], ssl_context=None):
            opener = urllib.request.OpenerDirector()
            opener.add_handler(_MockHTTPSHandler(context=ssl_context or uw.build_ssl_context()))
            opener.add_handler(
                uw._SecureHTTPSRedirectHandler(
                    allowed_hosts=allowed_hosts, max_redirects=uw.MAX_REDIRECTS
                )
            )
            opener.add_handler(urllib.request.HTTPErrorProcessor())
            opener.add_handler(urllib.request.HTTPDefaultErrorHandler())
            return opener

        return factory

    def fetcher(self) -> uw.SecureHTTPSFetcher:
        return uw.SecureHTTPSFetcher(opener_factory=self.make_opener_factory())


@unittest.skipUnless(sys.platform == "win32", "Windows updater tests")
class WindowsUpdaterTests(unittest.TestCase):
    def setUp(self) -> None:
        # Strict offline guarantee: fail immediately if anything tries to open a real socket.
        def _deny_network(*args, **kwargs):
            raise AssertionError(f"Real network access attempted in offline test: {args!r}")

        p1 = mock.patch.object(socket, "socket", side_effect=_deny_network)
        p2 = mock.patch.object(socket, "create_connection", side_effect=_deny_network)
        p1.start()
        p2.start()
        self.addCleanup(p1.stop)
        self.addCleanup(p2.stop)

        self._tmp = tempfile.TemporaryDirectory(prefix="namedrop-win-update-test-")
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name)
        self.isolated_home = self.root / "isolated home"
        self.isolated_home.mkdir()

    def install_version(
        self,
        version: str,
        *,
        dest_name: str = "Namedrop Install With Spaces",
        state_name: str | None = None,
        runtime: dict | None = None,
    ) -> tuple[Path, Path]:
        archive_dir = self.root / f"pkg-{version}-{uuid.uuid4().hex[:6]}"
        archive, checksum = build_synthetic_release_archive(
            archive_dir, version, runtime=runtime
        )
        dest = self.root / dest_name
        state_dir = (self.root / state_name) if state_name else (dest / "state")
        iw.install_archive(
            archive=archive,
            dest=dest,
            checksum=checksum,
            require_checksum=True,
            state_dir=state_dir,
        )
        return dest, state_dir

    def run_cli_subprocess(
        self, *args: str, extra_env: dict[str, str] | None = None
    ) -> subprocess.CompletedProcess[str]:
        env = sanitized_env(self.isolated_home)
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            [sys.executable, "-B", str(SCRIPTS / "update_windows.py"), *args],
            cwd=str(self.root),
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=30,
        )

    # ------------------------------------------------------------------
    # TLS, URL, and Opener Hardening
    # ------------------------------------------------------------------

    def test_ssl_context_and_secure_opener_enforce_tls12_and_https_only(self) -> None:
        ctx = uw.build_ssl_context()
        self.assertTrue(ctx.check_hostname)
        self.assertEqual(ctx.verify_mode, ssl.CERT_REQUIRED)
        self.assertGreaterEqual(ctx.minimum_version, ssl.TLSVersion.TLSv1_2)

        opener = uw.build_secure_opener(allowed_hosts=uw.ALLOWED_API_HOSTS)
        handler_types = {type(h) for h in opener.handlers}
        self.assertIn(urllib.request.HTTPSHandler, handler_types)
        self.assertIn(uw._SecureHTTPSRedirectHandler, handler_types)
        for forbidden in (
            urllib.request.HTTPHandler,
            urllib.request.FileHandler,
            urllib.request.FTPHandler,
            urllib.request.DataHandler,
            urllib.request.ProxyHandler,
            urllib.request.UnknownHandler,
        ):
            self.assertNotIn(
                forbidden,
                handler_types,
                f"Secure opener must not include {forbidden.__name__}",
            )

    def test_validate_https_url_rejects_insecure_schemes_hosts_ports_and_traversal(self) -> None:
        uw.validate_https_url(uw.RELEASES_API_URL, allowed_hosts=uw.ALLOWED_API_HOSTS)
        uw.validate_https_url(
            "https://github.com:443/ericbust/namedrop/releases/download/v1.15.0/a.zip",
            allowed_hosts=uw.ALLOWED_ASSET_HOSTS,
        )

        bad_urls = [
            "",
            "http://api.github.com/repos/ericbust/namedrop/releases",
            "file:///C:/Windows/win.ini",
            "ftp://github.com/ericbust/namedrop/file.zip",
            "data:text/plain,hello",
            "https://evil.example/repos/ericbust/namedrop/releases",
            "https://api.github.com.evil.example/repos/ericbust/namedrop/releases",
            "https://api.github.com./repos/ericbust/namedrop/releases",
            "https://127.0.0.1/repos/ericbust/namedrop/releases",
            "https://169.254.169.254/latest/meta-data/",
            "https://user:pass@api.github.com/repos/ericbust/namedrop/releases",
            "https://api.github.com:8443/repos/ericbust/namedrop/releases",
            "https://api.github.com/repos/ericbust/namedrop/releases#frag",
            "https://api.github.com/repos/ericbust/../other/releases",
            "https://api.github.com/repos/ericbust/%2e%2e/other/releases",
            "https://api.github.com/repos/ericbust\\namedrop/releases",
            "https://api.github.com/repos/ericbust/namedrop/releases\r\nX-Injected: 1",
        ]
        for url in bad_urls:
            with self.subTest(url=url):
                with self.assertRaises(uw.UpdateError) as ctx:
                    uw.validate_https_url(url, allowed_hosts=uw.ALLOWED_API_HOSTS)
                self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)

    # ------------------------------------------------------------------
    # Version & Channel Safeguards
    # ------------------------------------------------------------------

    def test_version_parsing_ordering_and_channel_rules(self) -> None:
        ordered = [
            "1.14.1",
            "1.14.2",
            "1.14.10",
            "1.15.0-exp.1",
            "1.15.0-exp.2",
            "1.15.0-exp.10",
            "1.15.0",
            "2.0.0",
        ]
        keys = [uw.parse_version(v) for v in ordered]
        self.assertEqual(keys, sorted(keys))

        for invalid in (
            "",
            "v1.14.2",
            "1.14",
            "01.14.2",
            "1.14.2-beta.1",
            "1.14.2-exp.01",
            "1.14.2;echo hi",
            "1.14.2\n",
            f"{1 << 65}.0.0",
        ):
            with self.subTest(invalid=invalid):
                with self.assertRaises(uw.UpdateError) as ctx:
                    uw.parse_version(invalid)
                self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)

        # Same version -> up_to_date
        self.assertEqual(uw.evaluate_version_transition("1.14.2", "1.14.2"), "up_to_date")

        # Downgrade -> refused on EVERY channel
        for channel in uw.VALID_CHANNELS:
            with self.assertRaises(uw.UpdateError) as ctx:
                uw.evaluate_version_transition("1.14.2", "1.14.1", channel=channel)
            self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)
            self.assertIn("downgrade", str(ctx.exception).lower())

        # Stable install on auto: accepts newer stable, rejects experimental
        self.assertEqual(
            uw.evaluate_version_transition("1.14.2", "1.14.3", channel="auto"),
            "update_available",
        )
        with self.assertRaises(uw.UpdateError):
            uw.evaluate_version_transition("1.14.2", "1.15.0-exp.1", channel="auto")
        # Stable install opting into experimental channel explicitly
        self.assertEqual(
            uw.evaluate_version_transition("1.14.2", "1.15.0-exp.1", channel="experimental"),
            "update_available",
        )
        # Experimental install on auto: accepts later same-core exp or newer stable, rejects other core exp
        self.assertEqual(
            uw.evaluate_version_transition("1.15.0-exp.1", "1.15.0-exp.2", channel="auto"),
            "update_available",
        )
        self.assertEqual(
            uw.evaluate_version_transition("1.15.0-exp.1", "1.15.0", channel="auto"),
            "update_available",
        )
        with self.assertRaises(uw.UpdateError):
            uw.evaluate_version_transition("1.15.0-exp.1", "1.16.0-exp.1", channel="auto")
        # Experimental install on stable channel: refuses exp, accepts stable
        with self.assertRaises(uw.UpdateError):
            uw.evaluate_version_transition("1.15.0-exp.1", "1.15.0-exp.2", channel="stable")
        self.assertEqual(
            uw.evaluate_version_transition("1.15.0-exp.1", "1.15.0", channel="stable"),
            "update_available",
        )

    # ------------------------------------------------------------------
    # Herdr --open Mode
    # ------------------------------------------------------------------

    def test_open_tab_mode_and_validation(self) -> None:
        stub_dir = self.root / "herdr stub"
        stub_dir.mkdir()
        args_log = self.root / "herdr-args.json"
        herdr_py = stub_dir / "herdr_stub.py"
        herdr_py.write_text(
            "import json, sys\n"
            f"open({str(args_log)!r}, 'w', encoding='utf-8').write(json.dumps(sys.argv[1:]))\n"
            "sys.exit(0)\n",
            encoding="utf-8",
        )
        herdr_cmd = stub_dir / "herdr.cmd"
        herdr_cmd.write_text(f'@"{sys.executable}" -B "{herdr_py}" %*\r\n', encoding="utf-8")

        res = self.run_cli_subprocess(
            "--open",
            extra_env={
                "HERDR_WORKSPACE_ID": "ws-123",
                "HERDR_SOCKET_PATH": r"\\.\pipe\herdr-test",
                "HERDR_BIN_PATH": str(herdr_cmd),
            },
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(
            json.loads(args_log.read_text(encoding="utf-8")),
            [
                "plugin",
                "pane",
                "open",
                "--plugin",
                "namedrop",
                "--entrypoint",
                "update-windows",
                "--placement",
                "tab",
                "--workspace",
                "ws-123",
                "--focus",
                "--env",
                "NAMEDROP_TAB_PYTHON=" + sys.executable,
            ],
        )

        # Missing HERDR_WORKSPACE_ID -> EX_USAGE
        res = self.run_cli_subprocess(
            "--open",
            extra_env={"HERDR_SOCKET_PATH": r"\\.\pipe\herdr-test"},
        )
        self.assertEqual(res.returncode, uw.EX_USAGE)

        # Conflicting flags with --open -> EX_USAGE
        res = self.run_cli_subprocess("--open", "--dest", str(self.root / "x"))
        self.assertEqual(res.returncode, uw.EX_USAGE)

        # Invalid entrypoint -> EX_USAGE
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.open_update_tab(
                entrypoint="../bad",
                env={"HERDR_WORKSPACE_ID": "ws-1", "HERDR_SOCKET_PATH": "sock"},
            )
        self.assertEqual(ctx.exception.exit_code, uw.EX_USAGE)

        # Missing herdr binary -> EX_UNAVAILABLE
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.open_update_tab(
                env={"HERDR_WORKSPACE_ID": "ws-1", "HERDR_SOCKET_PATH": "sock", "PATH": ""},
            )
        self.assertEqual(ctx.exception.exit_code, uw.EX_UNAVAILABLE)

    # ------------------------------------------------------------------
    # Explicit --dest & Preflight Safeguards
    # ------------------------------------------------------------------

    def test_requires_explicit_valid_installed_dest_before_any_fetch(self) -> None:
        # Missing --dest on CLI -> EX_USAGE
        res = self.run_cli_subprocess("--check-only")
        self.assertEqual(res.returncode, uw.EX_USAGE)

        mock_https = OfflineHTTPSServerMock({})
        fetcher = mock_https.fetcher()

        # Non-existent dest
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(
                dest=self.root / "does-not-exist",
                check_only=True,
                fetcher=fetcher,
            )
        self.assertEqual(ctx.exception.exit_code, uw.EX_USAGE)

        # Existing empty dir without .namedrop-install.json
        empty_dir = self.root / "empty-dir"
        empty_dir.mkdir()
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=empty_dir, check_only=True, fetcher=fetcher)
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)

        # Source repo checkout refused
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=REPO, check_only=True, fetcher=fetcher)
        self.assertEqual(ctx.exception.exit_code, uw.EX_USAGE)

        # Protected real Namedrop location refused
        real_local = Path(os.environ.get("LOCALAPPDATA", r"C:\Users\nobody\AppData\Local")) / "namedrop"
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=real_local, check_only=True, fetcher=fetcher)
        self.assertEqual(ctx.exception.exit_code, uw.EX_USAGE)

        # Tampered installation refused before any HTTPS fetch
        dest, _ = self.install_version("1.14.2")
        (dest / "README.md").write_text("tampered\n", encoding="utf-8")
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, check_only=True, fetcher=fetcher)
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)

        # Unfinished transaction marker refused before any HTTPS fetch
        dest2, _ = self.install_version("1.14.2", dest_name="Install Tx")
        (dest2 / iw.TX_FILENAME).write_text('{"phase":"applying"}\n', encoding="utf-8")
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest2, check_only=True, fetcher=fetcher)
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)

        # Zero network requests attempted for any invalid destination!
        self.assertEqual(mock_https.requested_urls, [])

    def test_refuses_reparse_point_dest_mocked_and_real_junction(self) -> None:
        real_dest, _ = self.install_version("1.14.2", dest_name="Real Installed Dest")

        # Always-executed mocked reparse-point check (works even in restricted sandboxes)
        with mock.patch.object(
            iw, "is_reparse_or_link", side_effect=lambda p: Path(p) == real_dest
        ):
            with self.assertRaises(uw.UpdateError) as ctx:
                uw.update_windows(dest=real_dest, check_only=True)
            self.assertEqual(ctx.exception.exit_code, uw.EX_USAGE)

        # Also exercise real NTFS junction when host/sandbox permissions allow it
        import _winapi

        junction = self.root / "Junction Dest"
        try:
            _winapi.CreateJunction(str(real_dest), str(junction))
        except OSError:
            return
        self.addCleanup(lambda: os.rmdir(junction) if os.path.lexists(junction) else None)

        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=junction, check_only=True)
        self.assertEqual(ctx.exception.exit_code, uw.EX_USAGE)

    # ------------------------------------------------------------------
    # Local Offline Archive Update (--archive)
    # ------------------------------------------------------------------

    def test_local_archive_check_update_and_state_preservation(self) -> None:
        dest, state_dir = self.install_version("1.14.2")
        # Create user state DB (schema 8) and unrelated user files that must survive update.
        db_path = state_dir / "namedrop.sqlite3"
        with contextlib.closing(sqlite3.connect(db_path)) as conn:
            conn.execute("PRAGMA user_version = 8")
            conn.execute("CREATE TABLE notes (body TEXT)")
            conn.execute("INSERT INTO notes VALUES ('keep-me')")
            conn.commit()
        user_file = dest / "my-notes.txt"
        user_file.write_text("unrelated user content\n", encoding="utf-8")

        new_archive, new_checksum = build_synthetic_release_archive(
            self.root / "release 1.14.3", "1.14.3"
        )

        # 1. --check-only leaves dest unchanged
        before_snap = snapshot_tree(dest)
        check_res = uw.update_windows(dest=dest, archive=new_archive, check_only=True)
        self.assertEqual(check_res["outcome"], "update_available")
        self.assertEqual(check_res["source_kind"], "local_archive")
        self.assertEqual(check_res["installed_version"], "1.14.2")
        self.assertEqual(check_res["target_version"], "1.14.3")
        self.assertFalse(check_res["changed"])
        self.assertEqual(snapshot_tree(dest), before_snap)

        # 2. Subprocess CLI update with --yes --json works fully offline
        proc = self.run_cli_subprocess(
            "--dest",
            str(dest),
            "--archive",
            str(new_archive),
            "--checksum",
            str(new_checksum),
            "--yes",
            "--json",
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        payload = json.loads(proc.stdout)
        self.assertEqual(payload["status"], "ok")
        self.assertEqual(payload["outcome"], "updated")
        self.assertEqual(payload["previous_version"], "1.14.2")
        self.assertEqual(payload["version"], "1.14.3")
        self.assertTrue(payload["changed"])

        # Validate installation integrity and preserved state/files
        val = iw.validate_installation(dest=dest)
        self.assertEqual(val["version"], "1.14.3")
        self.assertEqual(user_file.read_text(encoding="utf-8"), "unrelated user content\n")
        with contextlib.closing(sqlite3.connect(db_path)) as conn:
            self.assertEqual(conn.execute("SELECT body FROM notes").fetchall(), [("keep-me",)])

        # 3. Re-running with same archive reports up_to_date without changes
        after_snap = snapshot_tree(dest)
        same_res = uw.update_windows(dest=dest, archive=new_archive, yes=True)
        self.assertEqual(same_res["outcome"], "up_to_date")
        self.assertFalse(same_res["changed"])
        self.assertEqual(snapshot_tree(dest), after_snap)

    def test_local_archive_rejects_missing_or_bad_checksum_downgrade_and_version_pin_mismatch(self) -> None:
        dest, _ = self.install_version("1.14.2")
        before_snap = snapshot_tree(dest)

        # Missing detached checksum refused (fail-closed)
        no_sum_archive, no_sum_chk = build_synthetic_release_archive(
            self.root / "no-sum", "1.14.3"
        )
        no_sum_chk.unlink()
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, archive=no_sum_archive, yes=True)
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)

        # Tampered checksum refused
        bad_sum_archive, bad_sum_chk = build_synthetic_release_archive(
            self.root / "bad-sum", "1.14.3"
        )
        bad_sum_chk.write_text(f"{'0' * 64}  {bad_sum_archive.name}\n", encoding="utf-8")
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, archive=bad_sum_archive, yes=True)
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)

        # Downgrade archive refused
        old_archive, _ = build_synthetic_release_archive(self.root / "old", "1.14.1")
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, archive=old_archive, yes=True)
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)
        self.assertIn("downgrade", str(ctx.exception).lower())

        # Experimental archive refused on auto channel for stable install
        exp_archive, _ = build_synthetic_release_archive(self.root / "exp", "1.15.0-exp.1")
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, archive=exp_archive, yes=True)
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)

        # --version pin mismatch with --archive refused
        good_archive, _ = build_synthetic_release_archive(self.root / "good", "1.14.3")
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, archive=good_archive, version="1.14.4", yes=True)
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)

        # --checksum without --archive refused (EX_USAGE)
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, checksum=bad_sum_chk, yes=True)
        self.assertEqual(ctx.exception.exit_code, uw.EX_USAGE)

        # Destination untouched after every refusal
        self.assertEqual(snapshot_tree(dest), before_snap)

    # ------------------------------------------------------------------
    # Official HTTPS Release Fetch (Offline Mocked)
    # ------------------------------------------------------------------

    def test_https_official_release_check_redirect_and_update_end_to_end(self) -> None:
        dest, _ = self.install_version("1.14.2")
        archive_115, checksum_115 = build_synthetic_release_archive(
            self.root / "remote-1.15.0", "1.15.0"
        )
        archive_bytes = archive_115.read_bytes()
        checksum_bytes = checksum_115.read_bytes()

        archive_url, checksum_url = uw.expected_asset_urls("1.15.0")
        cdn_archive_url = "https://objects.githubusercontent.com/github-production-release-asset/namedrop-1.15.0.zip?sig=ok"
        cdn_checksum_url = "https://release-assets.githubusercontent.com/namedrop-1.15.0.zip.sha256?sig=ok"

        releases_payload = [
            make_github_release("1.16.0-exp.1"),  # Ignored on auto for stable install
            make_github_release("1.15.1", draft=True),  # Draft ignored
            make_github_release("1.15.2", include_checksum=False),  # Missing .sha256 ignored
            make_github_release("1.15.0", archive_size=len(archive_bytes), checksum_size=len(checksum_bytes)),
            make_github_release("1.14.3"),
            make_github_release("1.14.2"),
        ]
        routes = {
            uw.RELEASES_API_URL: json.dumps(releases_payload).encode("utf-8"),
            checksum_url: (302, {"Location": cdn_checksum_url}, b""),
            cdn_checksum_url: checksum_bytes,
            archive_url: (302, {"Location": cdn_archive_url}, b""),
            cdn_archive_url: archive_bytes,
        }
        mock_https = OfflineHTTPSServerMock(routes)

        # 1. --check-only queries ONLY Releases API JSON (never downloads zip/checksum)
        before_snap = snapshot_tree(dest)
        check_res = uw.update_windows(
            dest=dest,
            check_only=True,
            fetcher=mock_https.fetcher(),
        )
        self.assertEqual(check_res["outcome"], "update_available")
        self.assertEqual(check_res["target_version"], "1.15.0")
        self.assertEqual(check_res["source_kind"], "https_release")
        self.assertFalse(check_res["changed"])
        self.assertEqual(mock_https.requested_urls, [uw.RELEASES_API_URL])
        self.assertEqual(snapshot_tree(dest), before_snap)

        # 2. Full HTTPS update follows allowlisted GitHub CDN redirects and applies atomically
        mock_https.requested_urls.clear()
        res = uw.update_windows(
            dest=dest,
            yes=True,
            fetcher=mock_https.fetcher(),
        )
        self.assertEqual(res["outcome"], "updated")
        self.assertEqual(res["previous_version"], "1.14.2")
        self.assertEqual(res["version"], "1.15.0")
        self.assertTrue(res["changed"])
        self.assertEqual(res["archive_sha256"], iw.sha256_file(archive_115))
        self.assertEqual(
            mock_https.requested_urls,
            [uw.RELEASES_API_URL, checksum_url, cdn_checksum_url, archive_url, cdn_archive_url],
        )
        self.assertEqual(iw.validate_installation(dest=dest)["version"], "1.15.0")

        # 3. Checking again now reports up_to_date
        mock_https.requested_urls.clear()
        res2 = uw.update_windows(dest=dest, yes=True, fetcher=mock_https.fetcher())
        self.assertEqual(res2["outcome"], "up_to_date")
        self.assertFalse(res2["changed"])
        self.assertEqual(mock_https.requested_urls, [uw.RELEASES_API_URL])

    def test_https_explicit_version_skips_network_for_same_or_downgrade_and_fetches_tag_for_upgrade(self) -> None:
        dest, _ = self.install_version("1.14.2")
        archive_1143, checksum_1143 = build_synthetic_release_archive(
            self.root / "remote-1.14.3", "1.14.3"
        )
        archive_url, checksum_url = uw.expected_asset_urls("1.14.3")
        tag_api = uw.RELEASE_BY_TAG_API_TEMPLATE.format(version="1.14.3")
        mock_https = OfflineHTTPSServerMock(
            {
                tag_api: json.dumps(
                    make_github_release(
                        "1.14.3",
                        archive_size=archive_1143.stat().st_size,
                        checksum_size=checksum_1143.stat().st_size,
                    )
                ).encode("utf-8"),
                checksum_url: checksum_1143.read_bytes(),
                archive_url: archive_1143.read_bytes(),
            }
        )

        # Same version -> up_to_date with ZERO HTTPS calls
        same = uw.update_windows(dest=dest, version="1.14.2", yes=True, fetcher=mock_https.fetcher())
        self.assertEqual(same["outcome"], "up_to_date")
        self.assertEqual(mock_https.requested_urls, [])

        # Downgrade -> EX_DATAERR with ZERO HTTPS calls
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, version="1.14.1", yes=True, fetcher=mock_https.fetcher())
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)
        self.assertEqual(mock_https.requested_urls, [])

        # Valid explicit upgrade -> fetches exact tag endpoint and updates
        res = uw.update_windows(dest=dest, version="1.14.3", yes=True, fetcher=mock_https.fetcher())
        self.assertEqual(res["outcome"], "updated")
        self.assertEqual(res["version"], "1.14.3")
        self.assertEqual(mock_https.requested_urls, [tag_api, checksum_url, archive_url])

    def test_https_blocks_insecure_redirects_and_redirect_loops(self) -> None:
        dest, _ = self.install_version("1.14.2")
        archive_115, checksum_115 = build_synthetic_release_archive(
            self.root / "redir-1.15.0", "1.15.0"
        )
        archive_url, checksum_url = uw.expected_asset_urls("1.15.0")
        tag_api = uw.RELEASE_BY_TAG_API_TEMPLATE.format(version="1.15.0")
        release_json = json.dumps(
            make_github_release(
                "1.15.0",
                archive_size=archive_115.stat().st_size,
                checksum_size=checksum_115.stat().st_size,
            )
        ).encode("utf-8")

        bad_redirects = [
            ("http downgrade", "http://objects.githubusercontent.com/file.zip"),
            ("untrusted host", "https://evil.example/file.zip"),
            ("localhost", "https://127.0.0.1/file.zip"),
            ("file scheme", "file:///C:/Windows/win.ini"),
            ("non-443 port", "https://objects.githubusercontent.com:8443/file.zip"),
        ]
        for label, target_url in bad_redirects:
            with self.subTest(redirect=label):
                mock_https = OfflineHTTPSServerMock(
                    {
                        tag_api: release_json,
                        checksum_url: checksum_115.read_bytes(),
                        archive_url: (302, {"Location": target_url}, b""),
                    }
                )
                with self.assertRaises(uw.UpdateError) as ctx:
                    uw.update_windows(
                        dest=dest, version="1.15.0", yes=True, fetcher=mock_https.fetcher()
                    )
                self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)
                self.assertNotIn(target_url, mock_https.requested_urls)

        # Redirect loop (> MAX_REDIRECTS) refused
        loop_routes: dict[str, object] = {
            tag_api: release_json,
            checksum_url: checksum_115.read_bytes(),
            archive_url: (
                302,
                {"Location": "https://objects.githubusercontent.com/hop-1"},
                b"",
            ),
        }
        for i in range(1, uw.MAX_REDIRECTS + 3):
            loop_routes[f"https://objects.githubusercontent.com/hop-{i}"] = (
                302,
                {"Location": f"https://objects.githubusercontent.com/hop-{i + 1}"},
                b"",
            )
        loop_mock = OfflineHTTPSServerMock(loop_routes)
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(
                dest=dest, version="1.15.0", yes=True, fetcher=loop_mock.fetcher()
            )
        self.assertEqual(ctx.exception.exit_code, uw.EX_UNAVAILABLE)
        self.assertIn("Too many HTTPS redirects", str(ctx.exception))

    def test_https_refuses_spoofed_urls_bad_checksum_version_swap_tls_error_and_oversize(self) -> None:
        dest, _ = self.install_version("1.14.2")
        before_snap = snapshot_tree(dest)
        archive_115, checksum_115 = build_synthetic_release_archive(
            self.root / "sec-1.15.0", "1.15.0"
        )
        archive_url, checksum_url = uw.expected_asset_urls("1.15.0")
        tag_api = uw.RELEASE_BY_TAG_API_TEMPLATE.format(version="1.15.0")

        # 1. Spoofed asset browser_download_url in release JSON -> refused
        spoofed_release = make_github_release(
            "1.15.0", archive_url_override="https://evil.example/namedrop-1.15.0.zip"
        )
        m1 = OfflineHTTPSServerMock({tag_api: json.dumps(spoofed_release).encode("utf-8")})
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, version="1.15.0", yes=True, fetcher=m1.fetcher())
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)

        # 2. Malformed remote .sha256 stops BEFORE downloading archive .zip
        good_release = json.dumps(
            make_github_release(
                "1.15.0",
                archive_size=archive_115.stat().st_size,
                checksum_size=checksum_115.stat().st_size,
            )
        ).encode("utf-8")
        m2 = OfflineHTTPSServerMock(
            {
                tag_api: good_release,
                checksum_url: b"not-a-valid-sha256-line\n",
                archive_url: archive_115.read_bytes(),
            }
        )
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, version="1.15.0", yes=True, fetcher=m2.fetcher())
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)
        self.assertNotIn(archive_url, m2.requested_urls)

        # 3. Tampered archive bytes fail SHA-256 verification
        m3 = OfflineHTTPSServerMock(
            {
                tag_api: good_release,
                checksum_url: checksum_115.read_bytes(),
                archive_url: archive_115.read_bytes() + b"tampered",
            }
        )
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, version="1.15.0", yes=True, fetcher=m3.fetcher())
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)
        self.assertIn("SHA-256 mismatch", str(ctx.exception))

        # 4. Version substitution attack (archive claims 1.14.9 inside a v1.15.0 zip + matching sha256)
        swapped_zip, swapped_chk = build_synthetic_release_archive(
            self.root / "swapped",
            "1.15.0",
            root_version_override="1.14.9",
        )
        m4 = OfflineHTTPSServerMock(
            {
                tag_api: json.dumps(
                    make_github_release(
                        "1.15.0",
                        archive_size=swapped_zip.stat().st_size,
                        checksum_size=swapped_chk.stat().st_size,
                    )
                ).encode("utf-8"),
                checksum_url: swapped_chk.read_bytes(),
                archive_url: swapped_zip.read_bytes(),
            }
        )
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, version="1.15.0", yes=True, fetcher=m4.fetcher())
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)
        self.assertIn("internal version", str(ctx.exception))

        # 5. TLS certificate error -> EX_UNAVAILABLE
        m5 = OfflineHTTPSServerMock(
            {tag_api: ssl.SSLCertVerificationError("certificate verify failed")}
        )
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, version="1.15.0", yes=True, fetcher=m5.fetcher())
        self.assertEqual(ctx.exception.exit_code, uw.EX_UNAVAILABLE)
        self.assertIn("TLS verification failed", str(ctx.exception))

        # 6. Oversized checksum response -> EX_DATAERR
        m6 = OfflineHTTPSServerMock(
            {
                tag_api: good_release,
                checksum_url: b"a" * (uw.MAX_CHECKSUM_BYTES + 10),
            }
        )
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, version="1.15.0", yes=True, fetcher=m6.fetcher())
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)
        self.assertIn("exceeded size limit", str(ctx.exception))

        # 7. HTTP 429 rate limit -> EX_UNAVAILABLE
        m7 = OfflineHTTPSServerMock({tag_api: (429, {}, b"rate limited")})
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, version="1.15.0", yes=True, fetcher=m7.fetcher())
        self.assertEqual(ctx.exception.exit_code, uw.EX_UNAVAILABLE)

        # Destination completely unchanged after every attack/error
        self.assertEqual(snapshot_tree(dest), before_snap)

    # ------------------------------------------------------------------
    # Interactive Confirmation & TOCTOU Protection
    # ------------------------------------------------------------------

    def test_confirmation_requires_tty_or_yes_and_handles_cancel_and_toctou(self) -> None:
        dest, _ = self.install_version("1.14.2")
        archive_115, checksum_115 = build_synthetic_release_archive(
            self.root / "conf-1.15.0", "1.15.0"
        )
        archive_url, checksum_url = uw.expected_asset_urls("1.15.0")
        tag_api = uw.RELEASE_BY_TAG_API_TEMPLATE.format(version="1.15.0")
        routes = {
            tag_api: json.dumps(
                make_github_release(
                    "1.15.0",
                    archive_size=archive_115.stat().st_size,
                    checksum_size=checksum_115.stat().st_size,
                )
            ).encode("utf-8"),
            checksum_url: checksum_115.read_bytes(),
            archive_url: archive_115.read_bytes(),
        }

        # Non-TTY without --yes fails closed before downloading archive
        m1 = OfflineHTTPSServerMock(routes)
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(
                dest=dest,
                version="1.15.0",
                yes=False,
                fetcher=m1.fetcher(),
                is_tty_fn=lambda: False,
            )
        self.assertEqual(ctx.exception.exit_code, uw.EX_USAGE)
        self.assertEqual(m1.requested_urls, [tag_api])

        # TTY user declines -> cancelled, exit ok, zero download, zero disk writes
        before_snap = snapshot_tree(dest)
        m2 = OfflineHTTPSServerMock(routes)
        prompts: list[str] = []
        res = uw.update_windows(
            dest=dest,
            version="1.15.0",
            yes=False,
            fetcher=m2.fetcher(),
            is_tty_fn=lambda: True,
            confirm_fn=lambda p: (prompts.append(p), False)[1],
        )
        self.assertEqual(res["outcome"], "cancelled")
        self.assertFalse(res["changed"])
        self.assertEqual(len(prompts), 1)
        self.assertIn("1.14.2 -> 1.15.0", prompts[0])
        self.assertEqual(m2.requested_urls, [tag_api])
        self.assertEqual(snapshot_tree(dest), before_snap)

        # TOCTOU: another update applies while waiting for confirmation -> aborted!
        archive_1143, checksum_1143 = build_synthetic_release_archive(
            self.root / "toctou-1.14.3", "1.14.3"
        )
        m3 = OfflineHTTPSServerMock(routes)

        def concurrent_change(_prompt: str) -> bool:
            iw.install_archive(
                archive=archive_1143,
                dest=dest,
                checksum=checksum_1143,
                require_checksum=True,
                require_existing=True,
            )
            return True

        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(
                dest=dest,
                version="1.15.0",
                yes=False,
                fetcher=m3.fetcher(),
                is_tty_fn=lambda: True,
                confirm_fn=concurrent_change,
            )
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)
        self.assertIn("changed while waiting", str(ctx.exception))
        self.assertEqual(iw.validate_installation(dest=dest)["version"], "1.14.3")

    # ------------------------------------------------------------------
    # Atomic Rollback & State Schema Compatibility
    # ------------------------------------------------------------------

    def test_failed_apply_rolls_back_atomically_and_preserves_state(self) -> None:
        dest, state_dir = self.install_version("1.14.2")
        user_file = dest / "keep.txt"
        user_file.write_text("precious\n", encoding="utf-8")
        (state_dir / "state.txt").write_text("state-intact\n", encoding="utf-8")
        before_snap = snapshot_tree(dest)

        archive_115, checksum_115 = build_synthetic_release_archive(
            self.root / "rb-1.15.0", "1.15.0"
        )
        archive_url, checksum_url = uw.expected_asset_urls("1.15.0")
        tag_api = uw.RELEASE_BY_TAG_API_TEMPLATE.format(version="1.15.0")
        routes = {
            tag_api: json.dumps(
                make_github_release(
                    "1.15.0",
                    archive_size=archive_115.stat().st_size,
                    checksum_size=checksum_115.stat().st_size,
                )
            ).encode("utf-8"),
            checksum_url: checksum_115.read_bytes(),
            archive_url: archive_115.read_bytes(),
        }

        # Failure mid-placement rolls back completely
        def fail_mid_place(idx, _rel, _target):
            if idx == 3:
                raise OSError("Simulated mid-placement disk error")

        with self.assertRaises(OSError):
            uw.update_windows(
                dest=dest,
                version="1.15.0",
                yes=True,
                fetcher=OfflineHTTPSServerMock(routes).fetcher(),
                _install_hooks={"before_place_file": fail_mid_place},
            )
        self.assertEqual(snapshot_tree(dest), before_snap)
        self.assertEqual(iw.validate_installation(dest=dest)["version"], "1.14.2")
        self.assertFalse((dest / iw.TX_FILENAME).exists())

        # Failure right before manifest commit rolls back completely
        def fail_before_commit(_dest, _manifest):
            raise iw.InstallerError("Simulated pre-commit failure", iw.EX_DATAERR)

        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(
                dest=dest,
                archive=archive_115,
                yes=True,
                _install_hooks={"before_commit": fail_before_commit},
            )
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)
        self.assertEqual(snapshot_tree(dest), before_snap)
        self.assertEqual(iw.validate_installation(dest=dest)["version"], "1.14.2")

    def test_refuses_incompatible_newer_state_schema_and_flags_epoch_refresh(self) -> None:
        dest, state_dir = self.install_version("1.14.2")
        db_path = state_dir / "namedrop.sqlite3"
        with contextlib.closing(sqlite3.connect(db_path)) as conn:
            conn.execute("PRAGMA user_version = 99")
            conn.commit()

        archive_115, _ = build_synthetic_release_archive(
            self.root / "schema-1.15.0", "1.15.0", runtime=default_runtime_contract(state_schema=8)
        )
        with self.assertRaises(uw.UpdateError) as ctx:
            uw.update_windows(dest=dest, archive=archive_115, yes=True)
        self.assertEqual(ctx.exception.exit_code, uw.EX_DATAERR)
        self.assertIn("state_schema", str(ctx.exception))
        self.assertEqual(iw.validate_installation(dest=dest)["version"], "1.14.2")

        # Compatible DB + epoch increase -> updates and sets session_refresh_recommended=True
        with contextlib.closing(sqlite3.connect(db_path)) as conn:
            conn.execute("PRAGMA user_version = 8")
            conn.commit()
        archive_200, _ = build_synthetic_release_archive(
            self.root / "epoch-2.0.0",
            "2.0.0",
            runtime=default_runtime_contract(state_schema=8, live_upgrade_epoch=3),
        )
        res = uw.update_windows(dest=dest, archive=archive_200, yes=True)
        self.assertEqual(res["outcome"], "updated")
        self.assertTrue(res["session_refresh_recommended"])

    def test_rejects_non_windows_host(self) -> None:
        dest, _ = self.install_version("1.14.2")
        with mock.patch.object(uw.sys, "platform", "linux"):
            with self.assertRaises(uw.UpdateError) as ctx:
                uw.update_windows(dest=dest, check_only=True)
            self.assertEqual(ctx.exception.exit_code, uw.EX_UNAVAILABLE)

    def test_https_channel_filtering_experimental_and_github_prerelease_flag(self) -> None:
        # 1. Stable install ignores GitHub prerelease=True even without -exp. tag
        stable_dest, _ = self.install_version("1.14.2", dest_name="Stable Channel")
        rel_flagged = make_github_release("1.15.0", prerelease=True)
        m1 = OfflineHTTPSServerMock(
            {uw.RELEASES_API_URL: json.dumps([rel_flagged]).encode("utf-8")}
        )
        res = uw.update_windows(dest=stable_dest, check_only=True, fetcher=m1.fetcher())
        self.assertEqual(res["outcome"], "up_to_date")

        # 2. Experimental install on auto picks later same-core exp (1.15.0-exp.2), skips 1.16.0-exp.1
        exp_dest, _ = self.install_version("1.15.0-exp.1", dest_name="Exp Channel")
        a_exp2, c_exp2 = build_synthetic_release_archive(self.root / "exp2", "1.15.0-exp.2")
        u_exp2, cu_exp2 = uw.expected_asset_urls("1.15.0-exp.2")
        m2 = OfflineHTTPSServerMock(
            {
                uw.RELEASES_API_URL: json.dumps(
                    [
                        make_github_release("1.16.0-exp.1"),
                        make_github_release(
                            "1.15.0-exp.2",
                            archive_size=a_exp2.stat().st_size,
                            checksum_size=c_exp2.stat().st_size,
                        ),
                    ]
                ).encode("utf-8"),
                cu_exp2: c_exp2.read_bytes(),
                u_exp2: a_exp2.read_bytes(),
            }
        )
        res2 = uw.update_windows(dest=exp_dest, yes=True, fetcher=m2.fetcher())
        self.assertEqual(res2["outcome"], "updated")
        self.assertEqual(res2["version"], "1.15.0-exp.2")

        # 3. Stable install opting into --channel experimental can install 1.15.0-exp.2
        m3 = OfflineHTTPSServerMock(
            {
                uw.RELEASES_API_URL: json.dumps(
                    [
                        make_github_release(
                            "1.15.0-exp.2",
                            archive_size=a_exp2.stat().st_size,
                            checksum_size=c_exp2.stat().st_size,
                        ),
                    ]
                ).encode("utf-8"),
                cu_exp2: c_exp2.read_bytes(),
                u_exp2: a_exp2.read_bytes(),
            }
        )
        res3 = uw.update_windows(
            dest=stable_dest,
            channel="experimental",
            yes=True,
            fetcher=m3.fetcher(),
        )
        self.assertEqual(res3["outcome"], "updated")
        self.assertEqual(res3["version"], "1.15.0-exp.2")

    def test_update_works_when_cwd_is_inside_dest_and_sanitizes_cli_errors(self) -> None:
        dest, _ = self.install_version("1.14.2", dest_name="Cwd Dest")
        archive_1143, _ = build_synthetic_release_archive(self.root / "cwd-1.14.3", "1.14.3")
        original_cwd = os.getcwd()
        os.chdir(dest)
        try:
            res = uw.update_windows(dest=dest, archive=archive_1143, yes=True)
            self.assertEqual(res["outcome"], "updated")
            self.assertEqual(res["version"], "1.14.3")
        finally:
            os.chdir(original_cwd)

        # CLI --help returns 0
        help_proc = self.run_cli_subprocess("--help")
        self.assertEqual(help_proc.returncode, 0)
        self.assertIn("--dest", help_proc.stdout)
        self.assertIn("--archive", help_proc.stdout)
        self.assertIn("--open", help_proc.stdout)

        # CLI --json error envelope & invalid timeout
        err_proc = self.run_cli_subprocess("--dest", str(dest), "--timeout", "9999", "--json")
        self.assertEqual(err_proc.returncode, uw.EX_USAGE)
        err_json = json.loads(err_proc.stdout)
        self.assertEqual(err_json["status"], "error")
        self.assertEqual(err_json["exit_code"], uw.EX_USAGE)

        # Control-character / ANSI escape sanitization
        sanitized = uw.safe_text("bad\x1b[31mred\x00\r\nline")
        self.assertNotIn("\x1b", sanitized)
        self.assertNotIn("\x00", sanitized)
        self.assertTrue(sanitized.isprintable())


if __name__ == "__main__":
    unittest.main()
