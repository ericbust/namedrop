# Run Namedrop on Herdr app

> **Herdr app support is beta and under active development.** Use herdr-core 0.1.23 or newer and Herdr app 0.1.20 or newer. Earlier cores copy the starter's environment into new terminals, which can attach an agent to the wrong pane. This integration supports local machines only.

## Install Namedrop

You need:

- macOS on Apple silicon. Herdr app support has not been tested on other platforms.
- herdr-core 0.1.23 or newer and Herdr app 0.1.20 or newer. To update an older core, run `hc update`.
- Python 3.9 or newer. On macOS, `xcode-select --install` installs Python 3 with the Command Line Tools.
- Claude Code, Codex, or [Antigravity CLI (beta)](antigravity.md). Agy needs a Namedrop build from `experimental`; follow its guide instead of using a released 1.14.x archive.

If Namedrop is already installed in Herdr, follow [Use Namedrop already installed in Herdr](#use-namedrop-already-installed-in-herdr) after step 1.

1. Get Namedrop 1.14.0 or later. From the [releases page](https://github.com/ericbust/namedrop/releases), download `namedrop-<version>-aarch64-apple-darwin.tar.gz` and its `.sha256` file. Then check and extract the archive:

	```sh
	shasum -a 256 -c namedrop-<version>-aarch64-apple-darwin.tar.gz.sha256
	tar -xzf namedrop-<version>-aarch64-apple-darwin.tar.gz
	cd namedrop-<version>-aarch64-apple-darwin
	```

	To build from source instead, you need Git, Rust 1.97 or newer, and a C compiler:

	```sh
	git clone https://github.com/ericbust/namedrop.git
	cd namedrop
	sh scripts/build.sh
	```

2. Run the installer from that directory:

	```sh
	sh scripts/install.sh --host hc
	```

	The installer prints `Namedrop Herdr app install (beta)`, then the state directory, the launcher, where it writes the action launchers and keys, a line that says Herdr app support is beta, and a line that says it installs shared Claude Code and Codex hooks. It changes nothing until you answer `y` to `Install Namedrop for Herdr app? [y/N]`.

	Use `--yes --host hc` for an unattended install. `--herdr-app` is an alias for `--host hc`. Use `--host rex` to select Rex explicitly. Without a host flag, the installer uses integrations recorded for the selected state directory. With only `hc.json` recorded, it repairs app support and does not add Rex. With no recorded integration, it tries `rex` on `PATH`, then `$REX_BIN_DIR/rex`, then `herdr-app` on `PATH`. If neither host is found, it stops with `No host found. Put rex on PATH or set REX_BIN_DIR; choose --host rex or --host hc explicitly.` With `--yes`, an automatically detected host is printed before the installer writes. [Host selection](rex-reference.md#host-selection) gives the full rules.
3. Read the report. It lists the agent hook steps as JSON, under `codex` and `claude-code`. Do the `codex` steps in order: run any `codex plugin` commands, then start a new Codex session and approve Namedrop in `/hooks` if Codex asks. Codex's shared app-server stops Namedrop from telling which pane a Codex session is in, so start that session in the app as `codex --no-daemon`, or turn the app-server off as [Compatibility](compatibility.md#codex-0162-and-later-the-shared-app-server) describes. For Claude Code, start a new session, or run `/reload-plugins` in a running one.

	For Antigravity CLI, the report includes `antigravity` steps. Start a new `agy` session and submit a first prompt so its session binds. See the [Antigravity CLI guide](antigravity.md#herdr-app) for installation and Auto mode.
4. In the Herdr app, open the command palette and run **Namedrop: Activate**, then **Namedrop: Name this pane**. Give peers names such as `@build` and `@review`.
5. Open a new Herdr app terminal, so that `~/.local/bin/namedrop` is on your `PATH`, and run `namedrop doctor`. The installer adds `~/.local/bin` to `PATH` in your zsh or bash startup files only. For another shell, add it yourself. Doctor never starts a core or opens an app window. The [Doctor checks](#doctor-checks) explain its ND-HC codes.

The installer writes action launchers such as `mods/namedrop-name/`, the hidden `mods/namedrop-popup/` module, and merges `keys.json` under `HERDR_APP_HOME`, or `$XDG_CONFIG_HOME/herdr-app` when set, otherwise `~/.config/herdr-app`. Each launcher's `config.json` records the absolute Namedrop executable path. A new installation owns a standalone runtime. If Namedrop is already installed in Herdr, the installer adopts Herdr's runtime as described below. Separate installation records select the active integrations; installing either preserves the other's configuration and module.

To install both integrations in the same standalone runtime:

```sh
sh scripts/install.sh --host rex
sh scripts/install.sh --host hc
```

An explicit `--host` adds that integration. Every standalone install or repair refreshes the runtime and all integrations recorded for that state, including when you specify `--host rex` or `--host hc`.

## Use Namedrop already installed in Herdr

1. Update Namedrop in Herdr, then run **Activate Namedrop** in Herdr. Activation records the shared installation and publishes the Herdr app launcher source.
2. From the unpacked archive or built checkout, run `sh scripts/install.sh --host hc`. `--herdr-app` is an alias. The installer reports that Herdr keeps its runtime and that the archive publishes no runtime.
3. Follow the hook setup steps above, then run **Namedrop: Activate** and **Namedrop: Name this pane** in the app palette. To add Rex to the same installation, run `sh scripts/install.sh --host rex`.

All three hosts use `<Herdr Namedrop state>/runtime/namedrop`. The app launchers come from that runtime's `herdr-app/namedrop` directory, so it matches Herdr's installed Namedrop version. Herdr's updates and activation refresh the recorded app launchers and keys, preserving personal bindings. Run the installer again to repair the app integration. If the runtime lacks app support or its launcher source, the installer asks you to update and activate Namedrop in Herdr first.

## Choose keys

The default bindings are `alt-shift-i` for Name this pane, `alt-shift-m` for Manage, `alt-shift-d` for Doctor, `alt-shift-s` for Agent status, and `alt-shift-o` for Tour. Namedrop preserves existing bindings and reports refused keys. Repairs update keys that Namedrop still owns and do not restore default keys you deleted.

Each key opens an action launcher. To choose another key, edit the `global` object in Herdr app's `keys.json`. For example:

```json
{
	"global": {
		"alt-shift-i": {"command": "mod.open", "args": {"name": "namedrop-name"}}
	}
}
```

Use `namedrop-manage`, `namedrop-doctor`, `namedrop-status`, or `namedrop-tour` for the other default actions. Palette actions work immediately after installation. They do not need a persistent view.

## Name panes and send mentions

The naming screen can activate the current space before you name its pane. Name Claude Code, Codex, or [Antigravity CLI (beta)](antigravity.md) with `@name`, then send a mention from another agent's prompt. Submit a first prompt in a new agy pane so its session binds. Replies return to the sender.

### Popups and notices

Name, Manage, Doctor, Agent status, and Tour open as centered terminal dialogs, sized to fit an 80-column screen with a little room using your terminal font and spacing. Press Esc or click outside a dialog to close it. Their action launchers close after opening the screen. Namedrop removes popup terminals when their dialog closes or when they fail to get a view within eight seconds. If an action fails, its launcher shows a short error title and the full reason in the toast body.

The Herdr app handles sounds and notices when an agent needs you or finishes unseen. Namedrop does not add its own needs-you or reply notices.

For an agent that has finished its turn, Namedrop types a short note starting with `: Namedrop message`. The message body arrives through Namedrop's hook. The note contains a digest and, when valid, the sender's name; it does nothing if it reaches a shell after the agent exits. Messages wait while the agent is working, needs permission, or has a typed draft. Dim prompt suggestions do not count as drafts. An unreadable screen holds delivery.

## Doctor checks

- `ND-HC-001` checks that the existing core socket is reachable.
- `ND-HC-002` checks the running core's 0.1.23 version floor.
- `ND-HC-003` checks the installed action launcher and popup module files and the executable path.
- `ND-HC-004` checks that the app is running and reports no errors for Namedrop's action launchers and popup module.
- `ND-HC-005` reports effective key bindings and unmapped keys.
- `ND-HC-006` reports when the socket reaches a different core than the selected endpoint.
- `ND-HC-007` checks the bridge connection through a recent event or heartbeat, with a short startup grace period.

For agy's first-prompt notice, blocked remote modes (`ND-SESSION-005`), and shared-server information (`ND-SESSION-006`), see the [Antigravity Doctor checks](antigravity.md#doctor-checks).

When Doctor lists an issue, press **A** for **ask an agent to help**. It asks the agent in the pane that opened Doctor to investigate the report, after checking its session identity. For a done agent, a short safe Doctor note starts the turn and the report arrives through the hook once. Acceptance does not mean an issue is fixed; return to the invoking pane for the agent's report.

## Update or remove the integration

For a standalone runtime, run the installer again to update. For an adopted runtime, update Namedrop in Herdr and run **Activate Namedrop** there. With an adopted runtime, `sh scripts/install.sh --host hc` repairs only the app integration against Herdr's current runtime. Use `--host rex` to repair Rex separately. Repairs replace managed launcher files and refresh hooks without duplicating keys or restoring default keys you deleted. Avoid editing managed launcher files; keep key customizations in `keys.json`.

If the recorded app home is gone, activation warns and skips the app repair. It does not recreate the home. Run `sh scripts/install.sh --host hc` again. If you moved the home, set `HERDR_APP_HOME` to its new path before reinstalling. Moving the app home is your responsibility; activation does not search for it.

### Move a Rex-first install to Herdr

If you installed for Rex, added the app with `--host hc`, and then run **Activate Namedrop** in Herdr, activation refuses with `ND-INSTALL-002`. Remove app support before Herdr takes over:

1. Run the installed launcher to remove only app support:

	```sh
	namedrop hc install --remove --input-json '{"confirmed":true}'
	```

	The standalone runtime, Rex support, and shared agent packages remain installed.
2. Run **Activate Namedrop** in Herdr. Herdr takes over the Rex install and selects its own runtime. Names and messages stay in the old standalone state directory and are not copied to Herdr's state. Run **Activate Namedrop** again in each Rex session and name its panes again. Restart an agent that shows **Hook failed** or does not answer a mention.
3. From the unpacked archive or built checkout, run `sh scripts/install.sh --host hc`. This reinstalls app support against Herdr's runtime. The installer reports that the archive publishes no runtime. Activate each app space and name its panes again too.

### Remove app support

To remove the app integration, run:

```sh
namedrop hc install --remove --input-json '{"confirmed":true}'
```

Removal preserves the state directory and user key edits. It removes the app launchers, unchanged keys Namedrop added, and the app installation record. Herdr's runtime, shared agent packages, and other hosts remain installed on an adopted runtime. If Rex remains installed on a standalone runtime, its shared agent packages and launcher remain active. Conversely, `namedrop install --remove --input-json '{"confirmed":true}'` removes Rex while keeping the app integration active. Removing the last standalone integration retires that runtime and removes its shared agent packages; stored names and history remain. **Namedrop: Deactivate** turns off collaboration in the current space and preserves names and history; it does not uninstall the launchers.

## Limit core notes

Namedrop omits `caller` on its core API calls and starts its helper terminals with `no_parent: true`. Other programs can still create parent notes. If you want to disable core-generated notes and sender tags for the whole session, set this in your herdr-core `config.toml`:

```toml
notes = false
```

This is optional and applies beyond Namedrop. Namedrop does not change that setting.

## Known limits

Shared per-user agent packages have one owner. With Namedrop in Herdr, the app adopts Herdr's install; choosing another state directory does not give the app a second, standalone install in the same user profile. A standalone runtime that also serves the app cannot be handed over directly. For a Rex-first install, [remove app support, activate in Herdr, then adopt its runtime](#move-a-rex-first-install-to-herdr). An adopted install needs a Herdr release that carries the app launcher source; with an older one, update Namedrop in Herdr first.

If you start Herdr inside a Herdr app terminal, Namedrop inherits `HC_TERMINAL_ID` and `HC_TERMINAL_SOCKET` and verifies the core on every call. If the core identity remains in doubt, such as after the core dies and leaves its socket file behind, Namedrop fails even with a verified Herdr ancestor. Start Herdr outside an app terminal, or unset both variables before starting Herdr.

The updater checks `hc:<id>` bindings by resolving the core socket from its own environment, using the same path rules as the Rust client. A core started with a different environment can use another socket. The updater does not search for that socket or start a core.

Remote machines and remote relay addresses are not supported. A closed app window leaves the core running. Open the app window to use its command palette and keys. See [Compatibility](compatibility.md#herdr-app-beta) for evidence and version limits. Maintainers use the isolated [testbed hc lane](../testbed/README.md#the-herdr-app-lane) for agent, popup, and bridge checks, and `tests/hc_delivery.py` for done-agent delivery and Doctor hook checks.
