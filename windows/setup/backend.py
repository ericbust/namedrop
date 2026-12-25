"""Per-user Windows Setup backend for Namedrop.

Invoked by the C# Namedrop-Setup.exe bootstrap using the bundled embeddable
Python 3.12 runtime in isolated mode:

    python -I -B -X utf8 backend.py ACTION --hosts CSV --setup ABS_RUNNING_SETUP_EXE [--test-root ABS_PATH]

Standard library only. Performs zero network access and never modifies PATH.
Delegates core Namedrop payload installation, validation, atomic replacement,
and safe uninstallation to the adjacent install_windows.py module while
managing the bundled embedded Python runtime, maintenance setup copy,
per-user Installed Apps (HKCU) entry, and setup-owned host registrations.
"""

from __future__ import annotations

import argparse
import contextlib
from datetime import datetime, timezone
import json
import msvcrt
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import sys
import time
import uuid
import zipfile

if sys.platform == "win32":
    import winreg
else:  # pragma: no cover - Windows-only registry backend
    winreg = None  # type: ignore[assignment]

sys.dont_write_bytecode = True

_SCRIPT_DIR = Path(os.path.abspath(__file__)).parent
if str(_SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPT_DIR))

try:
    import install_windows as iw  # noqa: E402
except ModuleNotFoundError:
    _REPO_SCRIPTS_DIR = _SCRIPT_DIR.parent.parent / "scripts"
    if (_REPO_SCRIPTS_DIR / "install_windows.py").is_file():
        if str(_REPO_SCRIPTS_DIR) not in sys.path:
            sys.path.insert(1, str(_REPO_SCRIPTS_DIR))
        import install_windows as iw  # noqa: E402
    else:
        raise

try:
    import hosts as hosts  # noqa: E402
except ModuleNotFoundError:
    hosts = None  # type: ignore[assignment]

PRODUCT_NAME = "Namedrop"
PUBLISHER_NAME = "Namedrop"
URL_INFO_ABOUT = "https://github.com/ericbust/namedrop"

SETUP_EXE_NAME = "Namedrop-Setup.exe"
SETUP_MANIFEST_FILENAME = ".namedrop-setup.json"
SETUP_LOCK_FILENAME = ".namedrop-setup.lock"
SETUP_TX_FILENAME = ".namedrop-setup-tx.json"
SETUP_FORMAT_VERSION = 1

RETIRED_SETUP_PREFIX = ".namedrop-setup-retired."
TEST_REGISTRY_FILENAME = "registry.json"
UNINSTALL_REG_SUBKEY = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Namedrop"

SUPPORTED_HOSTS = ("rex", "desktop", "tui")
ACTIONS = ("detect", "install", "repair", "update", "uninstall")

SEMVER_RE = re.compile(
    r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-exp\.(0|[1-9][0-9]*))?$"
)
SHA256_HEX_RE = re.compile(r"^[0-9a-f]{64}$")

MAX_VERSION_LEN = 64
MAX_VERSION_PART = (1 << 64) - 1
MAX_PYTHON_FILES = 2000
MAX_PYTHON_TOTAL_BYTES = 512 * 1024 * 1024

EX_USAGE = iw.EX_USAGE
EX_DATAERR = iw.EX_DATAERR
EX_UNAVAILABLE = iw.EX_UNAVAILABLE


class SetupError(Exception):
    def __init__(self, message: str, exit_code: int = 2) -> None:
        super().__init__(message)
        self.exit_code = exit_code


def _check_host(check_host: bool) -> None:
    if not check_host:
        return
    machine = platform.machine().upper()
    if sys.platform != "win32" or machine not in ("AMD64", "X86_64"):
        raise SetupError(
            f"Namedrop Windows Setup runs on Windows x86_64 only; this machine reports "
            f"{platform.system()} {platform.machine()}.",
            EX_UNAVAILABLE,
        )


def parse_version(value: object, *, label: str = "version") -> tuple[int, int, int, bool, int]:
    """Validate and convert a Namedrop version string into a comparable sort key."""
    if not isinstance(value, str) or len(value) > MAX_VERSION_LEN:
        raise SetupError(
            f"Invalid {label} {value!r}: expected MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-exp.N.",
            EX_DATAERR,
        )
    match = SEMVER_RE.fullmatch(value)
    if not match:
        raise SetupError(
            f"Invalid {label} {value!r}: expected MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-exp.N.",
            EX_DATAERR,
        )
    major, minor, patch, exp = match.groups()
    parts = (int(major), int(minor), int(patch))
    exp_num = int(exp) if exp is not None else 0
    if any(part > MAX_VERSION_PART for part in (*parts, exp_num)):
        raise SetupError(
            f"{label} component exceeds 64-bit integer range: {value!r}.",
            EX_DATAERR,
        )
    # Stable release (exp is None -> True) sorts newer than -exp.N of the same core version.
    return (parts[0], parts[1], parts[2], exp is None, exp_num)


def parse_hosts_csv(raw: str | None) -> list[str]:
    """Parse and validate a comma-separated list of host IDs (rex, desktop, tui)."""
    if raw is None or not raw.strip():
        return []
    result: list[str] = []
    seen: set[str] = set()
    for token in raw.split(","):
        host = token.strip().lower()
        if not host:
            continue
        if host not in SUPPORTED_HOSTS:
            raise SetupError(
                f"Unknown host ID {host!r}; expected one of: {', '.join(SUPPORTED_HOSTS)}.",
                EX_USAGE,
            )
        if host not in seen:
            seen.add(host)
            result.append(host)
    return result


def _get_hosts_module():
    global hosts
    if hosts is not None:
        return hosts
    try:
        import hosts as imported_hosts  # noqa: E402
    except ModuleNotFoundError as error:
        raise SetupError(
            f"Required host integration module hosts.py is missing beside {Path(__file__).name}.",
            EX_UNAVAILABLE,
        ) from error
    hosts = imported_hosts
    return hosts


def _call_host_fn(fn, host: str, dest: Path, *, verb: str) -> None:
    """Invoke hosts.register(host, dest) or hosts.remove(host, dest) and normalize errors."""
    try:
        outcome = fn(host, dest)
    except Exception as error:
        detail = str(error).strip() or error.__class__.__name__
        raise SetupError(f"Failed to {verb} {host}: {detail}", EX_UNAVAILABLE) from error

    if outcome is False:
        raise SetupError(f"Failed to {verb} {host}.", EX_UNAVAILABLE)
    if isinstance(outcome, dict):
        if outcome.get("ok") is False or outcome.get("status") == "error":
            detail = str(
                outcome.get("error") or outcome.get("message") or f"{verb} returned error"
            ).strip()
            raise SetupError(f"Failed to {verb} {host}: {detail}", EX_UNAVAILABLE)


def _is_same_path_or_file(path_a: Path, path_b: Path) -> bool:
    if iw._norm_win(path_a) == iw._norm_win(path_b):
        return True
    if os.path.lexists(path_a) and os.path.lexists(path_b):
        try:
            return os.path.samefile(path_a, path_b)
        except OSError:
            return False
    return False


def _ensure_regular_source_file(path: Path, label: str, exit_code: int = EX_DATAERR) -> os.stat_result:
    if not os.path.lexists(path):
        raise SetupError(f"Missing {label}: {path}", exit_code)
    if iw.is_reparse_or_link(path):
        raise SetupError(f"Refusing link or reparse point for {label}: {path}", exit_code)
    st = os.lstat(path)
    if not stat.S_ISREG(st.st_mode):
        raise SetupError(f"Expected regular file for {label}: {path}", exit_code)
    return st


def _ensure_regular_dir(path: Path, label: str, exit_code: int = EX_DATAERR) -> None:
    if not os.path.lexists(path):
        raise SetupError(f"Missing {label}: {path}", exit_code)
    if iw.is_reparse_or_link(path):
        raise SetupError(f"Refusing link or reparse point for {label}: {path}", exit_code)
    st = os.lstat(path)
    if not stat.S_ISDIR(st.st_mode):
        raise SetupError(f"Expected regular directory for {label}: {path}", exit_code)


def _validate_local(
    raw: str | os.PathLike[str],
    *,
    label: str,
    require_absolute: bool = True,
    must_exist: bool = False,
    exit_code: int = EX_USAGE,
) -> Path:
    try:
        return iw.validate_local_path(
            raw,
            label=label,
            require_absolute=require_absolute,
            must_exist=must_exist,
            exit_code=exit_code,
        )
    except iw.InstallerError as error:
        raise SetupError(str(error), error.exit_code) from error


def _validate_dest(raw: str | os.PathLike[str], *, must_exist: bool = False) -> Path:
    try:
        return iw.validate_dest_path(raw, must_exist=must_exist)
    except iw.InstallerError as error:
        raise SetupError(str(error), error.exit_code) from error


def validate_test_root(raw: str | os.PathLike[str]) -> Path:
    """Validate an isolated --test-root directory path."""
    root = _validate_local(
        raw,
        label="test root (--test-root)",
        require_absolute=True,
        must_exist=False,
        exit_code=EX_USAGE,
    )
    if len(root.parts) <= 1:
        raise SetupError(f"Refusing drive root as test root: {root}", EX_USAGE)
    norm = iw._norm_win(root)
    exact_forbidden, prefix_forbidden = iw._forbidden_system_roots()
    if norm in exact_forbidden:
        raise SetupError(
            f"Refusing system or user profile root as test root: {root}", EX_USAGE
        )
    for forbidden in prefix_forbidden:
        if norm == forbidden or norm.startswith(forbidden + os.sep):
            raise SetupError(
                f"Refusing protected system or real Namedrop location as test root: {root}",
                EX_USAGE,
            )
    if os.path.lexists(root):
        if iw.is_reparse_or_link(root):
            raise SetupError(
                f"Refusing link or reparse point test root: {root}", EX_USAGE
            )
        if not stat.S_ISDIR(os.lstat(root).st_mode):
            raise SetupError(
                f"Test root exists and is not a directory: {root}", EX_USAGE
            )
        if os.path.lexists(root / "Cargo.toml"):
            raise SetupError(
                f"Refusing source repository checkout as test root: {root}", EX_USAGE
            )
    return root


def validate_setup_exe_path(
    raw: str | os.PathLike[str], *, require_non_empty: bool = True
) -> Path:
    """Validate --setup points to an existing local regular file with no reparse points."""
    path = _validate_local(
        raw,
        label="setup executable (--setup)",
        require_absolute=True,
        must_exist=True,
        exit_code=EX_USAGE,
    )
    st = _ensure_regular_source_file(path, "setup executable (--setup)", EX_USAGE)
    if require_non_empty and st.st_size <= 0:
        raise SetupError(f"Setup executable is empty: {path}", EX_DATAERR)
    return path


class RegistryStore:
    """Abstract store for the per-user Installed Apps entry."""

    def snapshot(self):
        raise NotImplementedError

    def write(self, values: dict[str, str | int]) -> None:
        raise NotImplementedError

    def restore(self, snapshot) -> None:
        raise NotImplementedError

    def delete(self) -> None:
        raise NotImplementedError


class WindowsRegistryStore(RegistryStore):
    """HKCU Installed Apps registry store."""

    def __init__(self, subkey: str = UNINSTALL_REG_SUBKEY) -> None:
        if winreg is None:
            raise SetupError(
                "Windows registry is unavailable on this platform.", EX_UNAVAILABLE
            )
        self.subkey = subkey

    def snapshot(self) -> dict[str, tuple[object, int]] | None:
        assert winreg is not None
        try:
            key = winreg.OpenKeyEx(
                winreg.HKEY_CURRENT_USER, self.subkey, 0, winreg.KEY_READ
            )
        except FileNotFoundError:
            return None
        except OSError as error:
            raise SetupError(
                f"Could not read Installed Apps registry entry: {error}", EX_DATAERR
            ) from error
        with key:
            _, value_count, _ = winreg.QueryInfoKey(key)
            snap: dict[str, tuple[object, int]] = {}
            for idx in range(value_count):
                name, value, reg_type = winreg.EnumValue(key, idx)
                snap[name] = (value, reg_type)
            return snap

    def write(self, values: dict[str, str | int]) -> None:
        assert winreg is not None
        try:
            key = winreg.CreateKeyEx(
                winreg.HKEY_CURRENT_USER,
                self.subkey,
                0,
                winreg.KEY_READ | winreg.KEY_WRITE,
            )
        except OSError as error:
            raise SetupError(
                f"Could not open Installed Apps registry entry for writing: {error}",
                EX_DATAERR,
            ) from error
        with key:
            _, existing_count, _ = winreg.QueryInfoKey(key)
            existing_names = [
                winreg.EnumValue(key, idx)[0] for idx in range(existing_count)
            ]
            for name, value in values.items():
                if isinstance(value, str):
                    reg_type = winreg.REG_SZ
                elif type(value) is int and 0 <= value <= 0xFFFFFFFF:
                    reg_type = winreg.REG_DWORD
                else:
                    raise SetupError(
                        f"Unsupported registry value type for {name!r}: {value!r}",
                        EX_DATAERR,
                    )
                try:
                    winreg.SetValueEx(key, name, 0, reg_type, value)
                except OSError as error:
                    raise SetupError(
                        f"Could not write registry value {name!r}: {error}",
                        EX_DATAERR,
                    ) from error
            for stale_name in existing_names:
                if stale_name not in values:
                    with contextlib.suppress(FileNotFoundError, OSError):
                        winreg.DeleteValue(key, stale_name)

    def restore(self, snapshot: dict[str, tuple[object, int]] | None) -> None:
        assert winreg is not None
        if snapshot is None:
            self.delete()
            return
        with winreg.CreateKeyEx(
            winreg.HKEY_CURRENT_USER,
            self.subkey,
            0,
            winreg.KEY_READ | winreg.KEY_WRITE,
        ) as key:
            _, existing_count, _ = winreg.QueryInfoKey(key)
            existing_names = [
                winreg.EnumValue(key, idx)[0] for idx in range(existing_count)
            ]
            for name, (value, reg_type) in snapshot.items():
                winreg.SetValueEx(key, name, 0, reg_type, value)
            for stale_name in existing_names:
                if stale_name not in snapshot:
                    with contextlib.suppress(FileNotFoundError, OSError):
                        winreg.DeleteValue(key, stale_name)

    def delete(self) -> None:
        assert winreg is not None
        try:
            winreg.DeleteKey(winreg.HKEY_CURRENT_USER, self.subkey)
        except FileNotFoundError:
            return
        except OSError as error:
            raise SetupError(
                f"Could not remove Installed Apps registry entry: {error}",
                EX_DATAERR,
            ) from error


class JsonRegistryStore(RegistryStore):
    """Test-mode replacement for HKCU Uninstall registry stored in <test_root>/registry.json."""

    def __init__(self, path: Path) -> None:
        self.path = path

    def _validate_target(self) -> None:
        _validate_local(
            self.path,
            label="test registry file",
            require_absolute=True,
            must_exist=False,
            exit_code=EX_DATAERR,
        )
        if os.path.lexists(self.path):
            try:
                iw.check_regular_non_hardlinked_file(self.path, "test registry file")
            except iw.InstallerError as error:
                raise SetupError(str(error), error.exit_code) from error

    def snapshot(self) -> dict[str, str | int] | None:
        self._validate_target()
        if not os.path.lexists(self.path):
            return None
        try:
            data = json.loads(self.path.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError, ValueError) as error:
            raise SetupError(
                f"Corrupt test registry file {self.path}: {error}", EX_DATAERR
            ) from error
        if not isinstance(data, dict):
            raise SetupError(
                f"Invalid test registry file {self.path}: expected JSON object.",
                EX_DATAERR,
            )
        return dict(data)

    def write(self, values: dict[str, str | int]) -> None:
        self._validate_target()
        self.path.parent.mkdir(parents=True, exist_ok=True)
        try:
            iw._write_json_atomic(self.path, dict(values))
        except (iw.InstallerError, OSError) as error:
            raise SetupError(
                f"Could not write test registry file {self.path}: {error}", EX_DATAERR
            ) from error

    def restore(self, snapshot: dict[str, str | int] | None) -> None:
        if snapshot is None:
            self.delete()
            return
        self.write(snapshot)

    def delete(self) -> None:
        self._validate_target()
        if not os.path.lexists(self.path):
            return
        try:
            self.path.unlink()
        except OSError as error:
            raise SetupError(
                f"Could not remove test registry file {self.path}: {error}", EX_DATAERR
            ) from error


def _owned_registry_snapshot(registry, dest, metadata):
    snapshot = registry.snapshot()
    if snapshot is not None:
        location = snapshot.get("InstallLocation")
        # Windows snapshots preserve each registry type alongside its value.
        if isinstance(location, tuple):
            location = location[0]
        if not metadata or not isinstance(location, str) or Path(location) != dest:
            raise SetupError(
                "The Namedrop entry in Installed Apps belongs to another installation. "
                "Remove it through that installation before continuing.", EX_DATAERR
            )
    return snapshot


def build_registry_values(
    dest: Path, version: str, estimated_kb: int
) -> dict[str, str | int]:
    """Build standard per-user Windows Installed Apps registry values."""
    setup_exe = dest / SETUP_EXE_NAME
    clamped_kb = max(1, min(int(estimated_kb), 0xFFFFFFFF))
    return {
        "DisplayIcon": str(setup_exe),
        "DisplayName": PRODUCT_NAME,
        "DisplayVersion": version,
        "EstimatedSize": clamped_kb,
        "InstallDate": datetime.now(timezone.utc).strftime("%Y%m%d"),
        "InstallLocation": str(dest),
        "ModifyPath": f'"{setup_exe}" --repair',
        "NoModify": 0,
        "NoRepair": 0,
        "Publisher": PUBLISHER_NAME,
        "QuietUninstallString": f'"{setup_exe}" --uninstall --silent',
        "URLInfoAbout": URL_INFO_ABOUT,
        "UninstallString": f'"{setup_exe}" --uninstall',
    }


def resolve_dest_and_registry(
    test_root: str | os.PathLike[str] | None = None,
) -> tuple[Path, RegistryStore, bool]:
    """Resolve (dest, registry_store, allow_host_mutations) for normal or --test-root mode."""
    if test_root is not None:
        root = validate_test_root(test_root)
        dest = _validate_dest(root / "Programs" / "Namedrop", must_exist=False)
        reg_path = _validate_local(
            root / TEST_REGISTRY_FILENAME,
            label="test registry path",
            require_absolute=True,
            must_exist=False,
            exit_code=EX_USAGE,
        )
        return dest, JsonRegistryStore(reg_path), False

    localappdata_raw = os.environ.get("LOCALAPPDATA", "")
    if not localappdata_raw.strip():
        raise SetupError(
            "LOCALAPPDATA environment variable is not set; cannot determine per-user install location.",
            EX_USAGE,
        )
    localappdata = _validate_local(
        localappdata_raw,
        label="LOCALAPPDATA",
        require_absolute=True,
        must_exist=False,
        exit_code=EX_USAGE,
    )
    dest = _validate_dest(localappdata / "Programs" / "Namedrop", must_exist=False)
    return dest, WindowsRegistryStore(), True


def _extract_archive_version(archive_path: Path) -> str:
    """Extract and validate the Namedrop version from the bundled release zip."""
    match = iw.ARCHIVE_ROOT_RE.fullmatch(archive_path.stem)
    if match:
        version = match.group(1)
        parse_version(version, label="bundled version")
        return version

    try:
        with zipfile.ZipFile(archive_path, "r") as zf:
            roots: set[str] = set()
            for info in zf.infolist():
                name = info.filename.rstrip("/")
                if not name:
                    continue
                if "\\" in name:
                    raise SetupError(
                        f"Malformed bundled archive {archive_path.name}: backslash in entry.",
                        EX_DATAERR,
                    )
                roots.add(name.split("/", 1)[0])
            if len(roots) != 1:
                raise SetupError(
                    f"Malformed bundled archive {archive_path.name}: expected a single top-level directory.",
                    EX_DATAERR,
                )
            root_name = next(iter(roots))
            root_match = iw.ARCHIVE_ROOT_RE.fullmatch(root_name)
            if not root_match:
                raise SetupError(
                    f"Unexpected top-level directory {root_name!r} in bundled archive {archive_path.name}.",
                    EX_DATAERR,
                )
            version = root_match.group(1)
            parse_version(version, label="bundled version")
            return version
    except SetupError:
        raise
    except (zipfile.BadZipFile, OSError, ValueError) as error:
        raise SetupError(
            f"Could not inspect bundled archive {archive_path.name}: {error}", EX_DATAERR
        ) from error


def discover_bundled_payload(payload_dir: Path) -> dict:
    """Locate and validate the single bundled namedrop-*.zip, sidecar .sha256, and python/ dir."""
    payload_dir = _validate_local(
        payload_dir,
        label="setup payload directory",
        require_absolute=True,
        must_exist=True,
        exit_code=EX_DATAERR,
    )
    _ensure_regular_dir(payload_dir, "setup payload directory", EX_DATAERR)

    archives: list[Path] = []
    for entry in sorted(payload_dir.iterdir(), key=lambda p: p.name.lower()):
        if entry.name.startswith("namedrop-") and entry.name.endswith(".zip"):
            archives.append(entry)

    if not archives:
        raise SetupError(
            f"Bundled Namedrop archive (namedrop-*.zip) not found in {payload_dir}.",
            EX_DATAERR,
        )
    if len(archives) > 1:
        names = ", ".join(p.name for p in archives)
        raise SetupError(
            f"Expected a single bundled namedrop-*.zip in {payload_dir}, found: {names}.",
            EX_DATAERR,
        )

    archive_path = archives[0]
    _ensure_regular_source_file(archive_path, "bundled archive", EX_DATAERR)

    checksum_path = Path(str(archive_path) + ".sha256")
    _ensure_regular_source_file(checksum_path, "bundled archive checksum", EX_DATAERR)

    version = _extract_archive_version(archive_path)
    return {
        "payload_dir": payload_dir,
        "archive": archive_path,
        "checksum": checksum_path,
        "python_dir": payload_dir / "python",
        "version": version,
    }


def scan_embedded_python(
    python_src: Path,
) -> tuple[dict[str, dict[str, object]], list[str]]:
    """Validate and hash every file in the bundled embedded python/ directory."""
    _ensure_regular_dir(python_src, "bundled embedded Python directory", EX_DATAERR)

    python_exe = python_src / "python.exe"
    _ensure_regular_source_file(python_exe, "bundled python.exe", EX_DATAERR)
    try:
        iw.validate_pe_x86_64(python_exe)
    except iw.InstallerError as error:
        raise SetupError(
            f"Invalid bundled embedded python.exe: {error}", error.exit_code
        ) from error

    files: dict[str, dict[str, object]] = {}
    seen_lower: set[str] = set()
    total_bytes = 0

    for root_str, dirnames, filenames in os.walk(python_src, topdown=True, followlinks=False):
        root_path = Path(root_str)
        if iw.is_reparse_or_link(root_path):
            raise SetupError(
                f"Refusing link or reparse point inside bundled python/: {root_path}",
                EX_DATAERR,
            )
        dirnames.sort()
        filenames.sort()

        for dirname in dirnames:
            dpath = root_path / dirname
            if iw.is_reparse_or_link(dpath):
                raise SetupError(
                    f"Refusing link or reparse point directory inside bundled python/: {dpath}",
                    EX_DATAERR,
                )
            rel_dir = dpath.relative_to(python_src).as_posix()
            try:
                iw.validate_safe_relpath(rel_dir, "embedded python directory")
            except iw.InstallerError as error:
                raise SetupError(str(error), error.exit_code) from error

        for filename in filenames:
            fpath = root_path / filename
            st = _ensure_regular_source_file(
                fpath, f"bundled python file {filename}", EX_DATAERR
            )
            rel_posix = fpath.relative_to(python_src).as_posix()
            try:
                iw.validate_safe_relpath(rel_posix, "embedded python file")
            except iw.InstallerError as error:
                raise SetupError(str(error), error.exit_code) from error

            lowered = rel_posix.lower()
            if lowered in seen_lower:
                raise SetupError(
                    f"Duplicate or case-colliding file in bundled python/: {rel_posix}",
                    EX_DATAERR,
                )
            seen_lower.add(lowered)

            if len(files) >= MAX_PYTHON_FILES:
                raise SetupError(
                    f"Bundled python/ exceeds maximum file count ({MAX_PYTHON_FILES}).",
                    EX_DATAERR,
                )
            total_bytes += st.st_size
            if total_bytes > MAX_PYTHON_TOTAL_BYTES:
                raise SetupError(
                    "Bundled python/ exceeds maximum size limit.", EX_DATAERR
                )

            files[rel_posix] = {
                "sha256": iw.sha256_file(fpath),
                "size": st.st_size,
            }

    if "python.exe" not in files:
        raise SetupError(
            f"Bundled embedded Python is missing python.exe in {python_src}.",
            EX_DATAERR,
        )

    return files, iw._managed_dirs_for(files)


def _validate_file_table(
    table: object, *, label: str, require_key: str | None = None
) -> dict[str, dict[str, object]]:
    if not isinstance(table, dict) or not table:
        raise SetupError(f"Invalid or empty {label} in {SETUP_MANIFEST_FILENAME}.", EX_DATAERR)
    if require_key is not None and require_key not in table:
        raise SetupError(
            f"Missing required {require_key!r} entry in {label} of {SETUP_MANIFEST_FILENAME}.",
            EX_DATAERR,
        )
    validated: dict[str, dict[str, object]] = {}
    seen_lower: set[str] = set()
    for rel, meta in table.items():
        try:
            iw.validate_safe_relpath(rel, label)
        except iw.InstallerError as error:
            raise SetupError(str(error), error.exit_code) from error
        lowered = rel.lower()
        if lowered in seen_lower:
            raise SetupError(
                f"Duplicate path {rel!r} in {label} of {SETUP_MANIFEST_FILENAME}.",
                EX_DATAERR,
            )
        seen_lower.add(lowered)
        if (
            not isinstance(meta, dict)
            or not isinstance(meta.get("sha256"), str)
            or not SHA256_HEX_RE.fullmatch(meta["sha256"])
            or type(meta.get("size")) is not int
            or meta["size"] < 0
        ):
            raise SetupError(
                f"Invalid file metadata for {rel!r} in {SETUP_MANIFEST_FILENAME}.",
                EX_DATAERR,
            )
        validated[rel] = {"sha256": meta["sha256"], "size": meta["size"]}
    return validated


def _read_setup_metadata(dest: Path) -> dict:
    meta_path = dest / SETUP_MANIFEST_FILENAME
    try:
        iw.check_regular_non_hardlinked_file(meta_path, SETUP_MANIFEST_FILENAME)
    except iw.InstallerError as error:
        raise SetupError(str(error), error.exit_code) from error

    try:
        data = json.loads(meta_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, ValueError) as error:
        raise SetupError(
            f"Corrupt setup metadata {meta_path}: {error}", EX_DATAERR
        ) from error

    if not isinstance(data, dict):
        raise SetupError(f"Invalid setup metadata {meta_path}.", EX_DATAERR)
    if (
        data.get("format_version") != SETUP_FORMAT_VERSION
        or data.get("product") != "namedrop"
    ):
        raise SetupError(
            f"Unsupported or invalid setup metadata in {meta_path}.", EX_DATAERR
        )

    version = data.get("version")
    parse_version(version, label=f"{SETUP_MANIFEST_FILENAME}:version")

    setup_exe = data.get("setup_exe")
    if (
        not isinstance(setup_exe, dict)
        or setup_exe.get("filename") != SETUP_EXE_NAME
        or not isinstance(setup_exe.get("sha256"), str)
        or not SHA256_HEX_RE.fullmatch(setup_exe["sha256"])
        or type(setup_exe.get("size")) is not int
        or setup_exe["size"] <= 0
    ):
        raise SetupError(
            f"Invalid setup_exe metadata in {meta_path}.", EX_DATAERR
        )

    python_files = _validate_file_table(
        data.get("python_files"), label="python_files", require_key="python.exe"
    )
    if data.get("python_dirs") != iw._managed_dirs_for(python_files):
        raise SetupError(
            f"Unexpected python_dirs in {meta_path}.", EX_DATAERR
        )

    reg_hosts = data.get("registered_hosts")
    if not isinstance(reg_hosts, list):
        raise SetupError(
            f"Invalid registered_hosts in {meta_path}.", EX_DATAERR
        )
    cleaned_hosts: list[str] = []
    seen_hosts: set[str] = set()
    for host in reg_hosts:
        if not isinstance(host, str) or host not in SUPPORTED_HOSTS:
            raise SetupError(
                f"Invalid host entry {host!r} in {meta_path}.", EX_DATAERR
            )
        if host in seen_hosts:
            raise SetupError(
                f"Duplicate host entry {host!r} in {meta_path}.", EX_DATAERR
            )
        seen_hosts.add(host)
        cleaned_hosts.append(host)

    return {
        "format_version": SETUP_FORMAT_VERSION,
        "product": "namedrop",
        "version": version,
        "installed_at": data.get("installed_at"),
        "setup_exe": {
            "filename": SETUP_EXE_NAME,
            "sha256": setup_exe["sha256"],
            "size": setup_exe["size"],
        },
        "python_files": python_files,
        "python_dirs": list(data["python_dirs"]),
        "registered_hosts": cleaned_hosts,
    }


def _write_setup_metadata(dest: Path, metadata: dict) -> None:
    meta_path = dest / SETUP_MANIFEST_FILENAME
    try:
        iw._write_json_atomic(meta_path, metadata)
    except (iw.InstallerError, OSError) as error:
        raise SetupError(
            f"Could not write {meta_path}: {error}", EX_DATAERR
        ) from error


@contextlib.contextmanager
def setup_lock(dest: Path, timeout: float = 5.0):
    """Acquire an exclusive lock on <dest>/.namedrop-setup.lock."""
    lock_path = dest / SETUP_LOCK_FILENAME
    if os.path.lexists(lock_path):
        try:
            iw.check_regular_non_hardlinked_file(lock_path, SETUP_LOCK_FILENAME)
        except iw.InstallerError as error:
            raise SetupError(str(error), error.exit_code) from error

    fd = os.open(lock_path, os.O_CREAT | os.O_RDWR)
    locked = False
    try:
        if iw.is_reparse_or_link(lock_path):
            raise SetupError(
                f"Refusing link or reparse point lock: {lock_path}", EX_DATAERR
            )
        os.lseek(fd, 0, os.SEEK_SET)
        if os.fstat(fd).st_size == 0:
            os.write(fd, b"0")
        deadline = time.monotonic() + timeout
        while True:
            os.lseek(fd, 0, os.SEEK_SET)
            try:
                msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
                locked = True
                break
            except OSError:
                if time.monotonic() >= deadline:
                    raise SetupError(
                        f"Another Namedrop Setup operation is currently holding {lock_path}.",
                        EX_UNAVAILABLE,
                    ) from None
                time.sleep(0.05)
        yield lock_path
    finally:
        if locked:
            with contextlib.suppress(OSError):
                os.lseek(fd, 0, os.SEEK_SET)
                msvcrt.locking(fd, msvcrt.LK_UNLCK, 1)
        os.close(fd)


def _cleanup_retired_setup_files(dest: Path) -> None:
    """Best-effort cleanup of previously retired setup backup directories."""
    if not os.path.lexists(dest) or iw.is_reparse_or_link(dest):
        return
    if not stat.S_ISDIR(os.lstat(dest).st_mode):
        return
    for entry in dest.iterdir():
        if not entry.name.startswith(RETIRED_SETUP_PREFIX):
            continue
        if iw.is_reparse_or_link(entry):
            continue
        with contextlib.suppress(OSError):
            if entry.is_dir():
                shutil.rmtree(entry, ignore_errors=True)
            else:
                entry.unlink(missing_ok=True)


def _cleanup_setup_backup(backup_dir: Path, dest: Path) -> None:
    """Remove backup_dir, retiring any locked in-use files aside safely."""
    if not os.path.lexists(backup_dir):
        return
    try:
        shutil.rmtree(backup_dir)
        return
    except PermissionError:
        pass

    retired_dir = dest / f"{RETIRED_SETUP_PREFIX}{os.getpid()}.{uuid.uuid4().hex[:8]}"
    try:
        os.replace(backup_dir, retired_dir)
    except OSError:
        shutil.rmtree(backup_dir, ignore_errors=True)


def _ensure_parent_dirs_no_links(target_dir: Path) -> list[Path]:
    """Create missing directories up to target_dir, rejecting reparse points."""
    missing: list[Path] = []
    cur = target_dir
    while not os.path.lexists(cur):
        missing.append(cur)
        parent = cur.parent
        if parent == cur:
            break
        cur = parent
    if os.path.lexists(cur):
        if iw.is_reparse_or_link(cur):
            raise SetupError(f"Refusing link or reparse point directory: {cur}", EX_USAGE)
        if not stat.S_ISDIR(os.lstat(cur).st_mode):
            raise SetupError(f"Expected directory but found file: {cur}", EX_USAGE)

    created: list[Path] = []
    for path in reversed(missing):
        path.mkdir()
        created.append(path)
    return created


def _backup_existing_app_payload(
    dest: Path, install_manifest: dict, app_backup_dir: Path
) -> list[str]:
    """Copy existing Namedrop payload and manifest so a later setup failure can roll back."""
    app_backup_dir.mkdir(parents=False, exist_ok=False)
    manifest_src = dest / iw.MANIFEST_FILENAME
    shutil.copyfile(manifest_src, app_backup_dir / iw.MANIFEST_FILENAME)

    backed_up: list[str] = []
    files_root = app_backup_dir / "files"
    files_root.mkdir(parents=False, exist_ok=False)
    for rel_posix in sorted(install_manifest["files"]):
        src = dest.joinpath(*rel_posix.split("/"))
        if os.path.lexists(src):
            dst = files_root.joinpath(*rel_posix.split("/"))
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src, dst)
            backed_up.append(rel_posix)
    return backed_up


def _rollback_app_payload(
    *,
    dest: Path,
    existing_install_manifest: dict | None,
    app_backup_dir: Path,
    backed_up_app_files: list[str],
    had_state_before: bool,
    stage_dir: Path,
) -> list[str]:
    """Roll back the Namedrop payload installed by install_windows.install_archive."""
    errors: list[str] = []
    if existing_install_manifest is None:
        if os.path.lexists(dest / iw.MANIFEST_FILENAME):
            try:
                iw.uninstall_installation(dest=dest)
            except (iw.InstallerError, OSError) as err:
                errors.append(f"uninstall newly placed Namedrop payload: {err}")
        if not had_state_before:
            with contextlib.suppress(OSError):
                (dest / "state").rmdir()
        with contextlib.suppress(OSError):
            (dest / iw.LOCK_FILENAME).unlink(missing_ok=True)
        return errors

    try:
        with iw.install_lock(dest):
            new_manifest: dict | None = None
            if os.path.lexists(dest / iw.MANIFEST_FILENAME):
                with contextlib.suppress(iw.InstallerError):
                    new_manifest = iw._read_install_manifest(dest)

            files_to_remove = (
                sorted(new_manifest["files"])
                if new_manifest is not None
                else sorted(existing_install_manifest["files"])
            )
            for rel_posix in reversed(files_to_remove):
                target = dest.joinpath(*rel_posix.split("/"))
                if os.path.lexists(target) and not iw.is_reparse_or_link(target):
                    try:
                        os.replace(
                            target, stage_dir / f"rb-app-{uuid.uuid4().hex[:8]}"
                        )
                    except OSError as err:
                        errors.append(f"remove updated {rel_posix}: {err}")

            files_root = app_backup_dir / "files"
            for rel_posix in backed_up_app_files:
                src = files_root.joinpath(*rel_posix.split("/"))
                dst = dest.joinpath(*rel_posix.split("/"))
                try:
                    dst.parent.mkdir(parents=True, exist_ok=True)
                    os.replace(src, dst)
                except OSError as err:
                    errors.append(f"restore {rel_posix}: {err}")

            manifest_bkp = app_backup_dir / iw.MANIFEST_FILENAME
            try:
                os.replace(manifest_bkp, dest / iw.MANIFEST_FILENAME)
            except OSError as err:
                errors.append(f"restore {iw.MANIFEST_FILENAME}: {err}")

            if new_manifest is not None:
                old_dirs = set(existing_install_manifest.get("managed_dirs", []))
                new_dirs = set(new_manifest.get("managed_dirs", []))
                for rel_dir in sorted(
                    new_dirs - old_dirs, key=lambda d: d.count("/"), reverse=True
                ):
                    candidate = dest.joinpath(*rel_dir.split("/"))
                    if os.path.lexists(candidate) and not iw.is_reparse_or_link(candidate):
                        with contextlib.suppress(OSError):
                            candidate.rmdir()
    except (iw.InstallerError, OSError) as err:
        errors.append(f"rollback Namedrop payload: {err}")

    return errors


def _preflight_python_target(
    dest: Path,
    incoming_python_files: dict[str, dict[str, object]],
    previous_python_files: dict[str, dict[str, object]],
) -> None:
    """Validate dest/python has no links, no unrelated collisions, and no modified managed files."""
    python_dest = dest / "python"
    if os.path.lexists(python_dest):
        if iw.is_reparse_or_link(python_dest):
            raise SetupError(
                f"Refusing link or reparse point directory: {python_dest}", EX_DATAERR
            )
        if not stat.S_ISDIR(os.lstat(python_dest).st_mode):
            raise SetupError(
                f"Refusing to overwrite unrelated file at {python_dest}.", EX_DATAERR
            )

    prev_lower = {k.lower(): k for k in previous_python_files}
    for rel_posix in sorted(incoming_python_files):
        try:
            target = iw.check_no_links_under(python_dest, rel_posix)
        except iw.InstallerError as error:
            raise SetupError(str(error), error.exit_code) from error
        if os.path.lexists(target):
            if rel_posix.lower() not in prev_lower:
                raise SetupError(
                    f"Refusing to overwrite unrelated existing path: {target}.",
                    EX_DATAERR,
                )
            try:
                iw.check_regular_non_hardlinked_file(target, f"python/{rel_posix}")
            except iw.InstallerError as error:
                raise SetupError(str(error), error.exit_code) from error

    for rel_posix, meta in sorted(previous_python_files.items()):
        try:
            prev_path = iw.check_no_links_under(python_dest, rel_posix)
        except iw.InstallerError as error:
            raise SetupError(str(error), error.exit_code) from error
        if os.path.lexists(prev_path):
            try:
                iw.check_regular_non_hardlinked_file(prev_path, f"python/{rel_posix}")
            except iw.InstallerError as error:
                raise SetupError(str(error), error.exit_code) from error
            if iw.sha256_file(prev_path) != meta["sha256"]:
                raise SetupError(
                    f"Refusing to replace modified embedded Python file: {prev_path}",
                    EX_DATAERR,
                )


def _preflight_setup_exe_target(
    dest: Path,
    setup_exe: Path,
    previous_setup_meta: dict | None,
) -> tuple[bool, str, int]:
    """Validate dest/Namedrop-Setup.exe target and return (running_from_dest, sha256, size)."""
    dest_setup_exe = dest / SETUP_EXE_NAME
    if os.path.lexists(dest_setup_exe) and iw.is_reparse_or_link(dest_setup_exe):
        raise SetupError(
            f"Refusing link or reparse point: {dest_setup_exe}", EX_DATAERR
        )

    running_from_dest = _is_same_path_or_file(setup_exe, dest_setup_exe)
    incoming_sha = iw.sha256_file(setup_exe)
    incoming_size = os.lstat(setup_exe).st_size

    if running_from_dest:
        _ensure_regular_source_file(dest_setup_exe, SETUP_EXE_NAME, EX_DATAERR)
        return True, incoming_sha, incoming_size

    if os.path.lexists(dest_setup_exe):
        if previous_setup_meta is None:
            raise SetupError(
                f"Refusing to overwrite unrelated existing path: {dest_setup_exe}.",
                EX_DATAERR,
            )
        try:
            iw.check_regular_non_hardlinked_file(dest_setup_exe, SETUP_EXE_NAME)
        except iw.InstallerError as error:
            raise SetupError(str(error), error.exit_code) from error
        prev_sha = previous_setup_meta["setup_exe"]["sha256"]
        if iw.sha256_file(dest_setup_exe) != prev_sha:
            raise SetupError(
                f"Refusing to replace modified {dest_setup_exe}.", EX_DATAERR
            )

    return False, incoming_sha, incoming_size


def detect_setup(
    *,
    payload_dir: Path = _SCRIPT_DIR,
    test_root: str | os.PathLike[str] | None = None,
) -> dict:
    """Inspect bundled payload, per-user installation state, and host availability."""
    payload = discover_bundled_payload(payload_dir)
    dest, _registry, _allow_mutations = resolve_dest_and_registry(test_root)

    installed = False
    registered: list[str] = []

    if os.path.lexists(dest):
        install_manifest_path = dest / iw.MANIFEST_FILENAME
        setup_manifest_path = dest / SETUP_MANIFEST_FILENAME

        if os.path.lexists(install_manifest_path):
            try:
                iw._read_install_manifest(dest)
            except iw.InstallerError as error:
                raise SetupError(str(error), error.exit_code) from error
            installed = True

        if os.path.lexists(setup_manifest_path):
            setup_meta = _read_setup_metadata(dest)
            installed = True
            registered = list(setup_meta["registered_hosts"])

    hosts_mod = _get_hosts_module()
    try:
        detected_hosts = hosts_mod.detect()
    except Exception as error:
        detail = str(error).strip() or error.__class__.__name__
        raise SetupError(f"Host detection failed: {detail}", EX_UNAVAILABLE) from error
    if not isinstance(detected_hosts, list):
        raise SetupError(
            "hosts.detect() returned a non-list value.", EX_DATAERR
        )

    return {
        "version": payload["version"],
        "installed": installed,
        "dest": str(dest),
        "hosts": detected_hosts,
        "registered": registered,
    }


def install_or_maintain(
    *,
    action: str,
    requested_hosts: list[str],
    setup_exe: Path,
    payload_dir: Path = _SCRIPT_DIR,
    test_root: str | os.PathLike[str] | None = None,
    check_host: bool = True,
    _hooks: dict | None = None,
) -> dict:
    """Install, repair, or update Namedrop, embedded Python, maintenance exe, registry, and hosts."""
    if action not in ("install", "repair", "update"):
        raise SetupError(f"Unsupported install action: {action!r}", EX_USAGE)

    hooks = _hooks or {}
    _check_host(check_host)

    dest, registry, allow_host_mutations = resolve_dest_and_registry(test_root)
    if requested_hosts and not allow_host_mutations:
        raise SetupError(
            "Host registration mutations are forbidden in --test-root mode.", EX_USAGE
        )

    setup_exe = validate_setup_exe_path(setup_exe, require_non_empty=True)
    payload = discover_bundled_payload(payload_dir)
    try:
        iw.verify_archive_checksum(
            payload["archive"], payload["checksum"], require_checksum=True
        )
    except iw.InstallerError as error:
        raise SetupError(str(error), error.exit_code) from error
    bundled_version: str = payload["version"]
    incoming_python_files, incoming_python_dirs = scan_embedded_python(
        payload["python_dir"]
    )

    # Pre-flight inspection of existing installation state before creating or mutating anything.
    existing_install_manifest: dict | None = None
    existing_setup_meta: dict | None = None
    if os.path.lexists(dest):
        if os.path.lexists(dest / iw.TX_FILENAME):
            raise SetupError(
                f"Found unfinished transaction marker {dest / iw.TX_FILENAME}. "
                "Inspect the installation before retrying.",
                EX_DATAERR,
            )
        if os.path.lexists(dest / SETUP_TX_FILENAME):
            raise SetupError(
                f"Found unfinished setup transaction marker {dest / SETUP_TX_FILENAME}. "
                "Inspect the installation before retrying.",
                EX_DATAERR,
            )
        if os.path.lexists(dest / iw.MANIFEST_FILENAME):
            try:
                existing_install_manifest = iw._read_install_manifest(dest)
            except iw.InstallerError as error:
                raise SetupError(str(error), error.exit_code) from error
        if os.path.lexists(dest / SETUP_MANIFEST_FILENAME):
            existing_setup_meta = _read_setup_metadata(dest)

    existing_version: str | None = None
    if existing_install_manifest is not None:
        existing_version = existing_install_manifest["version"]
    elif existing_setup_meta is not None:
        existing_version = existing_setup_meta["version"]

    if action in ("repair", "update") and existing_version is None:
        raise SetupError(
            f"Cannot {action}: Namedrop is not installed at {dest}.", EX_DATAERR
        )

    if existing_version is not None:
        if parse_version(bundled_version, label="bundled version") < parse_version(
            existing_version, label="installed version"
        ):
            raise SetupError(
                f"Refusing to downgrade Namedrop from installed version {existing_version} "
                f"to older version {bundled_version}.",
                EX_DATAERR,
            )

    had_dest_before = os.path.lexists(dest)
    had_state_before = os.path.lexists(dest / "state")
    created_outer_dirs: list[Path] = []
    if not had_dest_before:
        created_outer_dirs = _ensure_parent_dirs_no_links(dest)

    committed = False
    new_setup_meta: dict | None = None
    app_result: dict | None = None
    try:
        with setup_lock(dest):
            # Re-read under lock to protect against races.
            if os.path.lexists(dest / iw.TX_FILENAME):
                raise SetupError(
                    f"Found unfinished transaction marker {dest / iw.TX_FILENAME}.",
                    EX_DATAERR,
                )
            if os.path.lexists(dest / SETUP_TX_FILENAME):
                raise SetupError(
                    f"Found unfinished setup transaction marker {dest / SETUP_TX_FILENAME}.",
                    EX_DATAERR,
                )

            existing_install_manifest = None
            if os.path.lexists(dest / iw.MANIFEST_FILENAME):
                try:
                    existing_install_manifest = iw._read_install_manifest(dest)
                except iw.InstallerError as error:
                    raise SetupError(str(error), error.exit_code) from error

            existing_setup_meta = None
            if os.path.lexists(dest / SETUP_MANIFEST_FILENAME):
                existing_setup_meta = _read_setup_metadata(dest)

            if existing_install_manifest is not None and existing_setup_meta is None:
                raise SetupError("A separate ZIP installation already uses this directory.", EX_DATAERR)
            existing_version = (
                existing_install_manifest["version"]
                if existing_install_manifest is not None
                else (
                    existing_setup_meta["version"]
                    if existing_setup_meta is not None
                    else None
                )
            )
            if action in ("repair", "update") and existing_version is None:
                raise SetupError(
                    f"Cannot {action}: Namedrop is not installed at {dest}.", EX_DATAERR
                )
            if existing_version is not None:
                if parse_version(bundled_version) < parse_version(existing_version):
                    raise SetupError(
                        f"Refusing to downgrade Namedrop from installed version {existing_version} "
                        f"to older version {bundled_version}.",
                        EX_DATAERR,
                    )

            previous_python_files: dict[str, dict[str, object]] = (
                dict(existing_setup_meta["python_files"])
                if existing_setup_meta is not None
                else {}
            )
            previous_python_dirs: list[str] = (
                list(existing_setup_meta["python_dirs"])
                if existing_setup_meta is not None
                else []
            )
            owned_hosts: list[str] = (
                list(existing_setup_meta["registered_hosts"])
                if existing_setup_meta is not None
                else []
            )

            _preflight_python_target(dest, incoming_python_files, previous_python_files)
            running_from_dest_setup, setup_sha, setup_size = _preflight_setup_exe_target(
                dest, setup_exe, existing_setup_meta
            )

            _cleanup_retired_setup_files(dest)
            prev_registry = _owned_registry_snapshot(registry, dest, existing_setup_meta)

            run_id = f"{os.getpid()}.{uuid.uuid4().hex[:10]}"
            stage_dir = dest / f".namedrop-setup-stage.{run_id}"
            backup_dir = dest / f".namedrop-setup-backup.{run_id}"
            app_backup_dir = dest / f".namedrop-setup-appbkp.{run_id}"
            setup_tx_path = dest / SETUP_TX_FILENAME

            stage_dir.mkdir(parents=False, exist_ok=False)
            backup_dir.mkdir(parents=False, exist_ok=False)

            backed_up_app_files: list[str] = []
            app_applied = False
            placed_python_files: list[str] = []
            backed_up_python_files: list[tuple[str, Path]] = []
            created_python_dirs: list[Path] = []
            placed_setup_exe = False
            backed_up_setup_exe: Path | None = None
            registry_written = False

            try:
                # Step 1: Stage embedded Python files and maintenance setup exe onto dest volume.
                python_dest = dest / "python"
                python_src = payload["python_dir"]
                files_to_place: list[str] = []
                for rel_posix, meta in sorted(incoming_python_files.items()):
                    target_path = python_dest.joinpath(*rel_posix.split("/"))
                    if (
                        os.path.lexists(target_path)
                        and rel_posix in previous_python_files
                        and iw.sha256_file(target_path) == meta["sha256"]
                    ):
                        continue
                    src_file = python_src.joinpath(*rel_posix.split("/"))
                    staged_file = stage_dir / "python" / Path(*rel_posix.split("/"))
                    staged_file.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copyfile(src_file, staged_file)
                    if iw.sha256_file(staged_file) != meta["sha256"]:
                        raise SetupError(
                            f"Staging checksum mismatch for python/{rel_posix}.",
                            EX_DATAERR,
                        )
                    files_to_place.append(rel_posix)

                dest_setup_exe = dest / SETUP_EXE_NAME
                need_replace_setup_exe = False
                if not running_from_dest_setup:
                    if (
                        not os.path.lexists(dest_setup_exe)
                        or iw.sha256_file(dest_setup_exe) != setup_sha
                    ):
                        need_replace_setup_exe = True
                        staged_setup = stage_dir / SETUP_EXE_NAME
                        shutil.copyfile(setup_exe, staged_setup)
                        if iw.sha256_file(staged_setup) != setup_sha:
                            raise SetupError(
                                f"Staging checksum mismatch for {SETUP_EXE_NAME}.",
                                EX_DATAERR,
                            )

                if existing_install_manifest is not None:
                    backed_up_app_files = _backup_existing_app_payload(
                        dest, existing_install_manifest, app_backup_dir
                    )

                iw._write_json_atomic(
                    setup_tx_path,
                    {
                        "phase": "applying",
                        "run_id": run_id,
                        "action": action,
                        "previous_version": existing_version,
                        "incoming_version": bundled_version,
                    },
                )

                # Step 2: Install/update core Namedrop payload via scripts/install_windows.py.
                try:
                    app_result = iw.install_archive(
                        archive=payload["archive"],
                        dest=dest,
                        checksum=payload["checksum"],
                        require_checksum=True,
                        require_existing=(
                            action == "update" and existing_install_manifest is not None
                        ),
                        check_host=check_host,
                    )
                except iw.InstallerError as error:
                    raise SetupError(str(error), error.exit_code) from error
                app_applied = True

                if "after_install_archive" in hooks:
                    hooks["after_install_archive"](dest, app_result)

                # Step 3: Swap embedded Python files into dest/python.
                files_to_backup = sorted(
                    (set(previous_python_files) - set(incoming_python_files))
                    | (set(files_to_place) & set(previous_python_files))
                )
                for rel_posix in files_to_backup:
                    existing_path = python_dest.joinpath(*rel_posix.split("/"))
                    if os.path.lexists(existing_path):
                        bkp_path = backup_dir / "python" / Path(*rel_posix.split("/"))
                        bkp_path.parent.mkdir(parents=True, exist_ok=True)
                        os.replace(existing_path, bkp_path)
                        backed_up_python_files.append((rel_posix, bkp_path))

                if files_to_place and not os.path.lexists(python_dest):
                    python_dest.mkdir()
                    created_python_dirs.append(python_dest)

                for rel_posix in files_to_place:
                    parts = tuple(rel_posix.split("/"))
                    if len(parts) > 1:
                        try:
                            iw._ensure_dir_no_links(
                                python_dest, parts[:-1], created_python_dirs
                            )
                        except iw.InstallerError as error:
                            raise SetupError(str(error), error.exit_code) from error
                    staged_file = stage_dir / "python" / Path(*parts)
                    target_file = python_dest.joinpath(*parts)
                    os.replace(staged_file, target_file)
                    placed_python_files.append(rel_posix)

                # Verify every managed embedded Python file after placement.
                for rel_posix, meta in sorted(incoming_python_files.items()):
                    try:
                        target_file = iw.check_no_links_under(python_dest, rel_posix)
                        st = iw.check_regular_non_hardlinked_file(
                            target_file, f"python/{rel_posix}"
                        )
                    except iw.InstallerError as error:
                        raise SetupError(str(error), error.exit_code) from error
                    if st.st_size != meta["size"] or iw.sha256_file(target_file) != meta["sha256"]:
                        raise SetupError(
                            f"Post-placement integrity check failed for python/{rel_posix}.",
                            EX_DATAERR,
                        )
                try:
                    iw.validate_pe_x86_64(python_dest / "python.exe")
                except iw.InstallerError as error:
                    raise SetupError(
                        f"Installed python.exe failed verification: {error}",
                        error.exit_code,
                    ) from error

                if "after_python" in hooks:
                    hooks["after_python"](dest)

                # Step 4: Place maintenance Namedrop-Setup.exe (skip overwrite if running copy).
                if need_replace_setup_exe:
                    if os.path.lexists(dest_setup_exe):
                        bkp_setup = backup_dir / SETUP_EXE_NAME
                        os.replace(dest_setup_exe, bkp_setup)
                        backed_up_setup_exe = bkp_setup
                    os.replace(stage_dir / SETUP_EXE_NAME, dest_setup_exe)
                    placed_setup_exe = True

                if iw.is_reparse_or_link(dest_setup_exe):
                    raise SetupError(
                        f"Refusing link or reparse point: {dest_setup_exe}", EX_DATAERR
                    )
                if not running_from_dest_setup:
                    try:
                        st_setup = iw.check_regular_non_hardlinked_file(
                            dest_setup_exe, SETUP_EXE_NAME
                        )
                    except iw.InstallerError as error:
                        raise SetupError(str(error), error.exit_code) from error
                else:
                    st_setup = _ensure_regular_source_file(
                        dest_setup_exe, SETUP_EXE_NAME, EX_DATAERR
                    )
                if (
                    st_setup.st_size != setup_size
                    or iw.sha256_file(dest_setup_exe) != setup_sha
                ):
                    raise SetupError(
                        f"Post-placement integrity check failed for {SETUP_EXE_NAME}.",
                        EX_DATAERR,
                    )

                if "after_setup_exe" in hooks:
                    hooks["after_setup_exe"](dest)

                # Step 5: Compute total installed size and register Installed Apps entry.
                installed_manifest = iw._read_install_manifest(dest)
                total_bytes = (
                    sum(int(m["size"]) for m in installed_manifest["files"].values())
                    + sum(int(m["size"]) for m in incoming_python_files.values())
                    + setup_size
                )
                reg_values = build_registry_values(
                    dest, bundled_version, max(1, total_bytes // 1024)
                )
                registry_written = True
                registry.write(reg_values)

                if "after_registry" in hooks:
                    hooks["after_registry"](dest, reg_values)

                # Step 6: Atomic commit point — write .namedrop-setup.json.
                new_setup_meta = {
                    "format_version": SETUP_FORMAT_VERSION,
                    "product": "namedrop",
                    "version": bundled_version,
                    "installed_at": datetime.now(timezone.utc).strftime(
                        "%Y-%m-%dT%H:%M:%SZ"
                    ),
                    "setup_exe": {
                        "filename": SETUP_EXE_NAME,
                        "sha256": setup_sha,
                        "size": setup_size,
                    },
                    "python_files": incoming_python_files,
                    "python_dirs": incoming_python_dirs,
                    "registered_hosts": owned_hosts,
                }
                if "before_commit" in hooks:
                    hooks["before_commit"](dest, new_setup_meta)

                _write_setup_metadata(dest, new_setup_meta)
                committed = True
            except BaseException as exc:
                if not committed:
                    rollback_errors: list[str] = []

                    if registry_written:
                        try:
                            registry.restore(prev_registry)
                        except BaseException as rb_err:
                            rollback_errors.append(f"restore registry: {rb_err}")

                    if placed_setup_exe:
                        try:
                            if os.path.lexists(dest_setup_exe):
                                os.replace(
                                    dest_setup_exe,
                                    stage_dir / f"rb-setup-{uuid.uuid4().hex[:8]}",
                                )
                        except OSError as rb_err:
                            rollback_errors.append(f"remove {SETUP_EXE_NAME}: {rb_err}")
                    if backed_up_setup_exe is not None and os.path.lexists(backed_up_setup_exe):
                        try:
                            os.replace(backed_up_setup_exe, dest_setup_exe)
                        except OSError as rb_err:
                            rollback_errors.append(f"restore {SETUP_EXE_NAME}: {rb_err}")

                    python_dest = dest / "python"
                    for rel_posix in reversed(placed_python_files):
                        target_file = python_dest.joinpath(*rel_posix.split("/"))
                        try:
                            if os.path.lexists(target_file):
                                os.replace(
                                    target_file,
                                    stage_dir / f"rb-py-{uuid.uuid4().hex[:8]}",
                                )
                        except OSError as rb_err:
                            rollback_errors.append(
                                f"remove python/{rel_posix}: {rb_err}"
                            )
                    for rel_posix, bkp_path in reversed(backed_up_python_files):
                        target_file = python_dest.joinpath(*rel_posix.split("/"))
                        try:
                            target_file.parent.mkdir(parents=True, exist_ok=True)
                            os.replace(bkp_path, target_file)
                        except OSError as rb_err:
                            rollback_errors.append(
                                f"restore python/{rel_posix}: {rb_err}"
                            )
                    for directory in reversed(created_python_dirs):
                        with contextlib.suppress(OSError):
                            directory.rmdir()

                    if app_applied:
                        rollback_errors.extend(
                            _rollback_app_payload(
                                dest=dest,
                                existing_install_manifest=existing_install_manifest,
                                app_backup_dir=app_backup_dir,
                                backed_up_app_files=backed_up_app_files,
                                had_state_before=had_state_before,
                                stage_dir=stage_dir,
                            )
                        )

                    setup_tx_path.unlink(missing_ok=True)
                    shutil.rmtree(stage_dir, ignore_errors=True)
                    shutil.rmtree(backup_dir, ignore_errors=True)
                    shutil.rmtree(app_backup_dir, ignore_errors=True)

                    if rollback_errors:
                        raise SetupError(
                            f"Setup failed ({exc}) and rollback encountered errors: "
                            + "; ".join(rollback_errors),
                            EX_DATAERR,
                        ) from exc
                raise
            finally:
                if committed:
                    setup_tx_path.unlink(missing_ok=True)
                    shutil.rmtree(stage_dir, ignore_errors=True)
                    shutil.rmtree(app_backup_dir, ignore_errors=True)
                    _cleanup_setup_backup(backup_dir, dest)

            # Prune any previously managed python subdirectories that became empty.
            for rel_dir in sorted(
                set(previous_python_dirs) - set(incoming_python_dirs),
                key=lambda d: d.count("/"),
                reverse=True,
            ):
                candidate = (dest / "python").joinpath(*rel_dir.split("/"))
                if os.path.lexists(candidate) and not iw.is_reparse_or_link(candidate):
                    with contextlib.suppress(OSError):
                        candidate.rmdir()

            # Step 7: Process requested NEW host registrations, persisting each success immediately
            # so partial failure leaves setup intact and allows clean retry.
            assert new_setup_meta is not None
            newly_registered: list[str] = []
            host_failures: list[tuple[str, str]] = []
            new_hosts_to_register = [
                host for host in requested_hosts if host not in owned_hosts
            ]
            if new_hosts_to_register:
                if not allow_host_mutations:
                    raise SetupError(
                        "Host registration mutations are forbidden in --test-root mode.",
                        EX_USAGE,
                    )
                hosts_mod = _get_hosts_module()
                for host in new_hosts_to_register:
                    if "before_host_register" in hooks:
                        hooks["before_host_register"](host, dest)
                    try:
                        _call_host_fn(
                            hosts_mod.register, host, dest, verb="register"
                        )
                    except SetupError as err:
                        host_failures.append((host, str(err)))
                        continue
                    owned_hosts.append(host)
                    newly_registered.append(host)
                    new_setup_meta["registered_hosts"] = list(owned_hosts)
                    _write_setup_metadata(dest, new_setup_meta)

            if host_failures:
                failed_desc = "; ".join(
                    f"{host} ({msg})" for host, msg in host_failures
                )
                succeeded_note = (
                    f" Succeeded: {', '.join(newly_registered)}."
                    if newly_registered
                    else ""
                )
                raise SetupError(
                    f"Namedrop {bundled_version} is installed at {dest}, but host "
                    f"registration failed for: {failed_desc}.{succeeded_note} "
                    "Fix the issue and retry to register the remaining host(s).",
                    EX_UNAVAILABLE,
                )

            effective_op = action
            if action == "install":
                if existing_version is None:
                    effective_op = "install"
                elif parse_version(bundled_version) > parse_version(existing_version):
                    effective_op = "update"
                else:
                    effective_op = "repair"

            return {
                "status": "ok",
                "action": action,
                "operation": effective_op,
                "dest": str(dest),
                "version": bundled_version,
                "previous_version": existing_version,
                "state_dir": app_result["state_dir"] if app_result else str(dest / "state"),
                "newly_registered_hosts": newly_registered,
                "registered_hosts": list(owned_hosts),
            }
    except BaseException:
        if (
            not committed
            and not os.path.lexists(dest / iw.MANIFEST_FILENAME)
            and not os.path.lexists(dest / SETUP_MANIFEST_FILENAME)
        ):
            with contextlib.suppress(OSError):
                (dest / SETUP_LOCK_FILENAME).unlink(missing_ok=True)
            with contextlib.suppress(OSError):
                (dest / iw.LOCK_FILENAME).unlink(missing_ok=True)
            for created_dir in reversed(created_outer_dirs):
                with contextlib.suppress(OSError):
                    created_dir.rmdir()
        raise


def _preflight_uninstall_app_files(dest: Path, manifest: dict) -> None:
    """Fail-closed validation of Namedrop payload files before any host removal."""
    for rel_posix, meta in sorted(manifest["files"].items()):
        try:
            path = iw.check_no_links_under(dest, rel_posix)
        except iw.InstallerError as error:
            raise SetupError(str(error), error.exit_code) from error
        if not os.path.lexists(path):
            continue
        try:
            iw.check_regular_non_hardlinked_file(path, rel_posix)
        except iw.InstallerError as error:
            raise SetupError(str(error), error.exit_code) from error
        if iw.sha256_file(path) != meta["sha256"]:
            raise SetupError(
                f"Refusing to remove externally modified managed file: {path}",
                EX_DATAERR,
            )
    for rel_dir in manifest.get("managed_dirs", []):
        try:
            iw.validate_safe_relpath(rel_dir, "managed directory")
            iw.check_no_links_under(dest, rel_dir)
        except iw.InstallerError as error:
            raise SetupError(str(error), error.exit_code) from error


def _preflight_uninstall_python_files(dest: Path, setup_meta: dict) -> None:
    """Fail-closed validation of tracked dest/python files before any mutation."""
    python_dest = dest / "python"
    if os.path.lexists(python_dest) and iw.is_reparse_or_link(python_dest):
        raise SetupError(
            f"Refusing link or reparse point directory: {python_dest}", EX_DATAERR
        )
    for rel_posix, meta in sorted(setup_meta["python_files"].items()):
        try:
            path = iw.check_no_links_under(python_dest, rel_posix)
        except iw.InstallerError as error:
            raise SetupError(str(error), error.exit_code) from error
        if not os.path.lexists(path):
            continue
        try:
            iw.check_regular_non_hardlinked_file(path, f"python/{rel_posix}")
        except iw.InstallerError as error:
            raise SetupError(str(error), error.exit_code) from error
        if iw.sha256_file(path) != meta["sha256"]:
            raise SetupError(
                f"Refusing to remove externally modified embedded Python file: {path}",
                EX_DATAERR,
            )
    for rel_dir in setup_meta.get("python_dirs", []):
        try:
            iw.validate_safe_relpath(rel_dir, "embedded python directory")
            iw.check_no_links_under(python_dest, rel_dir)
        except iw.InstallerError as error:
            raise SetupError(str(error), error.exit_code) from error


def uninstall_setup(
    *,
    setup_exe: Path | None = None,
    test_root: str | os.PathLike[str] | None = None,
    check_host: bool = True,
    _hooks: dict | None = None,
) -> dict:
    """Remove setup-owned host registrations, Namedrop files, embedded Python, setup exe, and registry."""
    hooks = _hooks or {}
    _check_host(check_host)

    dest, registry, allow_host_mutations = resolve_dest_and_registry(test_root)
    dest = _validate_dest(dest, must_exist=True)

    validated_setup_exe: Path | None = None
    if setup_exe is not None:
        validated_setup_exe = validate_setup_exe_path(
            setup_exe, require_non_empty=False
        )

    with setup_lock(dest):
        if os.path.lexists(dest / iw.TX_FILENAME):
            raise SetupError(
                f"Found unfinished transaction marker {dest / iw.TX_FILENAME}; refusing uninstall.",
                EX_DATAERR,
            )
        if os.path.lexists(dest / SETUP_TX_FILENAME):
            raise SetupError(
                f"Found unfinished setup transaction marker {dest / SETUP_TX_FILENAME}; refusing uninstall.",
                EX_DATAERR,
            )

        install_manifest: dict | None = None
        if os.path.lexists(dest / iw.MANIFEST_FILENAME):
            try:
                install_manifest = iw._read_install_manifest(dest)
            except iw.InstallerError as error:
                raise SetupError(str(error), error.exit_code) from error

        setup_meta: dict | None = None
        if os.path.lexists(dest / SETUP_MANIFEST_FILENAME):
            setup_meta = _read_setup_metadata(dest)

        if setup_meta is None:
            raise SetupError(
                f"Refusing uninstall: Namedrop is not installed at {dest}.", EX_DATAERR
            )

        prev_registry = _owned_registry_snapshot(registry, dest, setup_meta)
        version = (
            install_manifest["version"]
            if install_manifest is not None
            else setup_meta["version"]  # type: ignore[index]
        )
        preserved_state_dir = (
            install_manifest.get("state_dir")
            if install_manifest is not None
            else str(dest / "state")
        )
        owned_hosts = (
            list(setup_meta["registered_hosts"]) if setup_meta is not None else []
        )

        if owned_hosts and not allow_host_mutations:
            raise SetupError(
                "Host removal mutations are forbidden in --test-root mode.", EX_USAGE
            )

        # Fail-closed validation of EVERY managed file before unregistering hosts or removing files.
        if install_manifest is not None:
            _preflight_uninstall_app_files(dest, install_manifest)
        if setup_meta is not None:
            _preflight_uninstall_python_files(dest, setup_meta)

        dest_setup_exe = dest / SETUP_EXE_NAME
        if os.path.lexists(dest_setup_exe) and iw.is_reparse_or_link(dest_setup_exe):
            raise SetupError(
                f"Refusing link or reparse point: {dest_setup_exe}", EX_DATAERR
            )
        running_from_dest_setup = (
            validated_setup_exe is not None
            and _is_same_path_or_file(validated_setup_exe, dest_setup_exe)
        )
        remove_setup_exe = False
        if (
            setup_meta is not None
            and os.path.lexists(dest_setup_exe)
            and not running_from_dest_setup
        ):
            try:
                iw.check_regular_non_hardlinked_file(dest_setup_exe, SETUP_EXE_NAME)
            except iw.InstallerError as error:
                raise SetupError(str(error), error.exit_code) from error
            if iw.sha256_file(dest_setup_exe) != setup_meta["setup_exe"]["sha256"]:
                raise SetupError(
                    f"Refusing to remove externally modified {dest_setup_exe}.",
                    EX_DATAERR,
                )
            remove_setup_exe = True

        # Step 1: Remove ONLY setup-owned host registrations while binaries are still present.
        removed_hosts: list[str] = []
        host_failures: list[tuple[str, str]] = []
        if owned_hosts:
            assert setup_meta is not None
            hosts_mod = _get_hosts_module()
            remaining_hosts = list(owned_hosts)
            for host in list(owned_hosts):
                if "before_host_remove" in hooks:
                    hooks["before_host_remove"](host, dest)
                try:
                    _call_host_fn(hosts_mod.remove, host, dest, verb="remove")
                except SetupError as err:
                    host_failures.append((host, str(err)))
                    continue
                remaining_hosts.remove(host)
                removed_hosts.append(host)
                setup_meta["registered_hosts"] = list(remaining_hosts)
                _write_setup_metadata(dest, setup_meta)

            if host_failures:
                failed_desc = "; ".join(
                    f"{host} ({msg})" for host, msg in host_failures
                )
                removed_note = (
                    f" Removed: {', '.join(removed_hosts)}." if removed_hosts else ""
                )
                raise SetupError(
                    f"Uninstall paused because host removal failed for: {failed_desc}."
                    f"{removed_note} Fix the issue and retry uninstall.",
                    EX_UNAVAILABLE,
                )

        _cleanup_retired_setup_files(dest)

        run_id = f"{os.getpid()}.{uuid.uuid4().hex[:10]}"
        backup_dir = dest / f".namedrop-setup-unbkp.{run_id}"
        app_backup_dir = dest / f".namedrop-setup-appunbkp.{run_id}"
        stage_dir = dest / f".namedrop-setup-unstage.{run_id}"
        backup_dir.mkdir(parents=False, exist_ok=False)
        stage_dir.mkdir(parents=False, exist_ok=False)

        backed_up_app_files: list[str] = []
        app_uninstalled = False
        moved_python_files: list[tuple[str, Path]] = []
        moved_setup_exe: Path | None = None
        registry_deleted = False
        committed = False

        try:
            # Step 2: Backup and remove core Namedrop payload via install_windows.py.
            if install_manifest is not None:
                backed_up_app_files = _backup_existing_app_payload(
                    dest, install_manifest, app_backup_dir
                )
                try:
                    iw.uninstall_installation(dest=dest)
                except iw.InstallerError as error:
                    raise SetupError(str(error), error.exit_code) from error
                app_uninstalled = True

            # Step 3: Move tracked dest/python files aside to backup_dir.
            python_dest = dest / "python"
            if setup_meta is not None:
                for rel_posix in sorted(setup_meta["python_files"]):
                    src_file = python_dest.joinpath(*rel_posix.split("/"))
                    if os.path.lexists(src_file):
                        dst_bkp = backup_dir / "python" / Path(*rel_posix.split("/"))
                        dst_bkp.parent.mkdir(parents=True, exist_ok=True)
                        os.replace(src_file, dst_bkp)
                        moved_python_files.append((rel_posix, dst_bkp))

            # Step 4: Move dest/Namedrop-Setup.exe aside (unless running from it).
            if remove_setup_exe and os.path.lexists(dest_setup_exe):
                dst_setup_bkp = backup_dir / SETUP_EXE_NAME
                os.replace(dest_setup_exe, dst_setup_bkp)
                moved_setup_exe = dst_setup_bkp

            if "before_registry_delete" in hooks:
                hooks["before_registry_delete"](dest)

            # Step 5: Remove Installed Apps registry entry.
            registry_deleted = True
            registry.delete()

            if "before_uninstall_commit" in hooks:
                hooks["before_uninstall_commit"](dest)

            # Step 6: Remove setup metadata and prune empty managed python directories.
            if setup_meta is not None:
                (dest / SETUP_MANIFEST_FILENAME).unlink(missing_ok=True)
                for rel_dir in sorted(
                    setup_meta.get("python_dirs", []),
                    key=lambda d: d.count("/"),
                    reverse=True,
                ):
                    dir_path = python_dest.joinpath(*rel_dir.split("/"))
                    if os.path.lexists(dir_path) and not iw.is_reparse_or_link(dir_path):
                        with contextlib.suppress(OSError):
                            dir_path.rmdir()
                if os.path.lexists(python_dest) and not iw.is_reparse_or_link(python_dest):
                    with contextlib.suppress(OSError):
                        python_dest.rmdir()

            committed = True
        except BaseException as exc:
            if not committed:
                rollback_errors: list[str] = []

                if registry_deleted:
                    try:
                        registry.restore(prev_registry)
                    except BaseException as rb_err:
                        rollback_errors.append(f"restore registry: {rb_err}")

                if moved_setup_exe is not None and os.path.lexists(moved_setup_exe):
                    try:
                        os.replace(moved_setup_exe, dest_setup_exe)
                    except OSError as rb_err:
                        rollback_errors.append(f"restore {SETUP_EXE_NAME}: {rb_err}")

                python_dest = dest / "python"
                for rel_posix, bkp_path in reversed(moved_python_files):
                    target_file = python_dest.joinpath(*rel_posix.split("/"))
                    try:
                        target_file.parent.mkdir(parents=True, exist_ok=True)
                        os.replace(bkp_path, target_file)
                    except OSError as rb_err:
                        rollback_errors.append(f"restore python/{rel_posix}: {rb_err}")

                if app_uninstalled and install_manifest is not None:
                    rollback_errors.extend(
                        _rollback_app_payload(
                            dest=dest,
                            existing_install_manifest=install_manifest,
                            app_backup_dir=app_backup_dir,
                            backed_up_app_files=backed_up_app_files,
                            had_state_before=True,
                            stage_dir=stage_dir,
                        )
                    )

                shutil.rmtree(stage_dir, ignore_errors=True)
                shutil.rmtree(backup_dir, ignore_errors=True)
                shutil.rmtree(app_backup_dir, ignore_errors=True)

                if rollback_errors:
                    raise SetupError(
                        f"Uninstall failed ({exc}) and rollback encountered errors: "
                        + "; ".join(rollback_errors),
                        EX_DATAERR,
                    ) from exc
            raise
        finally:
            if committed:
                shutil.rmtree(stage_dir, ignore_errors=True)
                shutil.rmtree(app_backup_dir, ignore_errors=True)
                _cleanup_setup_backup(backup_dir, dest)

    # Release setup lock before unlinking lock file and best-effort pruning empty dest.
    with contextlib.suppress(OSError):
        (dest / SETUP_LOCK_FILENAME).unlink(missing_ok=True)
    with contextlib.suppress(OSError):
        (dest / iw.LOCK_FILENAME).unlink(missing_ok=True)
    with contextlib.suppress(OSError):
        dest.rmdir()

    return {
        "status": "ok",
        "action": "uninstall",
        "dest": str(dest),
        "version": version,
        "removed_hosts": removed_hosts,
        "deferred_setup_exe": running_from_dest_setup,
        "preserved_state_dir": preserved_state_dir,
    }


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="backend.py",
        description="Per-user Windows Setup backend for Namedrop.",
    )
    parser.add_argument(
        "action",
        choices=ACTIONS,
        help="Setup action to perform: detect, install, repair, update, or uninstall.",
    )
    parser.add_argument(
        "--hosts",
        default="",
        help="Comma-separated host IDs for new registrations (rex,desktop,tui).",
    )
    parser.add_argument(
        "--setup",
        default=None,
        help="Absolute path to the running Namedrop-Setup.exe.",
    )
    parser.add_argument(
        "--test-root",
        default=None,
        help="Isolated absolute directory for test mode (isolates dest, uses JSON registry, forbids host mutations).",
    )
    return parser


def _print_action_summary(result: dict) -> None:
    action = result["action"]
    dest = result["dest"]
    version = result["version"]

    if action == "uninstall":
        print(f"Namedrop {version} uninstalled from {dest}.")
        if result.get("removed_hosts"):
            print(f"Removed host registrations: {', '.join(result['removed_hosts'])}.")
        state_dir = result.get("preserved_state_dir")
        if state_dir and os.path.isdir(state_dir):
            print(f"User state preserved at {state_dir}.")
        return

    op = result.get("operation", action)
    prev = result.get("previous_version")
    if op == "install":
        print(f"Namedrop {version} installed to {dest}.")
    elif op == "update" and prev and prev != version:
        print(f"Namedrop updated from {prev} to {version} at {dest}.")
    else:
        print(f"Namedrop {version} repaired at {dest}.")

    if result.get("newly_registered_hosts"):
        print(f"Registered hosts: {', '.join(result['newly_registered_hosts'])}.")


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as exc:
        code = exc.code if isinstance(exc.code, int) else EX_USAGE
        return 0 if code == 0 else EX_USAGE

    try:
        requested_hosts = parse_hosts_csv(args.hosts)
        test_root = Path(args.test_root) if args.test_root is not None else None

        if args.action == "detect":
            if args.setup is not None:
                validate_setup_exe_path(args.setup, require_non_empty=False)
            result = detect_setup(test_root=test_root)
            print(json.dumps(result, indent=2))
            return 0

        if args.action in ("install", "repair", "update"):
            if args.setup is None:
                raise SetupError(
                    f"--setup ABS_RUNNING_SETUP_EXE is required for {args.action}.",
                    EX_USAGE,
                )
            result = install_or_maintain(
                action=args.action,
                requested_hosts=requested_hosts,
                setup_exe=Path(args.setup),
                test_root=test_root,
            )
            _print_action_summary(result)
            return 0

        if args.action == "uninstall":
            if requested_hosts and test_root is not None:
                raise SetupError(
                    "Host mutations are forbidden in --test-root mode.", EX_USAGE
                )
            result = uninstall_setup(
                setup_exe=Path(args.setup) if args.setup is not None else None,
                test_root=test_root,
            )
            _print_action_summary(result)
            return 0

        raise SetupError(f"Unknown action: {args.action!r}", EX_USAGE)
    except SetupError as error:
        print(str(error), file=sys.stderr)
        return error.exit_code
    except OSError as error:
        print(f"Namedrop Setup error: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
