# Run Namedrop on Herdr app

> **Herdr app support is beta and under active development.** Use herdr-core 0.1.23 or newer and Herdr app 0.1.20 or newer. Earlier cores copy the starter's environment into new terminals, which can attach an agent to the wrong pane. This integration supports local machines only.

## Install Namedrop

1. Download and unpack the Namedrop release archive, or build this checkout with `sh scripts/build.sh`.
2. Run the installer from that directory:

	```sh
	sh scripts/install.sh --host hc
	```

	Use `--yes --host hc` for an unattended install. `--herdr-app` is an alias for `--host hc`. Use `--host rex` to select Rex explicitly. Without a host flag, the installer uses integrations recorded for the selected state directory. With only `hc.json` recorded, it repairs app support and does not add Rex. With no recorded integration, it tries `rex` on `PATH`, then `$REX_BIN_DIR/rex`, then `herdr-app` on `PATH`. If neither host is found, it stops with `No host found. Put rex on PATH or set REX_BIN_DIR; choose --host rex or --host hc explicitly.` With `--yes`, an automatically detected host is printed before the installer writes. [Host selection](rex-reference.md#host-selection) gives the full rules.
3. Read the report and follow the Claude Code and Codex hook setup steps. Start fresh agent sessions after installing or updating hooks.
4. On a personal layout, the installer docks Namedrop on the right automatically when the app is running. On a shipped layout, open **Namedrop: Open panel** from the command palette and click **Dock on the right**, then confirm the note. This makes a personal copy of the current layout; the copy stops receiving Herdr layout updates. Existing personal layouts are edited in place.

	You can also run `namedrop hc dock`. Repeating it preserves an existing Namedrop panel. `namedrop hc dock --undock` removes only the panel added by Namedrop docking. The open panel includes buttons for every Namedrop action, so you can use them before docking. Keep a panel docked for keys and notices to work after the overlay closes.
5. Run **Namedrop: Activate**, then **Namedrop: Name this pane**. Give peers names such as `@build` and `@review`. Agents in Herdr app terminals use the same `@name` addresses as other Namedrop hosts.
6. Run `namedrop doctor` in a Herdr app terminal. Doctor never starts a core or opens an app window. The [Doctor checks](#doctor-checks) below explain its ND-HC codes.

The installer writes `mods/namedrop/` and merges `keys.json` under `HERDR_APP_HOME`, or `$XDG_CONFIG_HOME/herdr-app` when set, otherwise `~/.config/herdr-app`. `mods/namedrop/config.json` records the absolute Namedrop launcher path. A new installation owns a standalone runtime. If Namedrop is already installed in Herdr, the installer adopts Herdr's runtime as described below. Agent packages and the shell launcher use the same installation mechanism as Rex. Separate installation records select the active integrations; installing either preserves the other's configuration and module.

To install both integrations in the same standalone runtime:

```sh
sh scripts/install.sh --host rex
sh scripts/install.sh --host hc
```

An explicit `--host` adds that integration. Every standalone install or repair refreshes the runtime and all integrations recorded for that state, including when you specify `--host rex` or `--host hc`.

## Use Namedrop already installed in Herdr

1. Update Namedrop in Herdr, then run **Activate Namedrop** in Herdr. Activation records the shared installation and publishes the Herdr app mod source.
2. From the unpacked archive or built checkout, run `sh scripts/install.sh --host hc`. `--herdr-app` is an alias. The installer reports that Herdr keeps its runtime and that the archive publishes no runtime.
3. Follow the hook setup and docking steps above. To add Rex to the same installation, run `sh scripts/install.sh --host rex`.

All three hosts use `<Herdr Namedrop state>/runtime/namedrop`. The app mod comes from that runtime's `herdr-app/namedrop` directory, so it matches Herdr's installed Namedrop version. Herdr's updates and activation refresh the recorded app mod and keys, preserving personal bindings. Run the installer again to repair the app integration. If the runtime lacks app support or its mod source, the installer asks you to update and activate Namedrop in Herdr first.

## Choose keys

The default bindings are `alt-shift-i` for Name this pane, `alt-shift-m` for Manage, `alt-shift-d` for Doctor, `alt-shift-s` for Agent status, and `alt-shift-o` for Tour. Namedrop preserves existing bindings and reports refused keys. Edit the `global` object in Herdr app's `keys.json` to choose another key for a `namedrop.<action>` command.

## Name panes and send mentions

The naming screen can activate the current space before you name its pane. Name Claude Code and Codex with `@name`, then mention either from the other's prompt. Replies return to the sender. The panel lists named panes and their status; click a name to focus its pane. Name, Manage, Doctor, Agent status, and Tour open as terminal popups. When you type a mention into an agent's prompt yourself, the reply shows as a toast such as `@codex replied`. The shown mod also shows toasts when an agent needs you.

For an agent that has finished its turn, Namedrop types a short note starting with `: Namedrop message`. The message body arrives through Namedrop's hook. The note contains a digest and, when valid, the sender's name; it does nothing if it reaches a shell after the agent exits. Messages wait while the agent is working, needs permission, or has a typed draft. Dim prompt suggestions do not count as drafts. An unreadable screen holds delivery.

## Doctor checks

- `ND-HC-001` checks that the existing core socket is reachable.
- `ND-HC-002` checks the running core's 0.1.23 version floor.
- `ND-HC-003` checks the installed mod files and launcher path.
- `ND-HC-004` checks that the app is running and the panel is shown, has no mod errors, and accepts a ping.
- `ND-HC-005` reports effective key bindings and unmapped keys.
- `ND-HC-006` reports when the socket reaches a different core than the selected endpoint.
- `ND-HC-007` checks the bridge connection through a recent event or heartbeat, with a short startup grace period.

When Doctor lists an issue, press **A** for **ask an agent to help**. It asks the agent in the pane that opened Doctor to investigate the report, after checking its session identity. For a done agent, a short safe Doctor note starts the turn and the report arrives through the hook once. Acceptance does not mean an issue is fixed; return to the invoking pane for the agent's report.

## Update or remove the integration

For a standalone runtime, run the installer again to update. For an adopted runtime, update Namedrop in Herdr and run **Activate Namedrop** there. With an adopted runtime, `sh scripts/install.sh --host hc` repairs only the app integration against Herdr's current runtime. Use `--host rex` to repair Rex separately. Repairs replace managed mod files and refresh hooks without duplicating keys or restoring default keys you deleted. Avoid editing managed mod files; keep key customizations in `keys.json`.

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

Removal preserves the state directory and user key edits. It removes the app mod, unchanged keys Namedrop added, and the app installation record. Herdr's runtime, shared agent packages, and other hosts remain installed on an adopted runtime. If Rex remains installed on a standalone runtime, its shared agent packages and launcher remain active. Conversely, `namedrop install --remove --input-json '{"confirmed":true}'` removes Rex while keeping the app integration active. Removing the last standalone integration retires that runtime and removes its shared agent packages; stored names and history remain. **Namedrop: Deactivate** turns off collaboration in the current space and preserves names and history; it does not uninstall the mod.

## Limit core notes

Namedrop omits `caller` on its core API calls and starts its helper terminals with `no_parent: true`. Other programs can still create parent notes. If you want to disable core-generated notes and sender tags for the whole session, set this in your herdr-core `config.toml`:

```toml
notes = false
```

This is optional and applies beyond Namedrop. Namedrop does not change that setting.

## Known limits

Shared per-user agent packages have one owner. With Namedrop in Herdr, the app adopts Herdr's install; choosing another state directory does not give the app a second, standalone install in the same user profile. A standalone runtime that also serves the app cannot be handed over directly. For a Rex-first install, [remove app support, activate in Herdr, then adopt its runtime](#move-a-rex-first-install-to-herdr). An adopted install needs a Herdr release that carries the app mod; with an older one, update Namedrop in Herdr first.

If you start Herdr inside a Herdr app terminal, Namedrop inherits `HC_TERMINAL_ID` and `HC_TERMINAL_SOCKET` and verifies the core on every call. If the core identity remains in doubt, such as after the core dies and leaves its socket file behind, Namedrop fails even with a verified Herdr ancestor. Start Herdr outside an app terminal, or unset both variables before starting Herdr.

The updater checks `hc:<id>` bindings by resolving the core socket from its own environment, using the same path rules as the Rust client. A core started with a different environment can use another socket. The updater does not search for that socket or start a core.

Remote machines and remote relay addresses are not supported. The roster mod must stay shown. A closed app window leaves the core running, but its mod cannot show notices or handle keys. See [Compatibility](compatibility.md#herdr-app-beta) for evidence and version limits. Maintainers use the isolated [testbed hc lane](../testbed/README.md#the-herdr-app-lane) for agent, popup, and bridge checks, and `tests/hc_delivery.py` for done-agent delivery and Doctor hook checks.
