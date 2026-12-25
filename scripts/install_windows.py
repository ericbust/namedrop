"""Offline Windows installer, updater, validator, and uninstaller for Namedrop.

Self-contained (Python standard library only, zero network access). Requires an
explicit isolated destination (--dest), supports paths with spaces, rejects
links/reparse points and malformed archives, preserves user state, performs
staged atomic updates with full rollback on error, and uninstalls only
Namedrop-managed files while protecting unrelated files.
"""

from __future__ import annotations

import argparse
import contextlib
import ctypes
from datetime import datetime, timezone
import hashlib
import json
import msvcrt
import os
from pathlib import Path
import platform
import re
import shutil
import sqlite3
import stat
import struct
import sys
import tempfile
import time
import tomllib
import uuid
import zipfile

sys.dont_write_bytecode = True

TARGET = "x86_64-pc-windows-msvc"
MANIFEST_FILENAME = ".namedrop-install.json"
LOCK_FILENAME = ".namedrop-install.lock"
TX_FILENAME = ".namedrop-tx.json"
INSTALL_FORMAT_VERSION = 1

ARCHIVE_ROOT_RE = re.compile(
    r"^namedrop-((?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-exp\.(?:0|[1-9][0-9]*))?)-x86_64-pc-windows-msvc$"
)
SHA256_LINE_RE = re.compile(r"^([0-9a-f]{64})  (.+)$")
URL_SCHEME_RE = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*://")
RETIRED_EXE_RE = re.compile(r"^\.namedrop\.retired\.[0-9]+\.[0-9a-f]+\.exe$")

WINDOWS_RESERVED_NAMES = frozenset(
    {
        "CON",
        "PRN",
        "AUX",
        "NUL",
        *(f"COM{i}" for i in range(1, 10)),
        *(f"LPT{i}" for i in range(1, 10)),
    }
)

REQUIRED_PACKAGE_FILES = (
    "bin/namedrop.exe",
    "herdr-plugin.toml",
    "runtime.json",
    "scripts/run.py",
    "scripts/install_windows.py",
    "README.md",
    "CHANGELOG.md",
    "CONTRIBUTING.md",
    "LICENSE",
    "docs/windows.md",
)

IMAGE_FILE_MACHINE_AMD64 = 0x8664
IMAGE_FILE_EXECUTABLE_IMAGE = 0x0002
IMAGE_FILE_DLL = 0x2000
PE32_PLUS_MAGIC = 0x020B
FILE_ATTRIBUTE_REPARSE_POINT = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x0400)
DRIVE_REMOTE = 4

MAX_ARCHIVE_ENTRIES = 500
MAX_SINGLE_FILE_BYTES = 256 * 1024 * 1024
MAX_TOTAL_EXTRACT_BYTES = 512 * 1024 * 1024

EX_USAGE = 64
EX_DATAERR = 65
EX_UNAVAILABLE = 69


class InstallerError(Exception):
    def __init__(self, message: str, exit_code: int = 2) -> None:
        super().__init__(message)
        self.exit_code = exit_code


def is_reparse_or_link(path: Path) -> bool:
    """Return True if path is a symlink, NTFS junction, or any Windows reparse point."""
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return False
    if stat.S_ISLNK(st.st_mode):
        return True
    isjunction = getattr(os.path, "isjunction", None)
    if isjunction is not None and isjunction(path):
        return True
    attrs = getattr(st, "st_file_attributes", 0)
    return bool(attrs & FILE_ATTRIBUTE_REPARSE_POINT)


def _check_drive_not_remote(path: Path, label: str) -> None:
    if sys.platform != "win32":
        return
    anchor = path.anchor
    if not anchor:
        return
    try:
        drive_type = ctypes.windll.kernel32.GetDriveTypeW(anchor)
    except (AttributeError, OSError):
        return
    if drive_type == DRIVE_REMOTE:
        raise InstallerError(
            f"Refusing remote network drive for {label}: {path}", EX_USAGE
        )


def _norm_win(path: Path) -> str:
    return os.path.normcase(os.path.normpath(str(path)))


def validate_local_path(
    raw: str | os.PathLike[str],
    *,
    label: str,
    require_absolute: bool = False,
    must_exist: bool = False,
    exit_code: int = EX_USAGE,
) -> Path:
    """Validate path is local, non-remote, non-device, and has no links/reparse points."""
    text = os.fspath(raw)
    if not isinstance(text, str) or not text or not text.strip():
        raise InstallerError(f"Explicit {label} is required.", exit_code)
    if "\x00" in text or any(ord(ch) < 32 for ch in text):
        raise InstallerError(f"Invalid control character in {label}: {text!r}", exit_code)
    if URL_SCHEME_RE.match(text):
        raise InstallerError(
            f"Remote URLs are not permitted for {label}: {text}", exit_code
        )
    if text.startswith("\\\\") or text.startswith("//"):
        raise InstallerError(
            f"UNC, device, or extended paths are not permitted for {label}: {text}",
            exit_code,
        )
    tail = text[2:] if len(text) >= 2 and text[1] == ":" and text[0].isalpha() else text
    if ":" in tail:
        raise InstallerError(
            f"Alternate data streams or colons are not permitted in {label}: {text}",
            exit_code,
        )

    raw_path = Path(text)
    if ".." in raw_path.parts:
        raise InstallerError(
            f"Parent traversal ('..') is not permitted in {label}: {text}", exit_code
        )
    if require_absolute and not raw_path.is_absolute():
        raise InstallerError(
            f"Explicit absolute path is required for {label}: {text}", exit_code
        )

    path = Path(os.path.abspath(text))
    _check_drive_not_remote(path, label)

    for component in reversed([path, *path.parents]):
        if not os.path.lexists(component):
            break
        if is_reparse_or_link(component):
            raise InstallerError(
                f"Refusing link or reparse point in {label}: {component}", exit_code
            )

    if must_exist and not os.path.lexists(path):
        raise InstallerError(f"Required {label} does not exist: {path}", exit_code)
    return path


def _forbidden_system_roots() -> tuple[set[str], set[str]]:
    """Return (exact_forbidden, prefix_forbidden) normalized Windows paths."""
    exact: set[str] = set()
    prefixes: set[str] = set()

    for var in ("SystemRoot", "WINDIR", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"):
        val = os.environ.get(var)
        if val:
            norm = _norm_win(Path(os.path.abspath(val)))
            exact.add(norm)
            prefixes.add(norm)

    for var in ("USERPROFILE", "HOME", "APPDATA", "LOCALAPPDATA", "PUBLIC", "ALLUSERSPROFILE"):
        val = os.environ.get(var)
        if val:
            base = Path(os.path.abspath(val))
            exact.add(_norm_win(base))

    # Protect real user Namedrop/Herdr config and state locations from accidental installs.
    for var in ("USERPROFILE", "HOME"):
        val = os.environ.get(var)
        if val:
            home = Path(os.path.abspath(val))
            for rel in (
                (".config", "namedrop"),
                (".local", "state", "namedrop"),
                (".local", "state", "herdr", "plugins", "namedrop"),
            ):
                p = _norm_win(home.joinpath(*rel))
                exact.add(p)
                prefixes.add(p)

    for var in ("APPDATA", "LOCALAPPDATA"):
        val = os.environ.get(var)
        if val:
            base = Path(os.path.abspath(val))
            for rel in (("namedrop",), ("herdr", "plugins", "namedrop")):
                p = _norm_win(base.joinpath(*rel))
                exact.add(p)
                prefixes.add(p)

    return exact, prefixes


def validate_dest_path(raw: str | os.PathLike[str], *, must_exist: bool = False) -> Path:
    """Validate an explicit isolated installation destination."""
    dest = validate_local_path(
        raw,
        label="destination (--dest)",
        require_absolute=True,
        must_exist=must_exist,
        exit_code=EX_USAGE,
    )
    if len(dest.parts) <= 1:
        raise InstallerError(
            f"Refusing drive root as destination: {dest}", EX_USAGE
        )

    norm = _norm_win(dest)
    exact_forbidden, prefix_forbidden = _forbidden_system_roots()
    if norm in exact_forbidden:
        raise InstallerError(
            f"Refusing real system or user profile root as destination: {dest}. "
            "Pass an explicit isolated subdirectory.",
            EX_USAGE,
        )
    for forbidden in prefix_forbidden:
        if norm == forbidden or norm.startswith(forbidden + os.sep):
            raise InstallerError(
                f"Refusing protected system or real Namedrop location as destination: {dest}. "
                "Pass an explicit isolated destination.",
                EX_USAGE,
            )

    if os.path.lexists(dest):
        if is_reparse_or_link(dest):
            raise InstallerError(f"Refusing link or reparse point destination: {dest}", EX_USAGE)
        if not stat.S_ISDIR(os.lstat(dest).st_mode):
            raise InstallerError(f"Destination exists and is not a directory: {dest}", EX_USAGE)
        if os.path.lexists(dest / "Cargo.toml"):
            raise InstallerError(
                f"Refusing to install into a source repository checkout: {dest}", EX_USAGE
            )

    return dest


def validate_state_dir(raw: str | os.PathLike[str], dest: Path) -> Path:
    """Validate an isolated state directory, ensuring it does not overlap managed payload paths."""
    state = validate_local_path(
        raw,
        label="state directory (--state-dir)",
        require_absolute=True,
        must_exist=False,
        exit_code=EX_USAGE,
    )
    if len(state.parts) <= 1:
        raise InstallerError(f"Refusing drive root as state directory: {state}", EX_USAGE)
    norm_state = _norm_win(state)
    norm_dest = _norm_win(dest)
    if norm_state == norm_dest:
        raise InstallerError(
            "State directory must not be the installation root itself; use a subdirectory such as <dest>\\state or a separate directory.",
            EX_USAGE,
        )
    for managed in ("bin", "scripts", "docs"):
        managed_norm = _norm_win(dest / managed)
        if norm_state == managed_norm or norm_state.startswith(managed_norm + os.sep):
            raise InstallerError(
                f"State directory must not overlap managed directory {dest / managed}.",
                EX_USAGE,
            )
    if os.path.lexists(state):
        if is_reparse_or_link(state) or not stat.S_ISDIR(os.lstat(state).st_mode):
            raise InstallerError(
                f"State directory must be a regular directory, not a link or file: {state}",
                EX_USAGE,
            )
    return state


def check_no_links_under(base: Path, rel_posix: str) -> Path:
    """Resolve rel_posix under base while rejecting links/reparse points at every step."""
    parts = rel_posix.split("/")
    cur = base
    if os.path.lexists(cur) and is_reparse_or_link(cur):
        raise InstallerError(f"Refusing link or reparse point: {cur}", EX_DATAERR)
    for part in parts:
        cur = cur / part
        if os.path.lexists(cur) and is_reparse_or_link(cur):
            raise InstallerError(f"Refusing link or reparse point: {cur}", EX_DATAERR)
    return cur


def check_regular_non_hardlinked_file(path: Path, label: str) -> os.stat_result:
    if not os.path.lexists(path):
        raise InstallerError(f"Missing {label}: {path}", EX_DATAERR)
    if is_reparse_or_link(path):
        raise InstallerError(f"Refusing link or reparse point for {label}: {path}", EX_DATAERR)
    st = os.lstat(path)
    if not stat.S_ISREG(st.st_mode):
        raise InstallerError(f"Expected regular file for {label}: {path}", EX_DATAERR)
    if st.st_nlink > 1:
        raise InstallerError(
            f"Refusing hard-linked file (st_nlink={st.st_nlink}) for {label}: {path}",
            EX_DATAERR,
        )
    return st


def validate_safe_relpath(rel_posix: str, label: str = "archive entry") -> tuple[str, ...]:
    """Validate a POSIX-style relative path for safety on Windows filesystems."""
    if not isinstance(rel_posix, str) or not rel_posix:
        raise InstallerError(f"Empty {label} path.", EX_DATAERR)
    if "\\" in rel_posix:
        raise InstallerError(
            f"Backslash is not permitted in {label}: {rel_posix!r}", EX_DATAERR
        )
    if rel_posix.startswith("/") or rel_posix.endswith("/"):
        raise InstallerError(f"Invalid leading/trailing slash in {label}: {rel_posix!r}", EX_DATAERR)
    if "\x00" in rel_posix or any(ord(ch) < 32 for ch in rel_posix):
        raise InstallerError(f"Control character in {label}: {rel_posix!r}", EX_DATAERR)
    if ":" in rel_posix:
        raise InstallerError(f"Colon/drive/ADS is not permitted in {label}: {rel_posix!r}", EX_DATAERR)

    parts = tuple(rel_posix.split("/"))
    for segment in parts:
        if not segment or segment in (".", ".."):
            raise InstallerError(f"Unsafe path segment in {label}: {rel_posix!r}", EX_DATAERR)
        if segment.endswith((".", " ")):
            raise InstallerError(
                f"Trailing dot or space is not permitted on Windows in {label}: {rel_posix!r}",
                EX_DATAERR,
            )
        stem = segment.split(".", 1)[0].upper()
        if stem in WINDOWS_RESERVED_NAMES:
            raise InstallerError(
                f"Windows reserved device name in {label}: {rel_posix!r}", EX_DATAERR
            )
    return parts


def validate_payload_path(rel: str) -> None:
    """An archive or manifest cannot claim state, installer metadata or other apps."""
    if rel not in REQUIRED_PACKAGE_FILES and rel not in ("SHA256SUMS", "scripts/update_windows.py", "bin/namedrop-rex.exe") and not re.fullmatch(
        r"docs/[a-zA-Z0-9_-]+\.md", rel
    ):
        raise InstallerError(f"Unexpected Namedrop payload path: {rel!r}", EX_DATAERR)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def validate_runtime_contract(data: object, label: str = "runtime.json") -> dict:
    if not isinstance(data, dict):
        raise InstallerError(f"{label} must be a JSON object.", EX_DATAERR)
    if (
        type(data.get("runtime_protocol")) is not int
        or data["runtime_protocol"] != 1
        or type(data.get("live_upgrade_epoch")) is not int
        or data["live_upgrade_epoch"] <= 0
        or type(data.get("state_schema")) is not int
        or data["state_schema"] <= 0
        or not isinstance(data.get("collaboration_protocol"), str)
        or not data["collaboration_protocol"]
    ):
        raise InstallerError(f"Invalid runtime contract in {label}.", EX_DATAERR)
    command_gate = data.get("command_gate", 0)
    migrate_from = data.get("live_migrate_from", [])
    if (
        type(command_gate) is not int
        or command_gate not in (0, 1)
        or not isinstance(migrate_from, list)
        or not all(
            type(schema) is int and 0 < schema < data["state_schema"]
            for schema in migrate_from
        )
    ):
        raise InstallerError(
            f"Invalid live migration declaration in {label}.", EX_DATAERR
        )
    return data


def validate_pe_x86_64(binary: Path) -> None:
    """Verify binary is a valid 64-bit x86_64 Windows PE32+ executable."""
    if not os.path.lexists(binary) or is_reparse_or_link(binary):
        raise InstallerError(f"Invalid executable path: {binary}", EX_DATAERR)
    st = os.lstat(binary)
    if not stat.S_ISREG(st.st_mode) or st.st_size < 64:
        raise InstallerError(
            f"Executable is not a valid PE32+ binary for {TARGET}: {binary}", EX_DATAERR
        )
    try:
        with binary.open("rb") as stream:
            dos = stream.read(64)
            if len(dos) < 64 or dos[:2] != b"MZ":
                raise InstallerError(
                    f"Executable is missing Windows MZ header: {binary}", EX_DATAERR
                )
            pe_offset = struct.unpack_from("<I", dos, 0x3C)[0]
            if pe_offset < 64 or pe_offset + 26 > st.st_size:
                raise InstallerError(
                    f"Executable has invalid PE header offset: {binary}", EX_DATAERR
                )
            stream.seek(pe_offset)
            header = stream.read(26)
    except OSError as error:
        raise InstallerError(f"Could not read executable {binary}: {error}", EX_DATAERR) from error

    if len(header) < 26 or header[:4] != b"PE\x00\x00":
        raise InstallerError(f"Executable is missing PE signature: {binary}", EX_DATAERR)
    machine, _, _, _, _, opt_size, characteristics = struct.unpack_from("<HHIIIHH", header, 4)
    opt_magic = struct.unpack_from("<H", header, 24)[0]
    if machine != IMAGE_FILE_MACHINE_AMD64:
        raise InstallerError(
            f"Executable architecture 0x{machine:04x} is not x86_64 (0x8664).", EX_DATAERR
        )
    if opt_size < 2 or opt_magic != PE32_PLUS_MAGIC:
        raise InstallerError(
            f"Executable optional header 0x{opt_magic:04x} is not PE32+ (0x020b).", EX_DATAERR
        )
    if not (characteristics & IMAGE_FILE_EXECUTABLE_IMAGE) or (characteristics & IMAGE_FILE_DLL):
        raise InstallerError(
            f"Executable characteristics 0x{characteristics:04x} do not match a standalone EXE.",
            EX_DATAERR,
        )


def verify_manifest_toml(manifest_path: Path, expected_version: str) -> None:
    try:
        parsed = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise InstallerError(f"Invalid herdr-plugin.toml: {error}", EX_DATAERR) from error
    if parsed.get("version") != expected_version:
        raise InstallerError(
            f"herdr-plugin.toml version {parsed.get('version')!r} != {expected_version!r}.",
            EX_DATAERR,
        )
    if parsed.get("platforms") != ["windows"]:
        raise InstallerError(
            f"herdr-plugin.toml must declare platforms = ['windows'], got {parsed.get('platforms')!r}.",
            EX_DATAERR,
        )
    if "build" in parsed:
        raise InstallerError(
            "Release herdr-plugin.toml must not contain a [[build]] entry.", EX_DATAERR
        )
    for kind in ("startup", "actions", "events", "panes"):
        entries = parsed.get(kind)
        if not isinstance(entries, list) or not entries:
            raise InstallerError(
                f"Release herdr-plugin.toml is missing [[{kind}]] entries.", EX_DATAERR
            )
        for entry in entries:
            if not isinstance(entry, dict) or "platforms" in entry:
                raise InstallerError(
                    f"Invalid entry in [[{kind}]] of release herdr-plugin.toml.", EX_DATAERR
                )
            command = entry.get("command")
            # Herdr's PTY rebuilds PATH and may lose the server's Python.
            if kind == "panes" and entry.get("placement") == "tab":
                valid = any(entry.get("id") == mode + "-windows"
                            and command == ["./bin/namedrop.exe", "--windows-tab", mode]
                            for mode in ("setup", "update"))
            elif kind == "panes":
                valid = command in [
                    ["./bin/namedrop.exe", "ui", "run", *mode]
                    for mode in ([], ["manage"], ["doctor"], ["status"], ["tour"])
                ]
            else:
                valid = (isinstance(command, list) and len(command) >= 3
                         and command[0] in ("python", "./python/python.exe")
                         and command[1] == "./scripts/run.py")
            if not valid:
                raise InstallerError(
                    f"Unexpected command in [[{kind}]] of release herdr-plugin.toml: {command!r}",
                    EX_DATAERR,
                )


def parse_sha256sums(path: Path) -> dict[str, str]:
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as error:
        raise InstallerError(f"Could not read SHA256SUMS: {error}", EX_DATAERR) from error
    entries: dict[str, str] = {}
    seen_lower: set[str] = set()
    for line_no, raw_line in enumerate(text.splitlines(), start=1):
        if not raw_line:
            continue
        match = SHA256_LINE_RE.fullmatch(raw_line)
        if not match:
            raise InstallerError(
                f"Malformed line {line_no} in SHA256SUMS.", EX_DATAERR
            )
        digest, rel = match.group(1), match.group(2)
        validate_safe_relpath(rel, "SHA256SUMS entry")
        if rel == "SHA256SUMS":
            raise InstallerError("SHA256SUMS must not list itself.", EX_DATAERR)
        lowered = rel.lower()
        if lowered in seen_lower:
            raise InstallerError(f"Duplicate path in SHA256SUMS: {rel}", EX_DATAERR)
        seen_lower.add(lowered)
        entries[rel] = digest
    if not entries:
        raise InstallerError("SHA256SUMS is empty.", EX_DATAERR)
    return entries


def verify_archive_checksum(
    archive_path: Path, checksum_path: Path | None, *, require_checksum: bool
) -> str:
    """Compute archive SHA-256 and verify against explicit or sidecar .sha256 file."""
    actual = sha256_file(archive_path)
    chosen: Path | None = None
    if checksum_path is not None:
        chosen = validate_local_path(
            checksum_path, label="checksum file (--checksum)", must_exist=True, exit_code=EX_DATAERR
        )
    else:
        sidecar = Path(str(archive_path) + ".sha256")
        if os.path.lexists(sidecar):
            chosen = validate_local_path(
                sidecar, label="sidecar checksum file", must_exist=True, exit_code=EX_DATAERR
            )
        elif require_checksum:
            raise InstallerError(
                f"Required checksum file not found: {sidecar}", EX_DATAERR
            )

    if chosen is not None:
        if is_reparse_or_link(chosen) or not stat.S_ISREG(os.lstat(chosen).st_mode):
            raise InstallerError(f"Checksum path is not a regular file: {chosen}", EX_DATAERR)
        try:
            lines = [line for line in chosen.read_text(encoding="utf-8").splitlines() if line.strip()]
        except (OSError, UnicodeDecodeError) as error:
            raise InstallerError(f"Could not read checksum file {chosen}: {error}", EX_DATAERR) from error
        if len(lines) != 1:
            raise InstallerError(f"Malformed checksum file {chosen}: expected 1 line.", EX_DATAERR)
        match = SHA256_LINE_RE.fullmatch(lines[0])
        if not match:
            raise InstallerError(f"Malformed checksum line in {chosen}.", EX_DATAERR)
        expected_digest, expected_name = match.group(1), match.group(2)
        if expected_name != archive_path.name:
            raise InstallerError(
                f"Checksum file {chosen} names {expected_name!r}, not {archive_path.name!r}.",
                EX_DATAERR,
            )
        if actual != expected_digest:
            raise InstallerError(
                f"Archive SHA-256 mismatch for {archive_path.name}: expected {expected_digest}, got {actual}.",
                EX_DATAERR,
            )
    return actual


def extract_and_validate_archive(
    archive_path: Path,
    extract_root: Path,
    *,
    checksum_path: Path | None = None,
    require_checksum: bool = False,
) -> dict:
    """Safely validate and extract a Windows release zip archive into extract_root."""
    archive_path = validate_local_path(
        archive_path, label="archive (--archive)", must_exist=True, exit_code=EX_DATAERR
    )
    if is_reparse_or_link(archive_path) or not stat.S_ISREG(os.lstat(archive_path).st_mode):
        raise InstallerError(f"Archive is not a regular file: {archive_path}", EX_DATAERR)

    archive_sha256 = verify_archive_checksum(
        archive_path, checksum_path, require_checksum=require_checksum
    )

    try:
        zf = zipfile.ZipFile(archive_path, "r")
    except (zipfile.BadZipFile, OSError, ValueError) as error:
        raise InstallerError(f"Malformed zip archive {archive_path}: {error}", EX_DATAERR) from error

    with zf:
        infos = zf.infolist()
        if not infos:
            raise InstallerError("Malformed archive: zip contains no entries.", EX_DATAERR)
        if len(infos) > MAX_ARCHIVE_ENTRIES:
            raise InstallerError(
                f"Malformed archive: too many entries ({len(infos)} > {MAX_ARCHIVE_ENTRIES}).",
                EX_DATAERR,
            )

        root_dir_name: str | None = None
        version: str | None = None
        seen_paths_lower: set[str] = set()
        file_infos: list[tuple[zipfile.ZipInfo, str]] = []

        for info in infos:
            raw_name = info.filename
            if info.flag_bits & 0x1:
                raise InstallerError(
                    f"Malformed archive: encrypted entry is not supported ({raw_name!r}).",
                    EX_DATAERR,
                )
            if "\\" in raw_name:
                raise InstallerError(
                    f"Malformed archive: backslash in zip entry ({raw_name!r}).", EX_DATAERR
                )
            if info.external_attr & FILE_ATTRIBUTE_REPARSE_POINT:
                raise InstallerError(
                    f"Malformed archive: reparse-point attribute set on zip entry ({raw_name!r}).",
                    EX_DATAERR,
                )
            unix_mode = (info.external_attr >> 16) & 0xFFFF
            file_type = unix_mode & 0o170000
            if file_type != 0 and file_type not in (0o100000, 0o040000):
                raise InstallerError(
                    f"Malformed archive: non-regular/symlink entry refused ({raw_name!r}, mode=0o{unix_mode:o}).",
                    EX_DATAERR,
                )

            is_dir_entry = raw_name.endswith("/")
            stripped = raw_name[:-1] if is_dir_entry else raw_name
            parts = validate_safe_relpath(stripped, "zip entry")

            top = parts[0]
            if root_dir_name is None:
                match = ARCHIVE_ROOT_RE.fullmatch(top)
                if not match:
                    raise InstallerError(
                        f"Malformed archive: unexpected top-level directory {top!r} "
                        f"(expected namedrop-<version>-{TARGET}).",
                        EX_DATAERR,
                    )
                root_dir_name = top
                version = match.group(1)
            elif top != root_dir_name:
                raise InstallerError(
                    f"Malformed archive: multiple top-level entries ({root_dir_name!r} and {top!r}).",
                    EX_DATAERR,
                )

            if is_dir_entry:
                if info.file_size != 0:
                    raise InstallerError(
                        f"Malformed archive: directory entry has non-zero payload ({raw_name!r}).",
                        EX_DATAERR,
                    )
                continue

            if file_type == 0o040000:
                raise InstallerError(
                    f"Malformed archive: directory mode on file entry ({raw_name!r}).",
                    EX_DATAERR,
                )
            if len(parts) < 2:
                raise InstallerError(
                    f"Malformed archive: file at archive root ({raw_name!r}).", EX_DATAERR
                )

            rel_posix = "/".join(parts[1:])
            validate_payload_path(rel_posix)
            lowered = rel_posix.lower()
            if lowered in seen_paths_lower:
                raise InstallerError(
                    f"Malformed archive: duplicate or case-colliding entry ({rel_posix!r}).",
                    EX_DATAERR,
                )
            seen_paths_lower.add(lowered)
            file_infos.append((info, rel_posix))

        if not file_infos or root_dir_name is None or version is None:
            raise InstallerError("Malformed archive: contains no package files.", EX_DATAERR)

        package_dir = extract_root / root_dir_name
        package_dir.mkdir(parents=True, exist_ok=False)

        total_bytes = 0
        extracted_files: dict[str, dict[str, object]] = {}

        for info, rel_posix in file_infos:
            dest_file = package_dir.joinpath(*rel_posix.split("/"))
            dest_file.parent.mkdir(parents=True, exist_ok=True)
            digest = hashlib.sha256()
            written = 0
            try:
                with zf.open(info, "r") as src_stream, dest_file.open("xb") as dst_stream:
                    while True:
                        chunk = src_stream.read(1024 * 1024)
                        if not chunk:
                            break
                        written += len(chunk)
                        total_bytes += len(chunk)
                        if written > MAX_SINGLE_FILE_BYTES:
                            raise InstallerError(
                                f"Malformed archive: entry {rel_posix!r} exceeds single-file size limit.",
                                EX_DATAERR,
                            )
                        if total_bytes > MAX_TOTAL_EXTRACT_BYTES:
                            raise InstallerError(
                                "Malformed archive: total uncompressed size exceeds safety limit.",
                                EX_DATAERR,
                            )
                        digest.update(chunk)
                        dst_stream.write(chunk)
            except InstallerError:
                raise
            except (zipfile.BadZipFile, OSError, EOFError, RuntimeError, ValueError) as error:
                raise InstallerError(
                    f"Malformed archive: failed to extract {rel_posix!r}: {error}",
                    EX_DATAERR,
                ) from error

            extracted_files[rel_posix] = {
                "sha256": digest.hexdigest(),
                "size": written,
            }

    # Verify SHA256SUMS completeness and integrity.
    if "SHA256SUMS" not in extracted_files:
        raise InstallerError("Malformed archive: missing SHA256SUMS.", EX_DATAERR)
    expected_sums = parse_sha256sums(package_dir / "SHA256SUMS")
    non_sum_files = {k: v for k, v in extracted_files.items() if k != "SHA256SUMS"}

    missing_from_archive = sorted(set(expected_sums) - set(non_sum_files))
    if missing_from_archive:
        raise InstallerError(
            f"Malformed archive: SHA256SUMS lists missing files: {', '.join(missing_from_archive)}",
            EX_DATAERR,
        )
    unlisted_files = sorted(set(non_sum_files) - set(expected_sums))
    if unlisted_files:
        raise InstallerError(
            f"Malformed archive: archive ships unlisted files absent from SHA256SUMS: {', '.join(unlisted_files)}",
            EX_DATAERR,
        )
    for rel_posix, expected_digest in expected_sums.items():
        actual_digest = non_sum_files[rel_posix]["sha256"]
        if actual_digest != expected_digest:
            raise InstallerError(
                f"Malformed archive: SHA-256 mismatch for {rel_posix} "
                f"(expected {expected_digest}, got {actual_digest}).",
                EX_DATAERR,
            )

    for required in (*REQUIRED_PACKAGE_FILES, "scripts/update_windows.py"):
        if required not in non_sum_files:
            raise InstallerError(
                f"Malformed archive: missing required release file {required}.", EX_DATAERR
            )

    # Inspect data only. The builder tests the executable before distribution.
    try:
        runtime_contract = validate_runtime_contract(
            json.loads((package_dir / "runtime.json").read_text(encoding="utf-8")),
            "runtime.json",
        )
    except (OSError, UnicodeDecodeError, ValueError) as error:
        raise InstallerError(f"Invalid runtime.json in archive: {error}", EX_DATAERR) from error

    verify_manifest_toml(package_dir / "herdr-plugin.toml", version)
    validate_pe_x86_64(package_dir / "bin/namedrop.exe")
    if "bin/namedrop-rex.exe" in extracted_files:
        validate_pe_x86_64(package_dir / "bin/namedrop-rex.exe")

    return {
        "version": version,
        "target": TARGET,
        "root_name": root_dir_name,
        "package_dir": package_dir,
        "archive_sha256": archive_sha256,
        "binary_sha256": extracted_files["bin/namedrop.exe"]["sha256"],
        "runtime": runtime_contract,
        "files": extracted_files,
    }


def _managed_dirs_for(files: dict[str, dict[str, object]]) -> list[str]:
    dirs: set[str] = set()
    for rel_posix in files:
        parts = rel_posix.split("/")
        for depth in range(1, len(parts)):
            dirs.add("/".join(parts[:depth]))
    return sorted(dirs)


def _read_install_manifest(dest: Path) -> dict:
    manifest_path = dest / MANIFEST_FILENAME
    check_regular_non_hardlinked_file(manifest_path, MANIFEST_FILENAME)
    try:
        data = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, ValueError) as error:
        raise InstallerError(
            f"Corrupt installation manifest {manifest_path}: {error}", EX_DATAERR
        ) from error
    if not isinstance(data, dict):
        raise InstallerError(f"Invalid installation manifest {manifest_path}.", EX_DATAERR)
    if (
        data.get("format_version") != INSTALL_FORMAT_VERSION
        or data.get("product") != "namedrop"
        or data.get("target") != TARGET
        or not isinstance(data.get("version"), str)
        or not data["version"]
        or not isinstance(data.get("files"), dict)
        or not data["files"]
    ):
        raise InstallerError(
            f"Unsupported or invalid installation manifest in {manifest_path}.", EX_DATAERR
        )
    if not set(REQUIRED_PACKAGE_FILES).issubset(data["files"]) or "SHA256SUMS" not in data["files"]:
        raise InstallerError("Incomplete Namedrop install manifest.", EX_DATAERR)
    if data.get("managed_dirs") != _managed_dirs_for(data["files"]):
        raise InstallerError("Unexpected managed directories in install manifest.", EX_DATAERR)
    for rel, meta in data["files"].items():
        validate_safe_relpath(rel, "install manifest file entry")
        validate_payload_path(rel)
        if (
            not isinstance(meta, dict)
            or not isinstance(meta.get("sha256"), str)
            or not re.fullmatch(r"[0-9a-f]{64}", meta["sha256"])
            or type(meta.get("size")) is not int
            or meta["size"] < 0
        ):
            raise InstallerError(
                f"Invalid file metadata for {rel!r} in {manifest_path}.", EX_DATAERR
            )
    validate_runtime_contract(data.get("runtime"), f"{MANIFEST_FILENAME}:runtime")
    return data


def _write_json_atomic(path: Path, payload: dict) -> None:
    if os.path.lexists(path) and is_reparse_or_link(path):
        raise InstallerError(f"Refusing link or reparse point: {path}", EX_DATAERR)
    tmp = path.parent / f".{path.name}.tmp.{os.getpid()}.{uuid.uuid4().hex[:8]}"
    data = (json.dumps(payload, indent=2, sort_keys=True) + "\n").encode("utf-8")
    try:
        with tmp.open("xb") as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(tmp, path)
    finally:
        tmp.unlink(missing_ok=True)


@contextlib.contextmanager
def install_lock(dest: Path, timeout: float = 5.0):
    """Acquire an exclusive Windows file lock on <dest>/.namedrop-install.lock."""
    lock_path = dest / LOCK_FILENAME
    if os.path.lexists(lock_path):
        check_regular_non_hardlinked_file(lock_path, LOCK_FILENAME)
    fd = os.open(lock_path, os.O_CREAT | os.O_RDWR)
    locked = False
    try:
        if is_reparse_or_link(lock_path):
            raise InstallerError(f"Refusing link or reparse point lock: {lock_path}", EX_DATAERR)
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
                    raise InstallerError(
                        f"Another Namedrop installer operation is currently holding {lock_path}.",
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


def _cleanup_retired_executables(dest: Path) -> None:
    bin_dir = dest / "bin"
    if not os.path.lexists(bin_dir) or is_reparse_or_link(bin_dir):
        return
    if not stat.S_ISDIR(os.lstat(bin_dir).st_mode):
        return
    for entry in bin_dir.iterdir():
        if RETIRED_EXE_RE.fullmatch(entry.name) and not is_reparse_or_link(entry):
            with contextlib.suppress(OSError):
                entry.unlink()


def _check_state_schema_compatible(state_dir: Path, incoming_contract: dict) -> None:
    """Read-only compatibility check against an existing state/namedrop.sqlite3."""
    db_path = state_dir / "namedrop.sqlite3"
    if not os.path.lexists(db_path):
        return
    check_regular_non_hardlinked_file(db_path, "state database")
    try:
        with contextlib.closing(
            sqlite3.connect(db_path.as_uri() + "?mode=ro", uri=True, timeout=2)
        ) as conn:
            row = conn.execute("PRAGMA user_version").fetchone()
    except sqlite3.Error:
        # Leave non-SQLite or locked user state untouched; do not corrupt it.
        return
    if not row:
        return
    current_schema = row[0]
    incoming_schema = incoming_contract["state_schema"]
    if current_schema > incoming_schema:
        raise InstallerError(
            f"Refusing to install runtime with state_schema {incoming_schema} over newer "
            f"existing user state schema {current_schema} in {db_path}.",
            EX_DATAERR,
        )


def _ensure_dir_no_links(base: Path, rel_parts: tuple[str, ...], created_dirs: list[Path]) -> None:
    cur = base
    for part in rel_parts:
        cur = cur / part
        if os.path.lexists(cur):
            if is_reparse_or_link(cur):
                raise InstallerError(f"Refusing link or reparse point directory: {cur}", EX_DATAERR)
            if not stat.S_ISDIR(os.lstat(cur).st_mode):
                raise InstallerError(
                    f"Expected directory but found non-directory: {cur}", EX_DATAERR
                )
        else:
            cur.mkdir()
            created_dirs.append(cur)


def _cleanup_backup_dir(backup_dir: Path, dest: Path) -> list[str]:
    """Delete backup_dir; retire any still-running namedrop.exe aside cleanly."""
    retired: list[str] = []
    if not backup_dir.exists():
        return retired
    try:
        shutil.rmtree(backup_dir)
        return retired
    except PermissionError:
        pass
    # If an old bin/namedrop.exe is still running, move it aside to bin/.namedrop.retired.*.exe.
    old_exe = backup_dir / "bin" / "namedrop.exe"
    if os.path.lexists(old_exe) and not is_reparse_or_link(old_exe):
        retired_name = f".namedrop.retired.{os.getpid()}.{uuid.uuid4().hex[:8]}.exe"
        retired_path = dest / "bin" / retired_name
        with contextlib.suppress(OSError):
            os.replace(old_exe, retired_path)
            retired.append(f"bin/{retired_name}")
    shutil.rmtree(backup_dir, ignore_errors=True)
    return retired


def install_archive(
    *,
    archive: Path,
    dest: Path,
    checksum: Path | None = None,
    require_checksum: bool = False,
    state_dir: Path | None = None,
    require_existing: bool = False,
    check_host: bool = True,
    _hooks: dict | None = None,
) -> dict:
    """Install or atomically update Namedrop from an offline release zip into an explicit --dest."""
    hooks = _hooks or {}
    if check_host:
        machine = platform.machine().upper()
        if sys.platform != "win32" or machine not in ("AMD64", "X86_64"):
            raise InstallerError(
                f"Namedrop Windows installer runs on Windows x86_64 only; this machine reports "
                f"{platform.system()} {platform.machine()}.",
                EX_UNAVAILABLE,
            )

    dest = validate_dest_path(dest, must_exist=require_existing)
    if state_dir is not None:
        resolved_state: Path | None = validate_state_dir(state_dir, dest)
    else:
        resolved_state = None

    # Validate archive completely in an isolated temp directory BEFORE touching dest.
    with tempfile.TemporaryDirectory(prefix="namedrop-extract-") as temp_extract:
        package = extract_and_validate_archive(
            archive,
            Path(temp_extract),
            checksum_path=checksum,
            require_checksum=require_checksum,
        )

        # Ensure dest exists (remembering whether we created it so rollback removes it cleanly).
        created_dest = False
        had_manifest_before = os.path.lexists(dest / MANIFEST_FILENAME)
        if not os.path.lexists(dest):
            if require_existing:
                raise InstallerError(
                    f"Cannot update: destination does not exist ({dest}).", EX_USAGE
                )
            dest.mkdir(parents=True, exist_ok=False)
            created_dest = True

        try:
            with install_lock(dest):
                tx_path = dest / TX_FILENAME
                if os.path.lexists(tx_path):
                    raise InstallerError(
                        f"Found unfinished transaction marker {tx_path}. "
                        "Inspect the installation before retrying.",
                        EX_DATAERR,
                    )

                manifest_path = dest / MANIFEST_FILENAME
                existing_manifest: dict | None = None
                if os.path.lexists(manifest_path):
                    existing_manifest = _read_install_manifest(dest)
                elif require_existing:
                    raise InstallerError(
                        f"Cannot update: {dest} is not an existing Namedrop installation "
                        f"(missing {MANIFEST_FILENAME}).",
                        EX_DATAERR,
                    )

                if resolved_state is None:
                    if existing_manifest and isinstance(existing_manifest.get("state_dir"), str):
                        resolved_state = validate_state_dir(existing_manifest["state_dir"], dest)
                    else:
                        resolved_state = validate_state_dir(dest / "state", dest)

                _check_state_schema_compatible(resolved_state, package["runtime"])

                previous_files: dict[str, dict[str, object]] = (
                    dict(existing_manifest["files"]) if existing_manifest else {}
                )
                incoming_files: dict[str, dict[str, object]] = package["files"]
                previous_keys_lower = {k.lower(): k for k in previous_files}

                # Pre-flight collision & reparse checks on EVERY target and previously-managed path.
                for rel_posix in sorted(incoming_files):
                    target_path = check_no_links_under(dest, rel_posix)
                    if os.path.lexists(target_path):
                        if rel_posix.lower() not in previous_keys_lower:
                            raise InstallerError(
                                f"Refusing to overwrite unrelated existing path: {target_path}. "
                                "Choose a clean isolated --dest or move the unrelated file.",
                                EX_DATAERR,
                            )
                        check_regular_non_hardlinked_file(target_path, rel_posix)

                for rel_posix in sorted(previous_files):
                    prev_path = check_no_links_under(dest, rel_posix)
                    if os.path.lexists(prev_path):
                        check_regular_non_hardlinked_file(prev_path, rel_posix)
                        if sha256_file(prev_path) != previous_files[rel_posix]["sha256"]:
                            raise InstallerError(
                                f"Refusing to replace modified file: {prev_path}", EX_DATAERR
                            )

                _cleanup_retired_executables(dest)

                # Stage all validated payload files onto the same volume as dest.
                run_id = f"{os.getpid()}.{uuid.uuid4().hex[:10]}"
                stage_dir = dest / f".namedrop-stage.{run_id}"
                backup_dir = dest / f".namedrop-backup.{run_id}"
                stage_dir.mkdir(parents=False, exist_ok=False)
                backup_dir.mkdir(parents=False, exist_ok=False)

                placed_files: list[str] = []
                moved_to_backup: list[tuple[str, Path]] = []
                created_dirs: list[Path] = []
                committed = False

                try:
                    package_dir: Path = package["package_dir"]
                    for rel_posix in sorted(incoming_files):
                        src = package_dir.joinpath(*rel_posix.split("/"))
                        dst = stage_dir.joinpath(*rel_posix.split("/"))
                        dst.parent.mkdir(parents=True, exist_ok=True)
                        shutil.copyfile(src, dst)
                        if sha256_file(dst) != incoming_files[rel_posix]["sha256"]:
                            raise InstallerError(
                                f"Staging checksum mismatch for {rel_posix}.", EX_DATAERR
                            )

                    if "after_stage" in hooks:
                        hooks["after_stage"](dest, stage_dir, backup_dir)

                    _write_json_atomic(
                        tx_path,
                        {
                            "phase": "applying",
                            "run_id": run_id,
                            "previous_version": existing_manifest["version"] if existing_manifest else None,
                            "incoming_version": package["version"],
                        },
                    )

                    # Step 1: Move every existing managed file to backup_dir (same-volume rename).
                    for rel_posix in sorted(previous_files):
                        existing_path = dest.joinpath(*rel_posix.split("/"))
                        if os.path.lexists(existing_path):
                            bkp_path = backup_dir.joinpath(*rel_posix.split("/"))
                            bkp_path.parent.mkdir(parents=True, exist_ok=True)
                            os.replace(existing_path, bkp_path)
                            moved_to_backup.append((rel_posix, bkp_path))

                    # Step 2: Move every staged incoming file into dest.
                    for idx, rel_posix in enumerate(sorted(incoming_files)):
                        parts = tuple(rel_posix.split("/"))
                        if len(parts) > 1:
                            _ensure_dir_no_links(dest, parts[:-1], created_dirs)
                        staged_file = stage_dir.joinpath(*parts)
                        target_file = dest.joinpath(*parts)
                        if "before_place_file" in hooks:
                            hooks["before_place_file"](idx, rel_posix, target_file)
                        os.replace(staged_file, target_file)
                        placed_files.append(rel_posix)

                    # Step 3: Post-placement verification BEFORE committing manifest.
                    for rel_posix, meta in sorted(incoming_files.items()):
                        target_file = check_no_links_under(dest, rel_posix)
                        st = check_regular_non_hardlinked_file(target_file, rel_posix)
                        if st.st_size != meta["size"] or sha256_file(target_file) != meta["sha256"]:
                            raise InstallerError(
                                f"Post-placement integrity check failed for {rel_posix}.",
                                EX_DATAERR,
                            )

                    if "before_verify" in hooks:
                        hooks["before_verify"](dest)

                    validate_pe_x86_64(dest / "bin/namedrop.exe")

                    # Step 4: Prepare state directory without touching any existing files inside it.
                    if not os.path.lexists(resolved_state):
                        resolved_state.mkdir(parents=True, exist_ok=True)

                    # Step 5: Atomic commit point - write .namedrop-install.json last!
                    new_manifest = {
                        "format_version": INSTALL_FORMAT_VERSION,
                        "product": "namedrop",
                        "target": TARGET,
                        "version": package["version"],
                        "archive_sha256": package["archive_sha256"],
                        "binary_sha256": package["binary_sha256"],
                        "runtime": package["runtime"],
                        "state_dir": str(resolved_state),
                        "installed_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                        "files": incoming_files,
                        "managed_dirs": _managed_dirs_for(incoming_files),
                        "retired_files": [],
                    }
                    if "before_commit" in hooks:
                        hooks["before_commit"](dest, new_manifest)

                    _write_json_atomic(manifest_path, new_manifest)
                    committed = True
                except BaseException as exc:
                    if not committed:
                        # Rollback every placed file, restore every backed-up file.
                        rollback_errors: list[str] = []
                        for rel_posix in reversed(placed_files):
                            target_file = dest.joinpath(*rel_posix.split("/"))
                            try:
                                if os.path.lexists(target_file):
                                    os.replace(
                                        target_file,
                                        stage_dir / f"rollback-{uuid.uuid4().hex[:8]}",
                                    )
                            except OSError as rb_err:
                                rollback_errors.append(f"remove {rel_posix}: {rb_err}")

                        for rel_posix, bkp_path in reversed(moved_to_backup):
                            target_file = dest.joinpath(*rel_posix.split("/"))
                            try:
                                target_file.parent.mkdir(parents=True, exist_ok=True)
                                os.replace(bkp_path, target_file)
                            except OSError as rb_err:
                                rollback_errors.append(f"restore {rel_posix}: {rb_err}")

                        for directory in reversed(created_dirs):
                            with contextlib.suppress(OSError):
                                directory.rmdir()

                        tx_path.unlink(missing_ok=True)
                        shutil.rmtree(stage_dir, ignore_errors=True)
                        shutil.rmtree(backup_dir, ignore_errors=True)
                        if rollback_errors:
                            raise InstallerError(
                                f"Update failed ({exc}) and rollback encountered errors: "
                                + "; ".join(rollback_errors),
                                EX_DATAERR,
                            ) from exc
                    raise
                finally:
                    if committed:
                        tx_path.unlink(missing_ok=True)
                        shutil.rmtree(stage_dir, ignore_errors=True)
                        retired = _cleanup_backup_dir(backup_dir, dest)
                        if retired:
                            new_manifest["retired_files"] = retired
                            with contextlib.suppress(OSError, InstallerError):
                                _write_json_atomic(manifest_path, new_manifest)

                # Prune any previously managed directories that became empty (e.g. removed subdir).
                if existing_manifest:
                    old_dirs = set(existing_manifest.get("managed_dirs", []))
                    new_dirs = set(new_manifest["managed_dirs"])
                    for rel_dir in sorted(old_dirs - new_dirs, key=lambda d: d.count("/"), reverse=True):
                        candidate = dest.joinpath(*rel_dir.split("/"))
                        if os.path.lexists(candidate) and not is_reparse_or_link(candidate):
                            with contextlib.suppress(OSError):
                                candidate.rmdir()

                operation = "update" if existing_manifest else "install"
                return {
                    "status": "ok",
                    "operation": operation,
                    "dest": str(dest),
                    "version": package["version"],
                    "previous_version": existing_manifest["version"] if existing_manifest else None,
                    "executable": str(dest / "bin" / "namedrop.exe"),
                    "launcher": str(dest / "scripts" / "run.py"),
                    "state_dir": str(resolved_state),
                    "managed_file_count": len(incoming_files),
                    "archive_sha256": package["archive_sha256"],
                }
        except BaseException:
            if not had_manifest_before and not os.path.lexists(dest / MANIFEST_FILENAME):
                # Refused or failed fresh install: leave no lock file behind.
                with contextlib.suppress(OSError):
                    (dest / LOCK_FILENAME).unlink(missing_ok=True)
            if created_dest:
                # Fresh install failed before commit: clean up empty dest dir.
                with contextlib.suppress(OSError):
                    dest.rmdir()
            raise


def validate_installation(*, dest: Path, check_host: bool = True) -> dict:
    """Read-only integrity and runtime validation of an installed Namedrop directory."""
    if check_host:
        machine = platform.machine().upper()
        if sys.platform != "win32" or machine not in ("AMD64", "X86_64"):
            raise InstallerError(
                f"Namedrop Windows validation runs on Windows x86_64 only; this machine reports "
                f"{platform.system()} {platform.machine()}.",
                EX_UNAVAILABLE,
            )

    dest = validate_dest_path(dest, must_exist=True)
    if os.path.lexists(dest / TX_FILENAME):
        raise InstallerError(
            f"Found unfinished transaction marker {dest / TX_FILENAME}.", EX_DATAERR
        )

    manifest = _read_install_manifest(dest)
    files: dict[str, dict[str, object]] = manifest["files"]

    for required in (*REQUIRED_PACKAGE_FILES, "SHA256SUMS"):
        if required not in files:
            raise InstallerError(
                f"Installation manifest is missing required managed file {required}.",
                EX_DATAERR,
            )

    for rel_posix, meta in sorted(files.items()):
        path = check_no_links_under(dest, rel_posix)
        st = check_regular_non_hardlinked_file(path, rel_posix)
        if st.st_size != meta["size"]:
            raise InstallerError(
                f"Size mismatch for {rel_posix}: expected {meta['size']}, got {st.st_size}.",
                EX_DATAERR,
            )
        actual_sha = sha256_file(path)
        if actual_sha != meta["sha256"]:
            raise InstallerError(
                f"SHA-256 mismatch for {rel_posix}: expected {meta['sha256']}, got {actual_sha}.",
                EX_DATAERR,
            )

    # Cross-check installed SHA256SUMS against manifest files.
    sums = parse_sha256sums(dest / "SHA256SUMS")
    non_sum_manifest = {k: v["sha256"] for k, v in files.items() if k != "SHA256SUMS"}
    if sums != non_sum_manifest:
        raise InstallerError(
            "Installed SHA256SUMS does not match .namedrop-install.json.", EX_DATAERR
        )

    runtime_contract = validate_runtime_contract(
        json.loads((dest / "runtime.json").read_text(encoding="utf-8")), "runtime.json"
    )
    if runtime_contract != manifest["runtime"]:
        raise InstallerError(
            "Installed runtime.json disagrees with .namedrop-install.json.", EX_DATAERR
        )

    verify_manifest_toml(dest / "herdr-plugin.toml", manifest["version"])
    validate_pe_x86_64(dest / "bin/namedrop.exe")

    state_dir_str = manifest.get("state_dir")
    state_exists = False
    if isinstance(state_dir_str, str) and state_dir_str:
        state_path = validate_state_dir(state_dir_str, dest)
        state_exists = state_path.is_dir()

    return {
        "status": "ok",
        "operation": "validate",
        "dest": str(dest),
        "version": manifest["version"],
        "executable": str(dest / "bin" / "namedrop.exe"),
        "state_dir": state_dir_str,
        "state_exists": state_exists,
        "managed_file_count": len(files),
    }


def uninstall_installation(*, dest: Path, force: bool = False) -> dict:
    """Safely uninstall only Namedrop-managed files, protecting unrelated files and user state."""
    dest = validate_dest_path(dest, must_exist=True)
    with install_lock(dest):
        if os.path.lexists(dest / TX_FILENAME):
            raise InstallerError(
                f"Found unfinished transaction marker {dest / TX_FILENAME}; refusing uninstall.",
                EX_DATAERR,
            )
        manifest_path = dest / MANIFEST_FILENAME
        if not os.path.lexists(manifest_path):
            raise InstallerError(
                f"Refusing uninstall: {dest} does not contain {MANIFEST_FILENAME}.",
                EX_DATAERR,
            )

        manifest = _read_install_manifest(dest)
        files: dict[str, dict[str, object]] = manifest["files"]
        managed_dirs: list[str] = list(manifest.get("managed_dirs") or _managed_dirs_for(files))
        state_dir_str = manifest.get("state_dir")

        # Validate EVERY managed path BEFORE unlinking anything (fail-closed!).
        targets_to_remove: list[tuple[str, Path]] = []
        modified_files: list[str] = []
        for rel_posix, meta in sorted(files.items()):
            path = check_no_links_under(dest, rel_posix)
            if not os.path.lexists(path):
                continue
            check_regular_non_hardlinked_file(path, rel_posix)
            if not force and sha256_file(path) != meta["sha256"]:
                modified_files.append(rel_posix)
            targets_to_remove.append((rel_posix, path))

        if modified_files:
            raise InstallerError(
                "Refusing to remove externally modified managed files (pass --force to override): "
                + ", ".join(modified_files),
                EX_DATAERR,
            )

        # Validate managed directories are not links/reparse points before pruning.
        for rel_dir in managed_dirs:
            validate_safe_relpath(rel_dir, "managed directory")
            check_no_links_under(dest, rel_dir)

        # Remove ONLY verified managed files.
        removed_files: list[str] = []
        for rel_posix, path in targets_to_remove:
            path.unlink()
            removed_files.append(rel_posix)

        # Best-effort clean retired executables in bin/ (still rejecting links).
        _cleanup_retired_executables(dest)

        # Remove install manifest.
        manifest_path.unlink()

        # Prune ONLY empty managed directories (deepest first). Any directory
        # containing unrelated files stays untouched because rmdir refuses non-empty dirs.
        removed_dirs: list[str] = []
        for rel_dir in sorted(managed_dirs, key=lambda d: d.count("/"), reverse=True):
            dir_path = dest.joinpath(*rel_dir.split("/"))
            if os.path.lexists(dir_path) and not is_reparse_or_link(dir_path):
                try:
                    dir_path.rmdir()
                    removed_dirs.append(rel_dir)
                except OSError:
                    pass

    # Release lock first, then remove the lock file.
    with contextlib.suppress(OSError):
        (dest / LOCK_FILENAME).unlink(missing_ok=True)

    return {
        "status": "ok",
        "operation": "uninstall",
        "dest": str(dest),
        "version": manifest["version"],
        "removed_files": len(removed_files),
        "removed_dirs": removed_dirs,
        "preserved_state_dir": state_dir_str,
    }


def verify_archive_command(
    *,
    archive: Path,
    checksum: Path | None = None,
    require_checksum: bool = False,
    check_host: bool = True,
) -> dict:
    if check_host:
        machine = platform.machine().upper()
        if sys.platform != "win32" or machine not in ("AMD64", "X86_64"):
            raise InstallerError(
                f"Namedrop Windows archive verification runs on Windows x86_64 only; this machine reports "
                f"{platform.system()} {platform.machine()}.",
                EX_UNAVAILABLE,
            )
    with tempfile.TemporaryDirectory(prefix="namedrop-verify-archive-") as temp_extract:
        package = extract_and_validate_archive(
            archive,
            Path(temp_extract),
            checksum_path=checksum,
            require_checksum=require_checksum,
        )
        return {
            "status": "ok",
            "operation": "verify-archive",
            "archive": str(Path(os.path.abspath(archive))),
            "version": package["version"],
            "target": package["target"],
            "archive_sha256": package["archive_sha256"],
            "binary_sha256": package["binary_sha256"],
            "file_count": len(package["files"]),
        }


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="install_windows.py",
        description=(
            "Offline Windows installer, atomic updater, validator, and safe uninstaller for Namedrop. "
            "Requires an explicit isolated --dest directory and performs no remote network access."
        ),
    )
    sub = parser.add_subparsers(dest="command", required=True)

    for name, help_text in (
        ("install", "Install or atomically update Namedrop into an explicit isolated destination."),
        ("update", "Atomically update an existing Namedrop installation with rollback on errors."),
    ):
        cmd = sub.add_parser(name, help=help_text)
        cmd.add_argument("--archive", required=True, help="Path to local Windows release .zip archive.")
        cmd.add_argument(
            "--dest",
            required=True,
            help="Explicit isolated absolute installation directory (never defaulted).",
        )
        cmd.add_argument(
            "--checksum",
            default=None,
            help="Path to detached .sha256 checksum file (auto-detected beside archive if present).",
        )
        cmd.add_argument(
            "--require-checksum",
            action="store_true",
            help="Fail if no detached .sha256 checksum file is provided or present beside the archive.",
        )
        cmd.add_argument(
            "--state-dir",
            default=None,
            help="Explicit isolated absolute state directory to preserve (default: <dest>\\state).",
        )
        cmd.add_argument("--json", action="store_true", help="Emit JSON output.")

    val = sub.add_parser("validate", help="Safely validate an installed Namedrop directory (read-only).")
    val.add_argument("--dest", required=True, help="Explicit absolute installation directory.")
    val.add_argument("--json", action="store_true", help="Emit JSON output.")

    va = sub.add_parser("verify-archive", help="Verify a local Windows release .zip archive offline.")
    va.add_argument("--archive", required=True, help="Path to local Windows release .zip archive.")
    va.add_argument("--checksum", default=None, help="Path to detached .sha256 checksum file.")
    va.add_argument(
        "--require-checksum",
        action="store_true",
        help="Fail if no detached .sha256 checksum file is present.",
    )
    va.add_argument("--json", action="store_true", help="Emit JSON output.")

    un = sub.add_parser(
        "uninstall",
        help="Safely uninstall Namedrop-managed files while preserving unrelated files and user state.",
    )
    un.add_argument("--dest", required=True, help="Explicit absolute installation directory.")
    un.add_argument(
        "--force",
        action="store_true",
        help="Remove externally modified managed files (still preserves unrelated files and user state).",
    )
    un.add_argument("--json", action="store_true", help="Emit JSON output.")

    return parser


def _print_result(result: dict, as_json: bool) -> None:
    if as_json:
        print(json.dumps(result, indent=2, sort_keys=True))
        return
    op = result["operation"]
    if op in ("install", "update"):
        print(f"Namedrop {result['version']} {op} complete.")
        print(f"  Destination: {result['dest']}")
        print(f"  Executable:  {result['executable']}")
        print(f"  State dir:   {result['state_dir']} (preserved)")
    elif op == "validate":
        print(f"Namedrop {result['version']} installation is valid.")
        print(f"  Destination: {result['dest']}")
        print(f"  Files:       {result['managed_file_count']} verified")
    elif op == "verify-archive":
        print(f"Namedrop {result['version']} release archive is valid.")
        print(f"  Archive:     {result['archive']}")
        print(f"  SHA-256:     {result['archive_sha256']}")
    elif op == "uninstall":
        print(f"Namedrop {result['version']} uninstalled.")
        print(f"  Destination:     {result['dest']}")
        print(f"  Removed files:   {result['removed_files']}")
        if result.get("preserved_state_dir"):
            print(f"  Preserved state: {result['preserved_state_dir']}")


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as exc:
        code = exc.code if isinstance(exc.code, int) else EX_USAGE
        return 0 if code == 0 else EX_USAGE

    try:
        if args.command in ("install", "update"):
            result = install_archive(
                archive=Path(args.archive),
                dest=Path(args.dest),
                checksum=Path(args.checksum) if args.checksum else None,
                require_checksum=args.require_checksum,
                state_dir=Path(args.state_dir) if args.state_dir else None,
                require_existing=(args.command == "update"),
            )
        elif args.command == "validate":
            result = validate_installation(dest=Path(args.dest))
        elif args.command == "verify-archive":
            result = verify_archive_command(
                archive=Path(args.archive),
                checksum=Path(args.checksum) if args.checksum else None,
                require_checksum=args.require_checksum,
            )
        elif args.command == "uninstall":
            result = uninstall_installation(dest=Path(args.dest), force=args.force)
        else:
            raise InstallerError(f"Unknown command: {args.command}", EX_USAGE)
    except InstallerError as error:
        if getattr(args, "json", False):
            print(
                json.dumps(
                    {"status": "error", "error": str(error), "exit_code": error.exit_code},
                    indent=2,
                )
            )
        else:
            print(str(error), file=sys.stderr)
        return error.exit_code
    except OSError as error:
        if getattr(args, "json", False):
            print(json.dumps({"status": "error", "error": str(error), "exit_code": 2}, indent=2))
        else:
            print(f"Namedrop Windows installer error: {error}", file=sys.stderr)
        return 2

    _print_result(result, as_json=bool(getattr(args, "json", False)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
