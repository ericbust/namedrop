# Run Namedrop on Herdr app

> **Herdr app support is beta.** Use herdr-core 0.1.23 or newer. Earlier cores copy the starter's environment into new terminals, which can attach an agent to the wrong pane. This integration supports local machines only.

## Install Namedrop

1. Download and unpack the Namedrop release archive, or build this checkout with `sh scripts/build.sh`.
2. Run the installer from that directory:

	```sh
	sh scripts/install.sh --host hc
	```

	The installer also detects `herdr-app` on PATH. If Rex is available too, choose Herdr app at the prompt. Use `--yes --host hc` for an unattended install.
3. Read the report and follow the Claude Code and Codex hook setup steps. Start fresh agent sessions after installing or updating hooks.
4. Show the Namedrop mod:

	```sh
	herdr-app do pane.split --direction right --mod namedrop
	```

	Keep it docked in your layout. The mod must be shown for its palette actions, keys, and notices to work. A copied mod that is hidden cannot receive commands. Herdr app reloads saved mod files automatically.
5. Run **Namedrop: Activate**, then **Namedrop: Name this pane**. Give peers names such as `@build` and `@review`. Agents in Herdr app terminals use the same `@name` addresses as other Namedrop hosts.
6. Run `namedrop doctor` in a Herdr app terminal. ND-HC diagnostics cover the existing core socket, version, installed mod, running mod, and keys. Doctor never starts a core or opens an app window.

The installer writes `mods/namedrop/` and merges `keys.json` under `HERDR_APP_HOME`, or `$XDG_CONFIG_HOME/herdr-app` when set, otherwise `~/.config/herdr-app`. `mods/namedrop/config.json` records the absolute Namedrop launcher path. Shared runtime files live under the selected Namedrop state directory, with `owner=standalone` and `host=hc`. Agent packages and the shell launcher use the same installation mechanism as Rex. Installing on a machine that also uses Rex preserves Rex's configuration and module.

## Choose keys

The default bindings are `alt-shift-i` for Name this pane, `alt-shift-m` for Manage, `alt-shift-d` for Doctor, `alt-shift-s` for Agent status, and `alt-shift-o` for Tour. Namedrop preserves existing bindings and reports refused keys. Edit the `global` object in Herdr app's `keys.json` to choose another key for a `namedrop.<action>` command.

## Update or remove the integration

Run the installer again to update. It replaces managed mod files and refreshes hooks without duplicating keys. Avoid editing managed mod files; keep key customizations in `keys.json`.

To remove the app integration, run:

```sh
namedrop hc install --remove --input-json '{"confirmed":true}'
```

Removal preserves the state directory and user key edits. If Rex is registered on this machine, its shared agent packages and launcher remain installed. **Namedrop: Deactivate** turns off collaboration in the current space and preserves names and history; it does not uninstall the mod.

## Limit core notes

Namedrop omits `caller` on its core API calls and starts its helper terminals with `no_parent: true`. Other programs can still create parent notes. If you want to disable core-generated notes and sender tags for the whole session, set this in your herdr-core `config.toml`:

```toml
notes = false
```

This is optional and applies beyond Namedrop. Namedrop does not change that setting.

## Known limits

Remote machines and remote relay addresses are not supported. The roster mod must stay shown. A closed app window leaves the core running, but its mod cannot show notices or handle keys. The beta's full agent and popup verification remains part of the integration lane; see [Compatibility](compatibility.md#herdr-app-beta) for evidence and version limits.
