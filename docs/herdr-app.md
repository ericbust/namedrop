# Run Namedrop on Herdr app

> **Herdr app support is beta.** Use herdr-core 0.1.23 or newer. Earlier cores copy the starter's environment into new terminals, which can attach an agent to the wrong pane. This integration supports local machines only.

## Install Namedrop

1. Download and unpack the Namedrop release archive, or build this checkout with `sh scripts/build.sh`.
2. Run the installer from that directory:

	```sh
	sh scripts/install.sh --host hc
	```

	Use `--yes --host hc` for an unattended install. Without `--host`, the installer repairs the recorded integrations. On a first install it detects available hosts, preferring Rex when both are available.
3. Read the report and follow the Claude Code and Codex hook setup steps. Start fresh agent sessions after installing or updating hooks.
4. On a personal layout, the installer docks Namedrop on the right automatically when the app is running. On a shipped layout, open **Namedrop: Open panel** from the command palette and click **Dock on the right**, then confirm the note. This makes a personal copy of the current layout; the copy stops receiving Herdr layout updates. Existing personal layouts are edited in place.

	You can also run `namedrop hc dock`. Repeating it preserves an existing Namedrop panel. `namedrop hc dock --undock` removes only the panel added by Namedrop docking. The open panel includes buttons for every Namedrop action, so you can use them before docking. Keep a panel docked for keys and notices to work after the overlay closes.
5. Run **Namedrop: Activate**, then **Namedrop: Name this pane**. Give peers names such as `@build` and `@review`. Agents in Herdr app terminals use the same `@name` addresses as other Namedrop hosts.
6. Run `namedrop doctor` in a Herdr app terminal. ND-HC diagnostics cover the existing core socket, version, installed mod, running mod, and keys. Doctor never starts a core or opens an app window.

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

## Update or remove the integration

For a standalone runtime, run the installer again to update. For an adopted runtime, update Namedrop in Herdr and run **Activate Namedrop** there. The installer also repairs the app integration against Herdr's current runtime. Repairs replace managed mod files and refresh hooks without duplicating keys or restoring default keys you deleted. Avoid editing managed mod files; keep key customizations in `keys.json`.

If the recorded app home is gone, activation warns and skips the app repair. It does not recreate the home. Run `sh scripts/install.sh --host hc` again. If you moved the home, set `HERDR_APP_HOME` to its new path before reinstalling. Moving the app home is your responsibility; activation does not search for it.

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

The updater checks `hc:<id>` bindings by resolving the core socket from its own environment, using the same path rules as the Rust client. A core started with a different environment can use another socket. The updater does not search for that socket or start a core.

Remote machines and remote relay addresses are not supported. The roster mod must stay shown. A closed app window leaves the core running, but its mod cannot show notices or handle keys. The beta's full agent and popup verification remains part of the integration lane; see [Compatibility](compatibility.md#herdr-app-beta) for evidence and version limits.
