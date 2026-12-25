"""Windows user-invoked updater for Namedrop.

Windows equivalent of scripts/update.sh / scripts/update.py. Supports:
  - Opening the Herdr Update Namedrop tab (--open)
  - Checking or updating an explicit installed destination (--dest) from either:
      1. A local Windows release .zip archive + detached .sha256 (--archive)
      2. Official GitHub Releases over strict HTTPS only (TLS 1.2+, certificate
         and hostname verification, strict host/redirect allowlist, mandatory
         detached .sha256 + internal SHA256SUMS verification)
  - Reusing scripts/install_windows.py for explicit destination validation,
    reparse/link rejection, checksum verification, PE32+ validation, state
    schema compatibility, staged atomic replacement, and full rollback on error.

Standard library only. Never modifies real user profiles or defaults --dest.
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import http.client
import json
import os
from pathlib import Path
import platform
import re
import shutil
import ssl
import stat
import subprocess
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request

sys.dont_write_bytecode = True

_SCRIPTS_DIR = Path(__file__).resolve().parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

import install_windows as iw  # noqa: E402

TARGET = iw.TARGET
OFFICIAL_OWNER = "ericbust"
OFFICIAL_REPO = "namedrop"
DEFAULT_OPEN_ENTRYPOINT = "update-windows"

RELEASES_API_URL = (
    f"https://api.github.com/repos/{OFFICIAL_OWNER}/{OFFICIAL_REPO}/releases?per_page=30"
)
RELEASE_BY_TAG_API_TEMPLATE = (
    f"https://api.github.com/repos/{OFFICIAL_OWNER}/{OFFICIAL_REPO}/releases/tags/v{{version}}"
)
RELEASE_TAG_PAGE_TEMPLATE = (
    f"https://github.com/{OFFICIAL_OWNER}/{OFFICIAL_REPO}/releases/tag/v{{version}}"
)
RELEASE_DOWNLOAD_BASE = (
    f"https://github.com/{OFFICIAL_OWNER}/{OFFICIAL_REPO}/releases/download"
)

ALLOWED_API_HOSTS = frozenset({"api.github.com"})
ALLOWED_ASSET_HOSTS = frozenset(
    {
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
        "github-releases.githubusercontent.com",
    }
)

SEMVER_RE = re.compile(
    r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-exp\.(0|[1-9][0-9]*))?$"
)
ENTRYPOINT_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")

MAX_VERSION_LEN = 64
MAX_VERSION_PART = (1 << 64) - 1
MAX_API_RESPONSE_BYTES = 2 * 1024 * 1024
MAX_CHECKSUM_BYTES = 4096
MAX_ARCHIVE_BYTES = iw.MAX_SINGLE_FILE_BYTES
MAX_REDIRECTS = 5
DEFAULT_TIMEOUT_SECONDS = 30
MIN_TIMEOUT_SECONDS = 1
MAX_TIMEOUT_SECONDS = 120

USER_AGENT = "namedrop-windows-updater"

EX_USAGE = iw.EX_USAGE
EX_DATAERR = iw.EX_DATAERR
EX_UNAVAILABLE = iw.EX_UNAVAILABLE

VALID_CHANNELS = ("auto", "stable", "experimental")


class UpdateError(Exception):
    def __init__(self, message: str, exit_code: int = 2) -> None:
        super().__init__(message)
        self.exit_code = exit_code


def safe_text(value: object, *, limit: int = 512) -> str:
    """Strip non-printable control characters so remote text cannot inject terminal escapes."""
    text = "".join(ch if ch.isprintable() else " " for ch in str(value))
    return text[:limit]


def parse_version(value: object, *, label: str = "version") -> tuple[int, int, int, bool, int]:
    """Validate and convert a Namedrop version string into a comparable sort key."""
    if not isinstance(value, str) or len(value) > MAX_VERSION_LEN:
        raise UpdateError(
            f"Invalid {label} {value!r}: expected MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-exp.N.",
            EX_DATAERR,
        )
    match = SEMVER_RE.fullmatch(value)
    if not match:
        raise UpdateError(
            f"Invalid {label} {value!r}: expected MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-exp.N.",
            EX_DATAERR,
        )
    major, minor, patch, exp = match.groups()
    parts = [int(major), int(minor), int(patch)]
    exp_num = int(exp) if exp is not None else 0
    if any(part > MAX_VERSION_PART for part in (*parts, exp_num)):
        raise UpdateError(f"{label} component exceeds 64-bit integer range: {value!r}.", EX_DATAERR)
    return (parts[0], parts[1], parts[2], exp is None, exp_num)


def is_prerelease(version: str) -> bool:
    return "-exp." in version


def version_core(version: str) -> str:
    return version.partition("-exp.")[0]


def is_channel_allowed(
    installed: str,
    candidate: str,
    *,
    channel: str = "auto",
    github_prerelease: bool = False,
) -> tuple[bool, str | None]:
    """Check whether `candidate` is permitted for `installed` on `channel`."""
    if channel not in VALID_CHANNELS:
        raise UpdateError(
            f"Invalid channel {channel!r}; expected one of: {', '.join(VALID_CHANNELS)}.",
            EX_USAGE,
        )
    candidate_pre = is_prerelease(candidate) or github_prerelease
    if channel == "stable":
        if candidate_pre:
            return (
                False,
                f"Release {candidate} is a pre-release and is not allowed on the stable channel.",
            )
        return True, None
    if channel == "experimental":
        return True, None
    # channel == "auto": mirrors scripts/check-update.py offered() semantics.
    if not candidate_pre:
        return True, None
    if not is_prerelease(installed):
        return (
            False,
            f"Installed version {installed} is on the stable channel; refusing experimental "
            f"release {candidate}. Pass --channel experimental to opt in.",
        )
    if github_prerelease and not is_prerelease(candidate):
        return (
            False,
            f"Release {candidate} is marked pre-release without an -exp.N suffix on the auto channel.",
        )
    if version_core(candidate) != version_core(installed):
        return (
            False,
            f"Installed pre-release {installed} only auto-updates to later {version_core(installed)}-exp.N "
            f"pre-releases or newer stable releases; refusing {candidate}. "
            "Pass --channel experimental to switch series.",
        )
    return True, None


def evaluate_version_transition(
    installed: str,
    candidate: str,
    *,
    channel: str = "auto",
    github_prerelease: bool = False,
) -> str:
    """Validate upgrading from `installed` to `candidate`.

    Returns "up_to_date" or "update_available". Raises UpdateError on downgrades
    or channel policy violations.
    """
    installed_key = parse_version(installed, label="installed version")
    candidate_key = parse_version(candidate, label="target version")
    if candidate_key == installed_key:
        return "up_to_date"
    if candidate_key < installed_key:
        raise UpdateError(
            f"Refusing downgrade from installed version {installed} to older version {candidate}.",
            EX_DATAERR,
        )
    allowed, reason = is_channel_allowed(
        installed,
        candidate,
        channel=channel,
        github_prerelease=github_prerelease,
    )
    if not allowed:
        raise UpdateError(reason or f"Release {candidate} is not allowed on channel {channel}.", EX_DATAERR)
    return "update_available"


def expected_asset_names(version: str) -> tuple[str, str]:
    parse_version(version, label="release version")
    archive_name = f"namedrop-{version}-{TARGET}.zip"
    return archive_name, f"{archive_name}.sha256"


def expected_asset_urls(version: str) -> tuple[str, str]:
    archive_name, checksum_name = expected_asset_names(version)
    prefix = f"{RELEASE_DOWNLOAD_BASE}/v{version}"
    return f"{prefix}/{archive_name}", f"{prefix}/{checksum_name}"


def validate_https_url(
    url: str,
    *,
    allowed_hosts: frozenset[str],
    label: str = "URL",
) -> urllib.parse.SplitResult:
    """Strictly validate that a URL is HTTPS on default port 443 to an allowlisted host."""
    if not isinstance(url, str) or not url:
        raise UpdateError(f"Empty {label} is not permitted.", EX_DATAERR)
    if any(ord(ch) <= 32 or ord(ch) == 127 for ch in url):
        raise UpdateError(f"Invalid whitespace or control character in {label}.", EX_DATAERR)

    parsed = urllib.parse.urlsplit(url)
    if parsed.scheme.lower() != "https":
        raise UpdateError(
            f"Insecure or unsupported URL scheme {parsed.scheme!r} for {label}; only https:// is permitted.",
            EX_DATAERR,
        )
    if parsed.username is not None or parsed.password is not None:
        raise UpdateError(f"Credentials in {label} are not permitted.", EX_DATAERR)
    try:
        port = parsed.port
    except ValueError as error:
        raise UpdateError(f"Invalid port in {label}: {error}", EX_DATAERR) from error
    if port is not None and port != 443:
        raise UpdateError(
            f"Non-standard HTTPS port {port} is not permitted for {label}.", EX_DATAERR
        )
    if parsed.fragment:
        raise UpdateError(f"URL fragment is not permitted in {label}.", EX_DATAERR)

    host = (parsed.hostname or "").lower()
    if not host or host.endswith(".") or host not in allowed_hosts:
        raise UpdateError(
            f"Refusing untrusted host {host!r} for {label}.", EX_DATAERR
        )
    if not parsed.path.startswith("/"):
        raise UpdateError(f"Invalid URL path for {label}.", EX_DATAERR)
    decoded_path = urllib.parse.unquote(parsed.path)
    if "\\" in decoded_path or ".." in decoded_path.split("/"):
        raise UpdateError(f"Path traversal or backslash is not permitted in {label}.", EX_DATAERR)
    return parsed


def build_ssl_context() -> ssl.SSLContext:
    """Create a hardened TLS 1.2+ SSLContext with mandatory certificate and hostname verification."""
    context = ssl.create_default_context()
    context.check_hostname = True
    context.verify_mode = ssl.CERT_REQUIRED
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    return context


class _SecureHTTPSRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Redirect handler that enforces HTTPS, host allowlist, and hop limits on every redirect."""

    max_redirections = MAX_REDIRECTS

    def __init__(self, *, allowed_hosts: frozenset[str], max_redirects: int = MAX_REDIRECTS) -> None:
        self.allowed_hosts = allowed_hosts
        self.max_redirects = max_redirects

    def http_error_302(self, req, fp, code, msg, headers):
        if "location" in headers:
            newurl = headers["location"]
        elif "uri" in headers:
            newurl = headers["uri"]
        else:
            raise UpdateError(
                f"HTTPS redirect (HTTP {code}) missing Location header.", EX_UNAVAILABLE
            )
        resolved = urllib.parse.urljoin(req.full_url, newurl)
        validate_https_url(
            resolved, allowed_hosts=self.allowed_hosts, label="redirect target"
        )
        return super().http_error_302(req, fp, code, msg, headers)

    http_error_301 = http_error_303 = http_error_307 = http_error_308 = http_error_302

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if code not in (301, 302, 303, 307, 308):
            raise UpdateError(
                f"Refusing unexpected HTTP redirect status {code}.", EX_UNAVAILABLE
            )
        count = getattr(req, "_namedrop_redirect_count", 0) + 1
        if count > self.max_redirects:
            raise UpdateError(
                f"Too many HTTPS redirects (exceeded {self.max_redirects}).", EX_UNAVAILABLE
            )
        resolved = urllib.parse.urljoin(req.full_url, newurl)
        validate_https_url(
            resolved, allowed_hosts=self.allowed_hosts, label="redirect target"
        )
        new_req = urllib.request.Request(
            resolved,
            headers={
                "User-Agent": USER_AGENT,
                "Accept": req.get_header("Accept", "*/*"),
            },
            method="GET",
        )
        new_req._namedrop_redirect_count = count  # type: ignore[attr-defined]
        return new_req


def build_secure_opener(
    *,
    allowed_hosts: frozenset[str],
    ssl_context: ssl.SSLContext | None = None,
) -> urllib.request.OpenerDirector:
    """Build an OpenerDirector that speaks ONLY verified HTTPS (no HTTP/file/FTP/proxy)."""
    opener = urllib.request.OpenerDirector()
    opener.add_handler(urllib.request.HTTPSHandler(context=ssl_context or build_ssl_context()))
    opener.add_handler(
        _SecureHTTPSRedirectHandler(allowed_hosts=allowed_hosts, max_redirects=MAX_REDIRECTS)
    )
    opener.add_handler(urllib.request.HTTPErrorProcessor())
    opener.add_handler(urllib.request.HTTPDefaultErrorHandler())
    return opener


class SecureHTTPSFetcher:
    """Strict HTTPS-only fetcher with bounded streaming reads and host/redirect pinning."""

    def __init__(self, *, opener_factory=None) -> None:
        self._opener_factory = opener_factory or build_secure_opener

    def _open(
        self,
        url: str,
        *,
        allowed_hosts: frozenset[str],
        accept: str,
        timeout: int,
        label: str,
    ):
        validate_https_url(url, allowed_hosts=allowed_hosts, label=label)
        opener = self._opener_factory(allowed_hosts=allowed_hosts)
        req = urllib.request.Request(
            url,
            headers={
                "User-Agent": USER_AGENT,
                "Accept": accept,
            },
            method="GET",
        )
        try:
            response = opener.open(req, timeout=timeout)
        except UpdateError:
            raise
        except urllib.error.HTTPError as error:
            status = getattr(error, "code", 0)
            if status in (403, 429):
                raise UpdateError(
                    f"HTTPS request for {label} was refused or rate-limited (HTTP {status}). "
                    "Retry later or update from a local --archive.",
                    EX_UNAVAILABLE,
                ) from error
            if status == 404:
                raise UpdateError(
                    f"Official release resource not found for {label} (HTTP 404).",
                    EX_UNAVAILABLE,
                ) from error
            raise UpdateError(
                f"HTTPS request for {label} failed with HTTP {status}.",
                EX_UNAVAILABLE,
            ) from error
        except ssl.SSLError as error:
            raise UpdateError(
                f"TLS verification failed for {label}: {safe_text(error)}", EX_UNAVAILABLE
            ) from error
        except (urllib.error.URLError, TimeoutError, http.client.HTTPException, OSError) as error:
            reason = getattr(error, "reason", error)
            if isinstance(reason, ssl.SSLError):
                raise UpdateError(
                    f"TLS verification failed for {label}: {safe_text(reason)}", EX_UNAVAILABLE
                ) from error
            raise UpdateError(
                f"HTTPS request failed for {label}: {safe_text(reason)}", EX_UNAVAILABLE
            ) from error

        status = getattr(response, "status", None)
        if status is None and hasattr(response, "getcode"):
            status = response.getcode()
        if status is not None and status != 200:
            with contextlib.suppress(Exception):
                response.close()
            raise UpdateError(
                f"Unexpected HTTP status {status} for {label}.", EX_UNAVAILABLE
            )

        final_url = response.geturl() if hasattr(response, "geturl") else url
        try:
            validate_https_url(
                final_url, allowed_hosts=allowed_hosts, label=f"{label} final URL"
            )
        except BaseException:
            with contextlib.suppress(Exception):
                response.close()
            raise
        return response

    def fetch_bytes(
        self,
        url: str,
        *,
        allowed_hosts: frozenset[str],
        accept: str,
        max_bytes: int,
        timeout: int,
        label: str,
    ) -> bytes:
        response = self._open(
            url,
            allowed_hosts=allowed_hosts,
            accept=accept,
            timeout=timeout,
            label=label,
        )
        with contextlib.closing(response):
            chunks: list[bytes] = []
            total = 0
            while True:
                chunk = response.read(65536)
                if not chunk:
                    break
                total += len(chunk)
                if total > max_bytes:
                    raise UpdateError(
                        f"Remote response for {label} exceeded size limit ({max_bytes} bytes).",
                        EX_DATAERR,
                    )
                chunks.append(chunk)
        return b"".join(chunks)

    def download_to_file(
        self,
        url: str,
        dest_path: Path,
        *,
        allowed_hosts: frozenset[str],
        max_bytes: int,
        timeout: int,
        label: str,
    ) -> tuple[int, str]:
        if os.path.lexists(dest_path):
            raise UpdateError(
                f"Refusing to overwrite existing temporary download path: {dest_path}",
                EX_DATAERR,
            )
        response = self._open(
            url,
            allowed_hosts=allowed_hosts,
            accept="application/octet-stream",
            timeout=timeout,
            label=label,
        )
        digest = hashlib.sha256()
        total = 0
        try:
            with contextlib.closing(response), dest_path.open("xb") as stream:
                while True:
                    chunk = response.read(256 * 1024)
                    if not chunk:
                        break
                    total += len(chunk)
                    if total > max_bytes:
                        raise UpdateError(
                            f"Remote download for {label} exceeded size limit ({max_bytes} bytes).",
                            EX_DATAERR,
                        )
                    digest.update(chunk)
                    stream.write(chunk)
                stream.flush()
                os.fsync(stream.fileno())
        except BaseException:
            dest_path.unlink(missing_ok=True)
            raise
        if total == 0:
            dest_path.unlink(missing_ok=True)
            raise UpdateError(f"Remote download for {label} was empty.", EX_DATAERR)
        return total, digest.hexdigest()


def parse_release_record(record: object) -> dict | None:
    """Validate and extract a Namedrop Windows x86_64 release entry from GitHub Releases JSON."""
    if not isinstance(record, dict):
        return None
    draft = record.get("draft", False)
    if type(draft) is not bool:
        raise UpdateError("Malformed release metadata: 'draft' must be boolean.", EX_DATAERR)
    if draft:
        return None

    prerelease = record.get("prerelease", False)
    if type(prerelease) is not bool:
        raise UpdateError("Malformed release metadata: 'prerelease' must be boolean.", EX_DATAERR)

    tag_name = record.get("tag_name")
    if not isinstance(tag_name, str) or not tag_name.startswith("v"):
        return None
    version_str = tag_name[1:]
    try:
        parse_version(version_str, label="release tag")
    except UpdateError:
        return None

    assets = record.get("assets")
    if not isinstance(assets, list):
        return None

    archive_name, checksum_name = expected_asset_names(version_str)
    expected_archive_url, expected_checksum_url = expected_asset_urls(version_str)

    found: dict[str, dict] = {}
    for asset in assets:
        if not isinstance(asset, dict):
            continue
        name = asset.get("name")
        if name not in (archive_name, checksum_name):
            continue
        if name in found:
            raise UpdateError(
                f"Malformed release metadata for {tag_name}: duplicate asset {name!r}.",
                EX_DATAERR,
            )
        url = asset.get("browser_download_url")
        expected_url = expected_archive_url if name == archive_name else expected_checksum_url
        if not isinstance(url, str) or url != expected_url:
            raise UpdateError(
                f"Refusing release {tag_name}: asset {name!r} download URL does not match "
                f"the official GitHub release URL.",
                EX_DATAERR,
            )
        validate_https_url(url, allowed_hosts=ALLOWED_ASSET_HOSTS, label=f"asset {name}")
        size = asset.get("size")
        if size is not None:
            max_allowed = MAX_ARCHIVE_BYTES if name == archive_name else MAX_CHECKSUM_BYTES
            if type(size) is not int or size <= 0 or size > max_allowed:
                raise UpdateError(
                    f"Refusing release {tag_name}: asset {name!r} has invalid size {size!r}.",
                    EX_DATAERR,
                )
        found[name] = {"name": name, "url": url, "size": size}

    if archive_name not in found or checksum_name not in found:
        return None

    published_at = record.get("published_at")
    return {
        "version": version_str,
        "tag_name": tag_name,
        "prerelease": prerelease,
        "published_at": published_at if isinstance(published_at, str) else None,
        "release_url": RELEASE_TAG_PAGE_TEMPLATE.format(version=version_str),
        "archive_name": archive_name,
        "checksum_name": checksum_name,
        "archive_url": found[archive_name]["url"],
        "checksum_url": found[checksum_name]["url"],
    }


def resolve_official_release(
    *,
    installed_version: str,
    requested_version: str | None,
    channel: str,
    fetcher: SecureHTTPSFetcher,
    timeout: int,
) -> tuple[str, dict | None]:
    """Query GitHub Releases over HTTPS and pick the eligible official Windows release.

    Returns (outcome, release_info) where outcome is "update_available" or "up_to_date".
    """
    if requested_version is not None:
        # Validate version & channel safeguards BEFORE making any HTTPS request.
        transition = evaluate_version_transition(
            installed_version, requested_version, channel=channel
        )
        if transition == "up_to_date":
            return "up_to_date", None

        api_url = RELEASE_BY_TAG_API_TEMPLATE.format(version=requested_version)
        raw = fetcher.fetch_bytes(
            api_url,
            allowed_hosts=ALLOWED_API_HOSTS,
            accept="application/vnd.github+json",
            max_bytes=MAX_API_RESPONSE_BYTES,
            timeout=timeout,
            label=f"release v{requested_version} metadata",
        )
        try:
            payload = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as error:
            raise UpdateError(
                f"Malformed JSON from GitHub Releases API: {safe_text(error)}", EX_DATAERR
            ) from error
        if not isinstance(payload, dict):
            raise UpdateError("Malformed release object from GitHub Releases API.", EX_DATAERR)
        if payload.get("draft") is True:
            raise UpdateError(
                f"Official release v{requested_version} is a draft and cannot be installed.",
                EX_UNAVAILABLE,
            )
        parsed = parse_release_record(payload)
        if parsed is None or parsed["version"] != requested_version:
            archive_name, checksum_name = expected_asset_names(requested_version)
            raise UpdateError(
                f"Official release v{requested_version} is missing required Windows x86_64 "
                f"assets ({archive_name} and {checksum_name}).",
                EX_UNAVAILABLE,
            )
        # Re-check channel with GitHub's prerelease flag included.
        evaluate_version_transition(
            installed_version,
            parsed["version"],
            channel=channel,
            github_prerelease=parsed["prerelease"],
        )
        return "update_available", parsed

    raw = fetcher.fetch_bytes(
        RELEASES_API_URL,
        allowed_hosts=ALLOWED_API_HOSTS,
        accept="application/vnd.github+json",
        max_bytes=MAX_API_RESPONSE_BYTES,
        timeout=timeout,
        label="official releases list",
    )
    try:
        payload = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as error:
        raise UpdateError(
            f"Malformed JSON from GitHub Releases API: {safe_text(error)}", EX_DATAERR
        ) from error
    if not isinstance(payload, list):
        raise UpdateError("Expected a JSON list from GitHub Releases API.", EX_DATAERR)

    installed_key = parse_version(installed_version, label="installed version")
    candidates: list[dict] = []
    for item in payload:
        parsed = parse_release_record(item)
        if parsed is None:
            continue
        candidate_key = parse_version(parsed["version"], label="release version")
        if candidate_key <= installed_key:
            continue
        allowed, _ = is_channel_allowed(
            installed_version,
            parsed["version"],
            channel=channel,
            github_prerelease=parsed["prerelease"],
        )
        if allowed:
            candidates.append(parsed)

    if not candidates:
        return "up_to_date", None

    newest = max(candidates, key=lambda rec: parse_version(rec["version"], label="release version"))
    return "update_available", newest


def validate_detached_checksum_bytes(data: bytes, expected_archive_name: str) -> str:
    """Validate a downloaded .zip.sha256 payload before downloading the archive."""
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError as error:
        raise UpdateError("Downloaded checksum file is not valid UTF-8.", EX_DATAERR) from error
    lines = [line for line in text.splitlines() if line.strip()]
    if len(lines) != 1:
        raise UpdateError(
            f"Malformed checksum file for {expected_archive_name}: expected 1 line.",
            EX_DATAERR,
        )
    match = iw.SHA256_LINE_RE.fullmatch(lines[0])
    if not match:
        raise UpdateError(
            f"Malformed SHA-256 checksum line for {expected_archive_name}.", EX_DATAERR
        )
    digest, listed_name = match.group(1), match.group(2)
    if listed_name != expected_archive_name:
        raise UpdateError(
            f"Downloaded checksum file names {listed_name!r}, not {expected_archive_name!r}.",
            EX_DATAERR,
        )
    return digest


def _check_host(check_host: bool) -> None:
    if sys.version_info < (3, 11):
        raise UpdateError(
            "Update Namedrop on Windows requires Python 3.11 or newer.", EX_UNAVAILABLE
        )
    if not check_host:
        return
    machine = platform.machine().upper()
    if sys.platform != "win32" or machine not in ("AMD64", "X86_64"):
        raise UpdateError(
            f"Namedrop Windows updater runs on Windows x86_64 only; this machine reports "
            f"{platform.system()} {platform.machine()}.",
            EX_UNAVAILABLE,
        )


def _runtime_needs_session_refresh(previous_runtime: dict | None, incoming_runtime: dict | None) -> bool:
    if not previous_runtime or not incoming_runtime:
        return True
    for key in ("runtime_protocol", "live_upgrade_epoch", "collaboration_protocol"):
        if previous_runtime.get(key) != incoming_runtime.get(key):
            return True
    prev_schema = previous_runtime.get("state_schema")
    next_schema = incoming_runtime.get("state_schema")
    if prev_schema == next_schema:
        return False
    return not (
        incoming_runtime.get("command_gate") == 1
        and prev_schema in (incoming_runtime.get("live_migrate_from") or [])
    )


def _default_is_tty() -> bool:
    return bool(sys.stdin.isatty() and sys.stdout.isatty())


def _default_confirm(prompt: str) -> bool:
    try:
        answer = input(prompt)
    except EOFError:
        return False
    return answer.strip().lower() in ("y", "yes")


def open_update_tab(
    *,
    entrypoint: str = DEFAULT_OPEN_ENTRYPOINT,
    env: dict[str, str] | None = None,
    run_fn=None,
) -> int:
    """Open the Update Namedrop tab in Herdr (Windows equivalent of update.sh --open)."""
    if not isinstance(entrypoint, str) or not ENTRYPOINT_RE.fullmatch(entrypoint):
        raise UpdateError(
            f"Invalid Herdr entrypoint name {entrypoint!r}.", EX_USAGE
        )
    environ = os.environ if env is None else env
    workspace = environ.get("HERDR_WORKSPACE_ID", "")
    socket_path = environ.get("HERDR_SOCKET_PATH", "")
    if not workspace or workspace.startswith("-") or any(ord(c) < 32 for c in workspace):
        raise UpdateError(
            "Missing or invalid HERDR_WORKSPACE_ID; invoke Update Namedrop from a Herdr workspace.",
            EX_USAGE,
        )
    if not socket_path or any(ord(c) < 32 for c in socket_path):
        raise UpdateError(
            "Missing or invalid HERDR_SOCKET_PATH; invoke Update Namedrop from a Herdr workspace.",
            EX_USAGE,
        )

    herdr_override = environ.get("HERDR_BIN_PATH")
    if herdr_override:
        try:
            herdr_path = iw.validate_local_path(
                herdr_override,
                label="HERDR_BIN_PATH",
                must_exist=True,
                exit_code=EX_UNAVAILABLE,
            )
        except iw.InstallerError as error:
            raise UpdateError(str(error), error.exit_code) from error
        if not stat.S_ISREG(os.lstat(herdr_path).st_mode):
            raise UpdateError(f"HERDR_BIN_PATH is not a regular file: {herdr_path}", EX_UNAVAILABLE)
        herdr_bin = str(herdr_path)
    else:
        found = shutil.which("herdr", path=environ.get("PATH"))
        if not found:
            raise UpdateError(
                "Could not find 'herdr' on PATH. Open Update Namedrop from Herdr or set HERDR_BIN_PATH.",
                EX_UNAVAILABLE,
            )
        herdr_bin = found

    cmd = [
        herdr_bin,
        "plugin",
        "pane",
        "open",
        "--plugin",
        "namedrop",
        "--entrypoint",
        entrypoint,
        "--placement",
        "tab",
        "--workspace",
        workspace,
        "--focus",
        "--env",
        "NAMEDROP_TAB_PYTHON=" + sys.executable,
    ]
    runner = run_fn or subprocess.run
    try:
        completed = runner(cmd, env=dict(environ), stdin=subprocess.DEVNULL)
    except OSError as error:
        raise UpdateError(
            f"Failed to launch Herdr update tab: {safe_text(error)}", EX_UNAVAILABLE
        ) from error
    return int(completed.returncode)


@contextlib.contextmanager
def _leave_dest_cwd(dest: Path, fallback_dir: Path):
    """Avoid holding an open CWD handle inside dest while replacing files on Windows."""
    try:
        original = Path.cwd()
    except OSError:
        yield
        return
    norm_orig = os.path.normcase(os.path.normpath(str(original)))
    norm_dest = os.path.normcase(os.path.normpath(str(dest)))
    inside_dest = norm_orig == norm_dest or norm_orig.startswith(norm_dest + os.sep)
    if not inside_dest:
        yield
        return
    os.chdir(fallback_dir)
    try:
        yield
    finally:
        with contextlib.suppress(OSError):
            os.chdir(original)


def update_windows(
    *,
    dest: Path,
    archive: Path | None = None,
    checksum: Path | None = None,
    version: str | None = None,
    channel: str = "auto",
    state_dir: Path | None = None,
    check_only: bool = False,
    yes: bool = False,
    timeout: int = DEFAULT_TIMEOUT_SECONDS,
    check_host: bool = True,
    fetcher: SecureHTTPSFetcher | None = None,
    is_tty_fn=None,
    confirm_fn=None,
    _install_hooks: dict | None = None,
) -> dict:
    """Check or atomically update an existing Namedrop Windows installation."""
    _check_host(check_host)

    if channel not in VALID_CHANNELS:
        raise UpdateError(
            f"Invalid channel {channel!r}; expected one of: {', '.join(VALID_CHANNELS)}.",
            EX_USAGE,
        )
    if type(timeout) is not int or not (MIN_TIMEOUT_SECONDS <= timeout <= MAX_TIMEOUT_SECONDS):
        raise UpdateError(
            f"Timeout must be an integer between {MIN_TIMEOUT_SECONDS} and {MAX_TIMEOUT_SECONDS} seconds.",
            EX_USAGE,
        )
    if checksum is not None and archive is None:
        raise UpdateError(
            "--checksum can only be used together with --archive.", EX_USAGE
        )
    if version is not None:
        parse_version(version, label="--version")

    try:
        validated_dest = iw.validate_dest_path(dest, must_exist=True)
        if state_dir is not None:
            resolved_state = iw.validate_state_dir(state_dir, validated_dest)
        else:
            resolved_state = None
        # Fail closed on missing/corrupt/tampered install or unfinished tx BEFORE any network call.
        iw.validate_installation(dest=validated_dest, check_host=check_host)
        before_manifest = iw._read_install_manifest(validated_dest)
    except iw.InstallerError as error:
        raise UpdateError(str(error), error.exit_code) from error

    if (validated_dest / "Namedrop-Setup.exe").is_file() and not check_only:
        raise UpdateError(
            "Download the latest Namedrop-Setup.exe from https://github.com/ericbust/namedrop/releases "
            "and run it to update this installation.", iw.EX_USAGE
        )
    installed_version: str = before_manifest["version"]
    parse_version(installed_version, label="installed version")
    before_binary_sha = before_manifest.get("binary_sha256")
    before_runtime = before_manifest.get("runtime")

    if resolved_state is None:
        recorded_state = before_manifest.get("state_dir")
        try:
            if isinstance(recorded_state, str) and recorded_state:
                resolved_state = iw.validate_state_dir(recorded_state, validated_dest)
            else:
                resolved_state = iw.validate_state_dir(validated_dest / "state", validated_dest)
        except iw.InstallerError as error:
            raise UpdateError(str(error), error.exit_code) from error

    tty_check = is_tty_fn or _default_is_tty
    confirm = confirm_fn or _default_confirm

    def _base_result(
        *,
        outcome: str,
        source_kind: str,
        target_version: str | None,
        archive_sha256: str | None = None,
        release_url: str | None = None,
        archive_url: str | None = None,
        checksum_url: str | None = None,
        incoming_runtime: dict | None = None,
        changed: bool = False,
        final_version: str | None = None,
    ) -> dict:
        return {
            "status": "ok",
            "operation": "update",
            "outcome": outcome,
            "source_kind": source_kind,
            "dest": str(validated_dest),
            "state_dir": str(resolved_state),
            "installed_version": installed_version,
            "previous_version": installed_version,
            "target_version": target_version,
            "version": final_version or installed_version,
            "channel": channel,
            "archive_sha256": archive_sha256,
            "executable": str(validated_dest / "bin" / "namedrop.exe"),
            "release_url": release_url,
            "archive_url": archive_url,
            "checksum_url": checksum_url,
            "session_refresh_recommended": (
                _runtime_needs_session_refresh(before_runtime, incoming_runtime)
                if incoming_runtime is not None
                else False
            ),
            "changed": changed,
        }

    def _confirm_install(
        *,
        target_version: str,
        source_summary: str,
    ) -> bool:
        if yes:
            return True
        if not tty_check():
            raise UpdateError(
                "Interactive confirmation requires a terminal; pass --yes to confirm "
                "non-interactively, or --check-only to inspect without changing files.",
                EX_USAGE,
            )
        prompt = (
            f"Update Namedrop {installed_version} -> {target_version} "
            f"({source_summary}) in {validated_dest}? [y/N] "
        )
        return bool(confirm(prompt))

    def _verify_unchanged_before_apply() -> None:
        try:
            current_manifest = iw._read_install_manifest(validated_dest)
        except iw.InstallerError as error:
            raise UpdateError(str(error), error.exit_code) from error
        if (
            current_manifest.get("version") != installed_version
            or current_manifest.get("binary_sha256") != before_binary_sha
        ):
            raise UpdateError(
                "Installed Namedrop changed while waiting for confirmation; "
                "re-run the updater to review the current installation.",
                EX_DATAERR,
            )

    # ------------------------------------------------------------------
    # Path 1: Local offline archive update (--archive)
    # ------------------------------------------------------------------
    if archive is not None:
        with tempfile.TemporaryDirectory(prefix="namedrop-win-update-local-") as temp_dir:
            temp_root = Path(temp_dir)
            try:
                local_archive = iw.validate_local_path(
                    archive,
                    label="archive (--archive)",
                    must_exist=True,
                    exit_code=EX_DATAERR,
                )
                local_checksum = (
                    iw.validate_local_path(
                        checksum,
                        label="checksum (--checksum)",
                        must_exist=True,
                        exit_code=EX_DATAERR,
                    )
                    if checksum is not None
                    else None
                )
                package = iw.extract_and_validate_archive(
                    local_archive,
                    temp_root / "inspect",
                    checksum_path=local_checksum,
                    require_checksum=True,
                )
            except iw.InstallerError as error:
                raise UpdateError(str(error), error.exit_code) from error

            archive_version: str = package["version"]
            if version is not None and archive_version != version:
                raise UpdateError(
                    f"Archive version {archive_version!r} does not match requested --version {version!r}.",
                    EX_DATAERR,
                )

            transition = evaluate_version_transition(
                installed_version, archive_version, channel=channel
            )
            if transition == "up_to_date":
                return _base_result(
                    outcome="up_to_date",
                    source_kind="local_archive",
                    target_version=archive_version,
                    archive_sha256=package["archive_sha256"],
                    incoming_runtime=package["runtime"],
                    changed=False,
                )

            try:
                iw._check_state_schema_compatible(resolved_state, package["runtime"])
            except iw.InstallerError as error:
                raise UpdateError(str(error), error.exit_code) from error

            if check_only:
                return _base_result(
                    outcome="update_available",
                    source_kind="local_archive",
                    target_version=archive_version,
                    archive_sha256=package["archive_sha256"],
                    incoming_runtime=package["runtime"],
                    changed=False,
                )

            if not _confirm_install(
                target_version=archive_version,
                source_summary=f"local archive {local_archive.name}",
            ):
                return _base_result(
                    outcome="cancelled",
                    source_kind="local_archive",
                    target_version=archive_version,
                    archive_sha256=package["archive_sha256"],
                    incoming_runtime=package["runtime"],
                    changed=False,
                )

            _verify_unchanged_before_apply()
            try:
                with _leave_dest_cwd(validated_dest, temp_root):
                    install_result = iw.install_archive(
                        archive=local_archive,
                        dest=validated_dest,
                        checksum=local_checksum,
                        require_checksum=True,
                        state_dir=resolved_state,
                        require_existing=True,
                        check_host=check_host,
                        _hooks=_install_hooks,
                    )
                    post_validation = iw.validate_installation(
                        dest=validated_dest, check_host=check_host
                    )
            except iw.InstallerError as error:
                raise UpdateError(str(error), error.exit_code) from error

            if post_validation.get("version") != archive_version:
                raise UpdateError(
                    f"Post-update validation reported version {post_validation.get('version')!r}, "
                    f"expected {archive_version!r}.",
                    EX_DATAERR,
                )

            return _base_result(
                outcome="updated",
                source_kind="local_archive",
                target_version=archive_version,
                archive_sha256=install_result["archive_sha256"],
                incoming_runtime=package["runtime"],
                changed=True,
                final_version=archive_version,
            )

    # ------------------------------------------------------------------
    # Path 2: Official GitHub Releases over strict HTTPS only
    # ------------------------------------------------------------------
    https_fetcher = fetcher or SecureHTTPSFetcher()
    outcome, release = resolve_official_release(
        installed_version=installed_version,
        requested_version=version,
        channel=channel,
        fetcher=https_fetcher,
        timeout=timeout,
    )
    if outcome == "up_to_date" or release is None:
        return _base_result(
            outcome="up_to_date",
            source_kind="https_release",
            target_version=installed_version,
            changed=False,
        )

    target_version: str = release["version"]
    if check_only:
        return _base_result(
            outcome="update_available",
            source_kind="https_release",
            target_version=target_version,
            release_url=release["release_url"],
            archive_url=release["archive_url"],
            checksum_url=release["checksum_url"],
            changed=False,
        )

    if not _confirm_install(
        target_version=target_version,
        source_summary=f"official HTTPS release {release['tag_name']}",
    ):
        return _base_result(
            outcome="cancelled",
            source_kind="https_release",
            target_version=target_version,
            release_url=release["release_url"],
            archive_url=release["archive_url"],
            checksum_url=release["checksum_url"],
            changed=False,
        )

    _verify_unchanged_before_apply()

    with tempfile.TemporaryDirectory(prefix="namedrop-win-update-https-") as temp_dir:
        temp_root = Path(temp_dir)
        download_dir = temp_root / "downloads"
        download_dir.mkdir(parents=False, exist_ok=False)

        checksum_bytes = https_fetcher.fetch_bytes(
            release["checksum_url"],
            allowed_hosts=ALLOWED_ASSET_HOSTS,
            accept="application/octet-stream",
            max_bytes=MAX_CHECKSUM_BYTES,
            timeout=timeout,
            label=release["checksum_name"],
        )
        expected_digest = validate_detached_checksum_bytes(
            checksum_bytes, release["archive_name"]
        )

        downloaded_checksum = download_dir / release["checksum_name"]
        with downloaded_checksum.open("xb") as stream:
            stream.write(checksum_bytes)
            stream.flush()
            os.fsync(stream.fileno())

        downloaded_archive = download_dir / release["archive_name"]
        _, actual_digest = https_fetcher.download_to_file(
            release["archive_url"],
            downloaded_archive,
            allowed_hosts=ALLOWED_ASSET_HOSTS,
            max_bytes=MAX_ARCHIVE_BYTES,
            timeout=timeout,
            label=release["archive_name"],
        )
        if actual_digest != expected_digest:
            raise UpdateError(
                f"Downloaded archive SHA-256 mismatch for {release['archive_name']}: "
                f"expected {expected_digest}, got {actual_digest}.",
                EX_DATAERR,
            )

        try:
            package = iw.extract_and_validate_archive(
                downloaded_archive,
                temp_root / "inspect",
                checksum_path=downloaded_checksum,
                require_checksum=True,
            )
        except iw.InstallerError as error:
            raise UpdateError(str(error), error.exit_code) from error

        if package["version"] != target_version:
            raise UpdateError(
                f"Downloaded archive internal version {package['version']!r} does not match "
                f"official release {target_version!r}.",
                EX_DATAERR,
            )

        try:
            iw._check_state_schema_compatible(resolved_state, package["runtime"])
            with _leave_dest_cwd(validated_dest, temp_root):
                install_result = iw.install_archive(
                    archive=downloaded_archive,
                    dest=validated_dest,
                    checksum=downloaded_checksum,
                    require_checksum=True,
                    state_dir=resolved_state,
                    require_existing=True,
                    check_host=check_host,
                    _hooks=_install_hooks,
                )
                post_validation = iw.validate_installation(
                    dest=validated_dest, check_host=check_host
                )
        except iw.InstallerError as error:
            raise UpdateError(str(error), error.exit_code) from error

        if post_validation.get("version") != target_version:
            raise UpdateError(
                f"Post-update validation reported version {post_validation.get('version')!r}, "
                f"expected {target_version!r}.",
                EX_DATAERR,
            )

        return _base_result(
            outcome="updated",
            source_kind="https_release",
            target_version=target_version,
            archive_sha256=install_result["archive_sha256"],
            release_url=release["release_url"],
            archive_url=release["archive_url"],
            checksum_url=release["checksum_url"],
            incoming_runtime=package["runtime"],
            changed=True,
            final_version=target_version,
        )


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="update_windows.py",
        description=(
            "User-invoked Windows updater for Namedrop. Opens the Herdr Update Namedrop tab "
            "with --open, or safely checks/updates an explicit installed --dest from a local "
            "--archive or official GitHub Releases over strict HTTPS."
        ),
    )
    parser.add_argument(
        "--open",
        action="store_true",
        help="Open the Update Namedrop tab in Herdr (requires HERDR_WORKSPACE_ID and HERDR_SOCKET_PATH).",
    )
    parser.add_argument(
        "--entrypoint",
        default=DEFAULT_OPEN_ENTRYPOINT,
        help=f"Herdr pane entrypoint to open with --open (default: {DEFAULT_OPEN_ENTRYPOINT}).",
    )
    parser.add_argument(
        "--dest",
        default=None,
        help="Explicit isolated absolute path to an existing Namedrop installation (never defaulted).",
    )
    parser.add_argument(
        "--archive",
        default=None,
        help="Path to a local Windows release .zip archive (offline mode; zero network access).",
    )
    parser.add_argument(
        "--checksum",
        default=None,
        help="Path to detached .sha256 file for --archive (auto-detected beside archive if omitted).",
    )
    parser.add_argument(
        "--version",
        default=None,
        help="Explicit target release version (MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-exp.N).",
    )
    parser.add_argument(
        "--channel",
        choices=VALID_CHANNELS,
        default="auto",
        help="Release channel policy: auto (default), stable, or experimental.",
    )
    parser.add_argument(
        "--state-dir",
        default=None,
        help="Explicit isolated absolute state directory to preserve (default: recorded state_dir).",
    )
    parser.add_argument(
        "--check-only",
        action="store_true",
        help="Check installed version and available update without modifying --dest.",
    )
    parser.add_argument(
        "--yes",
        action="store_true",
        help="Confirm installation without interactive terminal prompt.",
    )
    parser.add_argument(
        "--timeout",
        type=int,
        default=DEFAULT_TIMEOUT_SECONDS,
        help=f"HTTPS request timeout in seconds ({MIN_TIMEOUT_SECONDS}-{MAX_TIMEOUT_SECONDS}, default: {DEFAULT_TIMEOUT_SECONDS}).",
    )
    parser.add_argument(
        "--keep-open",
        action="store_true",
        help="Wait for Enter before exiting when running interactively in a terminal.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit structured JSON output.",
    )
    return parser


def _print_result(result: dict, *, as_json: bool) -> None:
    if as_json:
        print(json.dumps(result, indent=2, sort_keys=True))
        return
    outcome = result["outcome"]
    if outcome == "up_to_date":
        print(f"Namedrop {result['installed_version']} is already up to date.")
        print(f"  Destination: {result['dest']}")
    elif outcome == "update_available":
        print(
            f"Update available: Namedrop {result['installed_version']} -> {result['target_version']}."
        )
        print(f"  Destination: {result['dest']}")
        print(f"  Source:      {result['source_kind']}")
        if result.get("release_url"):
            print(f"  Release:     {result['release_url']}")
    elif outcome == "cancelled":
        print("Update cancelled. No files were changed.")
        print(f"  Destination: {result['dest']}")
    elif outcome == "updated":
        print(
            f"Namedrop updated: {result['previous_version']} -> {result['version']}."
        )
        print(f"  Destination: {result['dest']}")
        print(f"  Executable:  {result['executable']}")
        print(f"  State dir:   {result['state_dir']} (preserved)")
        if result.get("archive_sha256"):
            print(f"  SHA-256:     {result['archive_sha256']}")
        if result.get("session_refresh_recommended"):
            print("  Note:        Restart running agent sessions to load the updated runtime.")


def main(
    argv: list[str] | None = None,
    *,
    fetcher: SecureHTTPSFetcher | None = None,
    is_tty_fn=None,
    confirm_fn=None,
    run_fn=None,
) -> int:
    parser = build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as exc:
        code = exc.code if isinstance(exc.code, int) else EX_USAGE
        return 0 if code == 0 else EX_USAGE

    code = 2
    try:
        if args.open:
            conflicting = [
                flag
                for flag, active in (
                    ("--dest", args.dest is not None),
                    ("--archive", args.archive is not None),
                    ("--checksum", args.checksum is not None),
                    ("--version", args.version is not None),
                    ("--state-dir", args.state_dir is not None),
                    ("--check-only", bool(args.check_only)),
                    ("--yes", bool(args.yes)),
                    ("--channel", args.channel != "auto"),
                    ("--keep-open", bool(args.keep_open)),
                    ("--json", bool(args.json)),
                )
                if active
            ]
            if conflicting:
                raise UpdateError(
                    f"--open cannot be combined with: {', '.join(conflicting)}.", EX_USAGE
                )
            code = open_update_tab(entrypoint=args.entrypoint, run_fn=run_fn)
            return code

        if not args.dest:
            raise UpdateError(
                "Explicit installed destination (--dest <absolute-path>) is required, "
                "or pass --open from a Herdr workspace.",
                EX_USAGE,
            )

        result = update_windows(
            dest=Path(args.dest),
            archive=Path(args.archive) if args.archive else None,
            checksum=Path(args.checksum) if args.checksum else None,
            version=args.version,
            channel=args.channel,
            state_dir=Path(args.state_dir) if args.state_dir else None,
            check_only=bool(args.check_only),
            yes=bool(args.yes),
            timeout=args.timeout,
            fetcher=fetcher,
            is_tty_fn=is_tty_fn,
            confirm_fn=confirm_fn,
        )
        _print_result(result, as_json=bool(args.json))
        code = 0
        return code
    except UpdateError as error:
        code = error.exit_code
        if args.json:
            print(
                json.dumps(
                    {
                        "status": "error",
                        "error": safe_text(error),
                        "exit_code": error.exit_code,
                    },
                    indent=2,
                    sort_keys=True,
                )
            )
        else:
            print(safe_text(error), file=sys.stderr)
        return code
    except KeyboardInterrupt:
        code = 130
        if args.json:
            print(
                json.dumps(
                    {
                        "status": "error",
                        "error": "Update interrupted.",
                        "exit_code": 130,
                    },
                    indent=2,
                    sort_keys=True,
                )
            )
        else:
            print("Update interrupted.", file=sys.stderr)
        return code
    except OSError as error:
        code = 2
        if args.json:
            print(
                json.dumps(
                    {"status": "error", "error": safe_text(error), "exit_code": 2},
                    indent=2,
                    sort_keys=True,
                )
            )
        else:
            print(f"Namedrop Windows updater error: {safe_text(error)}", file=sys.stderr)
        return code
    finally:
        if (
            args.keep_open
            and not args.open
            and not args.json
            and (is_tty_fn or _default_is_tty)()
        ):
            try:
                input("Press Enter to close… ")
            except (EOFError, KeyboardInterrupt):
                pass


if __name__ == "__main__":
    sys.exit(main())
