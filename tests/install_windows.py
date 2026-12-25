"""Isolated tests for scripts/package_windows.py and scripts/install_windows.py.

Uses only temporary directories, isolated environment variables, and an
existing local native namedrop.exe (no cargo builds, no network access, no
writes to real user/system locations or the repository checkout).
"""

from __future__ import annotations

import ast
import contextlib
import hashlib
import json
import msvcrt
import os
from pathlib import Path
import shutil
import sqlite3
import stat
import struct
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
from unittest import mock
import uuid
import zipfile

sys.dont_write_bytecode = True

REPO = Path(__file__).resolve().parents[1]
SCRIPTS = REPO / "scripts"
sys.path.insert(0, str(SCRIPTS))

import install_windows as iw  # noqa: E402
import package_windows as pw  # noqa: E402


def sanitized_env(temp_dir: Path) -> dict[str, str]:
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.upper().startswith(("REX_", "NAMEDROP_", "HERDR_", "HC_", "XDG_"))
    }
    for key in ("HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "TEMP", "TMP"):
        env[key] = str(temp_dir)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env["PYTHONUTF8"] = "1"
    return env


def find_native_binary() -> Path | None:
    """Locate an already-built native namedrop.exe without invoking cargo."""
    override = os.environ.get("NAMEDROP_TEST_BINARY")
    candidates = []
    if override:
        candidates.append(Path(override))
    candidates.extend(
        [
            REPO / "target" / "x86_64-pc-windows-msvc" / "release" / "namedrop.exe",
            REPO / "target" / "release" / "namedrop.exe",
            REPO / "target" / "x86_64-pc-windows-msvc" / "debug" / "namedrop.exe",
            REPO / "target" / "debug" / "namedrop.exe",
            REPO / "bin" / "namedrop.exe",
        ]
    )
    for path in candidates:
        if path.is_file():
            return path
    return None


def make_fake_pe(machine: int, opt_magic: int, characteristics: int) -> bytes:
    """Build a minimal synthetic PE header for negative architecture/type tests."""
    dos = bytearray(64)
    dos[0:2] = b"MZ"
    struct.pack_into("<I", dos, 0x3C, 64)
    pe = bytearray(b"PE\x00\x00")
    pe += struct.pack("<HHIIIHH", machine, 0, 0, 0, 0, 240, characteristics)
    pe += struct.pack("<H", opt_magic)
    pe += b"\x00" * 64
    return bytes(dos + pe)


def snapshot_tree(root: Path) -> dict[str, tuple]:
    """Capture a complete byte-for-byte snapshot of a directory tree."""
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


def rebuild_zip_from_dir(
    package_dir: Path,
    archive_path: Path,
    *,
    recompute_sums: bool = True,
    extra_entries: list[tuple[zipfile.ZipInfo, bytes]] | None = None,
) -> Path:
    """Repack a modified package directory into a zip + .sha256 sidecar for test scenarios."""
    if recompute_sums:
        files = sorted(
            (p for p in package_dir.rglob("*") if p.is_file() and p.name != "SHA256SUMS"),
            key=lambda p: p.relative_to(package_dir).as_posix(),
        )
        lines = [
            f"{iw.sha256_file(p)}  {p.relative_to(package_dir).as_posix()}\n"
            for p in files
        ]
        (package_dir / "SHA256SUMS").write_bytes("".join(lines).encode("utf-8"))

    root_name = package_dir.name
    with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for p in sorted(
            (p for p in package_dir.rglob("*") if p.is_file()),
            key=lambda p: p.relative_to(package_dir).as_posix(),
        ):
            rel = p.relative_to(package_dir).as_posix()
            info = zipfile.ZipInfo(f"{root_name}/{rel}", date_time=(2020, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            mode = 0o100755 if rel.endswith((".exe", ".py")) else 0o100644
            info.external_attr = (mode & 0xFFFF) << 16
            zf.writestr(info, p.read_bytes())
        for info, payload in extra_entries or []:
            zf.writestr(info, payload)

    checksum_path = Path(str(archive_path) + ".sha256")
    checksum_path.write_bytes(
        f"{iw.sha256_file(archive_path)}  {archive_path.name}\n".encode("utf-8")
    )
    return checksum_path


@unittest.skipUnless(sys.platform == "win32", "Windows-only packaging and installer tests")
class WindowsPackagingAndInstallerTests(unittest.TestCase):
    native_binary: Path | None = None
    version: str = ""
    shared_temp: tempfile.TemporaryDirectory[str] | None = None
    base_archive: Path
    base_checksum: Path

    @classmethod
    def setUpClass(cls) -> None:
        cls.native_binary = find_native_binary()
        if cls.native_binary is None:
            raise unittest.SkipTest(
                "No prebuilt namedrop.exe found (set NAMEDROP_TEST_BINARY or build target/debug/namedrop.exe)."
            )
        cls.version = pw.read_release_versions(REPO)
        cls.shared_temp = tempfile.TemporaryDirectory(prefix="namedrop-win-dist-")
        dist_dir = Path(cls.shared_temp.name) / "dist with spaces"
        cls.base_archive, cls.base_checksum = pw.package_windows(
            source_root=REPO,
            output_dir=dist_dir,
            binary=cls.native_binary,
        )

    @classmethod
    def tearDownClass(cls) -> None:
        if cls.shared_temp is not None:
            cls.shared_temp.cleanup()

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="namedrop-win-test-")
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name)
        self.isolated_home = self.root / "isolated home"
        self.isolated_home.mkdir()

    def isolated_env(self, state_dir: Path | None = None) -> dict[str, str]:
        env = sanitized_env(self.isolated_home)
        if state_dir is not None:
            env["NAMEDROP_STATE_DIR"] = str(state_dir)
        return env

    def run_script(self, script: Path, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-B", str(script), *args],
            cwd=str(self.root),
            env=self.isolated_env(),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=30,
        )

    def make_variant_archive(
        self,
        name: str,
        mutate_fn,
        *,
        recompute_sums: bool = True,
        extra_entries: list[tuple[zipfile.ZipInfo, bytes]] | None = None,
    ) -> tuple[Path, Path]:
        """Unpack base_archive into a scratch dir, apply mutate_fn(package_dir), and repack."""
        work = self.root / f"variant-{name}-{uuid.uuid4().hex[:6]}"
        work.mkdir()
        with zipfile.ZipFile(self.base_archive, "r") as zf:
            zf.extractall(work)
        package_dir = work / f"namedrop-{self.version}-{pw.TARGET}"
        mutate_fn(package_dir)
        out_dir = self.root / f"out-{name}-{uuid.uuid4().hex[:6]}"
        out_dir.mkdir()
        archive = out_dir / self.base_archive.name
        checksum = rebuild_zip_from_dir(
            package_dir,
            archive,
            recompute_sums=recompute_sums,
            extra_entries=extra_entries,
        )
        return archive, checksum

    # ------------------------------------------------------------------
    # Static offline / no-remote-access guard
    # ------------------------------------------------------------------

    def test_scripts_import_no_network_modules(self) -> None:
        forbidden = {"urllib", "http", "socket", "ssl", "ftplib", "xmlrpc", "requests", "httpx"}
        for script in (SCRIPTS / "package_windows.py", SCRIPTS / "install_windows.py"):
            tree = ast.parse(script.read_text(encoding="utf-8"), filename=str(script))
            imported: set[str] = set()
            for node in ast.walk(tree):
                if isinstance(node, ast.Import):
                    for alias in node.names:
                        imported.add(alias.name.split(".", 1)[0])
                elif isinstance(node, ast.ImportFrom) and node.module:
                    imported.add(node.module.split(".", 1)[0])
            self.assertEqual(
                imported & forbidden,
                set(),
                f"{script.name} imported forbidden network modules: {imported & forbidden}",
            )

    # ------------------------------------------------------------------
    # Packager tests (scripts/package_windows.py)
    # ------------------------------------------------------------------

    def test_release_archive_layout_manifest_and_checksums(self) -> None:
        expected_name = f"namedrop-{self.version}-{pw.TARGET}.zip"
        self.assertEqual(self.base_archive.name, expected_name)
        self.assertEqual(self.base_checksum.name, expected_name + ".sha256")
        self.assertIn(" ", str(self.base_archive))

        checksum_line = self.base_checksum.read_text(encoding="utf-8").strip()
        expected_digest, listed_name = checksum_line.split("  ", 1)
        self.assertEqual(listed_name, expected_name)
        self.assertEqual(iw.sha256_file(self.base_archive), expected_digest)

        extract_dir = self.root / "inspected release"
        with zipfile.ZipFile(self.base_archive, "r") as zf:
            names = zf.namelist()
            zf.extractall(extract_dir)

        root_prefix = f"namedrop-{self.version}-{pw.TARGET}/"
        self.assertTrue(all(n.startswith(root_prefix) for n in names))
        rel_files = {n.removeprefix(root_prefix) for n in names}

        expected_files = {
            "bin/namedrop.exe",
            "bin/namedrop-rex.exe",
            "herdr-plugin.toml",
            "runtime.json",
            "SHA256SUMS",
            "README.md",
            "CHANGELOG.md",
            "CONTRIBUTING.md",
            "LICENSE",
            "scripts/run.py",
            "scripts/install_windows.py",
            "scripts/update_windows.py",
            *(f"docs/{doc}.md" for doc in pw.RELEASE_DOCS),
        }
        self.assertEqual(rel_files, expected_files)

        # No source-build inputs or Unix-only shell scripts shipped.
        for forbidden in ("Cargo.toml", "Cargo.lock", "scripts/build.py", "scripts/build.sh", "scripts/run.sh"):
            self.assertNotIn(forbidden, rel_files)

        pkg = extract_dir / f"namedrop-{self.version}-{pw.TARGET}"
        # The GUI subsystem avoids allocating a console before main runs.
        # The interactive CLI still needs the console subsystem for ConPTY.
        for name, subsystem in (("namedrop-rex.exe", 2), ("namedrop.exe", 3)):
            data = (pkg / "bin" / name).read_bytes()
            pe = struct.unpack_from("<I", data, 0x3C)[0]
            self.assertEqual(struct.unpack_from("<H", data, pe + 24 + 68)[0], subsystem, name)
        manifest = tomllib.loads((pkg / "herdr-plugin.toml").read_text(encoding="utf-8"))
        self.assertEqual(manifest["version"], self.version)
        self.assertEqual(manifest["platforms"], ["windows"])
        self.assertNotIn("build", manifest)

        # Verify every Windows entrypoint from source herdr-plugin.toml survived intact.
        source_manifest = tomllib.loads((REPO / "herdr-plugin.toml").read_text(encoding="utf-8"))
        for kind in ("startup", "actions", "events", "panes"):
            expected_entries = [
                {k: v for k, v in entry.items() if k != "platforms"}
                for entry in source_manifest[kind]
                if "windows" in entry.get("platforms", [])
            ]
            self.assertEqual(manifest[kind], expected_entries, f"mismatch in [[{kind}]]")

        # Internal SHA256SUMS covers every file except SHA256SUMS itself.
        sums = iw.parse_sha256sums(pkg / "SHA256SUMS")
        self.assertEqual(set(sums.keys()), expected_files - {"SHA256SUMS"})
        for rel, digest in sums.items():
            self.assertEqual(iw.sha256_file(pkg / rel), digest)

    def test_windows_update_probe_checks_once_and_preserves_last_success(self):
        import runpy

        probe = runpy.run_path(str(REPO / "scripts/check-update.py"))
        state = self.root / "update state"
        prefs = self.root / "settings.json"
        cache = state / "update-check.json"
        calls = []

        def lookup(root):
            calls.append(root)
            if len(calls) > 1:
                raise OSError("offline")
            return "9.8.7"

        def check(now):
            probe["check"](state, prefs, now=now, windows_root=self.root,
                           lookup_windows=lookup)

        prefs.write_text('{"check_for_updates":false}', encoding="utf-8")
        check(1)
        self.assertFalse(cache.exists())
        prefs.write_text("{}", encoding="utf-8")
        check(2)
        check(3)
        self.assertEqual(calls, [self.root])
        self.assertEqual(json.loads(cache.read_text())["remote_version"], "9.8.7")
        check(2 + probe["DAY_MS"])
        latest = json.loads(cache.read_text())
        self.assertEqual(calls, [self.root, self.root])
        self.assertEqual(latest["last_success_at"], 2)
        self.assertEqual(latest["remote_version"], "9.8.7")
        self.assertEqual(latest["last_error"], "offline")

    def test_packager_refuses_overwrite_bad_target_bad_binary_and_version_mismatch(self) -> None:
        # Never overwrites existing output (exit 73).
        original_bytes = self.base_archive.read_bytes()
        res = self.run_script(
            SCRIPTS / "package_windows.py",
            "--binary",
            str(self.native_binary),
            "--output",
            str(self.base_archive.parent),
        )
        self.assertEqual(res.returncode, pw.EX_CANTCREAT, res.stderr)
        self.assertEqual(self.base_archive.read_bytes(), original_bytes)

        # Unsupported target triple (exit 64).
        res = self.run_script(
            SCRIPTS / "package_windows.py",
            "--target",
            "aarch64-apple-darwin",
            "--binary",
            str(self.native_binary),
            "--output",
            str(self.root / "bad-target-out"),
        )
        self.assertEqual(res.returncode, pw.EX_USAGE)
        self.assertFalse((self.root / "bad-target-out").exists())

        # Non-PE / foreign architecture / DLL binaries refused (exit 65).
        bad_binaries = [
            ("text.exe", b"not a PE executable at all" * 4),
            ("elf.exe", b"\x7fELF\x02\x01\x01" + b"\x00" * 128),
            ("x86-32.exe", make_fake_pe(0x014C, 0x010B, 0x0002)),
            ("arm64.exe", make_fake_pe(0xAA64, 0x020B, 0x0002)),
            ("dll.exe", make_fake_pe(0x8664, 0x020B, 0x2002)),
        ]
        out = self.root / "bad-bin-out"
        for filename, content in bad_binaries:
            with self.subTest(binary=filename):
                fake = self.root / filename
                fake.write_bytes(content)
                res = self.run_script(
                    SCRIPTS / "package_windows.py",
                    "--binary",
                    str(fake),
                    "--output",
                    str(out),
                )
                self.assertEqual(res.returncode, pw.EX_DATAERR, res.stderr)
        self.assertFalse(out.exists())

        # Version mismatch between Cargo.toml and herdr-plugin.toml (exit 65).
        fake_repo = self.root / "mismatched repo"
        fake_repo.mkdir()
        shutil.copyfile(REPO / "Cargo.toml", fake_repo / "Cargo.toml")
        (fake_repo / "herdr-plugin.toml").write_text(
            (REPO / "herdr-plugin.toml").read_text(encoding="utf-8").replace(
                f'version = "{self.version}"', 'version = "9.9.9"', 1
            ),
            encoding="utf-8",
        )
        res = self.run_script(
            SCRIPTS / "package_windows.py",
            "--source-root",
            str(fake_repo),
            "--binary",
            str(self.native_binary),
            "--output",
            str(self.root / "mismatch-out"),
        )
        self.assertEqual(res.returncode, pw.EX_DATAERR, res.stderr)
        self.assertIn("versions must match", res.stderr)

    # ------------------------------------------------------------------
    # Explicit isolated destination & no-remote-access guards
    # ------------------------------------------------------------------

    def test_installer_requires_explicit_isolated_dest_and_rejects_remote_paths(self) -> None:
        # Missing --dest -> exit 64.
        res = self.run_script(
            SCRIPTS / "install_windows.py",
            "install",
            "--archive",
            str(self.base_archive),
        )
        self.assertEqual(res.returncode, iw.EX_USAGE)

        # Relative, drive root, protected system, real Namedrop, checkout, remote URLs, UNC.
        bad_dests = [
            "relative\\dest",
            self.root.anchor,
            r"C:\Windows\NamedropTest",
            os.environ.get("USERPROFILE", r"C:\Users\nobody"),
            str(Path(os.environ.get("LOCALAPPDATA", r"C:\Users\nobody\AppData\Local")) / "namedrop"),
            str(REPO),
            "https://example.com/namedrop",
            r"\\server\share\namedrop",
            r"\\.\C:\namedrop",
            str(self.root / "bad:ads"),
        ]
        for bad in bad_dests:
            with self.subTest(dest=bad):
                with self.assertRaises(iw.InstallerError) as ctx:
                    iw.validate_dest_path(bad)
                self.assertEqual(ctx.exception.exit_code, iw.EX_USAGE)

        # Remote archive URLs and UNC archives rejected.
        for bad_archive in ("https://example.com/namedrop.zip", r"\\server\share\namedrop.zip"):
            with self.subTest(archive=bad_archive):
                with self.assertRaises(iw.InstallerError):
                    iw.verify_archive_command(archive=Path(bad_archive))

        # Remote mapped drive (GetDriveTypeW == DRIVE_REMOTE) rejected.
        with mock.patch("ctypes.windll.kernel32.GetDriveTypeW", return_value=iw.DRIVE_REMOTE):
            with self.assertRaises(iw.InstallerError) as ctx:
                iw.validate_dest_path(self.root / "remote drive dest")
            self.assertIn("remote network drive", str(ctx.exception).lower())

    # ------------------------------------------------------------------
    # Install, native execution, paths with spaces, validation
    # ------------------------------------------------------------------

    def test_verification_and_install_never_run_package_contents(self) -> None:
        dest = self.root / "passive validation"
        with mock.patch.object(subprocess, "Popen", side_effect=AssertionError("unexpected process")):
            iw.verify_archive_command(archive=self.base_archive)
            iw.install_archive(archive=self.base_archive, dest=dest)
            iw.validate_installation(dest=dest)

    def test_archive_and_manifest_cannot_claim_state_or_other_directories(self) -> None:
        def add_state(pkg: Path) -> None:
            (pkg / "state").mkdir()
            (pkg / "state" / "settings.json").write_bytes(b"{}")

        archive, _ = self.make_variant_archive("state-entry", add_state)
        with self.assertRaisesRegex(iw.InstallerError, "payload path"):
            iw.verify_archive_command(archive=archive)
        dest = self.root / "protected"
        iw.install_archive(archive=self.base_archive, dest=dest)
        other = dest / "personal"
        other.mkdir()
        manifest = dest / iw.MANIFEST_FILENAME
        data = json.loads(manifest.read_text(encoding="utf-8"))
        data["managed_dirs"].append("personal")
        manifest.write_text(json.dumps(data), encoding="utf-8")
        with self.assertRaisesRegex(iw.InstallerError, "managed directories"):
            iw.uninstall_installation(dest=dest)
        self.assertTrue(other.is_dir())
        self.assertTrue((dest / "bin" / "namedrop.exe").is_file())

    def test_update_preserves_local_edits(self) -> None:
        dest = self.root / "local edits"
        iw.install_archive(archive=self.base_archive, dest=dest)
        note = dest / "README.md"
        note.write_bytes(b"local notes")
        with self.assertRaisesRegex(iw.InstallerError, "modified file"):
            iw.install_archive(archive=self.base_archive, dest=dest, require_existing=True)
        self.assertEqual(note.read_bytes(), b"local notes")

    def test_install_validate_and_run_native_exe_in_path_with_spaces(self) -> None:
        dest = self.root / "My Isolated Apps" / "Namedrop Beta (Test)"
        state_dir = self.root / "My Isolated State" / "namedrop state"

        # Verify archive offline first via CLI.
        verify_res = self.run_script(
            SCRIPTS / "install_windows.py",
            "verify-archive",
            "--archive",
            str(self.base_archive),
            "--require-checksum",
            "--json",
        )
        self.assertEqual(verify_res.returncode, 0, verify_res.stderr)
        verify_payload = json.loads(verify_res.stdout)
        self.assertEqual(verify_payload["version"], self.version)

        # Install into destination with spaces.
        install_res = self.run_script(
            SCRIPTS / "install_windows.py",
            "install",
            "--archive",
            str(self.base_archive),
            "--dest",
            str(dest),
            "--state-dir",
            str(state_dir),
            "--require-checksum",
            "--json",
        )
        self.assertEqual(install_res.returncode, 0, install_res.stderr)
        payload = json.loads(install_res.stdout)
        self.assertEqual(payload["operation"], "install")
        self.assertEqual(payload["version"], self.version)
        self.assertTrue((dest / "bin" / "namedrop.exe").is_file())
        self.assertTrue(state_dir.is_dir())

        # Execute the installed native namedrop.exe directly and via scripts/run.py.
        exe = dest / "bin" / "namedrop.exe"
        env = self.isolated_env(state_dir=state_dir)

        ver = subprocess.run(
            [str(exe), "--version"],
            cwd=str(dest),
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(ver.returncode, 0, ver.stderr)
        self.assertEqual(ver.stdout.strip(), f"namedrop {self.version}")

        desc = subprocess.run(
            [str(exe), "describe", "--json"],
            cwd=str(dest),
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(desc.returncode, 0, desc.stderr)
        self.assertEqual(json.loads(desc.stdout)["status"], "ok")

        run_py = subprocess.run(
            [sys.executable, "-B", str(dest / "scripts" / "run.py"), "--version"],
            cwd=str(dest),
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(run_py.returncode, 0, run_py.stderr)
        self.assertEqual(run_py.stdout.strip(), f"namedrop {self.version}")

        # Validate installed directory (read-only).
        before_snap = snapshot_tree(dest)
        val_res = self.run_script(
            SCRIPTS / "install_windows.py",
            "validate",
            "--dest",
            str(dest),
            "--json",
        )
        self.assertEqual(val_res.returncode, 0, val_res.stderr)
        val_payload = json.loads(val_res.stdout)
        self.assertEqual(val_payload["status"], "ok")
        self.assertEqual(val_payload["version"], self.version)
        self.assertEqual(snapshot_tree(dest), before_snap)

        # Ensure installed scripts/install_windows.py works standalone from inside dest.
        self_val = self.run_script(
            dest / "scripts" / "install_windows.py",
            "validate",
            "--dest",
            str(dest),
            "--json",
        )
        self.assertEqual(self_val.returncode, 0, self_val.stderr)

    # ------------------------------------------------------------------
    # Atomic update, state preservation, and rollback on errors
    # ------------------------------------------------------------------

    def test_atomic_update_preserves_state_and_unrelated_files(self) -> None:
        dest = self.root / "update target with spaces"
        dest.mkdir()
        # Unrelated files coexisting in dest before install.
        (dest / "unrelated.txt").write_text("keep me", encoding="utf-8")
        (dest / "bin").mkdir()
        (dest / "bin" / "other-tool.exe").write_bytes(b"other tool")
        (dest / "docs").mkdir()
        (dest / "docs" / "personal-notes.md").write_text("# mine\n", encoding="utf-8")

        iw.install_archive(archive=self.base_archive, dest=dest, require_checksum=True)

        # Populate user state (including a real SQLite DB with schema 8).
        state_dir = dest / "state"
        db_path = state_dir / "namedrop.sqlite3"
        with contextlib.closing(sqlite3.connect(db_path)) as conn:
            conn.execute("PRAGMA user_version = 8")
            conn.execute("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT)")
            conn.execute("INSERT INTO notes (body) VALUES ('important user state')")
            conn.commit()
        user_cfg = state_dir / "settings.json"
        user_cfg.write_text('{"check_for_updates": false}\n', encoding="utf-8")
        db_before = db_path.read_bytes()

        # Build v2 archive: update docs/windows.md, add a new doc, remove an old doc.
        def mutate_v2(pkg: Path) -> None:
            (pkg / "docs" / "windows.md").write_text("# Updated Windows doc v2\n", encoding="utf-8")
            (pkg / "docs" / "release-v2-note.md").write_text("added in v2\n", encoding="utf-8")
            (pkg / "docs" / "channels-testing.md").unlink()

        v2_archive, _ = self.make_variant_archive("v2", mutate_v2)

        update_res = self.run_script(
            SCRIPTS / "install_windows.py",
            "update",
            "--archive",
            str(v2_archive),
            "--dest",
            str(dest),
            "--require-checksum",
            "--json",
        )
        self.assertEqual(update_res.returncode, 0, update_res.stderr)
        payload = json.loads(update_res.stdout)
        self.assertEqual(payload["operation"], "update")

        # Verify v2 changes applied and obsolete managed file removed.
        self.assertEqual(
            (dest / "docs" / "windows.md").read_text(encoding="utf-8"),
            "# Updated Windows doc v2\n",
        )
        self.assertTrue((dest / "docs" / "release-v2-note.md").is_file())
        self.assertFalse((dest / "docs" / "channels-testing.md").exists())
        iw.validate_installation(dest=dest)

        # User state and unrelated files preserved byte-for-byte.
        self.assertEqual(db_path.read_bytes(), db_before)
        self.assertEqual(user_cfg.read_text(encoding="utf-8"), '{"check_for_updates": false}\n')
        self.assertEqual((dest / "unrelated.txt").read_text(encoding="utf-8"), "keep me")
        self.assertEqual((dest / "bin" / "other-tool.exe").read_bytes(), b"other tool")
        self.assertEqual((dest / "docs" / "personal-notes.md").read_text(encoding="utf-8"), "# mine\n")

    def test_atomic_update_rolls_back_completely_on_mid_apply_and_verify_errors(self) -> None:
        dest = self.root / "rollback target with spaces"
        iw.install_archive(archive=self.base_archive, dest=dest, require_checksum=True)

        # Add user state and unrelated files.
        (dest / "unrelated.txt").write_text("untouched", encoding="utf-8")
        (dest / "state" / "user.json").write_text('{"preserved": true}\n', encoding="utf-8")
        before_snap = snapshot_tree(dest)

        def mutate_v2(pkg: Path) -> None:
            (pkg / "docs" / "windows.md").write_text("# v2 broken update\n", encoding="utf-8")
            (pkg / "docs" / "only-in-v2.md").write_text("should be rolled back\n", encoding="utf-8")
            (pkg / "docs" / "channels-testing.md").unlink()

        v2_archive, _ = self.make_variant_archive("v2-rb", mutate_v2)

        # Case 1: Error mid-placement (after 4 files already placed).
        def fail_mid_place(idx: int, rel_posix: str, _target: Path) -> None:
            if idx == 4:
                raise OSError(f"simulated disk failure while placing {rel_posix}")

        with self.assertRaises(OSError):
            iw.install_archive(
                archive=v2_archive,
                dest=dest,
                require_existing=True,
                _hooks={"before_place_file": fail_mid_place},
            )

        self.assertEqual(snapshot_tree(dest), before_snap)
        self.assertFalse((dest / "docs" / "only-in-v2.md").exists())
        self.assertTrue((dest / "docs" / "channels-testing.md").is_file())
        iw.validate_installation(dest=dest)

        # Case 2: Error during post-placement verification (after ALL files placed, before commit).
        def fail_verify(_dest: Path) -> None:
            raise iw.InstallerError("simulated post-placement verification failure", iw.EX_DATAERR)

        with self.assertRaises(iw.InstallerError):
            iw.install_archive(
                archive=v2_archive,
                dest=dest,
                require_existing=True,
                _hooks={"before_verify": fail_verify},
            )

        self.assertEqual(snapshot_tree(dest), before_snap)
        iw.validate_installation(dest=dest)

        # Case 3: Fresh install failure removes newly created dest cleanly.
        fresh_dest = self.root / "failed fresh install"
        with self.assertRaises(OSError):
            iw.install_archive(
                archive=v2_archive,
                dest=fresh_dest,
                _hooks={"before_place_file": fail_mid_place},
            )
        self.assertFalse(fresh_dest.exists())

    def test_update_refuses_non_installed_dest_and_newer_state_schema(self) -> None:
        empty_dest = self.root / "not installed yet"
        empty_dest.mkdir()
        res = self.run_script(
            SCRIPTS / "install_windows.py",
            "update",
            "--archive",
            str(self.base_archive),
            "--dest",
            str(empty_dest),
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn(iw.MANIFEST_FILENAME, res.stderr)

        # Newer SQLite user_version in state_dir refuses downgrade without modifying DB.
        dest = self.root / "future schema dest"
        state_dir = self.root / "future state"
        state_dir.mkdir()
        db_path = state_dir / "namedrop.sqlite3"
        with contextlib.closing(sqlite3.connect(db_path)) as conn:
            conn.execute("PRAGMA user_version = 999")
            conn.commit()
        db_before = db_path.read_bytes()

        with self.assertRaises(iw.InstallerError) as ctx:
            iw.install_archive(archive=self.base_archive, dest=dest, state_dir=state_dir)
        self.assertIn("state_schema", str(ctx.exception))
        self.assertFalse(dest.exists())
        self.assertEqual(db_path.read_bytes(), db_before)

    def test_fresh_install_refuses_to_overwrite_unrelated_colliding_file(self) -> None:
        dest = self.root / "colliding dest"
        (dest / "bin").mkdir(parents=True)
        (dest / "bin" / "namedrop.exe").write_bytes(b"unrelated executable")
        before = snapshot_tree(dest)

        with self.assertRaises(iw.InstallerError) as ctx:
            iw.install_archive(archive=self.base_archive, dest=dest)
        self.assertIn("unrelated existing path", str(ctx.exception))
        self.assertEqual(snapshot_tree(dest), before)

    def test_concurrent_install_lock_is_enforced(self) -> None:
        dest = self.root / "locked dest"
        iw.install_archive(archive=self.base_archive, dest=dest)

        lock_path = dest / iw.LOCK_FILENAME
        fd = os.open(lock_path, os.O_CREAT | os.O_RDWR)
        try:
            os.lseek(fd, 0, os.SEEK_SET)
            os.write(fd, b"0")
            os.lseek(fd, 0, os.SEEK_SET)
            msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
            with self.assertRaises(iw.InstallerError) as ctx:
                with iw.install_lock(dest, timeout=0.15):
                    pass
            self.assertEqual(ctx.exception.exit_code, iw.EX_UNAVAILABLE)
        finally:
            os.lseek(fd, 0, os.SEEK_SET)
            msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)
            os.close(fd)

    # ------------------------------------------------------------------
    # Safe validation & safe uninstall protecting unrelated files
    # ------------------------------------------------------------------

    def test_validate_detects_tampering_missing_file_and_tx_marker(self) -> None:
        dest = self.root / "validate target"
        iw.install_archive(archive=self.base_archive, dest=dest)
        iw.validate_installation(dest=dest)

        # Unfinished tx marker detected.
        tx = dest / iw.TX_FILENAME
        tx.write_text('{"phase":"applying"}\n', encoding="utf-8")
        with self.assertRaises(iw.InstallerError):
            iw.validate_installation(dest=dest)
        tx.unlink()

        # Tampered file detected.
        readme = dest / "README.md"
        orig = readme.read_bytes()
        readme.write_bytes(orig + b"\ntampered\n")
        with self.assertRaises(iw.InstallerError) as ctx:
            iw.validate_installation(dest=dest)
        self.assertIn("mismatch", str(ctx.exception).lower())
        readme.write_bytes(orig)

        # Missing managed file detected.
        (dest / "LICENSE").unlink()
        with self.assertRaises(iw.InstallerError):
            iw.validate_installation(dest=dest)

    def test_uninstall_protects_unrelated_files_user_state_and_modified_files(self) -> None:
        dest = self.root / "uninstall target with spaces"
        iw.install_archive(archive=self.base_archive, dest=dest)

        # Place unrelated files alongside managed files and inside state/.
        (dest / "unrelated.txt").write_text("root unrelated", encoding="utf-8")
        (dest / "bin" / "other-tool.exe").write_bytes(b"do not delete")
        (dest / "docs" / "my-notes.md").write_text("keep my notes", encoding="utf-8")
        (dest / "state" / "namedrop.sqlite3").write_bytes(b"user db bytes")
        (dest / "state" / "config.json").write_text('{"keep":true}\n', encoding="utf-8")

        # Externally modify one managed file -> default uninstall must refuse with ZERO deletions!
        readme = dest / "README.md"
        readme.write_text("user customized readme", encoding="utf-8")
        before_refusal = snapshot_tree(dest)

        res = self.run_script(
            SCRIPTS / "install_windows.py",
            "uninstall",
            "--dest",
            str(dest),
        )
        self.assertEqual(res.returncode, iw.EX_DATAERR, res.stderr)
        self.assertIn("externally modified", res.stderr)
        self.assertEqual(snapshot_tree(dest), before_refusal)

        # With --force, managed files are removed while ALL unrelated files & state remain intact!
        res = self.run_script(
            SCRIPTS / "install_windows.py",
            "uninstall",
            "--dest",
            str(dest),
            "--force",
            "--json",
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        payload = json.loads(res.stdout)
        self.assertEqual(payload["operation"], "uninstall")
        self.assertGreater(payload["removed_files"], 0)

        # Every managed file and metadata file is gone.
        self.assertFalse((dest / "bin" / "namedrop.exe").exists())
        self.assertFalse((dest / "scripts" / "run.py").exists())
        self.assertFalse((dest / "scripts").exists())  # empty managed dir pruned
        self.assertFalse((dest / iw.MANIFEST_FILENAME).exists())
        self.assertFalse((dest / iw.LOCK_FILENAME).exists())
        self.assertFalse((dest / "README.md").exists())

        # Unrelated files and non-empty dirs and user state are 100% preserved!
        self.assertEqual((dest / "unrelated.txt").read_text(encoding="utf-8"), "root unrelated")
        self.assertEqual((dest / "bin" / "other-tool.exe").read_bytes(), b"do not delete")
        self.assertEqual((dest / "docs" / "my-notes.md").read_text(encoding="utf-8"), "keep my notes")
        self.assertEqual((dest / "state" / "namedrop.sqlite3").read_bytes(), b"user db bytes")
        self.assertEqual((dest / "state" / "config.json").read_text(encoding="utf-8"), '{"keep":true}\n')

        # Uninstalling again (no manifest) is refused safely.
        res2 = self.run_script(SCRIPTS / "install_windows.py", "uninstall", "--dest", str(dest))
        self.assertEqual(res2.returncode, iw.EX_DATAERR)
        self.assertEqual((dest / "unrelated.txt").read_text(encoding="utf-8"), "root unrelated")

    # ------------------------------------------------------------------
    # Malformed archive rejection
    # ------------------------------------------------------------------

    def test_malformed_archives_are_rejected_without_creating_dest(self) -> None:
        root_name = f"namedrop-{self.version}-{pw.TARGET}"

        # 1. Not a zip file at all.
        not_zip = self.root / "corrupt.zip"
        not_zip.write_bytes(b"definitely not a zip")

        # 2. Empty zip file.
        empty_zip = self.root / "empty.zip"
        with zipfile.ZipFile(empty_zip, "w"):
            pass

        # 3. Path traversal entry.
        trav_info = zipfile.ZipInfo(f"{root_name}/../../evil.txt")
        trav_zip, _ = self.make_variant_archive(
            "traversal", lambda _: None, extra_entries=[(trav_info, b"pwn")]
        )

        # 4. Backslash entry smuggling.
        bs_info = zipfile.ZipInfo(f"{root_name}\\bin\\evil.txt")
        bs_zip, _ = self.make_variant_archive(
            "backslash", lambda _: None, extra_entries=[(bs_info, b"pwn")]
        )

        # 5. Symlink entry inside zip (Unix S_IFLNK mode).
        sym_info = zipfile.ZipInfo(f"{root_name}/docs/evil-link")
        sym_info.external_attr = (0o120777 & 0xFFFF) << 16
        sym_zip, _ = self.make_variant_archive(
            "zip-symlink", lambda _: None, extra_entries=[(sym_info, b"C:/Windows")]
        )

        # 6. Windows reparse-point attribute set on zip entry.
        rep_info = zipfile.ZipInfo(f"{root_name}/docs/reparse-entry")
        rep_info.external_attr = iw.FILE_ATTRIBUTE_REPARSE_POINT
        rep_zip, _ = self.make_variant_archive(
            "zip-reparse", lambda _: None, extra_entries=[(rep_info, b"x")]
        )

        # 7. Windows reserved device name inside zip.
        res_info = zipfile.ZipInfo(f"{root_name}/docs/CON.txt")
        res_zip, _ = self.make_variant_archive(
            "reserved-name", lambda _: None, extra_entries=[(res_info, b"x")]
        )

        # 8. Case-colliding duplicate entry on Windows.
        dup_info = zipfile.ZipInfo(f"{root_name}/readme.md")
        dup_zip, _ = self.make_variant_archive(
            "case-dup", lambda _: None, extra_entries=[(dup_info, b"collision")]
        )

        # 9. Unlisted file absent from SHA256SUMS.
        unlisted_zip, _ = self.make_variant_archive(
            "unlisted",
            lambda pkg: (pkg / "docs" / "unlisted.md").write_text("sneaky\n", encoding="utf-8"),
            recompute_sums=False,
        )

        # 10. Tampered file failing internal SHA256SUMS.
        tampered_zip, _ = self.make_variant_archive(
            "tampered-inner",
            lambda pkg: (pkg / "README.md").write_text("tampered\n", encoding="utf-8"),
            recompute_sums=False,
        )

        # 11. Manifest containing [[build]] step.
        build_zip, _ = self.make_variant_archive(
            "has-build",
            lambda pkg: (pkg / "herdr-plugin.toml").write_text(
                (pkg / "herdr-plugin.toml").read_text(encoding="utf-8")
                + '\n[[build]]\ncommand = ["python", "./scripts/build.py"]\n',
                encoding="utf-8",
            ),
        )

        # 12. Sidecar checksum mismatch.
        bad_sidecar_zip, bad_sidecar_sha = self.make_variant_archive("bad-sidecar", lambda _: None)
        bad_sidecar_sha.write_text(f"{'0' * 64}  {bad_sidecar_zip.name}\n", encoding="utf-8")

        cases = [
            ("corrupt", not_zip),
            ("empty", empty_zip),
            ("traversal", trav_zip),
            ("backslash", bs_zip),
            ("zip-symlink", sym_zip),
            ("zip-reparse", rep_zip),
            ("reserved-name", res_zip),
            ("case-collision", dup_zip),
            ("unlisted-file", unlisted_zip),
            ("tampered-inner", tampered_zip),
            ("has-build", build_zip),
            ("bad-sidecar-sha256", bad_sidecar_zip),
        ]

        for label, bad_archive in cases:
            with self.subTest(case=label):
                dest = self.root / f"never-created-{label}"
                with self.assertRaises(iw.InstallerError):
                    iw.install_archive(archive=bad_archive, dest=dest)
                self.assertFalse(dest.exists(), f"{label} created dest on failure")

    # ------------------------------------------------------------------
    # Link and reparse-point path rejection (OS-level + deterministic)
    # ------------------------------------------------------------------

    def test_reparse_point_paths_rejected_deterministically(self) -> None:
        # Install a valid copy first so we can test update, validate, and uninstall rejection.
        dest = self.root / "reparse check dest"
        iw.install_archive(archive=self.base_archive, dest=dest)
        before_snap = snapshot_tree(dest)

        real_is_reparse = iw.is_reparse_or_link

        def flag_path(target: Path):
            target_norm = os.path.normcase(os.path.abspath(target))
            return lambda p: True if os.path.normcase(os.path.abspath(p)) == target_norm else real_is_reparse(p)

        # 1. Reparse point on --dest itself.
        with mock.patch.object(iw, "is_reparse_or_link", side_effect=flag_path(dest)):
            with self.assertRaises(iw.InstallerError) as ctx:
                iw.install_archive(archive=self.base_archive, dest=dest)
            self.assertIn("reparse", str(ctx.exception).lower())

        # 2. Reparse point on an ancestor of --dest.
        with mock.patch.object(iw, "is_reparse_or_link", side_effect=flag_path(self.root)):
            with self.assertRaises(iw.InstallerError):
                iw.validate_installation(dest=dest)

        # 3. Reparse point on --archive.
        with mock.patch.object(iw, "is_reparse_or_link", side_effect=flag_path(self.base_archive)):
            with self.assertRaises(iw.InstallerError):
                iw.verify_archive_command(archive=self.base_archive)

        # 4. Reparse point on a managed subdirectory inside --dest refuses validate & uninstall with ZERO deletions!
        docs_dir = dest / "docs"
        with mock.patch.object(iw, "is_reparse_or_link", side_effect=flag_path(docs_dir)):
            with self.assertRaises(iw.InstallerError):
                iw.validate_installation(dest=dest)
            with self.assertRaises(iw.InstallerError):
                iw.uninstall_installation(dest=dest, force=True)
        self.assertEqual(snapshot_tree(dest), before_snap)

        # 5. Packager also refuses a reparse point --output.
        pkg_out = self.root / "reparse pkg out"
        pkg_out.mkdir()
        real_pw_reparse = pw.is_reparse_or_link
        pkg_norm = os.path.normcase(os.path.abspath(pkg_out))
        with mock.patch.object(
            pw,
            "is_reparse_or_link",
            side_effect=lambda p: True if os.path.normcase(os.path.abspath(p)) == pkg_norm else real_pw_reparse(p),
        ):
            with self.assertRaises(pw.PackageError):
                pw.package_windows(source_root=REPO, output_dir=pkg_out, binary=self.native_binary)

    def test_real_ntfs_junction_and_symlink_rejected_when_os_permits(self) -> None:
        import _winapi

        real_dir = self.root / "real target dir"
        real_dir.mkdir()
        junction = self.root / "junction dest"
        try:
            _winapi.CreateJunction(str(real_dir), str(junction))
        except OSError as error:
            self.skipTest(f"Environment does not permit creating NTFS junctions: {error}")
        self.addCleanup(lambda: os.rmdir(junction) if os.path.lexists(junction) else None)

        self.assertTrue(iw.is_reparse_or_link(junction))
        with self.assertRaises(iw.InstallerError):
            iw.install_archive(archive=self.base_archive, dest=junction)
        with self.assertRaises(iw.InstallerError):
            iw.install_archive(archive=self.base_archive, dest=junction / "nested")
        self.assertEqual(list(real_dir.iterdir()), [])

        # Also test real symbolic link if Developer Mode / privilege permits.
        sym_dir = self.root / "symlink dest"
        try:
            os.symlink(real_dir, sym_dir, target_is_directory=True)
        except OSError:
            return
        self.addCleanup(lambda: sym_dir.unlink() if os.path.lexists(sym_dir) else None)
        with self.assertRaises(iw.InstallerError):
            iw.install_archive(archive=self.base_archive, dest=sym_dir)

    # ------------------------------------------------------------------
    # Optional live smoke test with an isolated private Rex named pipe
    # ------------------------------------------------------------------

    def test_installed_native_binary_with_private_rex_pipe_when_available(self) -> None:
        rex = shutil.which("rex")
        if rex is None:
            self.skipTest("rex executable is not on PATH")

        dest = self.root / "rex live install"
        state_dir = self.root / "rex live state"
        iw.install_archive(archive=self.base_archive, dest=dest, state_dir=state_dir)

        env = self.isolated_env(state_dir=state_dir)
        pipe = rf"\\.\pipe\namedrop-install-test-{uuid.uuid4().hex}"
        config = self.root / "init.lua"
        config.write_text("", encoding="utf-8")
        rex_state = self.root / "rex-server-state"
        rex_state.mkdir()

        server = subprocess.Popen(
            [
                rex,
                "server",
                "run",
                "--listen",
                pipe,
                "--restore=false",
                "--state-dir",
                str(rex_state),
                "--config",
                str(config),
                "--no-fs",
            ],
            cwd=str(self.root),
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        try:
            deadline = time.monotonic() + 10
            ready = False
            while server.poll() is None and time.monotonic() < deadline:
                probe = subprocess.run(
                    [rex, "--autostart=false", "-S", pipe, "server", "status", "--json"],
                    cwd=str(self.root),
                    env=env,
                    capture_output=True,
                    timeout=5,
                )
                if probe.returncode == 0:
                    ready = True
                    break
                time.sleep(0.05)
            self.assertTrue(ready, "Private Rex test server did not become ready")

            exe = dest / "bin" / "namedrop.exe"
            sessions = subprocess.run(
                [
                    str(exe),
                    "--plugin-state",
                    str(state_dir),
                    "--endpoint",
                    f"rex:{pipe}",
                    "rex",
                    "sessions",
                    "--json",
                ],
                cwd=str(dest),
                env=env,
                capture_output=True,
                text=True,
                timeout=15,
            )
            self.assertEqual(sessions.returncode, 0, sessions.stderr)
            self.assertEqual(json.loads(sessions.stdout)["status"], "ok")
        finally:
            subprocess.run(
                [rex, "--autostart=false", "-S", pipe, "server", "stop"],
                cwd=str(self.root),
                env=env,
                capture_output=True,
                timeout=10,
            )
            if server.poll() is None:
                server.terminate()
            server.wait(timeout=10)


if __name__ == "__main__":
    unittest.main()
