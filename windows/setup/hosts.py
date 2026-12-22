"""Per-user Windows host detection and explicit registration/removal for Namedrop.

Python 3.12 standard library only. Performs no network access, no Windows
Registry reads or writes, no stdout output, and no background registration:
  - detect() returns detected installed app IDs among:
    ("rex", "desktop", "tui", "claude", "codex")
    using Windows PATH (local absolute entries only, never cwd) plus trusted
    local installation locations derived from environment roots.
  - register(host, dest) registers only the explicitly requested host
    ("rex", "desktop", or "tui") against an installed Namedrop directory dest,
    using installed bin/namedrop.exe for Rex and Herdr Desktop and
    `herdr plugin link` for Herdr TUI, while refusing to hijack unrelated
    preexisting integrations.
  - remove(host, dest) removes only the registration owned by dest for the
    explicitly requested host, avoiding deletion of unrelated configuration.

All subprocess calls use bounded timeouts, stdin=DEVNULL, captured output
(no stdout leakage), and CREATE_NO_WINDOW (no console windows). Actionable
failures are reported via RuntimeError.
"""

from __future__ import annotations

from collections.abc import Mapping
import contextlib
import ctypes
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile

__all__ = (
    "DETECTABLE_HOSTS",
    "REGISTERABLE_HOSTS",
    "detect",
    "register",
    "remove",
)

DETECTABLE_HOSTS: tuple[str, ...] = ("rex", "desktop", "tui", "claude", "codex")
REGISTERABLE_HOSTS: tuple[str, ...] = ("rex", "desktop", "tui")

CONFIRMED_INPUT_JSON = '{"confirmed":true}'
INSTALL_MANIFEST_FILENAME = ".namedrop-install.json"

REX_TIMEOUT_SECONDS = 40.0
DESKTOP_TIMEOUT_SECONDS = 30.0
TUI_TIMEOUT_SECONDS = 20.0

_DRIVE_REMOTE = 4
_FILE_ATTRIBUTE_REPARSE_POINT = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x0400)
_SUBPROCESS_CREATIONFLAGS = getattr(subprocess, "CREATE_NO_WINDOW", 0)
_ALLOWED_PATHEXT = frozenset({".exe", ".com", ".bat", ".cmd"})
_DEFAULT_PATHEXT: tuple[str, ...] = (".exe", ".com", ".bat", ".cmd")
_URL_SCHEME_RE = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*://")
_WINDOWS_DRIVE_ABS_RE = re.compile(r"^[A-Za-z]:[\\/]")
_VERBATIM_DRIVE_RE = re.compile(r"^\\\\\?\\([A-Za-z]:\\.*)$")


def _env_get(env: Mapping[str, str], name: str) -> str:
    """Case-insensitive environment lookup returning stripped non-empty value or ''."""
    direct = env.get(name)
    if direct is not None:
        return direct
    target = name.lower()
    for key, value in env.items():
        if key.lower() == target:
            return value
    return ""


def _sanitize_text(value: object, *, limit: int = 600) -> str:
    """Collapse control characters so subprocess diagnostics stay readable."""
    text = "".join(ch if ch.isprintable() else " " for ch in str(value))
    text = " ".join(text.split())
    if len(text) > limit:
        return text[: limit - 3] + "..."
    return text


def _strip_verbatim_drive(text: str) -> str:
    """Strip \\\\?\\ prefix from plain local drive-letter paths only."""
    match = _VERBATIM_DRIVE_RE.match(text)
    return match.group(1) if match else text


def _is_remote_drive(path: Path) -> bool:
    if sys.platform != "win32":
        return False
    anchor = path.anchor
    if not anchor:
        return False
    try:
        drive_type = ctypes.windll.kernel32.GetDriveTypeW(anchor)
    except (AttributeError, OSError):
        return False
    return drive_type == _DRIVE_REMOTE


def _is_reparse_or_link(path: Path) -> bool:
    """Return True if path is a symlink, NTFS junction, or Windows reparse point."""
    try:
        st = os.lstat(path)
    except OSError:
        return False
    if stat.S_ISLNK(st.st_mode):
        return True
    isjunction = getattr(os.path, "isjunction", None)
    if isjunction is not None:
        try:
            if isjunction(path):
                return True
        except OSError:
            return False
    attrs = getattr(st, "st_file_attributes", 0)
    return bool(attrs & _FILE_ATTRIBUTE_REPARSE_POINT)


def _is_safe_local_abs_path(raw: str, *, allow_verbatim_drive: bool = False) -> bool:
    """Return True only for an absolute local Windows drive path without traversal or ADS."""
    if not isinstance(raw, str) or not raw or not raw.strip():
        return False
    text = _strip_verbatim_drive(raw) if allow_verbatim_drive else raw
    if "\x00" in text or any(ord(ch) < 32 for ch in text) or '"' in text:
        return False
    if _URL_SCHEME_RE.match(text):
        return False
    if text.startswith("\\\\") or text.startswith("//"):
        return False
    if not _WINDOWS_DRIVE_ABS_RE.match(text):
        return False
    if ":" in text[2:]:
        return False
    segments = re.split(r"[\\/]", text[2:])
    if any(seg == ".." for seg in segments):
        return False
    if _is_remote_drive(Path(text)):
        return False
    return True


def _norm_win_key(raw: str | os.PathLike[str]) -> str:
    """Case- and separator-insensitive Windows path key without following links."""
    text = _strip_verbatim_drive(os.fspath(raw))
    text = text.replace("/", "\\")
    normalized = os.path.normpath(text)
    return normalized.lower()


def _same_win_path(left: str | os.PathLike[str], right: str | os.PathLike[str]) -> bool:
    """Compare two Windows paths across casing, slashes, verbatim prefixes, and 8.3 names.

    Never equates a symlink/junction with its target.
    """
    left_str = _strip_verbatim_drive(os.fspath(left))
    right_str = _strip_verbatim_drive(os.fspath(right))
    if _norm_win_key(left_str) == _norm_win_key(right_str):
        return True
    left_path = Path(left_str)
    right_path = Path(right_str)
    if (
        os.path.lexists(left_path)
        and os.path.lexists(right_path)
        and not _is_reparse_or_link(left_path)
        and not _is_reparse_or_link(right_path)
    ):
        with contextlib.suppress(OSError):
            return os.path.samefile(left_path, right_path)
    return False


def _parse_pathext(env: Mapping[str, str]) -> tuple[str, ...]:
    """Parse runnable Windows executable extensions from PATHEXT, preferring .exe first."""
    raw = _env_get(env, "PATHEXT")
    if not raw.strip():
        return _DEFAULT_PATHEXT
    parsed: list[str] = []
    for item in raw.split(";"):
        ext = item.strip().lower()
        if ext in _ALLOWED_PATHEXT and ext not in parsed:
            parsed.append(ext)
    if not parsed:
        return _DEFAULT_PATHEXT
    if ".exe" in parsed:
        parsed.remove(".exe")
        parsed.insert(0, ".exe")
    return tuple(parsed)


def _split_safe_path_dirs(env: Mapping[str, str]) -> list[Path]:
    """Return unique safe local absolute directories from Windows PATH (never cwd)."""
    raw = _env_get(env, "PATH")
    if not raw:
        return []
    dirs: list[Path] = []
    seen: set[str] = set()
    for entry in raw.split(";"):
        cleaned = entry.strip().strip('"').strip()
        if not cleaned or cleaned in (".", ".\\", "./"):
            continue
        if not _is_safe_local_abs_path(cleaned):
            continue
        key = _norm_win_key(cleaned)
        if key in seen:
            continue
        seen.add(key)
        dirs.append(Path(os.path.normpath(cleaned)))
    return dirs


def _env_root_dirs(env: Mapping[str, str]) -> tuple[list[Path], list[Path], list[Path], list[Path]]:
    """Collect deduplicated safe local absolute (homes, local_appdata, appdata, program_files)."""
    def _collect(candidates: list[str | Path]) -> list[Path]:
        found: list[Path] = []
        seen: set[str] = set()
        for item in candidates:
            text = os.fspath(item).strip().strip('"').strip()
            if not _is_safe_local_abs_path(text):
                continue
            key = _norm_win_key(text)
            if key in seen:
                continue
            seen.add(key)
            found.append(Path(os.path.normpath(text)))
        return found

    homes = _collect([_env_get(env, "HOME"), _env_get(env, "USERPROFILE")])
    local_appdata = _collect(
        [_env_get(env, "LOCALAPPDATA"), *(home / "AppData" / "Local" for home in homes)]
    )
    appdata = _collect(
        [_env_get(env, "APPDATA"), *(home / "AppData" / "Roaming" for home in homes)]
    )
    program_files = _collect(
        [_env_get(env, "ProgramFiles"), _env_get(env, "ProgramFiles(x86)")]
    )
    return homes, local_appdata, appdata, program_files


def _safe_is_file(path: Path) -> bool:
    """Return True if path is a regular file (or link to one), ignoring OS access errors."""
    try:
        return path.is_file()
    except OSError:
        return False


def _runnable_candidate(candidate: Path, extensions: tuple[str, ...]) -> Path | None:
    """Resolve a safe local absolute executable path using allowed PATHEXT extensions."""
    raw = str(candidate)
    if not _is_safe_local_abs_path(raw):
        return None
    suffix = candidate.suffix.lower()
    if suffix:
        if suffix in extensions and _safe_is_file(candidate):
            return candidate
        return None
    for ext in extensions:
        with_ext = Path(f"{raw}{ext}")
        if _safe_is_file(with_ext):
            return with_ext
    return None


def _find_app_binary(app_id: str, env: Mapping[str, str]) -> Path | None:
    """Find an installed app executable via Windows PATH and trusted local locations (no cwd)."""
    extensions = _parse_pathext(env)
    path_dirs = _split_safe_path_dirs(env)
    homes, local_appdata, appdata, program_files = _env_root_dirs(env)

    candidates: list[Path] = []
    seen: set[str] = set()

    def _add(candidate: Path | str) -> None:
        text = os.fspath(candidate).strip().strip('"').strip()
        if not _is_safe_local_abs_path(text):
            return
        key = _norm_win_key(text)
        if key in seen:
            return
        seen.add(key)
        candidates.append(Path(os.path.normpath(text)))

    if app_id == "rex":
        rex_bin_dir = _env_get(env, "REX_BIN_DIR").strip().strip('"').strip()
        if _is_safe_local_abs_path(rex_bin_dir):
            _add(Path(rex_bin_dir) / "rex")
        for directory in path_dirs:
            _add(directory / "rex")
        for local in local_appdata:
            _add(local / "Programs" / "rex" / "rex.exe")
            _add(local / "rex" / "rex.exe")
            _add(local / "rex" / "bin" / "rex.exe")
            _add(local / "Microsoft" / "WinGet" / "Links" / "rex")
        for pf in program_files:
            _add(pf / "Rex" / "rex.exe")
        for home in homes:
            _add(home / ".local" / "bin" / "rex")
            _add(home / ".cargo" / "bin" / "rex.exe")
            _add(home / "scoop" / "shims" / "rex")

    elif app_id == "desktop":
        explicit = _env_get(env, "HERDR_APP_BIN_PATH").strip().strip('"').strip()
        if explicit:
            _add(explicit)
        for directory in path_dirs:
            _add(directory / "herdr-app")
        for local in local_appdata:
            _add(local / "Programs" / "herdr-app" / "herdr-app.exe")
            _add(local / "Programs" / "Herdr" / "herdr-app.exe")
            _add(local / "herdr-app" / "herdr-app.exe")
            _add(local / "Microsoft" / "WinGet" / "Links" / "herdr-app")
        for pf in program_files:
            _add(pf / "herdr-app" / "herdr-app.exe")
            _add(pf / "Herdr" / "herdr-app.exe")
        for home in homes:
            _add(home / ".local" / "bin" / "herdr-app")
            _add(home / ".cargo" / "bin" / "herdr-app.exe")
            _add(home / "scoop" / "shims" / "herdr-app")

    elif app_id == "tui":
        explicit = _env_get(env, "HERDR_BIN_PATH").strip().strip('"').strip()
        if explicit:
            _add(explicit)
        for directory in path_dirs:
            _add(directory / "herdr")
        for local in local_appdata:
            _add(local / "Programs" / "herdr" / "herdr.exe")
            _add(local / "herdr" / "herdr.exe")
            _add(local / "herdr" / "bin" / "herdr.exe")
            _add(local / "Microsoft" / "WinGet" / "Links" / "herdr")
        for pf in program_files:
            _add(pf / "herdr" / "herdr.exe")
            _add(pf / "Herdr" / "herdr.exe")
        for home in homes:
            _add(home / ".local" / "bin" / "herdr")
            _add(home / ".cargo" / "bin" / "herdr.exe")
            _add(home / "scoop" / "shims" / "herdr")

    elif app_id == "claude":
        for directory in path_dirs:
            _add(directory / "claude")
        for home in homes:
            _add(home / ".local" / "bin" / "claude")
            _add(home / ".claude" / "local" / "claude")
            _add(home / "scoop" / "shims" / "claude")
            _add(home / ".bun" / "bin" / "claude")
        for roaming in appdata:
            _add(roaming / "npm" / "claude")
        for local in local_appdata:
            _add(local / "Programs" / "claude" / "claude.exe")
            _add(local / "Programs" / "claude-code" / "claude.exe")
            _add(local / "pnpm" / "claude")
            _add(local / "Volta" / "bin" / "claude")
            _add(local / "Microsoft" / "WinGet" / "Links" / "claude")

    elif app_id == "codex":
        for directory in path_dirs:
            _add(directory / "codex")
        for home in homes:
            _add(home / ".local" / "bin" / "codex")
            _add(home / ".cargo" / "bin" / "codex.exe")
            _add(home / "scoop" / "shims" / "codex")
            _add(home / ".bun" / "bin" / "codex")
        for local in local_appdata:
            _add(local / "Programs" / "OpenAI" / "Codex" / "bin" / "codex.exe")
            _add(local / "Programs" / "codex" / "codex.exe")
            _add(local / "pnpm" / "codex")
            _add(local / "Volta" / "bin" / "codex")
            _add(local / "Microsoft" / "WinGet" / "Links" / "codex")
        for roaming in appdata:
            _add(roaming / "npm" / "codex")

    else:
        return None

    for candidate in candidates:
        resolved = _runnable_candidate(candidate, extensions)
        if resolved is not None:
            return resolved
    return None


def detect() -> list[str]:
    """Return installed app IDs among rex, desktop, tui, claude, codex.

    Checks Windows PATH (strictly local absolute entries, never cwd) and
    trusted local installation locations derived from environment roots.
    Purely read-only; never modifies files or registers any host.
    """
    env = os.environ
    return [app_id for app_id in DETECTABLE_HOSTS if _find_app_binary(app_id, env) is not None]


def _validate_host(host: str) -> str:
    if not isinstance(host, str):
        raise RuntimeError(
            f"Host ID must be a string ('rex', 'desktop', or 'tui'), got {type(host).__name__}."
        )
    if host in ("claude", "codex"):
        raise RuntimeError(
            f"'{host}' is an agent runtime, not a registerable host. "
            "Register 'rex', 'desktop', or 'tui' instead."
        )
    if host not in REGISTERABLE_HOSTS:
        raise RuntimeError(
            f"Unsupported host {host!r}. Expected one of: {', '.join(REGISTERABLE_HOSTS)}."
        )
    return host


def _check_no_reparse_ancestors(path: Path, label: str) -> None:
    for component in reversed([path, *path.parents]):
        if not os.path.lexists(component):
            break
        if _is_reparse_or_link(component):
            raise RuntimeError(
                f"Refusing link or reparse point in {label}: {component}."
            )


def _validate_dest(dest: Path | str | os.PathLike[str], *, must_exist: bool) -> Path:
    try:
        raw = os.fspath(dest)
    except TypeError as exc:
        raise RuntimeError(
            f"Installation destination must be a Path, got {type(dest).__name__}."
        ) from exc
    if not isinstance(raw, str) or not _is_safe_local_abs_path(raw):
        raise RuntimeError(
            f"Installation destination must be an absolute local Windows directory path: {raw!r}."
        )
    resolved = Path(os.path.normpath(raw))
    if len(resolved.parts) <= 1:
        raise RuntimeError(f"Refusing drive root as installation destination: {resolved}.")
    _check_no_reparse_ancestors(resolved, "installation destination")
    if must_exist:
        if not os.path.lexists(resolved):
            raise RuntimeError(f"Installation destination does not exist: {resolved}.")
        try:
            st = os.lstat(resolved)
        except OSError as exc:
            raise RuntimeError(
                f"Could not inspect installation destination {resolved}: {_sanitize_text(exc)}."
            ) from exc
        if not stat.S_ISDIR(st.st_mode):
            raise RuntimeError(
                f"Installation destination is not a regular directory: {resolved}."
            )
    elif os.path.lexists(resolved):
        try:
            st = os.lstat(resolved)
        except OSError as exc:
            raise RuntimeError(
                f"Could not inspect installation destination {resolved}: {_sanitize_text(exc)}."
            ) from exc
        if not stat.S_ISDIR(st.st_mode):
            raise RuntimeError(
                f"Installation destination is not a regular directory: {resolved}."
            )
    return resolved


def _require_regular_file(path: Path, label: str) -> Path:
    _check_no_reparse_ancestors(path, label)
    if not os.path.lexists(path):
        raise RuntimeError(
            f"Missing {label} at {path}. Reinstall Namedrop into its destination and retry."
        )
    try:
        st = os.lstat(path)
    except OSError as exc:
        raise RuntimeError(f"Could not inspect {label} at {path}: {_sanitize_text(exc)}.") from exc
    if _is_reparse_or_link(path) or not stat.S_ISREG(st.st_mode):
        raise RuntimeError(f"Expected a regular file for {label}: {path}.")
    return path


def _resolve_home(env: Mapping[str, str]) -> Path:
    for var in ("HOME", "USERPROFILE"):
        raw = _env_get(env, var).strip().strip('"').strip()
        if _is_safe_local_abs_path(raw):
            home = Path(os.path.normpath(raw))
            _check_no_reparse_ancestors(home, var)
            return home
    raise RuntimeError(
        "Could not determine user home directory: neither HOME nor USERPROFILE is set to an "
        "absolute local Windows path."
    )


def _resolve_state_dir(dest: Path, env: Mapping[str, str]) -> Path:
    explicit = _env_get(env, "NAMEDROP_STATE_DIR").strip().strip('"').strip()
    if explicit:
        if not _is_safe_local_abs_path(explicit):
            raise RuntimeError(
                f"NAMEDROP_STATE_DIR must be an absolute local Windows path: {explicit!r}."
            )
        state = Path(os.path.normpath(explicit))
        _check_no_reparse_ancestors(state, "NAMEDROP_STATE_DIR")
        return state

    manifest_path = dest / INSTALL_MANIFEST_FILENAME
    if os.path.lexists(manifest_path) and not _is_reparse_or_link(manifest_path):
        try:
            st = os.lstat(manifest_path)
            if stat.S_ISREG(st.st_mode):
                data = json.loads(manifest_path.read_text(encoding="utf-8"))
                recorded = data.get("state_dir") if isinstance(data, dict) else None
                if isinstance(recorded, str) and _is_safe_local_abs_path(recorded):
                    state = Path(os.path.normpath(recorded))
                    _check_no_reparse_ancestors(state, "recorded state_dir")
                    return state
        except (OSError, UnicodeDecodeError, ValueError):
            pass

    state = dest / "state"
    _check_no_reparse_ancestors(state, "state directory")
    return state


def _env_set(env: dict[str, str], name: str, value: str) -> None:
    target = name.lower()
    for key in [k for k in env if k.lower() == target and k != name]:
        env.pop(key, None)
    env[name] = value


def _build_subprocess_env(
    dest: Path,
    *,
    home: Path | None = None,
    state_dir: Path | None = None,
) -> dict[str, str]:
    """Construct child environment with HOME, optional state dir, and bundled Python on PATH."""
    env = dict(os.environ)
    _env_set(env, "PYTHONDONTWRITEBYTECODE", "1")
    _env_set(env, "PYTHONUTF8", "1")

    if home is not None and not _env_get(env, "HOME").strip():
        _env_set(env, "HOME", str(home))
    if state_dir is not None:
        _env_set(env, "NAMEDROP_STATE_DIR", str(state_dir))

    bundled_python_dir = dest / "python"
    bundled_python_exe = bundled_python_dir / "python.exe"
    has_bundled_python = False
    with contextlib.suppress(OSError):
        has_bundled_python = (
            os.path.lexists(bundled_python_dir)
            and not _is_reparse_or_link(bundled_python_dir)
            and stat.S_ISDIR(os.lstat(bundled_python_dir).st_mode)
            and os.path.lexists(bundled_python_exe)
            and not _is_reparse_or_link(bundled_python_exe)
            and stat.S_ISREG(os.lstat(bundled_python_exe).st_mode)
        )
    if has_bundled_python:
        py_dir_str = str(bundled_python_dir)
        path_key = next((k for k in env if k.lower() == "path"), "PATH")
        current_path = env.get(path_key, "")
        existing_entries = [e.strip().strip('"') for e in current_path.split(";") if e.strip()]
        if not existing_entries or _norm_win_key(existing_entries[0]) != _norm_win_key(py_dir_str):
            env[path_key] = f"{py_dir_str};{current_path}" if current_path else py_dir_str

    return env


def _run_subprocess(
    args: list[str],
    *,
    env: dict[str, str],
    cwd: Path,
    timeout: float,
    label: str,
) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(
            args,
            cwd=str(cwd),
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            creationflags=_SUBPROCESS_CREATIONFLAGS,
            check=False,
        )
    except subprocess.TimeoutExpired as exc:
        raise RuntimeError(
            f"{label} timed out after {timeout:.0f}s. Ensure the target host is responsive and retry."
        ) from exc
    except OSError as exc:
        raise RuntimeError(f"Could not run {label}: {_sanitize_text(exc)}") from exc


def _extract_namedrop_error(result: subprocess.CompletedProcess[str]) -> str:
    raw_out = (result.stdout or "").strip()
    if raw_out:
        with contextlib.suppress(ValueError):
            payload = json.loads(raw_out)
            if isinstance(payload, dict):
                err = payload.get("error")
                if isinstance(err, dict) and isinstance(err.get("message"), str) and err["message"].strip():
                    return _sanitize_text(err["message"])
                if isinstance(err, str) and err.strip():
                    return _sanitize_text(err)
                msg = payload.get("message")
                if isinstance(msg, str) and msg.strip():
                    return _sanitize_text(msg)
    raw_err = (result.stderr or "").strip()
    if raw_err:
        return _sanitize_text(raw_err)
    if raw_out:
        return _sanitize_text(raw_out)
    return f"exited with status {result.returncode}"


def _extract_cli_error(result: subprocess.CompletedProcess[str]) -> str:
    raw_out = (result.stdout or "").strip()
    if raw_out:
        with contextlib.suppress(ValueError):
            payload = json.loads(raw_out)
            if isinstance(payload, dict):
                err = payload.get("error")
                if isinstance(err, dict) and isinstance(err.get("message"), str) and err["message"].strip():
                    return _sanitize_text(err["message"])
                if isinstance(err, str) and err.strip():
                    return _sanitize_text(err)
    raw_err = (result.stderr or "").strip()
    if raw_err:
        return _sanitize_text(raw_err)
    if raw_out:
        return _sanitize_text(raw_out)
    return f"exited with status {result.returncode}"


def _read_json_record(path: Path, label: str) -> dict | None:
    """Read an optional JSON object record, failing closed on links or corruption."""
    if not os.path.lexists(path):
        return None
    _check_no_reparse_ancestors(path, label)
    try:
        st = os.lstat(path)
    except OSError as exc:
        raise RuntimeError(
            f"Could not inspect existing {label} at {path}: {_sanitize_text(exc)}."
        ) from exc
    if _is_reparse_or_link(path) or not stat.S_ISREG(st.st_mode):
        raise RuntimeError(
            f"Existing {label} at {path} is not a regular file. Inspect it before retrying."
        )
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, ValueError) as exc:
        raise RuntimeError(
            f"Could not read existing {label} at {path}: {_sanitize_text(exc)}. "
            "Inspect or remove the damaged record before retrying."
        ) from exc
    if not isinstance(data, dict):
        raise RuntimeError(
            f"Existing {label} at {path} is not a JSON object. Inspect it before retrying."
        )
    return data


def _read_install_state_record(home: Path) -> str | None:
    """Read ~/.config/namedrop/state-directory if present, failing closed on links."""
    record_path = home / ".config" / "namedrop" / "state-directory"
    if not os.path.lexists(record_path):
        return None
    _check_no_reparse_ancestors(record_path, "Namedrop install record")
    try:
        st = os.lstat(record_path)
    except OSError as exc:
        raise RuntimeError(
            f"Could not inspect Namedrop install record at {record_path}: {_sanitize_text(exc)}."
        ) from exc
    if _is_reparse_or_link(record_path) or not stat.S_ISREG(st.st_mode):
        raise RuntimeError(
            f"Existing Namedrop install record at {record_path} is not a regular file. "
            "Inspect it before retrying."
        )
    try:
        text = record_path.read_text(encoding="utf-8").strip()
    except (OSError, UnicodeDecodeError) as exc:
        raise RuntimeError(
            f"Could not read Namedrop install record at {record_path}: {_sanitize_text(exc)}."
        ) from exc
    return text or None


def _record_owned_by_dest(record: dict, *, exe: Path, state_dir: Path) -> bool:
    """Return True only when a host record (rex.json / hc.json) belongs to this dest."""
    rec_state = record.get("state")
    if not isinstance(rec_state, str) or not rec_state.strip():
        return False
    if not _same_win_path(rec_state, state_dir):
        return False
    rec_launcher = record.get("launcher")
    if rec_launcher is not None:
        if not isinstance(rec_launcher, str) or not rec_launcher.strip():
            return False
        if not _same_win_path(rec_launcher, exe):
            return False
    return True


def _check_no_unrelated_standalone_record(
    *,
    host_label: str,
    record_path: Path,
    home: Path,
    dest: Path,
    exe: Path,
    state_dir: Path,
) -> None:
    """Prevent hijacking a preexisting Rex/Desktop or shared-package registration."""
    existing = _read_json_record(record_path, f"{host_label} registration record")
    if existing is not None and not _record_owned_by_dest(existing, exe=exe, state_dir=state_dir):
        owner_hint = existing.get("launcher") or existing.get("state") or str(record_path)
        raise RuntimeError(
            f"{host_label} is already registered with another Namedrop installation "
            f"({_sanitize_text(owner_hint)}). Remove that registration first before "
            f"registering {dest}."
        )

    recorded_state = _read_install_state_record(home)
    if (
        recorded_state is not None
        and _is_safe_local_abs_path(recorded_state, allow_verbatim_drive=True)
        and not _same_win_path(recorded_state, state_dir)
    ):
        state_record_path = home / ".config" / "namedrop" / "state-directory"
        raise RuntimeError(
            "Namedrop's shared agent integrations are already registered to another installation "
            f"({_sanitize_text(recorded_state)} in {state_record_path}). Remove that "
            f"installation's host registrations before registering {dest}."
        )


@contextlib.contextmanager
def _hold_removed_retirement_marker(state_dir: Path):
    """Temporarily set aside a `reason: removed` marker so re-registering dest succeeds.

    Restores the marker if registration fails; deletes the aside copy only on success.
    Refuses `herdr_handoff` or unreadable markers without modifying them.
    """
    runtime_dir = state_dir / "runtime"
    marker = runtime_dir / "retired.json"
    aside = runtime_dir / "retired.aside.json"

    if not os.path.lexists(marker):
        yield
        return

    _check_no_reparse_ancestors(marker, "Namedrop retirement marker")
    try:
        st = os.lstat(marker)
    except OSError as exc:
        raise RuntimeError(
            f"Could not inspect Namedrop retirement marker at {marker}: {_sanitize_text(exc)}."
        ) from exc
    if _is_reparse_or_link(marker) or not stat.S_ISREG(st.st_mode):
        raise RuntimeError(
            f"Namedrop retirement marker at {marker} is not a regular file."
        )
    try:
        payload = json.loads(marker.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, ValueError) as exc:
        raise RuntimeError(
            f"Could not read Namedrop retirement marker at {marker}: {_sanitize_text(exc)}."
        ) from exc
    if not isinstance(payload, dict):
        raise RuntimeError(f"Invalid Namedrop retirement marker in {marker}.")

    reason = payload.get("reason")
    if reason == "herdr_handoff":
        successor = payload.get("successor") or "Herdr"
        raise RuntimeError(
            f"Namedrop state in {state_dir} was handed off to {successor}. "
            "Use that installation instead of re-registering this state directory."
        )
    if reason != "removed":
        raise RuntimeError(
            f"Namedrop state in {state_dir} has an unsupported retirement marker ({reason!r})."
        )

    if os.path.lexists(aside) and _is_reparse_or_link(aside):
        raise RuntimeError(f"Refusing link or reparse point at {aside}.")

    moved = False
    try:
        try:
            os.replace(marker, aside)
        except OSError as exc:
            raise RuntimeError(
                f"Could not temporarily clear Namedrop retirement marker {marker}: "
                f"{_sanitize_text(exc)}."
            ) from exc
        moved = True
        yield
    except BaseException:
        if moved and os.path.lexists(aside) and not os.path.lexists(marker):
            with contextlib.suppress(OSError):
                os.replace(aside, marker)
        raise
    else:
        if moved:
            with contextlib.suppress(OSError):
                aside.unlink(missing_ok=True)


def _register_rex(dest: Path) -> None:
    exe = _require_regular_file(dest / "bin" / "namedrop.exe", "installed bin/namedrop.exe")
    home = _resolve_home(os.environ)
    state_dir = _resolve_state_dir(dest, os.environ)
    record_path = home / ".config" / "namedrop" / "rex.json"

    _check_no_unrelated_standalone_record(
        host_label="Rex",
        record_path=record_path,
        home=home,
        dest=dest,
        exe=exe,
        state_dir=state_dir,
    )

    env = _build_subprocess_env(dest, home=home, state_dir=state_dir)
    cmd = [str(exe), "--json", "install", "--input-json", CONFIRMED_INPUT_JSON]

    with _hold_removed_retirement_marker(state_dir):
        result = _run_subprocess(
            cmd,
            env=env,
            cwd=dest,
            timeout=REX_TIMEOUT_SECONDS,
            label="Namedrop Rex registration",
        )

    if result.returncode != 0:
        detail = _extract_namedrop_error(result)
        raise RuntimeError(f"Rex registration failed: {detail}")

    try:
        payload = json.loads(result.stdout)
    except ValueError as exc:
        raise RuntimeError(
            "Rex registration returned unexpected non-JSON output from bin/namedrop.exe."
        ) from exc
    if not isinstance(payload, dict) or payload.get("status") != "ok":
        detail = _extract_namedrop_error(result)
        raise RuntimeError(f"Rex registration did not succeed: {detail}")


def _remove_rex(dest: Path) -> None:
    exe = _require_regular_file(dest / "bin" / "namedrop.exe", "installed bin/namedrop.exe")
    home = _resolve_home(os.environ)
    state_dir = _resolve_state_dir(dest, os.environ)
    record_path = home / ".config" / "namedrop" / "rex.json"

    existing = _read_json_record(record_path, "Rex registration record")
    if existing is None or not _record_owned_by_dest(existing, exe=exe, state_dir=state_dir):
        return

    env = _build_subprocess_env(dest, home=home, state_dir=state_dir)
    cmd = [str(exe), "--json", "install", "--remove", "--input-json", CONFIRMED_INPUT_JSON]
    result = _run_subprocess(
        cmd,
        env=env,
        cwd=dest,
        timeout=REX_TIMEOUT_SECONDS,
        label="Namedrop Rex unregistration",
    )

    if result.returncode != 0:
        detail = _extract_namedrop_error(result)
        raise RuntimeError(f"Rex unregistration failed: {detail}")

    try:
        payload = json.loads(result.stdout)
    except ValueError as exc:
        raise RuntimeError(
            "Rex unregistration returned unexpected non-JSON output from bin/namedrop.exe."
        ) from exc
    if not isinstance(payload, dict) or payload.get("status") != "ok":
        detail = _extract_namedrop_error(result)
        raise RuntimeError(f"Rex unregistration did not succeed: {detail}")
    data = payload.get("data")
    if isinstance(data, dict) and data.get("removed") is False:
        msg = data.get("message") or "Rex registration was not removed."
        raise RuntimeError(f"Rex unregistration did not complete: {_sanitize_text(msg)}")


def _register_desktop(dest: Path) -> None:
    exe = _require_regular_file(dest / "bin" / "namedrop.exe", "installed bin/namedrop.exe")
    home = _resolve_home(os.environ)
    state_dir = _resolve_state_dir(dest, os.environ)
    record_path = home / ".config" / "namedrop" / "hc.json"

    _check_no_unrelated_standalone_record(
        host_label="Herdr Desktop",
        record_path=record_path,
        home=home,
        dest=dest,
        exe=exe,
        state_dir=state_dir,
    )

    env = _build_subprocess_env(dest, home=home, state_dir=state_dir)
    cmd = [str(exe), "--json", "hc", "install", "--input-json", CONFIRMED_INPUT_JSON]

    with _hold_removed_retirement_marker(state_dir):
        result = _run_subprocess(
            cmd,
            env=env,
            cwd=dest,
            timeout=DESKTOP_TIMEOUT_SECONDS,
            label="Namedrop Herdr Desktop registration",
        )

    if result.returncode != 0:
        detail = _extract_namedrop_error(result)
        raise RuntimeError(f"Herdr Desktop registration failed: {detail}")

    try:
        payload = json.loads(result.stdout)
    except ValueError as exc:
        raise RuntimeError(
            "Herdr Desktop registration returned unexpected non-JSON output from bin/namedrop.exe."
        ) from exc
    if not isinstance(payload, dict) or payload.get("status") != "ok":
        detail = _extract_namedrop_error(result)
        raise RuntimeError(f"Herdr Desktop registration did not succeed: {detail}")


def _remove_desktop(dest: Path) -> None:
    exe = _require_regular_file(dest / "bin" / "namedrop.exe", "installed bin/namedrop.exe")
    home = _resolve_home(os.environ)
    state_dir = _resolve_state_dir(dest, os.environ)
    record_path = home / ".config" / "namedrop" / "hc.json"

    existing = _read_json_record(record_path, "Herdr Desktop registration record")
    if existing is None or not _record_owned_by_dest(existing, exe=exe, state_dir=state_dir):
        return

    env = _build_subprocess_env(dest, home=home, state_dir=state_dir)
    cmd = [str(exe), "--json", "hc", "install", "--remove", "--input-json", CONFIRMED_INPUT_JSON]
    result = _run_subprocess(
        cmd,
        env=env,
        cwd=dest,
        timeout=DESKTOP_TIMEOUT_SECONDS,
        label="Namedrop Herdr Desktop unregistration",
    )

    if result.returncode != 0:
        detail = _extract_namedrop_error(result)
        raise RuntimeError(f"Herdr Desktop unregistration failed: {detail}")

    try:
        payload = json.loads(result.stdout)
    except ValueError as exc:
        raise RuntimeError(
            "Herdr Desktop unregistration returned unexpected non-JSON output from bin/namedrop.exe."
        ) from exc
    if not isinstance(payload, dict) or payload.get("status") != "ok":
        detail = _extract_namedrop_error(result)
        raise RuntimeError(f"Herdr Desktop unregistration did not succeed: {detail}")
    data = payload.get("data")
    if isinstance(data, dict) and data.get("removed") is False:
        msg = data.get("message") or "Herdr Desktop registration was not removed."
        raise RuntimeError(f"Herdr Desktop unregistration did not complete: {_sanitize_text(msg)}")


def _require_herdr_cli() -> Path:
    herdr = _find_app_binary("tui", os.environ)
    if herdr is None:
        raise RuntimeError(
            "Herdr TUI ('herdr') was not found on PATH or in trusted local installation "
            "locations. Install Herdr TUI and ensure 'herdr.exe' is available before retrying."
        )
    return herdr


def _inspect_tui_namedrop_plugin(
    herdr_exe: Path,
    *,
    env: dict[str, str],
    cwd: Path,
) -> dict | None:
    """Query `herdr plugin list --plugin namedrop --json` and return the namedrop entry if any."""
    result = _run_subprocess(
        [str(herdr_exe), "plugin", "list", "--plugin", "namedrop", "--json"],
        env=env,
        cwd=cwd,
        timeout=TUI_TIMEOUT_SECONDS,
        label="Herdr TUI plugin list",
    )
    if result.returncode != 0:
        detail = _extract_cli_error(result)
        raise RuntimeError(
            f"Could not inspect existing Herdr TUI plugins: {detail}. "
            "Start the intended Herdr TUI server and retry."
        )
    try:
        payload = json.loads(result.stdout)
    except ValueError as exc:
        raise RuntimeError(
            "Could not parse JSON from 'herdr plugin list --plugin namedrop --json'. "
            "Refusing to modify Herdr TUI plugin registration without verifying existing plugins."
        ) from exc

    if not isinstance(payload, dict):
        raise RuntimeError(
            "Unexpected response from 'herdr plugin list --plugin namedrop --json': "
            "expected a JSON object."
        )
    if payload.get("error"):
        raise RuntimeError(
            f"Herdr TUI plugin list returned an error: {_extract_cli_error(result)}."
        )
    result_obj = payload.get("result")
    plugins = result_obj.get("plugins") if isinstance(result_obj, dict) else None
    if not isinstance(plugins, list) or not all(isinstance(entry, dict) for entry in plugins):
        raise RuntimeError(
            "Unexpected 'result.plugins' payload from 'herdr plugin list --plugin namedrop --json'. "
            "Refusing to modify Herdr TUI plugin registration."
        )

    matches = [entry for entry in plugins if entry.get("plugin_id") == "namedrop"]
    if not matches:
        return None
    if len(matches) > 1:
        raise RuntimeError(
            "Herdr TUI reported multiple 'namedrop' plugin registrations. "
            "Inspect 'herdr plugin list --plugin namedrop --json' before changing registration."
        )
    return matches[0]


def _tui_entry_matches_dest(entry: dict, dest: Path) -> bool:
    source = entry.get("source")
    kind = source.get("kind") if isinstance(source, dict) else None
    plugin_root = entry.get("plugin_root")
    if kind != "local" or not isinstance(plugin_root, str) or not plugin_root.strip():
        return False
    if not _is_safe_local_abs_path(plugin_root, allow_verbatim_drive=True):
        return False
    return _same_win_path(plugin_root, dest)


def _register_tui(dest: Path) -> None:
    manifest = dest / "herdr-plugin.toml"
    if os.path.lexists(manifest):
        _require_regular_file(manifest, "herdr-plugin.toml")
    binary = dest / "bin" / "namedrop.exe"
    if os.path.lexists(binary):
        _require_regular_file(binary, "installed bin/namedrop.exe")

    herdr_exe = _require_herdr_cli()
    env = _build_subprocess_env(dest)
    existing = _inspect_tui_namedrop_plugin(herdr_exe, env=env, cwd=dest)

    if existing is not None and not _tui_entry_matches_dest(existing, dest):
        source = existing.get("source")
        kind = source.get("kind") if isinstance(source, dict) else None
        plugin_root = existing.get("plugin_root")
        if kind == "github":
            raise RuntimeError(
                "Herdr TUI already has a GitHub-managed 'namedrop' plugin installed. "
                "Uninstall it with 'herdr plugin uninstall namedrop' before linking this local "
                "installation, rather than overwriting the managed plugin."
            )
        if kind == "local" and isinstance(plugin_root, str) and plugin_root.strip():
            raise RuntimeError(
                f"Herdr TUI already has 'namedrop' linked to another directory ({plugin_root}). "
                f"Run 'herdr plugin unlink namedrop' before linking {dest}."
            )
        raise RuntimeError(
            f"Herdr TUI already has an unrelated 'namedrop' plugin registration "
            f"(source={kind!r}, root={plugin_root!r}). Inspect "
            "'herdr plugin list --plugin namedrop --json' before changing it."
        )

    result = _run_subprocess(
        [str(herdr_exe), "plugin", "link", str(dest), "--enabled"],
        env=env,
        cwd=dest,
        timeout=TUI_TIMEOUT_SECONDS,
        label="Herdr TUI plugin link",
    )
    if result.returncode != 0:
        detail = _extract_cli_error(result)
        raise RuntimeError(
            f"Herdr TUI plugin link failed: {detail}. "
            "Ensure the intended Herdr TUI server is running and retry."
        )
    if result.stdout.strip():
        with contextlib.suppress(ValueError):
            payload = json.loads(result.stdout)
            if isinstance(payload, dict) and payload.get("error"):
                raise RuntimeError(
                    f"Herdr TUI plugin link failed: {_extract_cli_error(result)}."
                )


def _remove_tui(dest: Path) -> None:
    herdr_exe = _require_herdr_cli()
    env = _build_subprocess_env(dest)
    cwd = Path(tempfile.gettempdir())
    with contextlib.suppress(OSError):
        if os.path.lexists(dest) and not _is_reparse_or_link(dest) and stat.S_ISDIR(os.lstat(dest).st_mode):
            cwd = dest

    existing = _inspect_tui_namedrop_plugin(herdr_exe, env=env, cwd=cwd)
    if existing is None or not _tui_entry_matches_dest(existing, dest):
        return

    result = _run_subprocess(
        [str(herdr_exe), "plugin", "unlink", "namedrop"],
        env=env,
        cwd=cwd,
        timeout=TUI_TIMEOUT_SECONDS,
        label="Herdr TUI plugin unlink",
    )
    if result.returncode != 0:
        detail = _extract_cli_error(result)
        raise RuntimeError(f"Herdr TUI plugin unlink failed: {detail}.")
    if result.stdout.strip():
        with contextlib.suppress(ValueError):
            payload = json.loads(result.stdout)
            if isinstance(payload, dict):
                if payload.get("error"):
                    raise RuntimeError(
                        f"Herdr TUI plugin unlink failed: {_extract_cli_error(result)}."
                    )
                res_obj = payload.get("result")
                if isinstance(res_obj, dict) and res_obj.get("removed") is False:
                    raise RuntimeError(
                        "Herdr TUI reported that plugin 'namedrop' was not unlinked."
                    )


def register(host: str, dest: Path) -> None:
    """Register Namedrop at dest with an explicitly requested host ('rex', 'desktop', or 'tui')."""
    host_id = _validate_host(host)
    resolved_dest = _validate_dest(dest, must_exist=True)
    if host_id == "rex":
        _register_rex(resolved_dest)
    elif host_id == "desktop":
        _register_desktop(resolved_dest)
    elif host_id == "tui":
        _register_tui(resolved_dest)


def remove(host: str, dest: Path) -> None:
    """Unregister Namedrop at dest from an explicitly requested host ('rex', 'desktop', or 'tui').

    Leaves unrelated preexisting host registrations untouched.
    """
    host_id = _validate_host(host)
    resolved_dest = _validate_dest(dest, must_exist=(host_id != "tui"))
    if host_id == "rex":
        _remove_rex(resolved_dest)
    elif host_id == "desktop":
        _remove_desktop(resolved_dest)
    elif host_id == "tui":
        _remove_tui(resolved_dest)
