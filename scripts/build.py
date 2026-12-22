"""Herdr's Windows build: what scripts/build.sh does on macOS and Linux.

Herdr runs this build command while installing the plugin, before it is
registered, and without workspace, pane or socket context. It must not activate
Namedrop, contact the running host, change the manifest Herdr previewed, or
install a missing toolchain. A nonzero exit aborts installation, so a failed
build can never be reported as an installed plugin.
"""

import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys

TARGET = 'x86_64-pc-windows-msvc'


def fail(*lines):
    print('\n'.join(lines), file=sys.stderr)
    return 69


def publish(staged, target):
    """Rename a complete copy into place. Windows renames an executable that a
    running command is using but replaces none, so a running copy moves aside
    first and is removed by a later build once it has exited."""
    try:
        os.replace(staged, target)
        return
    except PermissionError:
        pass
    retired = target.with_name(f'.namedrop.retired.{os.getpid()}.exe')
    os.replace(target, retired)
    os.replace(staged, target)


def remove_retired(directory):
    for retired in directory.glob('.namedrop.retired.*.exe'):
        try:
            retired.unlink()
        except OSError:
            pass  # still running


def main():
    root = Path(__file__).resolve().parent.parent
    machine = platform.machine()
    if sys.platform != 'win32' or machine.upper() not in ('AMD64', 'X86_64'):
        return fail(f'Namedrop builds for Windows on x86_64 only; this machine reports '
                    f'{platform.system()} {machine}.')
    # Cargo itself refuses an older toolchain, because Cargo.toml declares
    # rust-version; this only reports the case where there is no cargo at all.
    cargo = shutil.which('cargo')
    if cargo is None:
        return fail('Building Namedrop from source needs Rust 1.97 or newer, and cargo is not on PATH.',
                    'Install Rust from https://rustup.rs with the Visual Studio C++ build tools it asks for, '
                    'open a new terminal so PATH is refreshed, then install Namedrop again.',
                    'Namedrop never installs a toolchain for you.')
    # Build inside this checkout even when the caller has configured a
    # different Cargo target directory.
    status = subprocess.call([cargo, 'build', '--locked', '--release', '--target', TARGET,
                              '--target-dir', str(root / 'target')], cwd=root)
    if status != 0:
        return status
    # Stage the result at bin\namedrop.exe, the path run.py starts.
    directory = root / 'bin'
    directory.mkdir(exist_ok=True)
    remove_retired(directory)
    staged = directory / f'.namedrop.{os.getpid()}.exe'
    try:
        shutil.copy2(root / 'target' / TARGET / 'release' / 'namedrop.exe', staged)
        publish(staged, directory / 'namedrop.exe')
    finally:
        staged.unlink(missing_ok=True)
    return 0


if __name__ == '__main__':
    sys.exit(main())
