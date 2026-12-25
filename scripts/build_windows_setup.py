"""Offline Windows WPF setup executable builder for Namedrop.

Compiles a single self-contained Namedrop-Setup.exe using the inbox .NET
Framework64 v4 C# 5 compiler (csc.exe), embedding compressed resources for the
verified Windows release archive + sidecar, embeddable amd64 Python runtime,
and setup scripts, along with an asInvoker DPI-aware manifest and Win32 version
resource generated from the archive version. Emits Namedrop-Setup.exe.sha256.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import hmac
import json
import os
from pathlib import Path
import platform
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import uuid
import zipfile

sys.dont_write_bytecode = True

_SCRIPTS_DIR = str(Path(__file__).resolve().parent)
if _SCRIPTS_DIR not in sys.path:
    sys.path.insert(0, _SCRIPTS_DIR)

import install_windows

EX_USAGE = install_windows.EX_USAGE
EX_DATAERR = install_windows.EX_DATAERR
EX_UNAVAILABLE = install_windows.EX_UNAVAILABLE
EX_CANTCREAT = 73

SETUP_EXE_NAME = "Namedrop-Setup.exe"
SETUP_SHA256_NAME = "Namedrop-Setup.exe.sha256"

SEMVER_RE = re.compile(
    r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-exp\.(0|[1-9][0-9]*))?$"
)
SHA256_HEX_RE = re.compile(r"^[0-9a-fA-F]{64}$")

MAX_RUNTIME_ENTRIES = 1000
MAX_SINGLE_FILE_BYTES = 256 * 1024 * 1024
MAX_TOTAL_EXTRACT_BYTES = 512 * 1024 * 1024

FRAMEWORK64_REFS = (
    "System.dll",
    "System.Core.dll",
    "System.Xaml.dll",
    "System.Xml.dll",
    "System.Web.Extensions.dll",
    "System.IO.Compression.dll",
    "System.IO.Compression.FileSystem.dll",
    "WPF/UIAutomationTypes.dll",
    "WPF/PresentationCore.dll",
    "WPF/PresentationFramework.dll",
    "WPF/WindowsBase.dll",
)


class SetupBuildError(Exception):
    def __init__(self, message: str, exit_code: int = EX_DATAERR) -> None:
        super().__init__(message)
        self.exit_code = exit_code


def _ensure_regular_file(path: Path, label: str, exit_code: int = EX_DATAERR) -> None:
    if not os.path.lexists(path):
        raise SetupBuildError(f"Missing {label}: {path}", exit_code)
    if install_windows.is_reparse_or_link(path):
        raise SetupBuildError(f"Refusing link or reparse point for {label}: {path}", exit_code)
    st = os.lstat(path)
    if not stat.S_ISREG(st.st_mode):
        raise SetupBuildError(f"Expected regular file for {label}: {path}", exit_code)


def _ensure_regular_dir(path: Path, label: str, exit_code: int = EX_DATAERR) -> None:
    if not os.path.lexists(path):
        raise SetupBuildError(f"Missing {label}: {path}", exit_code)
    if install_windows.is_reparse_or_link(path):
        raise SetupBuildError(f"Refusing link or reparse point for {label}: {path}", exit_code)
    st = os.lstat(path)
    if not stat.S_ISDIR(st.st_mode):
        raise SetupBuildError(f"Expected regular directory for {label}: {path}", exit_code)


def _validate_local(
    raw: str | os.PathLike[str],
    *,
    label: str,
    must_exist: bool = False,
    exit_code: int = EX_USAGE,
) -> Path:
    try:
        return install_windows.validate_local_path(
            raw,
            label=label,
            require_absolute=False,
            must_exist=must_exist,
            exit_code=exit_code,
        )
    except install_windows.InstallerError as error:
        raise SetupBuildError(str(error), error.exit_code) from error


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _gzip_deterministic(data: bytes) -> bytes:
    return gzip.compress(data, compresslevel=9, mtime=0)


def version_to_windows_quad(version: str) -> str:
    """Convert Namedrop semver (MAJOR.MINOR.PATCH[-exp.N]) to 4-part Windows version."""
    match = SEMVER_RE.fullmatch(version)
    if not match:
        raise SetupBuildError(
            f"Archive version {version!r} is not MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-exp.N.",
            EX_DATAERR,
        )
    major = int(match.group(1))
    minor = int(match.group(2))
    patch = int(match.group(3))
    revision = int(match.group(4)) if match.group(4) is not None else 0
    for part in (major, minor, patch, revision):
        if part < 0 or part > 65534:
            raise SetupBuildError(
                f"Version component {part} in {version!r} exceeds Windows version resource limit (0..65534).",
                EX_DATAERR,
            )
    return f"{major}.{minor}.{patch}.{revision}"


def _escape_csharp_string(value: str) -> str:
    return (
        value.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\r", "\\r")
        .replace("\n", "\\n")
    )


def render_app_manifest(win_version: str) -> str:
    """Render an asInvoker, PerMonitorV2 DPI-aware Windows application manifest."""
    return (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
        '<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">\n'
        f'  <assemblyIdentity version="{win_version}" processorArchitecture="amd64" '
        'name="Namedrop.Setup" type="win32" />\n'
        '  <description>Namedrop Setup for Windows</description>\n'
        '  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">\n'
        '    <security>\n'
        '      <requestedPrivileges>\n'
        '        <requestedExecutionLevel level="asInvoker" uiAccess="false" />\n'
        '      </requestedPrivileges>\n'
        '    </security>\n'
        '  </trustInfo>\n'
        '  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">\n'
        '    <application>\n'
        '      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}" />\n'
        '      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}" />\n'
        '      <supportedOS Id="{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}" />\n'
        '      <supportedOS Id="{35138b9a-5d96-4fbd-8e2d-a2440225f93a}" />\n'
        '    </application>\n'
        '  </compatibility>\n'
        '  <application xmlns="urn:schemas-microsoft-com:asm.v3">\n'
        '    <windowsSettings>\n'
        '      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/PM</dpiAware>\n'
        '      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>\n'
        '      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>\n'
        '    </windowsSettings>\n'
        '  </application>\n'
        '</assembly>\n'
    )


def render_build_info_cs(version: str, win_version: str, manifest_sha256: str) -> str:
    """Render BuildInfo.g.cs with Win32 version attributes and compiled manifest hash."""
    escaped_version = _escape_csharp_string(version)
    escaped_win_version = _escape_csharp_string(win_version)
    escaped_hash = _escape_csharp_string(manifest_sha256)
    return (
        "using System.Reflection;\n"
        "\n"
        '[assembly: AssemblyTitle("Namedrop Setup")]\n'
        '[assembly: AssemblyDescription("Namedrop Setup for Windows")]\n'
        '[assembly: AssemblyCompany("Namedrop")]\n'
        '[assembly: AssemblyProduct("Namedrop")]\n'
        '[assembly: AssemblyCopyright("Copyright (c) Namedrop contributors")]\n'
        f'[assembly: AssemblyVersion("{escaped_win_version}")]\n'
        f'[assembly: AssemblyFileVersion("{escaped_win_version}")]\n'
        f'[assembly: AssemblyInformationalVersion("{escaped_version}")]\n'
        "\n"
        "namespace NamedropSetup\n"
        "{\n"
        "    public partial class Engine\n"
        "    {\n"
        "        static partial void PopulateCompiledManifestHash(ref string expectedHash)\n"
        "        {\n"
        f'            expectedHash = "{escaped_hash}";\n'
        "        }\n"
        "    }\n"
        "}\n"
    )


def verify_runtime_zip(runtime_path: Path, expected_sha256: str, probe_dir: Path) -> dict[str, str]:
    """Verify the embeddable amd64 Python runtime ZIP hash, layout, and python.exe PE header."""
    if not isinstance(expected_sha256, str) or not SHA256_HEX_RE.fullmatch(expected_sha256.strip()):
        raise SetupBuildError(
            "Invalid --runtime-sha256 value: expected a 64-character hex SHA-256 digest.",
            EX_USAGE,
        )
    expected_lower = expected_sha256.strip().lower()
    _ensure_regular_file(runtime_path, "Python runtime ZIP (--runtime)", EX_DATAERR)

    actual_sha256 = install_windows.sha256_file(runtime_path)
    if not hmac.compare_digest(actual_sha256, expected_lower):
        raise SetupBuildError(
            f"Python runtime ZIP SHA-256 mismatch for {runtime_path.name}: "
            f"expected {expected_lower}, got {actual_sha256}.",
            EX_DATAERR,
        )

    try:
        zf = zipfile.ZipFile(runtime_path, "r")
    except (zipfile.BadZipFile, OSError, ValueError) as error:
        raise SetupBuildError(
            f"Malformed Python runtime ZIP {runtime_path}: {error}", EX_DATAERR
        ) from error

    python_exe_info: zipfile.ZipInfo | None = None
    seen_lower: set[str] = set()
    total_size = 0

    with zf:
        infos = zf.infolist()
        if not infos:
            raise SetupBuildError("Python runtime ZIP contains no entries.", EX_DATAERR)
        if len(infos) > MAX_RUNTIME_ENTRIES:
            raise SetupBuildError(
                f"Python runtime ZIP has too many entries ({len(infos)} > {MAX_RUNTIME_ENTRIES}).",
                EX_DATAERR,
            )

        for info in infos:
            raw_name = info.filename
            if info.flag_bits & 0x1:
                raise SetupBuildError(
                    f"Python runtime ZIP contains encrypted entry: {raw_name!r}", EX_DATAERR
                )
            if "\\" in raw_name:
                raise SetupBuildError(
                    f"Python runtime ZIP contains backslash in entry: {raw_name!r}", EX_DATAERR
                )
            if info.external_attr & install_windows.FILE_ATTRIBUTE_REPARSE_POINT:
                raise SetupBuildError(
                    f"Python runtime ZIP contains reparse-point entry: {raw_name!r}", EX_DATAERR
                )
            unix_mode = (info.external_attr >> 16) & 0xFFFF
            file_type = unix_mode & 0o170000
            if file_type != 0 and file_type not in (0o100000, 0o040000):
                raise SetupBuildError(
                    f"Python runtime ZIP contains non-regular/symlink entry: {raw_name!r}",
                    EX_DATAERR,
                )

            is_dir = raw_name.endswith("/")
            stripped = raw_name[:-1] if is_dir else raw_name
            try:
                install_windows.validate_safe_relpath(stripped, "runtime ZIP entry")
            except install_windows.InstallerError as error:
                raise SetupBuildError(str(error), error.exit_code) from error

            if is_dir:
                continue

            lowered = stripped.lower()
            if lowered in seen_lower:
                raise SetupBuildError(
                    f"Python runtime ZIP contains duplicate or case-colliding entry: {stripped!r}",
                    EX_DATAERR,
                )
            seen_lower.add(lowered)

            if info.file_size > MAX_SINGLE_FILE_BYTES:
                raise SetupBuildError(
                    f"Python runtime ZIP entry exceeds size limit: {stripped!r}", EX_DATAERR
                )
            total_size += info.file_size
            if total_size > MAX_TOTAL_EXTRACT_BYTES:
                raise SetupBuildError(
                    "Python runtime ZIP uncompressed size exceeds safety limit.", EX_DATAERR
                )

            if lowered == "python.exe":
                python_exe_info = info

        if python_exe_info is None:
            raise SetupBuildError(
                "Python runtime ZIP does not contain top-level python.exe (expected official embeddable amd64 ZIP).",
                EX_DATAERR,
            )

        probed_python = probe_dir / "python.exe"
        digest = hashlib.sha256()
        written = 0
        try:
            with zf.open(python_exe_info, "r") as src, probed_python.open("xb") as dst:
                while True:
                    chunk = src.read(1024 * 1024)
                    if not chunk:
                        break
                    written += len(chunk)
                    if written > MAX_SINGLE_FILE_BYTES:
                        raise SetupBuildError(
                            "Python runtime python.exe exceeds single-file size limit.", EX_DATAERR
                        )
                    digest.update(chunk)
                    dst.write(chunk)
        except SetupBuildError:
            raise
        except (zipfile.BadZipFile, OSError, EOFError, RuntimeError, ValueError) as error:
            raise SetupBuildError(
                f"Failed to read python.exe from runtime ZIP: {error}", EX_DATAERR
            ) from error

    try:
        install_windows.validate_pe_x86_64(probed_python)
    except install_windows.InstallerError as error:
        raise SetupBuildError(
            f"Bundled python.exe is not a valid Windows amd64 executable: {error}", EX_DATAERR
        ) from error

    return {
        "runtime_sha256": actual_sha256,
        "python_exe_sha256": digest.hexdigest(),
    }


def resolve_csc_and_references(csc_override: Path | None = None) -> tuple[Path, list[Path]]:
    """Locate inbox Framework64 v4 csc.exe and required .NET / WPF reference assemblies."""
    if csc_override is not None:
        csc_path = _validate_local(
            csc_override, label="C# compiler (--csc)", must_exist=True, exit_code=EX_UNAVAILABLE
        )
        framework_dir = csc_path.parent
    else:
        system_root = os.environ.get("SystemRoot") or r"C:\Windows"
        framework_dir = (
            Path(system_root) / "Microsoft.NET" / "Framework64" / "v4.0.30319"
        )
        csc_path = framework_dir / "csc.exe"

    _ensure_regular_file(csc_path, "Framework64 v4 csc.exe", EX_UNAVAILABLE)

    refs: list[Path] = []
    for rel in FRAMEWORK64_REFS:
        ref_path = framework_dir.joinpath(*rel.split("/"))
        _ensure_regular_file(ref_path, f".NET reference assembly ({rel})", EX_UNAVAILABLE)
        refs.append(ref_path)

    return csc_path, refs


def _quote_rsp_arg(arg: str) -> str:
    if any(ch in arg for ch in (' ', '\t', '"')):
        escaped = arg.replace('"', '\\"')
        return f'"{escaped}"'
    return arg


def _publish_atomic(src: Path, dst: Path, label: str) -> None:
    if os.path.lexists(dst) and install_windows.is_reparse_or_link(dst):
        raise SetupBuildError(f"Refusing to overwrite link or reparse point for {label}: {dst}", EX_CANTCREAT)
    tmp = dst.parent / f".{dst.name}.tmp.{os.getpid()}.{uuid.uuid4().hex[:8]}"
    try:
        shutil.copyfile(src, tmp)
        os.replace(tmp, dst)
    finally:
        tmp.unlink(missing_ok=True)


def build_windows_setup(
    *,
    archive: Path,
    runtime: Path,
    runtime_sha256: str,
    output_dir: Path,
    source_root: Path | None = None,
    csc: Path | None = None,
    signtool: Path | None = None,
    certificate: str | None = None,
    check_host: bool = True,
) -> tuple[Path, Path]:
    """Build Namedrop-Setup.exe and Namedrop-Setup.exe.sha256 into output_dir."""
    if check_host:
        machine = platform.machine().upper()
        if sys.platform != "win32" or machine not in ("AMD64", "X86_64"):
            raise SetupBuildError(
                f"Namedrop Windows setup builder runs on Windows x86_64 only; this machine reports "
                f"{platform.system()} {platform.machine()}.",
                EX_UNAVAILABLE,
            )

    repo_root = (
        _validate_local(source_root, label="source root", must_exist=True, exit_code=EX_USAGE)
        if source_root is not None
        else Path(__file__).resolve().parent.parent
    )
    _ensure_regular_dir(repo_root, "source root", EX_USAGE)

    archive_path = _validate_local(
        archive, label="release archive (--archive)", must_exist=True, exit_code=EX_DATAERR
    )
    _ensure_regular_file(archive_path, "release archive (--archive)", EX_DATAERR)

    runtime_path = _validate_local(
        runtime, label="Python runtime ZIP (--runtime)", must_exist=True, exit_code=EX_DATAERR
    )
    _ensure_regular_file(runtime_path, "Python runtime ZIP (--runtime)", EX_DATAERR)

    resolved_output = _validate_local(
        output_dir, label="output directory (--output)", must_exist=False, exit_code=EX_USAGE
    )

    # Verify the Windows release archive against its sidecar using install_windows.verify_archive_checksum.
    try:
        archive_sha256 = install_windows.verify_archive_checksum(
            archive_path, None, require_checksum=True
        )
    except install_windows.InstallerError as error:
        raise SetupBuildError(str(error), error.exit_code) from error

    sidecar_path = Path(str(archive_path) + ".sha256")
    _ensure_regular_file(sidecar_path, "archive checksum sidecar (.sha256)", EX_DATAERR)

    # Validate required repository sources before compiling.
    engine_cs = repo_root / "windows" / "setup" / "Engine.cs"
    wizard_cs = repo_root / "windows" / "setup" / "Wizard.cs"
    backend_py = repo_root / "windows" / "setup" / "backend.py"
    hosts_py = repo_root / "windows" / "setup" / "hosts.py"
    install_windows_py = repo_root / "scripts" / "install_windows.py"

    _ensure_regular_file(engine_cs, "windows/setup/Engine.cs", EX_DATAERR)
    _ensure_regular_file(wizard_cs, "windows/setup/Wizard.cs", EX_DATAERR)
    _ensure_regular_file(backend_py, "windows/setup/backend.py", EX_DATAERR)
    _ensure_regular_file(hosts_py, "windows/setup/hosts.py", EX_DATAERR)
    _ensure_regular_file(install_windows_py, "scripts/install_windows.py", EX_DATAERR)

    csc_path, ref_paths = resolve_csc_and_references(csc)

    with tempfile.TemporaryDirectory(prefix="namedrop-setup-build-") as temp_root_str:
        temp_root = Path(temp_root_str)
        archive_probe = temp_root / "archive-probe"
        runtime_probe = temp_root / "runtime-probe"
        stage_dir = temp_root / "stage"
        payloads_dir = stage_dir / "payloads"
        archive_probe.mkdir()
        runtime_probe.mkdir()
        payloads_dir.mkdir(parents=True)

        # Fully validate the archive structure and read its verified version.
        try:
            package = install_windows.extract_and_validate_archive(
                archive_path,
                archive_probe,
                checksum_path=sidecar_path,
                require_checksum=True,
            )
        except install_windows.InstallerError as error:
            raise SetupBuildError(str(error), error.exit_code) from error

        manifest = (package["package_dir"] / "herdr-plugin.toml").read_text(encoding="utf-8")
        if '"./python/python.exe"' not in manifest or '"python"' in manifest:
            raise SetupBuildError("Build this payload with package_windows.py --for-setup.", EX_DATAERR)
        version = package["version"]
        expected_archive_name = f"{package['root_name']}.zip"
        if archive_path.name != expected_archive_name:
            raise SetupBuildError(
                f"Archive filename {archive_path.name!r} does not match internal package root {expected_archive_name!r}.",
                EX_DATAERR,
            )
        win_version = version_to_windows_quad(version)

        runtime_info = verify_runtime_zip(runtime_path, runtime_sha256, runtime_probe)

        # Stage compressed payload resources and record exact SHA-256 digests.
        runtime_res_rel = Path("payloads") / "runtime.zip"
        shutil.copyfile(runtime_path, stage_dir / runtime_res_rel)
        if not hmac.compare_digest(
            install_windows.sha256_file(stage_dir / runtime_res_rel),
            runtime_info["runtime_sha256"],
        ):
            raise SetupBuildError(
                "Python runtime ZIP changed on disk during setup build.", EX_DATAERR
            )

        archive_res_rel = Path("payloads") / "archive.zip"

        payload_specs: list[tuple[str, str, Path, bool]] = [
            ("backend.py", "NamedropSetup.Payload.backend.py.gz", backend_py, True),
            ("hosts.py", "NamedropSetup.Payload.hosts.py.gz", hosts_py, True),
            ("install_windows.py", "NamedropSetup.Payload.install_windows.py.gz", install_windows_py, True),
            (archive_path.name, "NamedropSetup.Payload.archive.zip", archive_path, False),
            (sidecar_path.name, "NamedropSetup.Payload.archive.sha256.gz", sidecar_path, True),
        ]

        resource_entries: list[tuple[str, str]] = [
            (str(runtime_res_rel), "NamedropSetup.Payload.runtime.zip"),
        ]
        manifest_files: list[dict[str, object]] = []

        for logical_file_name, resource_name, src_path, use_gzip in payload_specs:
            raw_bytes = src_path.read_bytes()
            raw_sha256 = _sha256_bytes(raw_bytes)
            if src_path == archive_path:
                if not hmac.compare_digest(raw_sha256, archive_sha256):
                    raise SetupBuildError(
                        "Release archive changed on disk during setup build.", EX_DATAERR
                    )
                res_rel = archive_res_rel
                res_sha256 = raw_sha256
                (stage_dir / res_rel).write_bytes(raw_bytes)
            else:
                res_bytes = _gzip_deterministic(raw_bytes) if use_gzip else raw_bytes
                res_sha256 = _sha256_bytes(res_bytes)
                safe_res_file = resource_name.replace("NamedropSetup.Payload.", "")
                res_rel = Path("payloads") / safe_res_file
                (stage_dir / res_rel).write_bytes(res_bytes)

            resource_entries.append((str(res_rel), resource_name))
            manifest_files.append(
                {
                    "name": logical_file_name,
                    "resource": resource_name,
                    "compressed": use_gzip,
                    "resource_sha256": res_sha256,
                    "sha256": raw_sha256,
                }
            )

        manifest_obj = {
            "format_version": 1,
            "version": version,
            "archive_name": archive_path.name,
            "sidecar_name": sidecar_path.name,
            "runtime_zip": {
                "resource": "NamedropSetup.Payload.runtime.zip",
                "sha256": runtime_info["runtime_sha256"],
                "python_exe_sha256": runtime_info["python_exe_sha256"],
            },
            "files": manifest_files,
        }
        manifest_bytes = (
            json.dumps(manifest_obj, indent=2, sort_keys=True) + "\n"
        ).encode("utf-8")
        manifest_sha256 = _sha256_bytes(manifest_bytes)
        manifest_gz_rel = Path("payloads") / "manifest.json.gz"
        (stage_dir / manifest_gz_rel).write_bytes(_gzip_deterministic(manifest_bytes))
        resource_entries.insert(0, (str(manifest_gz_rel), "NamedropSetup.Payload.manifest.json.gz"))

        # Generate Win32 application manifest and BuildInfo.g.cs (version resource + manifest hash).
        app_manifest_path = stage_dir / "Namedrop-Setup.exe.manifest"
        app_manifest_path.write_bytes(render_app_manifest(win_version).encode("utf-8"))

        build_info_path = stage_dir / "BuildInfo.g.cs"
        build_info_path.write_bytes(
            render_build_info_cs(version, win_version, manifest_sha256).encode("utf-8")
        )

        staged_exe = stage_dir / SETUP_EXE_NAME

        rsp_lines: list[str] = [
            "/nologo",
            "/target:winexe",
            "/platform:x64",
            "/optimize+",
            "/debug-",
            "/langversion:5",
            "/utf8output",
            "/codepage:65001",
            _quote_rsp_arg(f"/win32manifest:{app_manifest_path.name}"),
            _quote_rsp_arg(f"/out:{staged_exe.name}"),
        ]
        for ref_path in ref_paths:
            rsp_lines.append(_quote_rsp_arg(f"/reference:{ref_path}"))
        for rel_file, logical_name in resource_entries:
            rsp_lines.append(_quote_rsp_arg(f"/resource:{rel_file},{logical_name}"))
        rsp_lines.append(_quote_rsp_arg(str(engine_cs)))
        rsp_lines.append(_quote_rsp_arg(str(wizard_cs)))
        rsp_lines.append(_quote_rsp_arg(build_info_path.name))

        rsp_path = stage_dir / "csc.rsp"
        # UTF-8 with BOM ensures Framework64 v4 csc.exe parses non-ASCII paths cleanly.
        rsp_path.write_text("\n".join(rsp_lines) + "\n", encoding="utf-8-sig")

        try:
            proc = subprocess.run(
                [str(csc_path), f"@{rsp_path.name}"],
                cwd=stage_dir,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=120,
            )
        except (OSError, subprocess.SubprocessError) as error:
            raise SetupBuildError(
                f"Failed to invoke Framework64 v4 csc.exe: {error}", EX_UNAVAILABLE
            ) from error

        if proc.returncode != 0:
            details = "\n".join(
                part.strip() for part in (proc.stdout, proc.stderr) if part and part.strip()
            )
            raise SetupBuildError(
                f"csc.exe failed with exit code {proc.returncode}:\n{details}",
                EX_DATAERR,
            )

        _ensure_regular_file(staged_exe, SETUP_EXE_NAME, EX_DATAERR)
        try:
            install_windows.validate_pe_x86_64(staged_exe)
        except install_windows.InstallerError as error:
            raise SetupBuildError(
                f"Compiled {SETUP_EXE_NAME} failed PE32+ x86_64 validation: {error}",
                EX_DATAERR,
            ) from error

        if signtool is not None or certificate is not None:
            if not signtool or not signtool.is_absolute() or not re.fullmatch(
                r"[0-9a-fA-F]{40}", certificate or ""
            ):
                raise SetupBuildError("Supply an absolute --signtool and --certificate thumbprint.", EX_USAGE)
            _ensure_regular_file(signtool, "Windows SDK SignTool")
            for command in (["sign", "/fd", "SHA256", "/sha1", certificate], ["verify", "/pa"]):
                if subprocess.run([signtool, *command, staged_exe]).returncode:
                    raise SetupBuildError("Authenticode signing or verification failed.", EX_DATAERR)
        exe_sha256 = install_windows.sha256_file(staged_exe)
        staged_sha256 = stage_dir / SETUP_SHA256_NAME
        staged_sha256.write_bytes(f"{exe_sha256}  {SETUP_EXE_NAME}\n".encode("utf-8"))

        # Create and verify output directory only after build and verification succeed.
        resolved_output.mkdir(parents=True, exist_ok=True)
        _ensure_regular_dir(resolved_output, "output directory (--output)", EX_USAGE)

        out_exe = resolved_output / SETUP_EXE_NAME
        out_sha256 = resolved_output / SETUP_SHA256_NAME

        _publish_atomic(staged_exe, out_exe, SETUP_EXE_NAME)
        try:
            _publish_atomic(staged_sha256, out_sha256, SETUP_SHA256_NAME)
        except BaseException:
            out_exe.unlink(missing_ok=True)
            raise

        return out_exe, out_sha256


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="build_windows_setup.py",
        description=(
            "Build a single self-contained Windows WPF Namedrop-Setup.exe and its "
            "Namedrop-Setup.exe.sha256 checksum from a verified Windows release archive "
            "and an official python.org embeddable amd64 runtime ZIP."
        ),
    )
    parser.add_argument(
        "--archive",
        required=True,
        help="Path to an existing verified Windows release .zip archive (with adjacent .sha256 sidecar).",
    )
    parser.add_argument(
        "--runtime",
        required=True,
        help="Path to an official python.org embeddable amd64 .zip runtime.",
    )
    parser.add_argument(
        "--runtime-sha256",
        required=True,
        help="Mandatory expected SHA-256 hex digest of the --runtime ZIP.",
    )
    parser.add_argument(
        "--output",
        required=True,
        help="Output directory for Namedrop-Setup.exe and Namedrop-Setup.exe.sha256.",
    )
    parser.add_argument(
        "--source-root",
        default=None,
        help="Path to the Namedrop checkout (default: repository root containing this script).",
    )
    parser.add_argument(
        "--csc",
        default=None,
        help="Optional explicit path to Framework64 v4 csc.exe.",
    )
    parser.add_argument("--signtool", type=Path, help="Absolute path to Windows SDK signtool.exe")
    parser.add_argument("--certificate", help="Signing certificate thumbprint in the user store")
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as exc:
        code = exc.code if isinstance(exc.code, int) else EX_USAGE
        return 0 if code == 0 else EX_USAGE

    try:
        out_exe, out_sha256 = build_windows_setup(
            signtool=args.signtool, certificate=args.certificate,
            archive=Path(args.archive),
            runtime=Path(args.runtime),
            runtime_sha256=args.runtime_sha256,
            output_dir=Path(args.output),
            source_root=Path(args.source_root) if args.source_root else None,
            csc=Path(args.csc) if args.csc else None,
        )
    except SetupBuildError as error:
        print(str(error), file=sys.stderr)
        return error.exit_code
    except OSError as error:
        print(f"Windows setup build failed: {error}", file=sys.stderr)
        return 2

    print(str(out_exe))
    print(str(out_sha256))
    return 0


if __name__ == "__main__":
    sys.exit(main())
