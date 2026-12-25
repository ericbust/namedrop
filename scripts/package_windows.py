"""Offline Windows release archive builder for Namedrop.

Builds and verifies a self-contained Windows x86_64 release zip archive and its
detached SHA-256 checksum without any network access, mirroring the layout and
exit-code contract of scripts/package-release.sh.
"""

from __future__ import annotations

import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import tomllib
import uuid
import zipfile

sys.dont_write_bytecode = True

TARGET = "x86_64-pc-windows-msvc"
SUPPORTED_TARGETS = (TARGET,)
RELEASE_DOCS = (
    "operations",
    "compatibility",
    "releasing",
    "herdr",
    "herdr-app",
    "rex",
    "rex-reference",
    "channels-testing",
    "windows",
)
ROOT_DOCS = ("README.md", "CHANGELOG.md", "CONTRIBUTING.md", "LICENSE")
RELEASE_SCRIPTS = ("run.py", "install_windows.py", "update_windows.py")

SEMVER_RE = re.compile(
    r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-exp\.(0|[1-9][0-9]*))?$"
)
URL_SCHEME_RE = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*://")

IMAGE_FILE_MACHINE_AMD64 = 0x8664
IMAGE_FILE_EXECUTABLE_IMAGE = 0x0002
IMAGE_FILE_DLL = 0x2000
PE32_PLUS_MAGIC = 0x020B
FILE_ATTRIBUTE_REPARSE_POINT = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x0400)
DRIVE_REMOTE = 4

ZIP_FIXED_DATE_TIME = (2020, 1, 1, 0, 0, 0)

EX_USAGE = 64
EX_DATAERR = 65
EX_UNAVAILABLE = 69
EX_CANTCREAT = 73


class PackageError(Exception):
    def __init__(self, message: str, exit_code: int = EX_DATAERR) -> None:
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
        raise PackageError(
            f"Refusing remote network drive for {label}: {path}", EX_USAGE
        )


def validate_local_path(
    raw: str | os.PathLike[str],
    *,
    label: str,
    must_exist: bool = False,
    exit_code: int = EX_USAGE,
) -> Path:
    """Validate that a user-supplied path is local, non-remote, and free of links/reparse points."""
    text = os.fspath(raw)
    if not isinstance(text, str) or not text or not text.strip():
        raise PackageError(f"Invalid empty {label}.", exit_code)
    if "\x00" in text or any(ord(ch) < 32 for ch in text):
        raise PackageError(f"Invalid control character in {label}: {text!r}", exit_code)
    if URL_SCHEME_RE.match(text):
        raise PackageError(
            f"Remote URLs are not permitted for {label}: {text}", exit_code
        )
    if text.startswith("\\\\") or text.startswith("//"):
        raise PackageError(
            f"UNC, device, or extended paths are not permitted for {label}: {text}",
            exit_code,
        )
    # Reject Windows alternate data streams (colon outside drive prefix).
    tail = text[2:] if len(text) >= 2 and text[1] == ":" and text[0].isalpha() else text
    if ":" in tail:
        raise PackageError(
            f"Alternate data streams or colons are not permitted in {label}: {text}",
            exit_code,
        )

    path = Path(os.path.abspath(text))
    _check_drive_not_remote(path, label)

    # Walk every existing ancestor from the anchor downward without following links.
    chain = list(reversed([path, *path.parents]))
    for component in chain:
        if not os.path.lexists(component):
            break
        if is_reparse_or_link(component):
            raise PackageError(
                f"Refusing link or reparse point in {label}: {component}", exit_code
            )

    if must_exist and not os.path.lexists(path):
        raise PackageError(f"Required {label} does not exist: {path}", exit_code)
    return path


def ensure_regular_file(path: Path, label: str, exit_code: int = EX_DATAERR) -> None:
    if not os.path.lexists(path):
        raise PackageError(f"Missing {label}: {path}", exit_code)
    if is_reparse_or_link(path):
        raise PackageError(f"Refusing link or reparse point for {label}: {path}", exit_code)
    st = os.lstat(path)
    if not stat.S_ISREG(st.st_mode):
        raise PackageError(f"Expected regular file for {label}: {path}", exit_code)


def ensure_regular_dir(path: Path, label: str, exit_code: int = EX_DATAERR) -> None:
    if not os.path.lexists(path):
        raise PackageError(f"Missing {label}: {path}", exit_code)
    if is_reparse_or_link(path):
        raise PackageError(f"Refusing link or reparse point for {label}: {path}", exit_code)
    st = os.lstat(path)
    if not stat.S_ISDIR(st.st_mode):
        raise PackageError(f"Expected regular directory for {label}: {path}", exit_code)


def validate_version(value: object, source: str) -> str:
    if not isinstance(value, str) or len(value) > 64 or not SEMVER_RE.fullmatch(value):
        raise PackageError(
            f"{source} version {value!r} is not MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-exp.N.",
            EX_DATAERR,
        )
    return value


def read_release_versions(source_root: Path) -> str:
    """Verify Cargo.toml, herdr-plugin.toml, and Cargo.lock declare the same valid version."""
    cargo_toml_path = source_root / "Cargo.toml"
    manifest_path = source_root / "herdr-plugin.toml"
    lock_path = source_root / "Cargo.lock"

    ensure_regular_file(cargo_toml_path, "Cargo.toml", EX_DATAERR)
    ensure_regular_file(manifest_path, "herdr-plugin.toml", EX_DATAERR)

    try:
        cargo_data = tomllib.loads(cargo_toml_path.read_text(encoding="utf-8"))
        manifest_data = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise PackageError(f"Could not parse release metadata: {error}", EX_DATAERR) from error

    cargo_version = validate_version(
        cargo_data.get("package", {}).get("version"), "Cargo.toml"
    )
    manifest_version = validate_version(manifest_data.get("version"), "herdr-plugin.toml")
    if cargo_version != manifest_version:
        raise PackageError(
            f"Cargo.toml ({cargo_version}) and herdr-plugin.toml ({manifest_version}) versions must match.",
            EX_DATAERR,
        )

    if os.path.lexists(lock_path):
        ensure_regular_file(lock_path, "Cargo.lock", EX_DATAERR)
        try:
            lock_data = tomllib.loads(lock_path.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
            raise PackageError(f"Could not parse Cargo.lock: {error}", EX_DATAERR) from error
        lock_versions = [
            pkg.get("version")
            for pkg in lock_data.get("package", [])
            if isinstance(pkg, dict) and pkg.get("name") == "namedrop"
        ]
        if not lock_versions or lock_versions[0] != cargo_version:
            found = lock_versions[0] if lock_versions else None
            raise PackageError(
                f"Cargo.lock has namedrop version {found!r} but Cargo.toml has {cargo_version!r}.",
                EX_DATAERR,
            )

    return cargo_version


def validate_runtime_contract(data: object, label: str = "runtime.json") -> dict:
    if not isinstance(data, dict):
        raise PackageError(f"{label} must be a JSON object.", EX_DATAERR)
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
        raise PackageError(f"Invalid runtime contract in {label}.", EX_DATAERR)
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
        raise PackageError(
            f"Invalid live migration declaration in {label}.", EX_DATAERR
        )
    return data


def validate_pe_x86_64(binary: Path) -> None:
    """Verify binary is a valid 64-bit x86_64 Windows PE32+ executable (not a DLL or foreign binary)."""
    ensure_regular_file(binary, "release binary", EX_DATAERR)
    try:
        size = os.lstat(binary).st_size
        if size < 64:
            raise PackageError(
                f"The release binary is not a valid PE executable for {TARGET}: file too small.",
                EX_DATAERR,
            )
        with binary.open("rb") as stream:
            dos = stream.read(64)
            if len(dos) < 64 or dos[:2] != b"MZ":
                raise PackageError(
                    f"The release binary is not an executable for {TARGET}: missing MZ header.",
                    EX_DATAERR,
                )
            pe_offset = struct.unpack_from("<I", dos, 0x3C)[0]
            if pe_offset < 64 or pe_offset + 26 > size:
                raise PackageError(
                    f"The release binary is not an executable for {TARGET}: invalid PE header offset.",
                    EX_DATAERR,
                )
            stream.seek(pe_offset)
            header = stream.read(26)
    except OSError as error:
        raise PackageError(f"Could not read release binary {binary}: {error}", EX_DATAERR) from error

    if len(header) < 26 or header[:4] != b"PE\x00\x00":
        raise PackageError(
            f"The release binary is not an executable for {TARGET}: missing PE signature.",
            EX_DATAERR,
        )
    machine, _, _, _, _, opt_size, characteristics = struct.unpack_from("<HHIIIHH", header, 4)
    opt_magic = struct.unpack_from("<H", header, 24)[0]

    if machine != IMAGE_FILE_MACHINE_AMD64:
        raise PackageError(
            f"The release binary is not an executable for {TARGET}: COFF machine 0x{machine:04x} != 0x8664.",
            EX_DATAERR,
        )
    if opt_size < 2 or opt_magic != PE32_PLUS_MAGIC:
        raise PackageError(
            f"The release binary is not a PE32+ 64-bit executable for {TARGET}: magic 0x{opt_magic:04x}.",
            EX_DATAERR,
        )
    if not (characteristics & IMAGE_FILE_EXECUTABLE_IMAGE) or (characteristics & IMAGE_FILE_DLL):
        raise PackageError(
            f"The release binary is not a standalone executable for {TARGET}: characteristics 0x{characteristics:04x}.",
            EX_DATAERR,
        )


def sanitized_env(temp_dir: Path) -> dict[str, str]:
    """Environment isolated from any user Namedrop/Rex/Herdr session state."""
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


def verify_binary_runtime(binary: Path, expected_version: str, expected_contract: dict) -> None:
    """Execute the PE binary offline in an isolated temp env and verify version and runtime contract."""
    validate_pe_x86_64(binary)
    with tempfile.TemporaryDirectory(prefix="namedrop-pkg-probe-") as probe_dir:
        env = sanitized_env(Path(probe_dir))
        try:
            ver_result = subprocess.run(
                [str(binary), "--version"],
                cwd=probe_dir,
                env=env,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=15,
            )
        except (OSError, subprocess.SubprocessError) as error:
            raise PackageError(
                f"The release binary failed to execute --version: {error}", EX_DATAERR
            ) from error
        if ver_result.returncode != 0 or ver_result.stdout.strip() != f"namedrop {expected_version}":
            raise PackageError(
                "The release binary does not run on this machine or its version does not match Cargo.toml "
                f"(expected 'namedrop {expected_version}', got {ver_result.stdout.strip()!r}, exit {ver_result.returncode}).",
                EX_DATAERR,
            )

        try:
            info_result = subprocess.run(
                [str(binary), "--runtime-info"],
                cwd=probe_dir,
                env=env,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=15,
            )
        except (OSError, subprocess.SubprocessError) as error:
            raise PackageError(
                f"The release binary failed to execute --runtime-info: {error}", EX_DATAERR
            ) from error
        if info_result.returncode != 0:
            raise PackageError(
                f"The release binary failed --runtime-info (exit {info_result.returncode}).",
                EX_DATAERR,
            )
        try:
            reported_contract = validate_runtime_contract(
                json.loads(info_result.stdout), "--runtime-info"
            )
        except (ValueError, PackageError) as error:
            raise PackageError(
                f"The release binary returned an invalid --runtime-info payload: {error}",
                EX_DATAERR,
            ) from error
        if reported_contract != expected_contract:
            raise PackageError(
                "The release binary's --runtime-info does not match runtime.json.",
                EX_DATAERR,
            )


def filter_windows_manifest(source_text: str, expected_version: str) -> str:
    """Filter herdr-plugin.toml for Windows, mirroring scripts/package-release.sh."""
    header_lines: list[str] = []
    kept_entries: list[str] = []
    entry_lines: list[str] = []
    comment_lines: list[str] = []
    in_tables = False
    keep = False

    def flush() -> None:
        nonlocal entry_lines
        if keep and entry_lines:
            kept_entries.append("".join(entry_lines))
        entry_lines = []

    for raw_line in source_text.splitlines():
        line = raw_line + "\n"
        if raw_line.startswith("[["):
            flush()
            keep = raw_line != "[[build]]"
            entry_lines = [*comment_lines, line]
            comment_lines = []
            in_tables = True
            continue
        if not in_tables:
            if raw_line.startswith("platforms = "):
                header_lines.append('platforms = ["windows"]\n')
            else:
                header_lines.append(line)
            continue
        if raw_line.startswith("#"):
            comment_lines.append(line)
            continue
        if raw_line.startswith("platforms = "):
            if '"windows"' not in raw_line:
                keep = False
            continue
        entry_lines.append(line)

    flush()
    rendered = "".join(header_lines) + "".join(kept_entries)
    rendered = re.sub(r"\n+$", "\n", rendered)

    # Validate the generated TOML thoroughly.
    try:
        parsed = tomllib.loads(rendered)
    except tomllib.TOMLDecodeError as error:
        raise PackageError(
            f"Filtered Windows herdr-plugin.toml is not valid TOML: {error}", EX_DATAERR
        ) from error

    if parsed.get("version") != expected_version:
        raise PackageError(
            f"Filtered manifest version {parsed.get('version')!r} != {expected_version!r}.",
            EX_DATAERR,
        )
    if parsed.get("platforms") != ["windows"]:
        raise PackageError(
            f"Filtered manifest must declare platforms = ['windows'], got {parsed.get('platforms')!r}.",
            EX_DATAERR,
        )
    if "build" in parsed:
        raise PackageError(
            "Filtered Windows release manifest must not include a [[build]] step.",
            EX_DATAERR,
        )
    for kind in ("startup", "actions", "events", "panes"):
        entries = parsed.get(kind)
        if not isinstance(entries, list) or not entries:
            raise PackageError(
                f"Filtered Windows release manifest is missing [[{kind}]] entries.",
                EX_DATAERR,
            )
        for entry in entries:
            if "platforms" in entry:
                raise PackageError(
                    f"Filtered manifest entry in [[{kind}]] still declares platforms.",
                    EX_DATAERR,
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
                         and command[:2] == ["python", "./scripts/run.py"])
            if not valid:
                raise PackageError(
                    f"Filtered Windows entry in [[{kind}]] has unexpected command: {command!r}",
                    EX_DATAERR,
                )
    return rendered


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _copy_checked_file(src: Path, dst: Path, label: str) -> None:
    ensure_regular_file(src, label, EX_DATAERR)
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src, dst)


def _write_deterministic_zip(package_dir: Path, zip_path: Path) -> None:
    root_name = package_dir.name
    files = sorted(
        (p for p in package_dir.rglob("*") if p.is_file()),
        key=lambda p: p.relative_to(package_dir).as_posix(),
    )
    with zipfile.ZipFile(
        zip_path, mode="w", compression=zipfile.ZIP_DEFLATED, compresslevel=6
    ) as archive:
        for file_path in files:
            ensure_regular_file(file_path, str(file_path), EX_DATAERR)
            rel_posix = file_path.relative_to(package_dir).as_posix()
            arcname = f"{root_name}/{rel_posix}"
            info = zipfile.ZipInfo(filename=arcname, date_time=ZIP_FIXED_DATE_TIME)
            info.compress_type = zipfile.ZIP_DEFLATED
            # Standard regular-file mode; executable bit for .exe/.py.
            mode = 0o100755 if rel_posix.endswith((".exe", ".py")) else 0o100644
            info.external_attr = (mode & 0xFFFF) << 16
            archive.writestr(info, file_path.read_bytes())


def _build_offline_binary(source_root: Path, target: str) -> Path:
    cargo = shutil.which("cargo")
    if cargo is None:
        raise PackageError(
            "Building Namedrop from source needs cargo on PATH, or pass --binary with a prebuilt namedrop.exe.",
            EX_UNAVAILABLE,
        )
    target_dir = source_root / "target" / "release-build"
    result = subprocess.run(
        [
            cargo,
            "build",
            "--manifest-path",
            str(source_root / "Cargo.toml"),
            "--locked",
            "--offline",
            "--release",
            "--target",
            target,
            "--target-dir",
            str(target_dir),
        ],
        cwd=source_root,
        stdin=subprocess.DEVNULL,
    )
    if result.returncode != 0:
        raise PackageError(
            f"Offline cargo build failed with exit code {result.returncode}.",
            result.returncode,
        )
    return target_dir / target / "release" / "namedrop.exe"


def _publish_no_clobber(src: Path, dst: Path) -> None:
    """Atomically move src to dst on Windows without ever overwriting an existing file."""
    try:
        os.rename(src, dst)
    except FileExistsError as error:
        raise PackageError(
            "Release output already exists. Choose a fresh --output directory; published artifacts are never overwritten.",
            EX_CANTCREAT,
        ) from error


def package_windows(
    *,
    source_root: Path,
    output_dir: Path,
    binary: Path | None = None,
    target: str = TARGET,
    check_host: bool = True,
    for_setup: bool = False,
) -> tuple[Path, Path]:
    """Build an offline Windows release archive and its .sha256 sidecar."""
    if check_host:
        machine = platform.machine().upper()
        if sys.platform != "win32" or machine not in ("AMD64", "X86_64"):
            raise PackageError(
                f"Namedrop Windows packaging runs on Windows x86_64 only; this machine reports "
                f"{platform.system()} {platform.machine()}.",
                EX_UNAVAILABLE,
            )

    if target not in SUPPORTED_TARGETS:
        raise PackageError(
            f"Unsupported Windows release target '{target}'. Choose {TARGET}.",
            EX_USAGE,
        )

    source_root = validate_local_path(
        source_root, label="source root", must_exist=True, exit_code=EX_USAGE
    )
    ensure_regular_dir(source_root, "source root", EX_USAGE)
    output_dir = validate_local_path(
        output_dir, label="output directory", must_exist=False, exit_code=EX_USAGE
    )

    version = read_release_versions(source_root)

    runtime_json_path = source_root / "runtime.json"
    ensure_regular_file(runtime_json_path, "runtime.json", EX_DATAERR)
    try:
        runtime_bytes = runtime_json_path.read_bytes()
        expected_contract = validate_runtime_contract(
            json.loads(runtime_bytes.decode("utf-8")), "runtime.json"
        )
    except (OSError, UnicodeDecodeError, ValueError) as error:
        raise PackageError(f"Could not read runtime.json: {error}", EX_DATAERR) from error

    manifest_source = (source_root / "herdr-plugin.toml").read_text(encoding="utf-8")
    filtered_manifest = filter_windows_manifest(manifest_source, version)
    if for_setup:
        # The setup payload is private to the EXE. Bare ZIP installs use PATH.
        filtered_manifest = filtered_manifest.replace(
            '["python", "./scripts/run.py"', '["./python/python.exe", "./scripts/run.py"'
        )
        if '"./python/python.exe"' not in filtered_manifest or '"python"' in filtered_manifest:
            raise PackageError("Cannot bind the setup launcher to private Python.", EX_DATAERR)

    name = f"namedrop-{version}-{target}"
    archive_path = output_dir / f"{name}.zip"
    checksum_path = output_dir / f"{name}.zip.sha256"

    if os.path.lexists(archive_path) or os.path.lexists(checksum_path):
        raise PackageError(
            "Release output already exists. Choose a fresh --output directory; published artifacts are never overwritten.",
            EX_CANTCREAT,
        )

    if binary is None:
        resolved_binary = _build_offline_binary(source_root, target)
    else:
        resolved_binary = validate_local_path(
            binary, label="release binary", must_exist=True, exit_code=EX_DATAERR
        )

    verify_binary_runtime(resolved_binary, version, expected_contract)

    # Create output directory only after all pre-flight validations succeed.
    output_dir.mkdir(parents=True, exist_ok=True)
    ensure_regular_dir(output_dir, "output directory", EX_USAGE)

    # Re-check non-clobber after mkdir.
    if os.path.lexists(archive_path) or os.path.lexists(checksum_path):
        raise PackageError(
            "Release output already exists. Choose a fresh --output directory; published artifacts are never overwritten.",
            EX_CANTCREAT,
        )

    stage_root = output_dir / f".namedrop-stage.{os.getpid()}.{uuid.uuid4().hex[:10]}"
    stage_root.mkdir(parents=False, exist_ok=False)
    try:
        package_dir = stage_root / name
        (package_dir / "bin").mkdir(parents=True)
        (package_dir / "scripts").mkdir(parents=True)
        (package_dir / "docs").mkdir(parents=True)

        _copy_checked_file(resolved_binary, package_dir / "bin" / "namedrop.exe", "bin/namedrop.exe")
        helper = stage_root / "namedrop-rex.exe"
        compiler = shutil.which("rustc")
        if not compiler:
            raise PackageError("Windows packaging needs rustc for the Rex action launcher.", EX_UNAVAILABLE)
        built = subprocess.run([
            compiler, "--edition=2024", "--target", target, "-C", "opt-level=s",
            "-C", "strip=symbols", "-C", "panic=abort",
            str(source_root / "windows/rex_action.rs"), "-o", str(helper),
        ], stdin=subprocess.DEVNULL)
        if built.returncode:
            raise PackageError("Could not build the Rex action launcher.", EX_DATAERR)
        _copy_checked_file(helper, package_dir / "bin" / helper.name, "bin/namedrop-rex.exe")
        (package_dir / "herdr-plugin.toml").write_bytes(filtered_manifest.encode("utf-8"))
        (package_dir / "runtime.json").write_bytes(runtime_bytes)

        for filename in ROOT_DOCS:
            _copy_checked_file(source_root / filename, package_dir / filename, filename)

        for script_name in RELEASE_SCRIPTS:
            _copy_checked_file(
                source_root / "scripts" / script_name,
                package_dir / "scripts" / script_name,
                f"scripts/{script_name}",
            )

        for doc_name in RELEASE_DOCS:
            rel = Path("docs") / f"{doc_name}.md"
            _copy_checked_file(source_root / rel, package_dir / rel, rel.as_posix())

        # Compute internal SHA256SUMS for every file in the staged package.
        packaged_files = sorted(
            (p for p in package_dir.rglob("*") if p.is_file()),
            key=lambda p: p.relative_to(package_dir).as_posix(),
        )
        checksum_lines = [
            f"{sha256_file(path)}  {path.relative_to(package_dir).as_posix()}\n"
            for path in packaged_files
        ]
        (package_dir / "SHA256SUMS").write_bytes("".join(checksum_lines).encode("utf-8"))

        staged_zip = stage_root / f"{name}.zip"
        _write_deterministic_zip(package_dir, staged_zip)

        archive_digest = sha256_file(staged_zip)
        staged_checksum = stage_root / f"{name}.zip.sha256"
        staged_checksum.write_bytes(f"{archive_digest}  {name}.zip\n".encode("utf-8"))

        _publish_no_clobber(staged_zip, archive_path)
        try:
            _publish_no_clobber(staged_checksum, checksum_path)
        except BaseException:
            archive_path.unlink(missing_ok=True)
            raise

        return archive_path, checksum_path
    finally:
        shutil.rmtree(stage_root, ignore_errors=True)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="package_windows.py",
        description=(
            "Build an offline Windows x86_64 release archive (.zip + .sha256) for Namedrop. "
            "Never overwrites existing release output and never accesses the network."
        ),
    )
    parser.add_argument(
        "--target",
        default=TARGET,
        help=f"Target triple (default: {TARGET}).",
    )
    parser.add_argument(
        "--output",
        default=None,
        help="Output directory for the release archive and checksum (default: <source-root>/target/dist).",
    )
    parser.add_argument(
        "--binary",
        default=None,
        help="Path to an existing native Windows x86_64 namedrop.exe (skips cargo build).",
    )
    parser.add_argument(
        "--source-root",
        default=None,
        help="Path to the Namedrop checkout (default: repository root containing this script).",
    )
    parser.add_argument("--for-setup", action="store_true", help="Private payload for Setup only")
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as exc:
        code = exc.code if isinstance(exc.code, int) else EX_USAGE
        return 0 if code == 0 else EX_USAGE

    default_root = Path(__file__).resolve().parent.parent
    source_root = Path(args.source_root) if args.source_root else default_root
    output_dir = Path(args.output) if args.output else source_root / "target" / "dist"
    binary = Path(args.binary) if args.binary else None

    try:
        archive_path, checksum_path = package_windows(
            source_root=source_root,
            output_dir=output_dir,
            binary=binary,
            target=args.target,
            for_setup=args.for_setup,
        )
    except PackageError as error:
        print(str(error), file=sys.stderr)
        return error.exit_code
    except OSError as error:
        print(f"Windows packaging failed: {error}", file=sys.stderr)
        return 2

    print(str(archive_path))
    print(str(checksum_path))
    return 0


if __name__ == "__main__":
    sys.exit(main())
