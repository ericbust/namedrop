"""Antigravity's file credentials and transcript format. Never reads the host's Gemini home."""

import json
import os
from pathlib import Path
import re
import shlex
import tempfile

SSH = {"SSH_CONNECTION": "127.0.0.1 50000 127.0.0.1 22",
       "SSH_CLIENT": "127.0.0.1 50000 22", "SSH_TTY": "/dev/ttys999"}
# agy updates itself beside the shared executable in ~/.local/bin unless told not to.
ENV = dict(SSH, AGY_CLI_DISABLE_AUTO_UPDATE="true")
FILES = {
    "antigravity-oauth-token": ".gemini/antigravity-cli/antigravity-oauth-token",
    "credential-user-scope": "Library/Application Support/antigravity/credential-user-scope",
    "onboarding.json": ".gemini/antigravity-cli/cache/onboarding.json",
}
TOKEN = "antigravity-oauth-token"


def private_path(path):
    """Refuse links at every level, including dangling links, before reading or writing auth."""
    path = Path(path).absolute()
    if any(part.is_symlink() for part in (path, *path.parents)):
        raise RuntimeError("agy auth path must not contain symlinks: " + str(path))
    path = path.resolve()
    protected = [Path.home() / name for name in (".gemini", ".claude", ".codex", ".herdr", "Library")]
    if any(path == root or root in path.parents or path in root.parents for root in protected):
        raise RuntimeError("agy auth path overlaps real configuration: " + str(path))
    return path


def auth_dir(testbed_home):
    return private_path(Path(os.environ.get("TESTBED_AGY_AUTH_DIR") or
                             str(testbed_home / "antigravity")).expanduser())


def atomic_private(path, content):
    path = private_path(path)
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    descriptor, temporary = tempfile.mkstemp(prefix="." + path.name + "-", dir=path.parent)
    try:
        with os.fdopen(descriptor, "wb") as stream:
            stream.write(content)
        os.replace(temporary, path)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def read_auth(path):
    path = private_path(path)
    if not path.is_file() or not path.stat().st_size:
        raise RuntimeError("agy auth file missing or empty: {}. Run testbed/testbed agy-login "
                           "once, then retry (TESTBED_AGY_AUTH_DIR selects another auth directory).".format(path))
    return path.read_bytes()


def seed(home, workspace, source):
    # Validate the complete bundle before changing anything. Copies, never credential links:
    # Antigravity refreshes its token in place.
    contents = {name: read_auth(source / name) for name in FILES}
    for name, relative in FILES.items():
        destination = private_path(home / relative)
        if not destination.exists() or (name == TOKEN and not destination.stat().st_size):
            atomic_private(destination, contents[name])
        else:
            destination.chmod(0o600)
    # Herdr's antigravity-cli integration refuses a home where agy has not created this yet.
    private_path(home / ".gemini/config").mkdir(parents=True, exist_ok=True, mode=0o700)
    trust(home, workspace)


def trust(home, workspace):
    path = private_path(home / ".gemini/antigravity-cli/settings.json")
    settings = json.loads(path.read_text()) if path.exists() else {}
    trusted = settings.setdefault("trustedWorkspaces", [])
    if not isinstance(trusted, list):
        raise RuntimeError("agy trustedWorkspaces must be an array: " + str(path))
    if str(workspace.resolve()) not in trusted:
        trusted.append(str(workspace.resolve()))
    atomic_private(path, (json.dumps(settings, indent=2) + "\n").encode())


def copy_back(home, source):
    token = private_path(home / FILES[TOKEN])
    if token.is_file() and token.stat().st_size:
        atomic_private(source / TOKEN, read_auth(token))
        token.unlink()


def wrapper(home, program):
    environment = dict(ENV, HOME=str(home))
    return '#!/bin/sh\nexec env ' + shlex.join(
        ["{}={}".format(*item) for item in sorted(environment.items())] + [program]) + ' "$@"\n'


def transcript_path(home, session):
    # A conversation id is a directory name, never a caller-supplied path.
    if not re.fullmatch(r"[A-Za-z0-9_-]+", session):
        raise RuntimeError("invalid agy conversation id")
    return home / ".gemini/antigravity-cli/brain" / session / ".system_generated/logs/transcript_full.jsonl"


def parse(lines, session, path):
    import livetest as live
    built = live.TranscriptBuilder()
    for entry in live.json_lines(lines):
        kind, content = entry.get("type"), entry.get("content") or ""
        if not isinstance(content, str):
            continue
        if kind == "USER_INPUT":
            request = re.search(r"<USER_REQUEST>\s*(.*?)\s*</USER_REQUEST>", content, re.S)
            built.prompt(request.group(1) if request else content)
        elif kind == "SYSTEM_MESSAGE" and entry.get("source") == "SYSTEM_SDK":
            built.context(content)
        elif kind == "PLANNER_RESPONSE":
            if entry.get("model"):
                built.models.add(entry["model"])
            built.call(str(entry.get("step_index")))
            if not entry.get("tool_calls"):
                built.answer(content)
            for call in entry.get("tool_calls") or ():
                arguments = call.get("arguments") or {}
                if isinstance(arguments, str):
                    try:
                        arguments = json.loads(arguments)
                    except ValueError:
                        arguments = {}
                built.command(arguments.get("CommandLine"))
    return built.build("agy", session, path)
