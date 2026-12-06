#!/usr/bin/env python3
"""Run production-built notes from stdin as lines in three real shells."""
import errno
import json
import os
from pathlib import Path
import pty
import select
import signal
import sys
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


def prove(argv, notes):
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
            for note in notes:
                assert note.startswith(": ")
                before = sorted(root.iterdir())
                os.write(fd, note.encode("ascii") + b"\n")
                os.write(fd, b"hc_note_status=$?; printf '__STATUS__%s__PWD__%s__END__\\n' \"$hc_note_status\" \"$PWD\"\n")
                output = read_until(fd, b"__END__\r\n")
                expected = f"__STATUS__0__PWD__{root}__END__\r\n".encode()
                assert output == expected, (argv, output, expected)
                assert sorted(root.iterdir()) == before, argv
                assert not (root / "UNSAFE_SHELL_INPUT").exists()
            print(f"{' '.join(argv)} -> {len(notes)} notes, status 0, no output, cwd/files unchanged")
        finally:
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
            os.close(fd)


if __name__ == "__main__":
    notes = json.load(sys.stdin)
    for shell in [["/bin/zsh", "-f", "-i"], ["/bin/bash", "--noprofile", "--norc", "-i"], ["/bin/sh", "-i"]]:
        prove(shell, notes)
