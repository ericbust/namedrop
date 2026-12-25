"""Herdr's Windows launcher: what scripts/run.sh does on macOS and Linux.

Windows actions, events and startup use Python. Popup panes start the binary
directly because Herdr rebuilds PATH in the PTY. The launcher waits for Namedrop
and returns its exit status to Herdr.
"""

import os
from pathlib import Path
import signal
import subprocess
import sys


def main(arguments):
    root = Path(__file__).resolve().parent.parent
    if arguments in (["open-tab", "setup"], ["open-tab", "update"]):
        workspace = os.environ.get("HERDR_WORKSPACE_ID")
        if not workspace or not os.environ.get("HERDR_SOCKET_PATH"):
            print("Open this tab from a Herdr workspace.", file=sys.stderr)
            return 64
        return subprocess.call([
            os.environ.get("HERDR_BIN_PATH") or "herdr", "plugin", "pane", "open",
            "--plugin", "namedrop", "--entrypoint", arguments[1] + "-windows",
            "--placement", "tab", "--workspace", workspace, "--focus",
            "--env", "NAMEDROP_TAB_PYTHON=" + sys.executable,
        ])
    # Herdr starts actions and events as its own children, never under
    # a pane's shell, and sets HERDR_PANE_ID for this exact invocation. The
    # runtime refuses an inherited pane it cannot trace to the caller's shell,
    # so pass Herdr's value as the explicit pane.
    pane = os.environ.get('HERDR_PANE_ID')
    if pane:
        arguments = ['--herdr-pane', pane, *arguments]
    executable = root / 'bin' / 'namedrop.exe'
    if not executable.is_file():
        print('Namedrop is not built in this checkout: bin\\namedrop.exe is missing. '
              'Run python scripts\\build.py in it, or install Namedrop again.', file=sys.stderr)
        return 69
    # Ctrl+C reaches Namedrop too, through the console they share. Namedrop
    # decides what it means; this launcher only waits for the answer.
    signal.signal(signal.SIGINT, signal.SIG_IGN)
    return subprocess.call([str(executable), *arguments])


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
