#!/usr/bin/env python3
"""Prove production-built notes are inert in real interactive shells."""
import errno
import json
import os
from pathlib import Path
import pty
import select
import signal
import sys
import subprocess
import tempfile
import termios
import time


def read_until(fd, marker):
    data = b""
    deadline = time.monotonic() + 10
    while marker not in data:
        assert time.monotonic() < deadline, repr(data)
        if select.select([fd], [], [], 0.1)[0]:
            try:
                chunk = os.read(fd, 65536)
            except OSError as error:
                if error.errno == errno.EIO:
                    raise AssertionError(repr(data)) from error
                raise
            assert chunk, repr(data)
            data += chunk
    return data


def prove(argv, notes, options=""):
    with tempfile.TemporaryDirectory(prefix="hc-note-shell-") as directory:
        root = Path(directory).resolve()
        pid, fd = pty.fork()
        if pid == 0:
            os.chdir(root)
            os.execve(argv[0], argv, {
                "HOME": directory, "PATH": "/usr/bin:/bin", "TERM": "dumb",
                "PS1": "", "PS2": "", "HISTFILE": "/dev/null", "LC_ALL": "C",
            })
        try:
            settings = termios.tcgetattr(fd)
            settings[3] &= ~termios.ECHO
            termios.tcsetattr(fd, termios.TCSANOW, settings)
            os.write(fd, b"unsetopt zle promptcr promptsp 2>/dev/null; stty -echo; PS1=''; PS2=''; printf '__READY__\\n'\n")
            read_until(fd, b"__READY__\r\n")
            if options:
                os.write(fd, (options + " && printf '__OPTIONS_READY__\\n'\n").encode())
                assert read_until(fd, b"__OPTIONS_READY__\r\n") == b"__OPTIONS_READY__\r\n"
            for note in notes:
                assert note.startswith(": ")
                assert "#" not in note
                before = sorted(root.iterdir())
                os.write(fd, note.encode("ascii") + b"\n")
                os.write(fd, b"hc_note_status=$?; printf '__STATUS__%s__PWD__%s__END__\\n' \"$hc_note_status\" \"$PWD\"\n")
                output = read_until(fd, b"__END__\r\n")
                expected = f"__STATUS__0__PWD__{root}__END__\r\n".encode()
                assert output == expected, (argv, output, expected)
                assert sorted(root.iterdir()) == before, argv
                assert not (root / "UNSAFE_SHELL_INPUT").exists()
            print(f"{' '.join(argv)} [{options or 'default options'}] -> {len(notes)} notes, status 0, no output, cwd/files unchanged")
        finally:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
            os.close(fd)


if __name__ == "__main__":
    if sys.argv[1:] != ["--notes-stdin"]:
        assert not sys.argv[1:], "usage: hc_note_shell.py [--notes-stdin]"
        result = subprocess.run(
            ["cargo", "test", "--locked", "--lib", "pointer::hc_note::tests::generated_notes_are_noops_in_real_interactive_shells", "--", "--exact", "--nocapture"],
            cwd=Path(__file__).resolve().parent.parent,
            stdin=subprocess.DEVNULL,
        )
        sys.exit(result.returncode)
    notes = json.load(sys.stdin)
    assert notes and all(isinstance(note, str) for note in notes)
    for shell, options in [
        (["/bin/zsh", "-f", "-i"], "setopt extendedglob nullglob interactivecomments globsubst"),
        (["/bin/bash", "--noprofile", "--norc", "-i"], "shopt -s extglob"),
        (["/bin/sh", "-i"], ""),
    ]:
        prove(shell, notes, options)
