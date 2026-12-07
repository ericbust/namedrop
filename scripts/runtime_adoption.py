"""Read-only checks shared by host installers adopting Herdr's runtime."""
import json
import os
from pathlib import Path
import stat
import subprocess

def require(condition, message):
    if not condition:
        raise ValueError(message)


def owner(state, which='this Namedrop state'):
    runtime = state / 'runtime'
    path = runtime / 'owner'
    require(not path.is_symlink(), f'Runtime file has an unexpected type: {path}')
    try:
        value = path.read_text().strip() if path.exists() else 'herdr' if (runtime / 'current').exists() else None
    except (OSError, UnicodeDecodeError):
        raise ValueError(f'Namedrop cannot read the owner of {which} in {path}: it is not a readable file. '
                         'Inspect that file, then run sh scripts/install.sh again.') from None
    require(value in (None, 'standalone', 'herdr'), f'Invalid Namedrop runtime owner in {state}')
    return value


def herdr_lists_namedrop(home, herdr):
    """Whether Herdr's plugin registry still lists Namedrop, and what a
    refusal says when it does not: the list read, and the way out for a
    Herdr that reads another. Herdr keeps it in
    $XDG_CONFIG_HOME/herdr/plugins.json whenever that is set, even empty or
    relative, else in ~/.config/herdr/plugins.json (herdr's
    config::config_dir), and reads a missing file as no plugins."""
    config = os.environ.get('XDG_CONFIG_HOME')
    registry = (home / '.config' if config is None else Path(config)) / 'herdr/plugins.json'
    # Herdr reads a relative directory from its own working directory, which
    # may not be this one, so a list missing here says nothing.
    relative = not registry.is_absolute()
    try:
        registry = registry.absolute()
        plugins = json.loads(registry.read_bytes())
    except FileNotFoundError:
        plugins = None if relative else []
    except (OSError, ValueError, RecursionError):
        # Python 3.9, macOS's own, parses deep nesting by recursion.
        plugins = None
    # A debug Herdr, or a Herdr server started with another XDG_CONFIG_HOME,
    # reads another list, so a refusal names this one, and that way out
    # before moving a live state away (round C's review, F2 and F3).
    elsewhere = (" XDG_CONFIG_HOME is relative, so Namedrop read that list from this working "
                 "directory, which may not be Herdr's." if relative else '')
    elsewhere += (" If Herdr uses another config directory, run sh scripts/install.sh again with "
                  "Herdr's XDG_CONFIG_HOME.")
    require(isinstance(plugins, list),
            f"Namedrop cannot read Herdr's plugin list in {registry}, so it cannot tell whether "
            f'Namedrop is still installed in Herdr ({herdr}).{elsewhere} Otherwise, if Namedrop is not '
            'installed in Herdr, move that state directory away, then run sh scripts/install.sh again.')
    listed = any(isinstance(plugin, dict) and plugin.get('plugin_id') == 'namedrop' for plugin in plugins)
    return listed, f"Herdr's plugin list in {registry} does not name Namedrop.{elsewhere}"


def supports_rex(launcher):
    """Whether the runtime behind `launcher` installs the Rex module. From
    1.12.0 on its --capabilities names rex_ui; an older one exits 64 on the flag."""
    try:
        result = subprocess.run([str(launcher), '--capabilities'], capture_output=True, text=True,
                                stdin=subprocess.DEVNULL)
        return result.returncode == 0 and json.loads(result.stdout).get('rex_ui') == 1
    except (OSError, ValueError, AttributeError):
        return False


def supports_hc(state):
    try:
        result = subprocess.run([str(state / 'runtime/namedrop'), '--capabilities'],
                                capture_output=True, text=True, stdin=subprocess.DEVNULL)
        source = state / 'runtime/herdr-app/namedrop'
        return (result.returncode == 0 and json.loads(result.stdout).get('hc_ui') == 1
                and all((source / name).is_file() for name in ('main.js', 'mod.json')))
    except (OSError, ValueError, AttributeError):
        return False


def recorded_state(record):
    """The state the record names, read as the binary reads it
    (locator::read_install_record, and packages.rs's stale rule)."""
    try:
        text = record.read_bytes().decode()
    except (OSError, UnicodeDecodeError):
        return None
    state = Path(text[:-1] if text.endswith('\n') else text)
    if not text or not state.is_absolute():
        return None
    try:
        launcher = os.lstat(state / 'runtime/namedrop')
    except OSError:
        return None
    return state if stat.S_ISREG(launcher.st_mode) and launcher.st_mode & 0o111 else None


