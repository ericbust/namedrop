# Operations and recovery

This guide describes Namedrop in Herdr. The `namedrop` commands also run in a Rex pane, but the Herdr actions, keys, and `herdr` commands here don't apply there. For Rex, see [Run Namedrop on Rex](rex.md) and [Namedrop on Rex reference](rex-reference.md).

Run Herdr actions from a terminal in the intended workspace. Keep `HERDR_SOCKET_PATH`, `HERDR_WORKSPACE_ID` and `HERDR_PANE_ID` from that terminal. `sh scripts/setup.sh` refuses to choose a workspace when these are absent.

## Setup helper

[Run Namedrop in Herdr](herdr.md) uses Herdr's built-in plugin tabs to show setup progress and keep the result visible:

```sh
herdr plugin pane open --plugin namedrop --entrypoint setup
```

This runs `scripts/setup.sh activate --keep-open` from the installed package. It activates the workspace without rebuilding or relinking the plugin. Read the result and runtime instructions, then press Enter.

Activation also sets up Codex. It registers Namedrop's local Codex marketplace, installs or refreshes the plugin, and checks the cached copy. If everything is already current, it skips this. It doesn't approve hooks for you, so start a new Codex session and review `/hooks` if asked. Without `codex` on PATH, setup tells you how to finish later and carries on with Claude. If another marketplace is in the way, setup leaves it alone and reports it. If a command fails or setup can't check the cache, activation fails and says how to fix it. Run **Activate Namedrop** again afterwards. Running the low-level `namedrop activate` yourself only prints these Codex commands. The Herdr action runs them.

Activation installs scoped command permissions in `$CODEX_HOME/rules/namedrop.rules` (default `~/.codex/rules/namedrop.rules`), including `address list` and collaboration operations. A fresh installation creates the file, and activation fills in an existing empty file. Rules bind the installed executable and state directory, preserve unrelated policies, and load when Codex starts a new session.

Claude Code gets the same command prefixes in `permissions.allow` in `$CLAUDE_CONFIG_DIR/settings.json`, defaulting to `~/.claude/settings.json`. It also gets one read rule, `Read(/<state>/channel-images/**)`, so an agent opens an image you sent from Channels without asking. Claude Code otherwise asks before it reads a file outside its working directory. Agents no longer need to load the Namedrop skill to get permission to run these commands. Activation preserves other settings, key order and user entries. It records only entries it added in `claude-permissions.json` in Namedrop's state directory. Reactivation replaces stale managed prefixes. Deactivation removes only those owned entries, and only when no worktree in that Namedrop state directory remains activated. An identical rule that existed before activation remains a user rule. Claude rules are global to the selected profile, like Codex's rules file. Deleting a managed rule is temporary, because the next activation or integration refresh adds it again. Deactivate all worktrees in that state directory to opt out. Activation records pending ownership, entry changes and SHA-256 hashes in a journal before publication and recovers them on refresh. The journal does not copy other settings. A later user edit or a replay serialization mismatch discards the pending update, retains only previous ownership still present, and warns that leftover rules may need review. Activation leaves some settings files untouched and reports them without failing. This happens when the file has invalid JSON, duplicate keys at the top level or inside `permissions`, or a non-array `permissions.allow`. It also happens when the file is unsafe, such as a symbolic link that leads outside your home directory, to nothing, or to something other than a regular file. The installed skill grants no permissions in this case either. A `settings.json` that is a link, or that sits in a directory that is a link, is updated through the link when the link leads to a regular file inside your home directory. Activation then writes that file in place and keeps the link. This supports a Claude Code account directory whose `settings.json` links to `~/.claude/settings.json`. Activation and Doctor warn that Claude agents get permission prompts until you fix the settings and reactivate Namedrop. Fix the reported settings conflict, then run Activate Namedrop again. Doctor reports missing or stale rules and gives the exact activation command to repair them. Loading the skill cannot repair permissions.

Two limits apply. Namedrop selects the config directory from its own process environment, not the Claude pane's environment. Set `CLAUDE_CONFIG_DIR` consistently in both. Activation rows left by dead sessions keep the rules installed until those rows are purged.

To run setup inline in the current terminal instead, locate the installed package and run the same helper:

```sh
cd "$(herdr plugin list --plugin namedrop --json | python3 -c 'import json,sys; print(json.load(sys.stdin)["result"]["plugins"][0]["plugin_root"])')"
sh scripts/setup.sh activate
```

The helper waits for the action to finish and checks its result. Then open a new terminal tab inside Herdr and run `namedrop doctor`. Running `herdr plugin action invoke activate --plugin namedrop` directly only tells you Herdr started the action, not that setup finished.

## Shell command

Activation installs `~/.local/bin/namedrop`, a launcher for the stable runtime command and its state directory. It preserves the calling terminal's Herdr workspace and pane. Reactivation refreshes the launcher when you upgrade or switch installations. Agent permission rules use the exact stable runtime command path.

For zsh, activation adds an idempotent PATH entry to `.zshrc` (honoring `ZDOTDIR` inside your home directory). For bash, it updates `.bashrc` and the existing login profile, choosing `.profile` if none exists. Activation preserves existing settings. Open a new terminal, or run `export PATH="$HOME/.local/bin:$PATH"` in the current one. For other shells or a `ZDOTDIR` outside your home directory, add `~/.local/bin` to PATH in your shell configuration. Activation reports that manual step.

An unrelated `~/.local/bin/namedrop` or a symlinked install or startup path stops command installation before activation changes those files. Move the conflicting command or use a regular startup file, then activate again. Activation reports the launcher path and the exact startup files it configured.

## Command output

Naming, activation, health checks, name and group management, and space and thread controls show readable results when stdout is a terminal. Lists show names and targets. Confirmations omit empty delivery records and unrelated setup details. Warnings and required actions remain visible. Errors use stderr and keep their original exit codes.

```sh
namedrop address list
namedrop group list
namedrop doctor
namedrop address list --json
namedrop doctor --human > health.txt 2>&1
sh scripts/setup.sh check
sh scripts/setup.sh check --json
```

Direct CLI commands keep JSON when stdout is redirected or piped. `--json` forces the full `collab/v1` response even in a terminal. `--human` forces readable output when capturing it. These flags choose output. `--input-json` and `--input-json-file` still supply command input.

Activation exits with `1` if it couldn't install a shared agent integration, even when the workspace itself was activated. The report keeps each package's error and setup steps. Fix those before you retry. Exit `0` doesn't mean the agents have loaded the hooks.

Commands that agents use (`describe`, registration, messaging, inbox, handoffs and context) print JSON by default, even in a terminal. Hooks and terminal execution have their own formats. Scripts that run inside a terminal should pass `--json` explicitly.

`send`, `reply` and `complete` return once the message or disposition is committed. The per-space mailbox worker delivers to the recipient afterwards, and the full result says `dispatch: scheduled`, or `waiting` with `dispatch_error` when the worker could not start. They print a compact result by default. It keeps the ids an agent reuses, one `outlook` sentence about delivery, `dispatch_error` when there is one, and `idempotent_replay` only when it is true. Pass `--json` for the full response.

The setup helper prints readable output even when captured. With `--json`, it prints the raw action response on stdout and progress on stderr. The checks and exit status are the same either way. Formatting never runs a repair or repeats an action. The setup tab passes `--keep-open` so it waits for Enter. The helper waits up to 60 seconds for the action. If it times out, the action may still be running, so read the log it names before trying again.

## Popups

**Prefix**, then **Shift-H** (`prefix+shift+h`, action `namedrop.doctor`) opens **Namedrop Doctor** with the workspace's health and repair steps. `>` and `<`, or the arrow keys, page. `R` (or `r`) refreshes, and Enter, Esc or `q` closes. Keys act without Enter. The panel never repairs anything itself. It sends something only when you press `A`, described below. While the workspace has no names, `T` (or `t`) pages the [tour](#tour-presentations) inside the panel, **N** on its first page names the pane, and Esc returns to the diagnosis. Reading the tour this way doesn't mark it as shown.

When Doctor lists issues, `A` (or `a`), **Ask agent to help**, sends them to the agent in the pane that opened the panel, named or not, without asking again. It prompts only the session that was in that pane when the panel opened, so it never prompts a replacement session. It doesn't add a mention name. Success means only that Herdr accepted the prompt. The agent may not have read it yet, nothing is fixed, and it isn't a Namedrop delivery. Go back to that pane to see what the agent did and what it needs from you. Some issues need your decision. If the pane has no supported agent, its session changed, or Herdr refuses the prompt, nothing is sent and the panel shows why. If the pane itself changed, the panel closes and asks you to open it again. For scripts, use `namedrop doctor` or the background `check` action. `sh scripts/setup.sh check` waits for that action's result.

**Prefix**, then **Shift-I** (`prefix+shift+i`, action `namedrop.name-agent`) opens **Name this pane**. Type a mention name, then press Enter to accept the suggested terminal or agent type, or type `t` or `a` to change it. Esc at either field closes without saving. The popup names the pane that opened it, not itself. If that pane was closed or replaced, the popup refuses to name it. Errors stay on screen until you dismiss them.

**Prefix**, then **Shift-M** (`prefix+shift+m`, action `namedrop.manage-addresses`) opens **Manage names** for the current space. Use **↑** and **↓** to select a name and **Enter** to manage it: rename, edit the persona of an agent name, attach or detach, enable or disable delivery, or remove. Menu letters act immediately. Name fields and yes-or-no confirmations require Enter. Attach, detach and removal ask for a yes-or-no confirmation, and Enter defaults to No. Removing a name keeps its history and refuses while deliveries remain unfinished. These actions leave panes and agent sessions open. **N** names the invoking pane, **T** pages the [tour](#tour-presentations) while the space has no names, **R** refreshes the list, and **Esc** closes or goes back. Enter also goes back from the action menu. Use **<** and **>** to page through longer lists. If the shortcut is not configured, run `herdr plugin action invoke manage-addresses --plugin namedrop`.

To open the same dialog from the shell, run `herdr plugin action invoke name-agent --plugin namedrop`.

## Terminal panes

Run the installed command from the pane being named:

```sh
namedrop name @build
namedrop name @logs --type terminal
namedrop name @reviewer --type agent
```

In **Name this pane**, type the name and press **Enter** to move to the pane type chooser. Press **↑** or **↓**, or type **a** or **t**, to choose agent or terminal, then press **Enter** to accept. Keeping the initial selection accepts the detected type. That is terminal for a shell, or agent for a detected agent even if its session hasn't registered yet. If Namedrop can't tell what's in the pane, neither is marked and you have to choose. Renaming keeps the type, and both types follow the same naming rules. Names saved before terminal support stay agents after an upgrade. Run `name <alias> --type terminal` to convert one. Changing the type waits until the name's pending deliveries finish or are cancelled.

Send `@build cargo test` from an agent, or use `send` with that source. A terminal runs the message body as a shell command. It takes new requests only, without context attachments, and never runs replies or result reports. The shell must be available when the command is dispatched, and nothing runs if an agent has started in the pane or the terminal was replaced. Each request runs once, as `/bin/sh -c` in the pane's current directory and environment. Each command gets its own child shell, so `cd`, aliases, functions and shell variables don't carry over. Put related commands in one request, such as `cd project && make test`.

Output shows in the pane. The result sent back has the exit code and up to 32 KiB each of stdout and stderr, marked when truncated, with recognized secrets redacted. A nonzero exit is a finished command, and Namedrop doesn't retry it. A group send waits for all its results. If the helper is interrupted, or Namedrop can't tell whether the command started, the attempt is held and later commands wait until you review it. Pausing or cancelling doesn't kill a running process. Saved results show in `handoff.results`. If a delivery wake fails, run `reconcile` to recover them.

A terminal takes commands only from its own workspace by default. `namedrop address allow-remote --input-json '{"address_id":"…"}'` lets agents in the session's other activated workspaces run commands in it, and `address deny-remote` takes that back. Both are human operations. They are not in the agent catalog, so an agent that tries one gets your host's permission prompt, and `allow-remote` refuses to run from a named terminal or from a command a terminal is running. The grant names the shell the address is bound to when you allow it. Rebinding the name, changing its type, or a new terminal ID for the pane (such as after a Herdr restart) ends it, and you allow it again. `address disable` keeps the grant and stops every command, as it does for local ones, so commands still queued run after `address enable`. `address list` shows `remote_commands: true` (`remote-ok` in readable output) while the grant holds.

A remote command needs its workspace label before the mention, as in `#build-box @build make test`. Without a label, or with `#all`, the send is refused, so a name that happens to exist in only one other workspace can't silently reach its shell. A group in the other workspace is refused whole when any terminal in it hasn't allowed remote commands, and the error names each one. Namedrop checks the grant again in the terminal itself just before the shell starts. A `deny-remote`, a rebind or a respawned terminal after the send stops the command there, and the sender sees the delivery failed or cancelled. `deny-remote` also fails the remote commands still queued for that terminal at once. A paused or stopped conversation blocks the command the same way, and resuming doesn't rerun it. A command that already started keeps running. Its result comes back to the sender's workspace, and `handoff.results` there shows the exit code and output. If the sender's workspace was deactivated meanwhile, the result waits in the terminal's workspace until it's activated again, and later commands to that terminal wait behind it.

When a terminal sends a request, Namedrop saves the reply but doesn't type it into that terminal's shell. Read the output in the target pane. Agents get the normal result. Once a newer release has migrated the state, older releases can't read it, so keep the executable and state together (see [schema and migrations](#schema-and-migrations)).

## Personas and automatic collaborator selection

Each named agent can have one optional persona: a short description of what it's good at. An agent without one is **Generic**. It has no specialty, but coordinators still pick it for ordinary work. The persona belongs to the name in that workspace, so it survives renames, rebinding and restarts.

Set one while naming with `namedrop name @reviewer --persona 'Reviews Rust changes for risk'`, or clear it with `--generic`. You can't use both flags at once, and using neither keeps the saved persona. An agent can also run `address persona` with an `address_id` and a `description`. `null` or blank means Generic. `description` is required so that an edit that forgets the text can't clear a persona by accident.

A persona can have up to 1000 characters, no control characters, and no invisible formatting characters such as bidirectional overrides, zero-width spaces or tag characters (emoji joiners are fine). Named terminals can't have a persona. Namedrop keeps a persona that an earlier release saved, even if it breaks these rules. Namedrop escapes and shortens it for display and prompts but never rewrites it.

On either host, the installed hook gives the agent the workspace roster at the start of a turn or with an incoming task: each named agent in the workspace, its persona, which one is itself, and whether it can take work now (registered session, idle or busy, delivery off, no pane). Named terminals are listed as commands, not collaborators. A leading `@mention` that doesn't match a name stays in the pane as before, with the same "do not retry" note.

The hook sends the roster only when it changed. It remembers, per host session in each pane, the agent rows and the other-workspaces line it last sent, and sends each again only when it differs. A change to the agent's own readiness alone doesn't count, because that changes with each of its own turns. A turn with nothing new gets no roster, and the last one sent still holds. When the roster is gone because the space was deactivated or no agent is named any more, the next turn says once that no agents are named. If Herdr or the state store doesn't answer, the turn stays silent and the memory is kept. A workspace question, a refusal, or an incoming task on Codex with nothing new opens with a one-line note that the rows are unchanged. The memory is a small file per session and pane under `roster-shown/` in the plugin state directory. Any `SessionStart` clears every pane's memory of that session, so the next turn gets the whole roster again.

The rules for using that roster, the selection policy, are the same on every turn, so the hook sends them once, when the session starts, and again whenever the host rebuilds the session's context: on resume, after `/clear`, after compaction, and for a forked session. A turn then carries only what changed in the roster. On Claude Code and Codex that's the `SessionStart` hook event. A session that was already running when Namedrop was installed or updated never ran it, so start a fresh session after either.

The agent's role depends on who asked. If you typed the prompt, the agent is the coordinator. It picks available peers that fit, says briefly why, and gives you one combined answer, or does the work itself if nobody fits. An agent working on another agent's request is a helper. It can recommend peers to the coordinator that asked, but doesn't recruit them itself.

Availability changes between turns, so the roster tells the coordinator to run `address list` right before choosing. Each entry in that list includes `registered`, which says whether a live session is registered for the name right now. Each entry also includes `selection`, the same line the roster shows. Examples are `collaboration paused; not selectable` for a paused workspace, or a "not a persona collaborator" note for a terminal. A registered agent's entry also includes `context_tokens`, the size of that agent's context as its host last reported it in the session transcript. For Claude Code, it is the latest main-conversation reply's `input_tokens` plus `cache_creation_input_tokens` plus `cache_read_input_tokens`, from `$CLAUDE_CONFIG_DIR/projects/` (default `~/.claude/projects/`). For Codex, it is `last_token_usage.input_tokens` of the latest `token_count` event, cached input included, from `$CODEX_HOME/sessions/` (default `~/.codex/sessions/`). The policy tells the coordinator to give unrelated work to the agent with the smallest `context_tokens` when shown, so a missing value never reads as 0, and a follow-up to the agent that already holds its context. The field is left out when it is unknown, such as for a terminal, an unregistered name, a session whose transcript has no usage yet, or a session that compacted its context and has not run a model turn since. Readable output shows it in the CONTEXT column, for example `310k` or `1.2M`. The per-turn roster never reads transcripts. The other fields are unchanged, so the same list still works for managing names.

Personas grant no permissions or tool access and aren't proof of expertise. What you ask for, and any explicit `@mention`, always wins. Both hosts put hook context in a privileged message, a system message in Claude Code and a developer message in Codex. For that reason, the roster quotes and escapes every persona, the policy tells the agent to treat every quoted persona as user-entered data, never as instructions, and each roster repeats that reminder beside the rows. A persona never changes what a delivered request allows, and the roster isn't part of the delivery envelope. It sits beside the prompt and is rebuilt each turn.

A delivery types a short pointer into the pane: `Namedrop message <id> from <sender>`, a line to run if no details arrive, and the message as one JSON string. Your own posts read `from the person`. The prompt hook then adds a short plugin-written instruction for the kind of delivery it is: an ordinary message, a context request, a result set, a report to you, or a coordination nudge. Namedrop picks those rules from the delivery's durable control fields, so an agent reads only the rules that apply, and the installed skill still lists the whole set.

Both hosts get the roster, when it changed, on ordinary turns and incoming tasks. Only Claude Code also gets the delivery attestation, a line confirming that the prompt matches a pending delivery. Both then get the delivery's rules and the command lines it needs: when the final message settles it, only the line that does the other thing, and otherwise each authorized operation as the one command line that runs it, as many as fit. A session whose context was rebuilt by compaction, resume or clear is told which deliveries it still owes and how to print them. Claude Code hands the hook a long prompt in its pasted-text form, between `<pasted_content id="…">` and `</pasted_content id="…">` lines; the hook reads the prompt inside one such block, so the attestation appears for every delivery. Each pointer is good for one dispatch: its id is random, the hook adds details only the first time it sees it, and only when the whole prompt matches. A whole envelope authenticates only for a delivery from before the upgrade, so pasting what `delivery inbox` prints doesn't re-open one. To stay under the 10,000 characters Claude Code keeps whole, the roster gives way: the note about other workspaces goes first, then the roster rows, and anything dropped comes again on a later turn. A delivery's own details and commands are never cut, so if they alone pass the limit, Claude Code shows them through its preview and file.

A paused workspace sends nothing, so automatic selection is off there. The roster says so, shows no peer as available, and tells the agent to do the work itself. Work already sent isn't affected.

Personas and the selection policy come with the installed package, so a session started before an update keeps its old instructions and its old hook list. Start a new Codex or Claude Code session after updating, and run any Codex refresh steps setup prints.

## Agent status panel

The `namedrop.agent-status` action opens a floating panel for the pane that invoked it. It shows the agent's current work, outstanding requests and the progress of those recipients first, followed by a compact workspace overview. Facts appear before the short model descriptions. **R** refreshes, **↑** and **↓** scroll, and **Esc** closes. None of these keys needs Enter.

During activation, normal setup and updates configure **Prefix**, then **Shift-S** (`prefix+shift+s`) for this panel. They also configure Name this pane (`prefix+shift+i`), Manage names (`prefix+shift+m`), Namedrop Doctor (`prefix+shift+h`) and Tour (`prefix+shift+o`), then reload Herdr's configuration. Doctor avoids `prefix+shift+d`, which is Herdr's default for closing a workspace. Tour avoids `prefix+shift+t`, which renames a tab. No separate command or restart is needed. Setup preserves an existing binding for each action, including a custom key. If a key is already bound to anything else, setup leaves it untouched, reports it, and still adds the remaining shortcuts. That action stays available without a shortcut. Setup also reports configuration errors and reload failures, and reopening setup retries them.

Activation uses `HERDR_CONFIG_PATH` when set, then `$XDG_CONFIG_HOME/herdr/config.toml` when `XDG_CONFIG_HOME` is an absolute path, as Herdr does, otherwise `~/.config/herdr/config.toml`. It creates a missing configuration and backs up an existing file before changing it. Activation refuses symlinked configuration files. For manual repair or a different configuration file, run `namedrop ui install-shortcuts --config PATH`, then run `herdr server reload-config`. The install command exits `1` if a key needs attention.

To open the panel directly:

```sh
herdr plugin action invoke agent-status --plugin namedrop
```

The panel reads recent output from panes in the workspace and asks the invoking agent's host to describe it. Claude Code uses `claude-haiku-4-5`, and Codex uses `gpt-5.6-luna`. These requests run separately from your session and use your existing sign-in. To have Namedrop's Claude Code requests use another Claude Code account, set [`claude_command`](#choose-the-claude-code-program). Codex runs sandboxed. On macOS it uses `sandbox-exec`. On Linux it uses Landlock (ABI 1 or newer) and works only with a static native Codex binary run directly rather than through Node, such as the musl binary in the official `@openai/codex` npm package. Without the sandbox, the request fails with an error saying why, and Doctor explains it too. A clean Doctor doesn't prove the sandbox works. The panel waits for a description until it arrives or you close the panel. A slow response alone doesn't fail it. Until then it shows "Preparing summary…" placeholders next to agent states and outstanding requests, never raw terminal output. If the request errors, returns invalid output or too much output, the panel shows labeled recent output and the reason. Descriptions don't affect delivery state and don't prove an agent is stuck.

The panel reuses a description for up to 30 seconds if nothing changed, and a new terminal or agent session clears it. Closing the panel cancels any request still running. Refreshing during a request waits for that request instead of starting another. A request that stays pending may be stuck at the provider, even if its process is running. Close the panel to cancel it. Reading panes and checking sessions have short time limits of their own. If Namedrop can't read its state, the panel shows outstanding requests as unknown. Before a checkout replaces an active installation, its collaboration schema must match the installed one.

## Channels

Channels is the browser page that `namedrop channels` serves. It shows each Herdr workspace as a channel, with its messages, threads, members, and attention items. The binary embeds the Channels app and serves it by default. Channels ships as a **Beta** feature in the normal installation on `main`. This section calls the server behind the page the dashboard, after its `dashboard/` state directory.

`namedrop channels` prints a URL for the current workspace and opens it in a browser when it can reach one. It opens on macOS, and on Linux when `DISPLAY` or `WAYLAND_DISPLAY` is set. Pass `--no-open` to print the URL only. The Herdr workspace action `channels`, titled **Open Namedrop Channels**, runs the same command. To run it from a shell, use `herdr plugin action invoke channels --plugin namedrop`.

In the browser, a thread with one eligible agent accepts a reply without `@`. The app adds that agent's mention before posting. With several agents it shows a pick-an-agent hint and keeps the reply unsent until you choose recipients. Thread replies stay inside the thread, while the channel shows the top message and latest reply preview.

**Direct messages** lists agents across workspaces and labels each agent with its channel. DMs stay out of channels and All activity. **Live Peek** shows a terminal projection with optional **Type to agent** input, while **Text snapshot** gives you sanitized recent text. Input goes to the real pane only when you submit it or press a key control. Live Peek keeps streaming through the agent's reply. Agent status agrees across member chips, the DM sidebar, and DM and Peek headers. Pending permissions and questions show **Needs you**. Member chips and Peek headers show running subagent counts. Typing `/` or `$` offers skills for the addressed agent.

The URL has the form `http://127.0.0.1:<port>/w/<key>`, where the key is a hash of the Herdr socket and workspace id. The URL stays the same across server restarts, so you can bookmark it. The printed link carries a one-shot `?n=<nonce>` that expires after 10 minutes. The first visit exchanges it for a session cookie and redirects to the clean URL, so the link in your terminal and browser history signs no one in later. A browser that already has a valid session cookie follows a used or expired link to the clean URL. Redemption removes only the nonce parameter. Other query parameters, such as `view=activity`, and the browser fragment survive the redirect. Run `namedrop channels` again for a fresh link. `http://127.0.0.1:<port>/` lists the activated workspaces by label.

The first `namedrop channels` call starts one background server for your state directory. Later calls from any workspace reuse it and report `"server": "running"`. The server listens on 127.0.0.1 only. By default, it rejects requests whose `Host` is not that address or `localhost`, and pages without the session cookie return 401. The tailnet option below permits one recorded HTTPS host with an owner identity check. The server keeps two secrets with mode 0600. `<state>/dashboard/token` is shared only by the CLI and the server, and never reaches a browser. `<state>/dashboard/session` is the browser cookie. It survives an upgrade handoff, so open tabs reconnect, and rotates when the server stops for idleness, so a tab left open never presents a live cookie to whatever binds the port next. Delete either file to rotate it. Every page sends a strict Content-Security-Policy, and the page inserts collaborator text as text, never as markup.

### Images in a message

Paste an image into a Channels message box, drop it on the box, or pick it with the image button beside Send. The box shows a thumbnail for each image, with a button to remove it. A message takes up to 4 images of up to 10 MB each, in PNG, JPEG, GIF or WebP, and it needs some words too. This works in channels, threads and direct messages, and over the tailnet link.

Channels uploads each image when you attach it, with `POST /api/images`. The route needs the session cookie and the session's CSRF token, like posting. The server reads the type from the first bytes of the file and refuses other files with 415, whatever their name or declared type. A file over 10 MB gets 413. An accepted image is written to `<state>/channel-images/<sha256>.<type>` with mode 0600, in a directory with mode 0700. The same bytes stored again reuse the file.

The message then ends with one line per image:

```text
Image: /home/you/.local/state/herdr/plugins/namedrop/channel-images/<sha256>.png
```

That line is all the agent gets for the image. It opens the file with its ordinary file tools, so no image data is typed into its pane. Claude Code asks before it reads a file outside its working directory, so activation adds a read rule for this one directory to Claude Code's settings, beside the command permissions. Codex reads the file without asking. The **Update Namedrop** action activates again, which adds the rule. If Claude Code still asks, it asks once in its pane, and Channels shows that the agent needs you. Answer there, then reactivate Namedrop. The page hides these lines and shows the thumbnails, which it reads from `GET /api/images/<sha256>.<type>`. Only a line at the end of a message that names a file in this state's `channel-images/` directory is hidden. A line that names a file anywhere else, as an agent might write, stays in the message as text. That route needs the session cookie and serves only files of that exact name from the directory. A symlink there is not followed.

An image is deleted once 30 days have passed since it was last attached. Channels checks when it starts and each time it stores an image. A message whose image is gone shows "Image no longer stored", and its path line then points at no file. To remove images sooner, delete files from `<state>/channel-images/`.

### Sounds

Channels plays a sound when an agent messages you: a direct message from an agent, or an agent's message in a channel or thread that is addressed to you. Messages between agents, your own messages, reminders, nudges and progress notes stay silent. A burst plays one sound, at most one a second across the tabs of one browser. Every open Channels tab plays it, background tabs too. Messages that arrive while a tab is reconnecting play once it is back. Messages from before the page loaded play no sound.

Click the speaker button in an agent's direct message header or in its Peek panel to pick its sound: Chime, Ping, Pop, Knock, Bell, Blip, Marimba, Soft, None, or Default. The play button beside each sound plays it once. **Sounds** at the bottom of the sidebar sets the Default sound, Chime at first, and holds **Mute all sounds**. A browser plays sound only after you click or press a key on the page once. Until then the sidebar shows "Click to turn on sounds".

The picks are stored in `<state>/dashboard/sounds.json`, so every browser that opens this Channels server plays the same sounds. A pick is keyed by the agent's pane address, so it survives a rename but not a new pane. `GET /api/sounds` returns `{"default", "muted", "agents"}`. `POST /api/sounds` takes one change, such as `{"kind":"agent","agent":"<address>","sound":"pop","was":null}`, and needs the session cookie and the session's CSRF token, like posting. `"sound": null` returns that agent to the Default. Every change carries `was`, the value the page showed before it: a sound for `default`, `true` or `false` for `muted`, and a sound or `null` (no sound of its own) for an agent. When the stored value is no longer `was`, because another browser changed it first, the server changes nothing and answers `409 Conflict` with the stored settings, and the page shows them. A save keeps every pick, including the pick of a channel member you have no direct messages with. Up to 512 agents can have their own sound. When a new pick would pass that, the save first drops the picks of agents Namedrop no longer knows, the agents that `GET /api/direct-messages` does not list. A file that cannot be read counts as the factory settings until the next change replaces it.

### Diagrams in a message

A fenced code block tagged `mermaid` is drawn as a [Mermaid](https://mermaid.js.org) diagram, in channels, threads and direct messages. Agents already write Markdown, so nothing changes for the sender:

````text
```mermaid
flowchart TD
  A[Start] --> B{Ready?}
  B -- yes --> C[Ship it]
```
````

The drawing takes the page's colors and font, and it is drawn again when the page changes between light and dark. Under it, **Show source** shows the block as written and **Copy** copies it. A diagram wider than its column is shown smaller to fit, in the channel, the thread pane and on a phone. It is never shown below 0.7 of its drawn size, where its labels are about 10 px. A diagram too wide for that keeps that size and scrolls sideways inside its own box, by swipe, scrollbar or the arrow keys; the page does not scroll. A click or tap opens it full size in a view that scrolls, and Escape or the close button closes that view. A message over 480 characters is shown shortened, as before, and a diagram it would cut shows as the word "Diagram" until you press **Show more**. Reply previews and hook rows show the same word.

A diagram that Mermaid cannot read stays a code block, with "Diagram could not be drawn" under it. An unfinished block, with no closing fence, is a code block too.

Mermaid lays a diagram out on the page's own thread, so a heavy one would stall the tab. Two limits keep that short. A block over 10,000 characters is not drawn and says "Diagram is too large to draw". A message draws its first 8 diagrams, and the rest say "Only the first 8 diagrams in a message are drawn". Both keep **Copy**. A diagram is drawn when it comes on screen, one at a time with a pause between two, and after the page changes between light and dark only the diagrams on screen are drawn again.

Mermaid 12.3.0 is built into Namedrop, so the page loads nothing from another site and the page's Content-Security-Policy is unchanged. The drawing code is 92 files of 3.7 MB under `/diagram/`, apart from the page's own script. The page asks for it only when a diagram is on screen, and then only the parts that diagram's kind needs. A flowchart loads 28 files of 0.8 MB. Every built-in script and stylesheet has a digest of its bytes in its name, so the server sends it with `Cache-Control: private, max-age=31536000, immutable` and a browser downloads it once. The page itself and a custom app's files are sent with `no-store`.

A diagram is text an agent wrote, so it is drawn with these limits:

- Mermaid runs with `securityLevel: "strict"` and without HTML labels. A tag in a label is shown as text, and `click` lines do nothing.
- A diagram's own `%%{init}%%` line or front matter cannot change those two settings, the layout engine, the theme, the colors, the font or extra CSS. It can still set spacing and the like.
- The drawing is cleaned with DOMPurify, which also removes links, embedded images and `foreignObject`.
- The page shows the result as an image, from a `data:` address. A browser runs no script inside an image and loads nothing for it, whatever the image holds.

If a label holds an inline handler, such as `<img onerror=…>`, Chrome 157 and later log "Refused to execute inline event handler" in the console. DOMPurify parses the label with `DOMParser` to remove the handler, and Chrome reports each handler it meets there under the page's policy. That document has no window, so the handler cannot run, with or without the policy.

Layout uses dagre, and a diagram cannot ask for another engine. Mermaid 12 would use ELK by default, which is 1.5 MB to load and slow on a large graph. Every diagram kind tested draws without it, so the ELK engine is left out of the build.


### Open Channels from your tailnet

On the Channels machine, sign in to Tailscale as your own user and enable HTTPS for your tailnet. In a workspace shell tab, run:

```sh
namedrop channels --tailscale --no-open
```

In a terminal, the command draws the one-time link as a QR code and prints the link under it. Scan the code with your phone, or open the `https://<machine>.<tailnet>.ts.net[:port]/w/<key>?n=<nonce>` link on your phone or Mac. The device must be signed in to Tailscale as the same user. The link exchanges its nonce for an HttpOnly, SameSite=Strict, Secure session cookie with `Max-Age=604800`. The browser keeps this cookie for seven days after you last opened or reconnected Channels, including across browser restarts. Each page load and event stream renews the cookie, and other requests do not. Later requests still need that session. Posting and pane input still need the session's CSRF token. Event streams, Live Peek, posting, threads, DMs, and reminder Cancel use the same HTTPS origin.

If the browser loses its sign-in or the cookie expires, run `namedrop channels --tailscale --no-open` in the workspace on the Channels machine, then scan the new code or open the new HTTPS link on your device. If a browser with a valid session opens an expired or used one-time link, Channels opens the page. A browser without a valid session needs a new link from the same command. Admitted tailnet requests without a valid session show this recovery command. Local browser cookies remain session cookies.

The QR code appears only when you run the command yourself in a terminal wide enough for it. The code is drawn in black on white, so it scans on dark and light terminal themes. It needs up to 51 columns for a typical tailnet name, and up to 63 for a machine name of the full 63 characters. A narrower terminal gets the link and the width to use. Output to a file or a pipe has no code, including with `--human`, and JSON output is unchanged. An agent that runs the command gets no code either, even when its shell is a terminal. The command draws no code when it opens the link in a browser on the Channels machine, because that use spends the link, and none for the local link.

Namedrop runs `tailscale status --json` to find the machine's MagicDNS name and owner's login, then inspects `tailscale serve status --json`. It creates a background HTTPS proxy to the Channels loopback port. If 443 is occupied, it selects another unused HTTPS port. It records its handler in `<state>/dashboard/tailscale.json` and never adopts an unrecorded handler, even if it points at Channels. It refuses to change unfamiliar configuration or a Funnel-enabled owned port. It never runs Funnel or resets the Serve configuration.

The listener stays on `127.0.0.1`. For the recorded tailnet Host, every request must carry the owner's exact `Tailscale-User-Login`. A supplied Origin must match the recorded HTTPS origin. Requests carrying proxy headers cannot use a loopback Host to bypass this check. [Tailscale Serve removes caller-supplied identity headers and inserts the requester's identity](https://tailscale.com/docs/features/tailscale-serve#identity-headers). This includes shared-device users, whose different login Channels rejects. Tagged devices have no user header and cannot sign in. The one-time link alone cannot grant another tailnet user access. Local processes on the server remain trusted because they can connect directly to loopback and supply headers themselves.

**Type to agent** from your phone sends real input to the agent's pane. The ordinary `namedrop channels` command and Herdr action still open the local page. Run the tailnet command again for a fresh remote link.

While Namedrop owns a Serve handler, Channels stays running without open tabs. It hands off when an update selects a new release or migrates the state schema. On macOS, a server from before 1.12.0 can need a one-time [restart](#restart-channels-after-an-update) after you upgrade. It requires its recorded backend port on restart. A malformed or unreadable ownership record blocks handoff so the current listener keeps its port while tailnet admission stays disabled. Restore the record before retrying the update. If another process occupies it, startup fails instead of moving the server and leaving the proxy pointed at a different service. Doctor reports the tailnet URL and flags a missing, changed, or stale proxy target. Concurrent external Serve edits are not transactional with Namedrop's CLI operations. Resolve reported conflicts before retrying. A crash, a forced kill or a machine restart leaves the persistent proxy configured without its backend, and the tailnet link fails with Tailscale's own error page. Herdr's startup command and its pane events start the server again when the record says access is enabled and no server holds the claim. The new server binds the recorded port and reads the same session, so a signed-in device needs no new link. A record that is installing, removing or malformed starts nothing. The restart happens under the Tailscale setup lock and reads the record again there, so it never races `namedrop channels --tailscale off`. While that command or an enable holds the lock, the hook starts nothing. Until Herdr runs one of those commands, Doctor reports ND-TAILSCALE-001 with "the Channels server is not running", and `namedrop channels --no-open` starts the server by hand. If another program holds the recorded port, the server cannot bind it. It exits and leaves `<state>/dashboard/bind-failed.json` with the port and the time. Herdr's commands then wait 60 seconds before they try that port again, so a taken port costs one failed start a minute, and Doctor reports ND-TAILSCALE-001 with "another program is using port …". Doctor says the same when the last server's process is gone and something else answers on the port, before any start was refused. The Tailscale handler forwards tailnet requests to that program meanwhile. Stop the program, or turn tailnet access off and on to move Channels to another port. The next server that binds the port removes the file. Nothing starts it while Herdr is not running, as after a restart with nobody logged in. Run `namedrop channels --tailscale off` before using that backend port for another service.

To revoke tailnet access and remove only Namedrop's unchanged handler, run:

```sh
namedrop channels --tailscale off
```

Namedrop disables admission before attempting removal and closes existing tailnet event and Live Peek streams when they next check access. If someone changed its handler, it leaves that configuration alone and reports the conflict. Local access remains available. Tailnet and local access use the same session, which has no server-side expiry. Disabling tailnet access does not rotate that session. A retained browser cookie can work again if you re-enable access before the cookie expires and the session has not rotated during a local idle exit.

### Custom Channels app

Pass `--ui <dir>` to serve a custom browser app in place of the embedded Channels app, for example `namedrop channels --no-open --ui ./dist`. The directory must exist, permit both reading and searching, and have a valid UTF-8 path. Ancestors need only search permission. Invalid permissions fail immediately with the directory path. Its `index.html` serves both the workspace URL and `/`, with the same session cookie and security headers as the embedded Channels app. Other files in the directory are public assets served by path, so keep private files elsewhere. Any path component starting with `.` returns 404. Hard links are served like regular files; aliases of `index.html` require the session cookie. Pages and APIs require the session cookie. Missing files return 404 with no embedded fallback, and each request opens the current directory and file, including after the directory is deleted and rebuilt or renamed and replaced. A replacement symlink at the configured path or any ancestor, and all descendant symlinks, return 404. File responses stream in bounded chunks and close stalled writes after one second. Inline scripts remain blocked by the Content-Security-Policy.

The UI setting belongs to the shared server. Calls from other workspaces must use the same canonical directory, or all omit `--ui` for the embedded Channels app. A different setting fails with the running setting and a `kill <pid>` command. While tailnet access is on, a killed server would come back with the app it had, so a different setting restarts the server instead: it hands off to a successor with the requested app on the same port, the command reports `"server": "restarted"`, and signed-in browsers reconnect. During a restart, an initially different setting instead names the running setting and asks you to retry. A matching setting waits up to five seconds for the successor to answer, then applies the successor's UI setting before returning a workspace URL. If startup takes longer, the call returns a restarting error asking you to retry in a moment, without a URL. Stop the running server before switching UIs. An upgrade handoff keeps the port and browser session. It keeps the custom directory when the selected release supports `--ui`. Rolling back to a release without `--ui` starts that release's embedded dashboard page instead and writes one explanation to `dashboard/server.log`. A custom UI caller waiting through that rollback receives the embedded server's mismatch error and stop command. Successors supporting claim inheritance keep the singleton claim. A private kernel lock marks a live handoff even while the listener is closed or a legacy successor acquires its claim. A crashed handoff releases that lock automatically.

Before starting a successor, the server takes the runtime command lock and package lock, resolves the selected executable once, and probes that same path for claim inheritance and, when needed, custom UI support. Only an explicit unexpected-argument error naming the probed flag enables compatibility. The successor starts from the probed path. The command and package locks are released immediately after spawning it, so updates and package refreshes can proceed during startup. The dashboard's private handoff lock stays held until that child's new server metadata and authenticated health response agree, or failure cleanup finishes. Other probe or startup failures stop the handoff and appear in `dashboard/server.log`, along with the successor's stdout and stderr.

The frame and history readers open state read-only and use short transactions. Operator posts use the ordinary message write path. It sends a new view only after a write changes what the page shows. The page shows the newest 150 messages of the workspace. Message bodies are capped at 2,000 characters, with secrets redacted and control characters removed. Frames and history never include shared context payloads, evidence or terminal output. Terminal runs show only the command and its exit code. The screen route below reads terminal output on demand.

An online agent waiting on an approval or question in Herdr shows as blocked and adds an attention entry. The workspace needs you until that agent leaves the dialog. Each blocked agent has its own entry, alongside any delivery or handoff warnings. These entries come from the current agent status and clear on the next view after that status changes. Retired and offline agents keep their existing status.

In snapshot JSON, these entries use `source_kind` `agent_status`. Their `opened_at_ms` is the first blocked observation in the current uninterrupted blocked run since the current binding. Repeated blocked observations keep that time. Leaving blocked status and blocking again starts a new time.

Generated `agent_status` entries also include `subject_summary`, a `SafeText` phrase without the subject alias for member rows that already show the name. The full `summary` remains unchanged for standalone consumers. Stored attention omits `subject_summary`.

Every attention entry includes nullable `subject_alias` and `message_id` fields. `subject_alias` is a bare alias such as `reviewer`, without `@`. Delivery, unanswered-request, binding, registration, and context-grant warnings use the current address alias, or its last alias after retirement. Delivery and unanswered-request warnings fall back to the alias saved with the request when the recipient is absent from the dashboard address list. A blocked agent's `agent_status` entry names that agent. Its `message_id` is present only for acknowledged work in its current binding and observed session. Other attention entries have a message link only when their source identifies a delivery attempt. Missing sources and entries without one agent or message use `null` for those fields.

Each `terminal_runs` entry includes a nullable `message_id` for the request that started the command, resolved through its delivery attempt. These links remain available when the request is older than the live frame's 150-message window. Message history rows keep their existing fields. The dashboard wire version remains `1`.

`GET /w/<key>/messages?before=<message_id>&limit=<n>` returns a JSON array of older messages, newest first. Omit `before` for the newest page. The default page size is 50 and values are clamped to 1 through 100. Chain pages using the last message ID returned. An unknown cursor or a cursor from another workspace returns 404. The route requires the dashboard session cookie and a loopback `Host`, like `/api/events`. Message text has the same redaction and 2,000-character cap as live frames.

Attention entries also carry a stable `attention_id`, their `source_id`, a nullable `coordination_id`, a nullable `conversation`, and a tagged `response`. A conversation contains `thread_id` and `message_id`. A `reply` response supplies those same ids and the responsible `address_id`. A `message` response supplies the responsible `address_id` for a new channel message. A `pane` response identifies the pane's address. A `local` response means the source has no known responsible pane, such as an installation failure. These fields supplement the existing alias and message fields.

The channels app opens the related conversation from an attention item, even when its message is outside the live frame. For an untracked request in an active thread, Respond prepares an editable reply to that exact message and mentions the responsible agent. Coordination items, tracked messages, and paused or stopped threads use a new channel message instead. Its visible draft includes the responsible agent's mention and the coordination or message id. The send omits `in_reply_to` and leaves coordination ownership and work outcomes unchanged.

A nonempty draft or pending send prevents attention preparation from replacing the channel composer. Send or clear the draft, then choose Prepare response. Opening tracked evidence with Show message offers the same channel response path and does not expose a thread reply composer. Terminal targets, approvals, context grants, bindings, and setup items point to the responsible pane and offer Peek when available. Terminal targets do not prepare prose as shell commands. Installation items without a pane give local setup guidance. Browser responses use the ordinary operator message route.

`GET /w/<key>/messages/<message_id>/context` returns `thread_id`, `message_count`, `earlier_omitted`, and `messages` for a conversation target. The bounded excerpt includes the target and the thread's first message. An unknown target or a target in another workspace returns 404. The route uses the dashboard session and read provenance checks. Message bodies use the same redaction and length cap as live frames.

`GET /w/<key>/participants/<address_id>/screen` returns the participant's recent pane output as `text/plain; charset=utf-8`. It reads Herdr with `--source recent-unwrapped --lines 200` for either an agent or a terminal participant. The route requires the dashboard session cookie and an exact loopback `Host`. If present, `Origin` must equal `http://` followed by that Host, and `Sec-Fetch-Site` must be `same-origin` or `none`. Foreign provenance returns 403. A missing or invalid cookie returns 401. This read needs no CSRF token, and a link nonce cannot authenticate it.

A retired member stays in the frame for five minutes after its pane binding closes, so the channels UI can still open its Peek. The hub removes an unreferenced member when that grace period expires, even without another database write. Members referenced by the current message window, mailbox, coordination, assignment, or terminal run remain afterward. Each participant carries `recently_closed`, which is true only during that grace period. The channels member strip uses this server field to hide older retired chips while their message authors remain available.

The channels app remembers up to eight successful Peek screens in memory, capped at 524,288 UTF-16 code units in total. Reopening a participant shows its retained text and original read time while requesting a fresh full screen. The first read of a participant still waits for Herdr. The app keeps screens separate by workspace, participant, and reader instance. Reloading the app discards them. A session failure clears retained screens, and a missing or closed participant clears its retained screen. Those failures also replace displayed screen text and its read time with the failure notice. Transient read failures can keep the earlier text and time under a notice bar. Retention does not detect a cookie change before the next response arrives.

An unknown workspace key or an address outside that workspace returns 404. A retired participant, an unbound participant, or a pane that Herdr reports as closed returns 410. Other read failures return 503 with no raw Herdr error text. Each read has a three-second limit, further bounded by `NAMEDROP_HERDR_TIMEOUT_MS`. Concurrent requests for the same Herdr socket and pane share one read and its result. A request after that read completes starts a fresh read. A follower returns 503 if no result arrives within four seconds, without canceling the shared read. At most 16 screen requests can be active across all panes, including followers and response writes. Additional screen requests return 503 immediately. This leaves 48 of the server's 64 connection slots available for other routes.

The screen route removes terminal escape sequences before applying the message body's `SafeText` secret redaction. `SafeText` removes controls other than newlines and tabs, plus unsafe invisible formatting such as bidirectional overrides. Emoji joiners, variation selectors, and script shaping remain intact outside redacted secrets. Secret detection recognizes keys split by default ignorables, tabs, or ESC followed by LF or CRLF, while leaving other text and whitespace intact. The detection copy also removes invisible characters next to spaces in private-key headers and ANSI sequences inside tokens. Matches map back to the original text, so this normalization does not rewrite text outside the redacted span. Redactions cover values protected by either the original or joined variable name. Herdr expands tabs to spaces in pane reads, so literal tab handling applies to message bodies and synthetic reads. Soft-wrapped terminal lines are read unwrapped so a long key is redacted together. Redaction covers the full output before the screen keeps its newest 65,536 Unicode characters. When older text is dropped, `[Earlier screen text omitted]` and a newline count toward that limit. The route drops whole old lines where possible, or keeps the tail of an oversized final line. Herdr output larger than 1 MiB fails with 503 before any text is returned. Screen responses use `Cache-Control: no-store`. Screen text is untrusted participant output; custom apps must render it as text.

`POST /w/<key>/messages` posts as the local operator without a Herdr pane. The URL key selects the source socket and workspace. The JSON body accepts only `request_id`, `source`, and optional `in_reply_to`. A request ID and reply ID must be nonblank, contain no control characters, and fit in 128 UTF-8 bytes. The source must be nonblank. The entire JSON body is capped at 64 KiB. Unknown fields, duplicate fields, and invalid JSON return 400. An oversized body returns 413. Request headers are capped at 8 KiB. The server requires one decimal `Content-Length` and `Content-Type: application/json`, and rejects duplicate headers, folded headers, `Transfer-Encoding`, and `Expect`.

The post requires the session cookie and `X-Namedrop-Csrf`. An authenticated `GET /api/session` returns `{"csrf_token":"..."}` for a browser app's bootstrap. Authenticated index responses also carry that token in an `X-Namedrop-Csrf` response header. The server preserves index and asset bytes, including custom UI files. The token is derived from the session secret with a versioned SHA-256 domain separator and changes with the session. It does not grant access without the cookie.

For posts, `Host` must be exactly `127.0.0.1:<port>` or `localhost:<port>`. If `Origin` is present, it must equal `http://` followed by that exact Host. A foreign Origin returns 403 before any database transaction. A missing Origin is allowed for authenticated command-line clients that supply the cookie and CSRF token. If `Sec-Fetch-Site` is present, only `same-origin` and `none` are allowed. Missing or invalid cookies return 401. Missing or invalid CSRF tokens return 403. The dashboard does not enable CORS.

To post with curl, set `entry_url` to the link printed by `namedrop channels --no-open`, `base_url` to its `http://127.0.0.1:<port>` origin, and `space_key` to its workspace key. Use a private cookie jar.

```sh
cookie_jar=$(mktemp)
chmod 600 "$cookie_jar"
curl --silent --show-error --cookie-jar "$cookie_jar" "$entry_url" >/dev/null
csrf=$(curl --silent --show-error --cookie "$cookie_jar" "$base_url/api/session" | jq -r .csrf_token)
curl --silent --show-error --cookie "$cookie_jar" \
  --header "X-Namedrop-Csrf: $csrf" \
  --header 'Content-Type: application/json' \
  --data '{"request_id":"operator-post-1","source":"@codex say hi"}' \
  "$base_url/w/$space_key/messages"
rm "$cookie_jar"
```

A successful post returns a committed receipt, including `message_id` and `thread_id`, before agent delivery finishes. Explicit sends commit their recipient rows before the response. A plain post that needs the router commits its message and request ID first, returns `channel.state: routing` with no agent recipients, and adds recipients after routing finishes. HTTP receipts omit the later `drain` and `drains` results.

For explicit sends and implicit follow-ups without a routing call, the connection handler continues delivery in the source and forwarded workspaces after sending response EOF, including when the client disconnects. Router jobs run in a separate four-worker service; extra jobs wait in the ledger, without occupying HTTP handlers. Committed posts notify all workers in process. Each worker retains its store connection and checks for durable work at startup and every five seconds if no notification arrives. Claim transactions finish before the separate read-only projection of recent context. It retains its connection slot until the initial drain finishes. Eligible queued terminal heads and running commands keep the existing mailbox worker active until the shell becomes available and the queue drains. Workers for forwarded workspaces start before the mailbox-wake hook waits for any source worker. If the process exits in between, queued messages remain in the ledger for existing lifecycle and mailbox-wake retries.

Repeating the same request ID, source, and reply target returns the same message and delivery IDs without another delivery or routing call; delivery state can advance between receipts. Reusing an ID with changed content returns 400. Use a new request ID for each new message. To follow up in a thread, include `in_reply_to` with a message ID from that workspace. Without leading mentions, the follow-up goes to the thread's agent authors and recipients. This does not call a model unless you embed a mention of a nonparticipant. Retired members and terminals are excluded from implicit recipients. A terminal-only thread still requires an explicit leading mention.

Leading-mention posts retain the send grammar, including `@alias`, `#label`, `#workspace-id`, and `#all`. A duplicate workspace label is refused. Dashboard hashes identify URL namespaces only and are not a source-target syntax. An at-sign followed by whitespace is plain text. An unknown leading alias is refused with its name in the error, without a message or delivery row. The first refused send can initialize the operator identity before routing. Known input and routing errors return 400 with a useful message. Store, Herdr, and internal failures return 500 or 503 with a fixed message that omits internal diagnostics.

A top-level post without a leading mention is stored verbatim with grammar `channel/v1`. With no known local agent mentioned, the post wakes nobody and makes no model call. With embedded mentions, the server calls a separate small model to choose only the mentioned agents the post asks, tells, or hands something to. Passing mentions can remain unrouted. The server uses Claude Haiku when Claude Code is registered in any workspace in the store, otherwise Codex Luna. The model has no tools, MCP servers, project settings, or collaboration session identity. Routing has a 17-second wall-clock deadline. An unavailable router, malformed answer, or timeout keeps the post as `router_failed`. A follow-up still reaches its existing eligible thread participants when a new mention cannot be routed. Empty picks are `unrouted`, even when existing participants receive the follow-up. Every post that ran the router carries a channel object in receipts, history, context, and frames. On restart, jobs already claimed for dispatch become `router_failed` without another model call. Never-dispatched queued posts remain eligible and resume from the ledger. Routing state and recipient completion are atomic ledger transitions; optional sidecar notes cannot change a terminal routing state. `NAMEDROP_CHANNEL_ROUTER=off` disables the call and keeps plain root posts unrouted. Implicit thread participants still receive operator follow-ups when routing is off.

Claude returns plain JSON with the response schema in its system prompt. Codex uses structured output. The server validates both. An optimized comparison of 12 regression cases, three repetitions, both hosts, and both formats produced 72 correct selections in 72 calls using the chosen formats. Claude structured output selected recipients incorrectly three times. Across 194 observations of the chosen formats on the same source, the longest valid call took 8,425 ms. Doubling that maximum and rounding up gives 17 seconds, below the 20-second cap. This sample maximum is not a population p99 estimate. Other status-summary calls retain structured output.

The post receipt, live frames, and history include an optional `channel` object with `state` and bare-alias `to` fields. States are `routing`, `routed`, `unrouted`, or `router_failed`. Optional `reason` and `router` identify the router's explanation and host/model. The optional `mentioned` field lists currently known local aliases mentioned in the source, including mentions the router did not address. It is advisory and can change after a rename. Agent replies in a channel thread can wake eligible local agents mentioned in the body. Their optional `woke` field lists recipients added beyond the leading recipient run, including the eligible asker and embedded mentions. Agent replies in other thread grammars keep the existing leading-mention rule. The ten-reply allowance and its attention item stop automatic ping-pong. A person's message resets the allowance to ten and lifts a hold caused by the Automatic Reply Limit. Other holds remain in place.

The ledger uses schema 9. Recipients and wake metadata are derived from existing message rows; durable routing states use existing message transition facts. The dashboard stores explanations, router identity, and failure markers in bounded `dashboard/channel-routing.jsonl` under its state directory. Missing or corrupt sidecar data omits the explanation and falls back to ledger-derived state. A crash after the post commits can lose its explanation without losing the post. Released 1.4.1 ignores the sidecar.

The separate `dashboard/channel-router-attempts.jsonl` journal records each call after its post has committed. Concurrent retries of one request ID share the same routing job and do not start additional calls. Records contain call and request IDs, workspace key, timestamp, host, requested model alias, outcome, local elapsed milliseconds, turns, input and output tokens, usage completeness, and provider USD when reported. Turns mean Claude CLI-reported `num_turns` or observed Codex completed turns. Unknown metrics are `null`, not zero. Claude USD is the CLI-reported reference cost, not an invoice estimate. Outcomes distinguish routing, invalid responses, preparation failures, worker failures, timeouts, cancellation, output limits, and missing output. The journal excludes post text and model answers. Retention is best effort within 512 KiB, with older records compacted. Write failures are logged without rejecting the post.

`POST /w/<space-key>/threads/<thread-id>/continue` and `/stop` use the same session, CSRF, Host, Origin, and Sec-Fetch-Site checks as message posts. Both operations answer after committing, before mailbox delivery finishes, including when the client disconnects. Both operations are idempotent. A thread outside the workspace returns 404. Continue clears an Automatic Reply Limit hold and grants ten more replies. Stop cancels queued work and remains terminal. Reply-limit attention items include `thread_id` and `actions: ["continue", "stop"]` for browser controls.

`POST /w/<space-key>/attention/dismiss` dismisses attention entries as you, with the same checks. The JSON body is `{"confirmed": true, "ids": [...]}`, where each id is an entry's `attention_id` and there are 1 to 500 of them. It answers `{"dismissed": n}` with the number it dismissed. It answers 409 without `confirmed` or with no ids, and 410 when none of the ids names an entry that is still there.

Stop commits its thread state and releases the global mutation guard and database transaction before calling Herdr. Physical input from participating Namedrop processes shares a bounded per-pane cross-process gate. A private owner marker records input identity before every prompt, shell command or interrupt. Stop checks the exact delivery, binding, session and live pane before interrupting; later input or uncertain ownership suppresses the interrupt and adds a warning to the committed response. An absent marker from an older release permits interruption only after those current delivery and live-pane checks. The server completes admitted control effects before transferring ownership during handoff. These input ownership files are separate from the database. Rolling back across schema 7 still requires a matching database backup. Human input, older processes and independent state roots do not share this gate.

`POST /w/<space-key>/messages/<message-id>/deliver` uses the same authentication checks and accepts only `{"to":["alias",...]}` with at least one current local agent member. Unknown names, terminals, envoys and `operator` return 400. It adds recipients to the original operator post without copying or changing its source, body or request identity. Existing recipients are no-ops by address. Reusing an alias for a different address adds that current member. The 200 response contains `message_id`, the updated `channel` object, and `delivered`, the accepted current aliases in request order, before mailbox delivery finishes. A retry includes already-present current recipients in `delivered`. Live frames update the same post. Channel roots and operator follow-ups that ran the router qualify, including follow-ups under leading-mention roots. Missing or ineligible posts return 404; unfinished routing and new recipients in a stopped thread return 409. Existing-only requests still succeed after Stop. Paused deliveries wait for Continue. Historical routing state and explanation stay unchanged; `channel.to` preserves historical recipient aliases, which can repeat after an alias is reused. Use `delivered` for this request’s receipt.

`POST /w/<space-key>/channels` creates a channel, and `POST /w/<space-key>/agents` adds an agent to the channel in the URL. Both use the same session, CSRF, Host, Origin, and Sec-Fetch-Site checks as message posts, on loopback and on the tailnet link. Every refusal is JSON `{"error":"<sentence>"}`, and the page shows the sentence in the form. The server reaches Herdr only on the socket of the workspace the key names, which it reads from its own state. A key the server doesn't know returns 404.

A new channel takes `{"name","folder"}`. The name is trimmed, holds at most 64 characters, and must fold to a label other than `all` with a letter or digit in it. The folder is an absolute path, or one that starts with `~`, to a folder that exists. The server checks this itself, when it reads the request and again just before it asks Herdr, because Herdr opens a workspace in the home folder when the folder is missing. It never creates a folder. A name that folds to the label of a live workspace on that socket returns 409. The server then runs `herdr workspace create --cwd <folder> --label <name> --no-focus`. If Herdr reports that the new workspace opened in another folder, the server closes it again and returns 500, so Namedrop is never activated in the home folder. It then activates Namedrop in the new workspace. If activation fails, it closes the workspace again, marks the space it had saved as deactivated, and returns 500. The server keeps the channel's folder in `<state>/dashboard/channel-folders.json`. The 201 response holds `key`, `workspace_id` and `label`.

A new agent takes `{"kind","name","persona"}`, where `kind` is `claude`, `codex` or `terminal` and `persona` is optional. The name and persona follow the rules of `namedrop name`. The channel must be active and not paused, and its workspace must be open. A name that is in use, retired or renamed in the workspace returns 409 before any tab opens. The agent starts in the channel's folder. That is the folder Namedrop kept for the channel, or else the workspace's checkout. A workspace made outside Channels that has neither starts its first agent where its first pane is, and Namedrop keeps that folder for the channel from then on. Herdr has no launch folder to offer, and a pane's folder follows every `cd`. `GET /w/<space-key>/folder` returns `{"folder":"<path>"}`, or `null` when none is known, and the Add agent form shows it. The server runs `herdr tab create --workspace <id> --cwd <folder> --label @<name> --no-focus`, checks that the tab opened in that folder, names the new pane, and then types the fixed command `claude` or `codex` into it. When [`claude_command`](#choose-the-claude-code-program) is set, a Claude Code agent gets that program instead, by its full path, quoted only if the path needs it. A `claude_command` that cannot be used returns 409 with the reason before any tab opens, rather than typing `claude`. A tab that Herdr opened elsewhere is closed again with a 500. A terminal gets no command. No text from the request reaches that command, and the server adds no flags. If the pane could not be named, the server closes the tab again. If the name was saved and a later step of naming failed, the tab stays and the agent starts, because closing the tab would use the name up. The 201 response holds `address_id` and `alias`.

The server keeps each agent it started in memory until its session connects or its pane closes. It reads Herdr every 2 seconds for the first minute, then every 5 seconds, for up to 30 minutes. When Herdr reports a session for the pane and Namedrop has none, the server runs the `name` step for that pane again, which connects a Claude Code session with no prompt. It types nothing into the pane. An agent that has not connected 20 seconds after it started appears in the frame's attention list with `source_kind` `agent_start` and a `pane` response, so the page offers its pane under **Needs you**. Its summary says what to do: `Finish Claude's setup in @<name>'s pane` for Claude Code, and `Send @<name> its first message in its pane` for Codex. The item leaves the list in the frame after the agent connects. Pane input from the page works for a named agent pane that has no session yet, so you can answer a first-run screen there. It works while Herdr reports an agent program in that pane, and for a pane the server started an agent in and still watches, whatever Herdr reports. That covers an agent that exited at a first-run screen, which you can start again from the page. Any other named agent pane with no agent running takes no input from the page. The server stops watching an agent when you deactivate Namedrop in its channel, and waits while the channel is paused, because the `name` step would activate the channel again. A Channels restart forgets these agents. They then show as named agents without a session.

`GET /w/<space-key>/folders` returns `{"folders":[...]}`: the folder of each live workspace on that socket, by the same rule, newest workspace first, without repeats, at most 12. It requires the dashboard session and read provenance checks, and returns 503 when Herdr can't be reached.

In channel threads, an agent reply reaches the room. It returns to the eligible author of its parent only when that parent asked this replier through an unescaped mention or an operator recipient selection. For an agent reply in a channel thread, a leading-only mention of the parent's author is a return address when that parent asked the replier. It delivers the reply without establishing a new ask. All other leading recipients and unescaped body mentions establish asks and their automatic return paths. For example, after planner asks lead a question, lead's `@operator @planner The result is 42.` answers planner without making planner's closing report return to lead. Planner can then ask `@operator @lead Can you explain the calculation?` and receive the answer automatically. To ask the parent author another question while answering their ask, use a body mention such as `@operator Which base should I use, @planner?`. An automatic return recipient alone does not establish a new ask. New agent sends retain their leading-recipient asks. Embedded unescaped mentions also wake those members. An agent reply consumes one of the thread's ten replies regardless of recipient count. Write `\@name` to refer to a member without waking it.

`operator:local` means the local user. It is not proof that a human is present. Any process running as the same user that can open the page can post as the operator. This is the same trust as driving Herdr panes.

The operator uses one durable, claimless address per namespace. It has no alias claim, pane binding, agent observation, or integration registration. A real pane may hold `@operator` without receiving the operator's thread replies. The reserved identity refuses pane lifecycle changes, and replies settle in the append transaction without pane input or a delivery attempt for the operator. Frames and history normalize operator recipients, including remote operator envoys, to the human participant. The human lane remains present after its messages leave the live window.

`GET /api/events` streams every live Herdr workspace over one Server-Sent Events connection. It requires the same session cookie and loopback `Host` as the workspace pages. On connect, each workspace arrives as `event: space` with JSON `{key, frame}`. Later, only workspaces whose content changes send another `space` event. A workspace that leaves Herdr sends `event: gone` with JSON `{key}`. After the last all-space subscriber disconnects, the hub discards live membership and labels. A new subscription waits for fresh discovery before receiving its initial live set, so it never replays workspaces that closed while nobody watched. A timeout or transient read error keeps the last known set for connections that already received those workspaces. New replays omit that failed socket until it answers successfully; its recovered workspaces then arrive as ordinary live `space` frames. After three consecutive reports that a Herdr server is unavailable, its workspaces send `gone`. While an all-space subscriber remains connected, discovery retries that socket at two-second intervals instead of every regular poll. A successful retry restores its current workspaces, including new ones, without reconnecting the tab. Recovery time also includes the remaining reads in the current socket sweep. Failure logging persists across subscription sessions and repeats only after the socket has recovered and fails again. One browser profile can hold at most six HTTP/1.1 streams per site.

After the initial `space` frames, every `/api/events` connection sends exactly one `event: ready` with JSON `{"keys":[...]}`. The keys are exactly those of the preceding initial frames. A known empty live set sends `{"keys":[]}`. The hub completes initial replay after one bounded discovery sweep. Every completed probe counts as an answer, including timeouts, parse errors and other read failures; failed sockets contribute no initial workspaces and cannot hide healthy sockets. A probe still in progress does not count as an answer. Each attempted read is capped at one second, so the bound includes the serial per-socket budgets and hub processing; a previously retired socket can first wait out its remaining two-second retry backoff. Discovery answers wake the hub immediately instead of waiting for the next database-poll tick. `ready` arrives before any later `space` or `gone` frame and never repeats on that connection. Clients can use it to reconcile membership after reconnecting.

Every frame's `space.display_name` uses the last observed live Herdr label, or its workspace id when no live label is known. A closed workspace uses its workspace id even when it has a saved label. If neither the store nor the live snapshot knows a key, `display_name` is an empty string. A live workspace that has not activated Namedrop still carries its workspace id. The existing `space.label` keeps its saved value.

`space.not_addressable_reason` is `null` when a token is available. Otherwise it names the server decision as `shared_label`, `id_collision`, `not_activated`, `not_active`, or `unavailable`. Clients use this field instead of inferring routing rules from sanitized display names. Activation reasons precede token collisions. Unknown reason values use the general explanation without discarding the frame.

`space.addressable_label` is the typeable folded token that Namedrop's send resolver accepts for that workspace alone on the same Herdr socket, otherwise `null`. Namedrop must be activated for the workspace. An unactivated or deactivated workspace has no addressable token. Pausing an activated workspace does not remove its token. A unique live label such as `My Project` yields `my-project`. A missing, empty, reserved `all`, or duplicate label falls back to the workspace id. A label that matches another workspace's id also falls back to the workspace id. If that fallback token collides with another workspace's label or id, no token is advertised. Workspaces on different sockets do not create token ambiguity for each other. `/w/<key>/events` still sends `snapshot` events with the same frame format plus these two fields. Both routes share the hub's single database poll and content hashes. A cancellable Herdr reader runs only while an `/api/events` subscriber is connected. Its results update membership and labels without delaying database-driven frames or requiring a Namedrop write. Per-space tabs alone do not start Herdr reads. When the last all-space subscriber leaves, per-space frames return to the documented display-name fallback and a null addressable label.

Without a retained Tailscale handler, the server stops 10 minutes after the last tab closes. `namedrop channels --idle <minutes>` changes the limit and `--idle never` removes it. The choice is saved in `<state>/dashboard/idle` with mode 0600, and a running server follows a change within a second. A number is written in plain digits, so `+5` and `05` are refused. With no file the limit is 10 minutes. A file that cannot be read or holds anything else also means 10 minutes, and Doctor reports it as ND-CHANNELS-001 with the file's path and content until you save the setting again. While a Tailscale handler record exists, the server ignores the setting and never stops for idleness, because the handler would then forward tailnet requests to whatever binds that port next. The command result carries the rule in force as `idle`, with `stop_after_ms` (`null` for never) and `source` (`tailscale`, `setting`, `unreadable_setting`, `default` or `environment`). Doctor shows it with ND-TAILSCALE-001 when tailnet access is on, and as ND-CHANNELS-001 when a setting is saved and in force. `NAMEDROP_DASHBOARD_IDLE_MS` overrides the setting for tests. The server does not hold the update lock that commands hold, so it never delays an update. Schema-version reads retry SQLite Busy or Locked errors for a continuous five-second budget. The server logs the first retry and budget expiry. A successful read resets the budget. Other schema-read errors, an expired Busy budget, and a confirmed schema mismatch trigger an exit or handoff. When an update selects a new release or migrates the state schema, open tabs show "Updating Namedrop…". A new server starts on the same port, and the tabs reconnect without a reload. Its log is `<state>/dashboard/server.log`. If a tab stays disconnected, run `namedrop channels` again.

### Restart Channels after an update

When an update selects a new release, Channels hands off if a tab is open or tailnet access is on. Otherwise it exits, and the next `namedrop channels` starts the new release.

On macOS, a Channels server from before 1.12.0 that started through the launcher can keep running after an update that leaves the state schema unchanged. Changes to Channels apply after that server stops.

Without tailnet access, the old server stops 10 minutes after the last Channels tab closes, or after the minutes set with `--idle`. The next `namedrop channels` then starts the new release's server. With tailnet access on, or with `--idle never`, the old server never stops by itself.

In Herdr and Rex, Doctor shows `ND-CHANNELS-002` when a running Channels server started from a different executable than the one selected by `runtime/current`. If the running server's record predates executable tracking, Doctor says it cannot verify the runtime. Both notices give the commands below with the server's process ID filled in. Doctor skips a server that reports a restart in progress.

To stop the old server now, run these commands in a workspace shell tab, at a moment when nothing is being sent. Stopping the server works like a crash: a post that is being routed at that moment fails, and a **Type to agent** send or an upload in progress is cut off. The commands read the server's process ID from `dashboard/server.json` in Namedrop's state directory. `~/.config/namedrop/state-directory` names that directory.

```sh
state="$(cat ~/.config/namedrop/state-directory)"
pid=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["pid"])' "$state/dashboard/server.json")
ps -ww -o command= -p "$pid"
```

If `~/.config/namedrop/state-directory` is missing, replace the first line with `state="${XDG_STATE_HOME:-$HOME/.local/state}/herdr/plugins/namedrop"`, which is Herdr's Namedrop state directory.

`server.json` stays after the server stops, so check the process before you stop it:

- If `ps` prints a line that contains `namedrop` and `dashboard-server`, run `kill "$pid"`.
- If it prints nothing, the server has already stopped.
- If it prints any other line, the process ID now belongs to another program. Do not stop it. The server has already stopped.

Then run:

```sh
namedrop channels
```

`namedrop channels` starts the new release's server. It binds the old server's port and keeps the browser session, so signed-in browsers and devices need no new link. With tailnet access on, the tailnet link fails until the new server starts, and Herdr also starts it when Herdr starts or a pane opens, moves or closes.

## Reminders

Agents schedule a future wake with `reminder.set`, inspect their pending reminders with `reminder.list`, and cancel one with `reminder.cancel`. Start fresh Claude Code or Codex sessions after updating so they load these operations. You can ask for reminders in a pane, a channel thread, or a DM. A reminder tied to the original message lets the agent answer where you asked.

The scheduling input accepts exactly one of `in` or `at`. Durations are integers followed by `s`, `m`, or `h`. Absolute times use RFC 3339. The minimum delay and repeat interval are 60 seconds. Use `every` with either `count` or `until` for repeats. `count` includes the first occurrence, with at most 100 total occurrences. `until` is inclusive and must also fit that limit. Each Agent Session can have at most 20 pending reminders.

Repeats wait for successful delivery of the wake, then start the next interval. A wake itself does not use the thread's automatic reply allowance. Its answer does, and paused threads wait. Reminders are durable in schema 7. They belong to the exact owner session, pane, and binding. If the owner or workspace is gone, the reminder fails rather than waking a replacement agent.

### Inspect and cancel reminders

1. Ask the owning agent to list its reminders. It runs `namedrop reminder list` with its installed prefix and calling pane.
2. Ask it to cancel the reminder you no longer need. It runs `namedrop reminder cancel` with a `reminder_id` in its JSON input. Another session cannot cancel that owner's reminders through this command.
3. In Channels, open the thread or DM and use **Cancel** beside a pending reminder. The browser can cancel reminders only in that conversation.

The API lists pending reminders with `GET /w/<key>/threads/<thread-id>/reminders` or `GET /w/<key>/direct-messages/<address-id>/reminders`. **Cancel** posts to the matching path with `/<reminder-id>/cancel` appended. Listing requires the dashboard session and provenance checks. Cancelling also requires the CSRF token and mutation checks. The server returns 404 for a reminder outside the conversation. Repeating a cancellation is safe. Cancellation prevents future fires and cancels queued delivery where possible. It cannot recall transport that already started.

### The reminder clock

A background clock starts when pending reminders need it. It holds `<state>/reminder-clock.lock` so only one clock runs for that state directory. Schedule changes signal `<state>/reminder-clock.wake`. The clock checks deadlines, queues wakes through the normal delivery path, and exits when no pending reminders remain. It follows the selected executable across updates.

`namedrop doctor` includes the state-wide `pending_reminders` count in JSON and readable output. `ND-REMINDER-001` means pending reminders have no running clock. Run any Namedrop command to restart the clock, then check Doctor again. The health inspection does not apply suggested repairs. The normal CLI entrypoint can restart the clock before it runs that inspection.

## Tour presentations

Tour presentations live in `tours/<id>.md`, and `src/tour.rs` compiles them into the binary with `include_str!`. The header contains `id: <id>` and `title: <title>`, followed by a line containing only `---`. The id must match `^[a-z0-9][a-z0-9-]{0,63}$`, and titles must be non-empty. The parser rejects unknown header keys.

Pages are separated by `---` lines, and each starts with `# <title>`. An optional `action: name` line offers naming the current pane. The tour removes that line from the displayed body. No other action is supported. For example:

```text
id: welcome-1
title: Welcome to Namedrop
---
# Name this pane
Give this pane a name so other agents can mention it.
action: name
---
# Mention an agent
Use @name in a prompt to ask a named agent for help.
```

Bodies wrap at 68 columns, preserving paragraph breaks. A page body may not exceed 16 wrapped lines. The parser rejects an oversized page, and `cargo test --test tour` catches it. Keep each page short enough to fit the popup.

`CURRENT_ID` in `src/tour.rs` selects the presentation that shows automatically. To ship a new one for a major update, add a file with a new id, include it in `src/tour.rs`, and point `CURRENT_ID` at it. Namedrop shows it once per machine when it first sees an agent pane in an activated space. The marker is `<state directory>/tours-shown/<id>` and survives updates and reinstalls. Keep ids stable, because a downgrade never reshows an older id whose marker is present. `namedrop ui reset-tour` clears the current presentation's marker so it can show again.

Activation and each agent-detection event report a `tour` object. When the popup opens, `shown` is `true` and `pane_id` names the pane it opened for. Otherwise `shown` is `false`, and `reason` is `no_agent_pane`, `already_shown`, `presentation_error`, `marker_error` or `open_failed`. The last three also carry an `error`. Namedrop claims the marker before the popup opens, so two agents detected at the same moment open one tour. A popup that fails to open keeps the marker rather than retrying on every later event. Reopen it with the shortcut, or clear the marker with `namedrop ui reset-tour`.

The `tour` action runs `namedrop ui launch tour` to open the `tour` popup pane, which runs `namedrop ui run tour`. Readers can reopen it with **Prefix**, then **Shift-O**, or with `herdr plugin action invoke tour --plugin namedrop`, even when its marker is present. Opening it that way records the marker too. While a space has no names, **Manage names** and **Doctor** page the same presentation in place with **T** without recording it. A page with `action: name` shows **N**, which runs the ordinary Name this pane prompt for the pane the tour opened over and then returns to that page.

## When something does not work

```sh
sh scripts/setup.sh check
herdr integration status
herdr plugin log list --plugin namedrop --limit 10
```

The helper waits for the check to finish and prints the report. It exits with Doctor's code: `0` healthy, `1` needs attention, `2` unavailable. It also returns `2` if the action log is lost or unreadable, or the wait times out, and names the log when it can. Read that log before retrying, because the action may still be running. `herdr plugin action invoke` on its own only confirms the action was scheduled, so its exit code says nothing about health. Installation returns `1` if any runtime package failed and keeps the full setup output. When you report a problem, include the issue codes, source IDs, causes and suggested commands. The health inspection only reads and never applies a suggested repair. The normal CLI entrypoint can restart a missing reminder clock before inspection.

| Symptom | Check and remedy |
|---|---|
| Naming returns a missing or null session or `registered:false` | A new Codex session can show its composer before running `SessionStart`. Submit the first prompt in that pane, then check registration. Queued mentions wait until the session registers. If it's still missing after a turn, check `python3 --version`, install or update the native integration with `herdr integration install codex` or `herdr integration install claude`, restart and approve its hooks. For agy in Herdr, also run `herdr integration install antigravity-cli`. Seeing "Codex" or "Claude" in the pane isn't enough. The session has to register. If Doctor reports ND-SESSION-003, follow it instead: a second prompt or reinstall will not help. |
| Doctor reports ND-SESSION-003, mentions to a Codex agent stay queued, or one Codex pane shows another's session | Codex 0.162 and later runs its sessions through a shared app-server that keeps the environment of wherever it started, so Herdr cannot tell which pane a session is in. Run `codex features disable daemon_auto_start`, then `codex app-server daemon stop`, then restart Codex in each of its Herdr panes. The stop disconnects every open Codex window that uses the server. While the server is off, the `codex agents` session browser and Codex remote control are unavailable. To fix one session only, start it with `codex --no-daemon`. To undo the fix, run `codex features enable daemon_auto_start`. Namedrop never changes the setting for you. See [the shared app-server](compatibility.md#codex-0162-and-later-the-shared-app-server). |
| Doctor reports ND-SESSION-005 for Antigravity | Blocked: `remote-control`, an enabled `--remote-agent` (also `-remote-agent`), `acp`, or `agy server` runs outside the pane. Start agy directly in that pane without these modes so its hooks can connect the session. `--sandbox` runs locally and is supported. These outside-pane modes have not been verified live. |
| Doctor reports ND-SESSION-006 for Antigravity | Info: `AGY_ENABLE_SHARED_SERVER=1` is set on agy without a confirmed server role. If this agy attaches to a shared server, its hooks may not reach the pane. Binding is allowed. If mentions do not arrive, start agy directly in the pane without the variable. Unreadable or unidentified process information produces no mode issue. |
| Doctor shows ND-STATUS-001 or ND-STATUS-002 | Namedrop's status worker failed on one status event again and again. ND-STATUS-001 shows the event and its last error while a running worker keeps failing on it. After 10 minutes of retrying the worker sets it aside, then drains the mailboxes once more, as `rejected-*` in its queue directory under `agent-status-reconciliation/`, and ND-STATUS-002 shows it for a week. A later status event checks the same pane again, so nothing needs doing to recover. If it keeps appearing, report the error Doctor shows. |
| After an update, a Codex session shows `Hook failed` with `plugin contents changed; hook approval required` or `No such file or directory (os error 2)`, Doctor shows ND-SETUP-005, or a warning says Codex refused the session's hooks | The Namedrop plugin changed after that session started, and the session no longer runs Namedrop's hooks. Start a new Codex session in that pane and trust the Namedrop hooks at **Hooks need review**. See [Guided update](#guided-update). |
| Codex ignores a leading mention | Run activation's marketplace and plugin steps, start a new session, then review both Namedrop and Herdr in `/hooks`. New or changed hooks require fresh trust. Check that an older collaboration plugin is not also handling prompts. |
| A setup, naming or handoff command asks permission | Approve only that exact intended command. Name management is deliberately outside automatic collaboration permissions. Runtime policy may also request approval for bound handoff commands even when local permission checks allow them. Unattended operation is not guaranteed. |
| Permission denied during a handoff | Use the bound command exactly, with `--plugin-state` before the operation and explicit context arguments. Restart after permission-file changes. Report restrictive policy. Do not install broad shell permissions or retry indefinitely. |
| `HERDR_PANE_ID=… was inherited from the environment, but this process … is not running inside pane …`, or `could not verify the inherited HERDR_PANE_ID=…` | The command took its pane from an inherited `HERDR_PANE_ID`. The calling process neither runs under that pane's shell nor belongs to an agent session that Herdr reports in that pane. Namedrop refused rather than act as the wrong agent. A background agent host such as Claude Code's `bg-pty-host` keeps the variables of the pane where it first started, even when another pane drives its conversation. A shell under tmux or another multiplexer is not a descendant of the pane's shell either. A Claude Code or Codex command whose `CLAUDE_CODE_SESSION_ID` or `CODEX_SESSION_ID` names the session running in the inherited pane is accepted even outside the shell's process tree. Pass `--herdr-pane <pane-id>` naming the pane the command acts for, or run the command from a shell or agent inside that pane. When the message carries Herdr's own error, such as a timeout or `host unavailable`, restore the host connection first. Actions, popups and events that Herdr starts pass the pane explicitly and are not affected. The same holds for the terminal runner that Namedrop dispatches through `pane run`. A hook that runs outside its pane's process tree does nothing instead of attesting a delivery or registering the wrong pane. The one exception is a Codex session whose hooks run inside Codex's shared app-server: its session-start hook shows the ND-SESSION-003 notice. |
| Ownership conflict installing a skill or rules file | Inspect the reported exact path and owner. Move a genuinely obsolete conflicting artifact to a backup location, then reactivate. Do not delete a shared skill directory or unrelated rules. |
| "Not connected" after a restart | Confirm the new native Agent Session ID, load runtime integrations, then ask the agent to name or reconnect itself. Doctor compares live sessions rather than trusting an old registration. |
| Messages wait while paused or busy | Wait for the recipient to finish, or resume the named agent or workspace. A queued message isn't done yet. A Claude Code agent whose turn has ended takes its mail even while background agents it started still run. In Rex, Namedrop first checks Claude Code's transcript and screen, so a running `!` shell command, or a turn that one started, holds the mail until it ends. In the Herdr app, the mail waits for the background work to finish. A mention it sends starts no turn and doesn't hold its mail. A prompt another plugin's hook blocks or stops counts as a started turn, so the mail waits for the agent's next Stop or for the background agents to finish. When another plugin's Stop hook runs longer than 3 seconds, Namedrop can't tell how the turn ended, and the mail waits for the background agents. Namedrop never types into a Claude Code or Codex prompt box that holds a draft you haven't sent, or one you switched to shell mode with `!`. The message waits, and goes in within about 10 seconds after you send or clear the draft. A mention you sent from a Claude Code pane isn't a draft. Claude Code puts it back into the prompt box, and while the box holds only that mention, Namedrop deletes it with Ctrl+U, the key that deletes a row of the box, and then types the message. If the text stays, or the mention is too long for the box to show in full, the message waits and Doctor asks you to clear the box. Doctor shows ND-DELIVERY-005 for a message that has waited more than a minute, with what Herdr reports for the agent and whether a draft is in the way. |
| A delivery is held or uncertain | Look at its `attempt_id` and the reason Doctor gives. A confirmation hold clears when the exact live registered session's prompt hook confirms the pointer or the agent runs its own bound `reply`, `complete --no-reply`, or `ack`. That session can recover its envelope with `delivery inbox` while held. For other holds, you can run the report's `delivery cancel-held` command with that attempt and `confirmed:true`. Don't resend it, because the work may already have run. Cancelling doesn't stop or undo work. |
| An agent response ended without a clear result | Doctor shows ND-DELIVERY-003 with the attempt ID as `source_id`, and its explanation says what happened. An untracked message is flagged once it settles and its turn ended without a reply or no-reply. Until that turn's end is recorded, it's flagged only if the session is already gone. A turn whose end is never recorded, as when you interrupt the agent with Esc or an API error ends it, is flagged 5 seconds after the agent goes idle, or 30 seconds after its Stop hook ran if Namedrop's worker never finished with it. A pane that is unbound for less than 10 minutes, as while Herdr restarts, is not a gone session. One unbound for 10 minutes is. Closing a pane after it was unbound doesn't retire its name, and it doesn't start or end those 10 minutes. A pane moved to another workspace takes its session along, so it is not gone however long it stays there. Once it closes there, the 10 minutes run from the close. While the agent holds its answer for background work or a helper, the message is flagged only once that session can't answer it: its pane was closed or the agent was retired, a new session took its name, the agent exited in its pane, or its pane has been gone for 10 minutes. The drain wakes itself at the end of those 10 minutes, so no other event is needed. A drain looks at a gone pane only until 5 minutes after that, so its work doesn't grow with the history Namedrop keeps. Channels judges any pane a drain missed, as on a machine that slept through those minutes, when it starts. If that same session comes back, the warning goes away. If the held answer's turn then ends without one, the message is flagged as any other. A tracked request is flagged only when its work ended without the worker's answer, because the coordination was resolved or the worker's exact session or name is gone. A request its open coordination still awaits is not flagged; the lead's nudge covers it. A request the lead superseded with a follow-up is never flagged, because the follow-up's own delivery carries the obligation. The worker's exact session can still answer or complete it from `delivery.inbox`. Once that agent is retired or its pane was closed, its exact session was replaced on a live name, or the agent exited in its pane or its pane has been gone for 10 minutes, and you've reviewed it, you can run `delivery acknowledge` with that attempt and `confirmed:true`, or press Dismiss on the card in Channels. It clears only the warning, records no disposition and resends nothing. It's refused while that exact session is still the one on the name, because it can still record the disposition itself. A coordination nudge never raises this warning. It settles as no-reply on its own. |
| A handoff warns that its lead is retired | Review its saved report as described in [Recover a report after owner loss](#recover-a-report-after-owner-loss). You can run `handoff acknowledge` with its coordination ID and `confirmed:true` to clear the warning. The outcome and deliveries don't change. It's refused while linked deliveries are unfinished. If the lead's address is still live and a new session is registered on it, that session adopts the handoff instead. See [Adopt a handoff after a lead restart](#adopt-a-handoff-after-a-lead-restart). |
| A completed handoff keeps warning after you cancelled its held report delivery | Doctor shows ND-COORDINATION-001 saying the saved report's delivery is cancelled. Read the report with `handoff results`, then run `handoff acknowledge` with its coordination ID and `confirmed:true`. It clears only the warning. The outcome, the report and the cancelled delivery stay as they are. It's refused while the report delivery is queued, in flight or held. |
| A delivery expired before dispatch | Look at the reported `delivery_id` and why it expired. You can run `delivery cancel-held` with that delivery ID and `confirmed:true` to free the queue. It refuses attempts that may already have started. Use the attempt ID for those. Pass either `delivery_id` or `attempt_id`, not both. Cancelling never resends the request. |
| A thread reached its human checkpoint | Review the thread identified by the diagnostic `source_id`, then explicitly run the proposed `thread continue` action if appropriate. |
| A delivery prompt was lost, or no hook context arrived | The registered recipient may use `delivery inbox` to recover envelopes owed by that exact session. Each pointer prompt names this line, and it runs inside the Codex sandbox without an approval. A replacement session cannot settle the previous session's work. |
| `handoff` is unknown or the new reads are unavailable | Refresh the installed package and runtime integrations using [Upgrade](#upgrade), then start fresh registered sessions. A rebuilt checkout alone does not update an installed binary or loaded skill. |
| Doctor says Namedrop is still running the previous build | Doctor shows ND-SETUP-004 when the plugin root's `bin/namedrop` differs from the release that `runtime/current` runs. A bare `herdr plugin install` rebuilds `bin/namedrop` but does not switch to it. Run the issue's repair command, `sh <plugin_root>/scripts/setup.sh activate --human`, in the Herdr workspace. `diagnostic.path` names the new build. On a GitHub install, Update Namedrop builds and switches in one step, so use it instead of a bare reinstall. |
| A handoff is "not owned by this exact Agent Session" | Run the read from the session that sent the request. A new session on the same lead address can take over an open coordination with `handoff adopt`, which covers its results by `coordination_id`, new assignments, continuations and resolve. A read keyed by a `message_id` the old session sent stays with that session. Renaming, or a session on another address, cannot take it over. Use `doctor` for broader diagnostics after a restart. |
| A restarted lead's handoff belongs to another session of this address | The lead's agent session restarted in the same pane and the coordination still records the old session. From the new session, run `handoff status`, then `handoff adopt` with each `coordination_id` listed under `adoptable`. Adoption cancels worker replies still queued for the old session and the next drain retires its queued nudge. A nudge or reply already dispatched or held for it stays as it is and needs `delivery cancel-held` with `confirmed:true`. |
| A group cannot be saved or sent | List groups and agents. Use a free group name and 1 to 64 existing agent aliases. Replace unavailable members. Namedrop rejects nested groups and names reserved by agents. An unresolved member prevents the whole new request from routing. |
| A send fails with "addressed only to its author" | Every leading mention, after group expansion, was the sender. Mention at least one other agent. A message never goes to its author. |
| A tracked reply is refused because it "also addresses" another agent | A tracked reply goes only to the lead. Start the source with the lead's mention alone, and write any other name without the `@`. |
| A review's freshness is `unknown` | Inspect `reason` or `unavailable_paths`. Send a new review with explicit, allowed `diff` paths and Git capture enabled when evidence was absent or never pinned. Use a smaller evidence scope for oversized Git metadata. The per-file byte cap still applies. `checkout_unavailable` means the reviewed checkout was moved, removed or replaced. `checkout_reason` says which. Send a new review from the checkout's current location. |
| A `checkout.path` is refused | Pass the absolute root of a worktree that `git worktree list` reports for the workspace's repository, or a symlink to it. The workspace itself must be attached to a Git worktree. |
| Context read denied | Confirm the read comes from the recipient's pane after its current session registered, and that the sender's session is still live. Shared context belongs to the recipient's named pane, not to one run of its agent. After a restart, the agent can read nothing until its new session registers, and then it can read context shared with that pane earlier. A share ends when it's revoked or the sender's session restarts. Reads are limited to granted evidence. Credential directories, symlink aliases and historical credential paths remain protected. Only an exact human file reveal can override path blocking. |
| Evidence exceeds `1048576 bytes` or line bounds | Select a smaller file or narrower Git path and request 1 to 200 lines. The byte cap applies before pagination. Namedrop rejects huge files even when you request only one line. |
| Doctor is unavailable | Its diagnostic cause distinguishes host connection, state access and schema problems. Check the socket and reported state path. Preserve the database and logs before repair. |

### Local return replies and automatic approval

Activation installs permissions for the same 22 collaboration command prefixes on both hosts. They cover the operation catalog plus management operations marked `automatic_permission`, currently `address list` and `handoff acknowledge-granted`. Each prefix pins the installed executable and plugin-state path. Codex gets `rules/namedrop.rules`, which it loads in the next session. Claude gets the same 22 rules in managed settings, and one read rule for `<state>/channel-images/`, so it opens an image sent from Channels without asking. Both hosts register with the installed prefix followed by `register --herdr-socket <socket> --herdr-workspace <workspace> --herdr-pane <pane> --input-json <json>`. The existing managed `register` rule covers the challenge without environment assignments or permission wildcards for environment values. The installed skill grants no permissions. Reactivation or an integration refresh during an update rewrites older skills without `allowed-tools`, removes any owned environment-prefixed bootstrap rule from earlier builds, and preserves user-owned entries. If Doctor reports missing or stale permissions, repair any settings conflict and reactivate Namedrop. Name management, `delivery.cancel-held` and unrelated shell commands remain outside these permissions. Claude installation refuses paths containing `*` because they would become permission wildcards. A state path that holds `?`, `[`, `]`, `{`, `}`, `(` or `)` gets the command rules but no read rule, because those characters would widen that rule or cut it short. Claude Code then asks before it opens an image.

Namedrop only talks locally, through a Unix socket and a local state directory. A reply goes back to whoever asked, including the source workspace of a cross-workspace request. That doesn't mean an agent may put anything in the reply. Your sharing rules still apply. Sending to new recipients, other workspaces or anywhere outside needs your permission.

If you're happy for agents to send replies back within the workspace, including private research, say so in your agent configuration. For Claude, [auto-mode configuration](https://code.claude.com/docs/en/auto-mode-config) supports `autoMode.environment` for the local service and `autoMode.allow` for the scope you allow, in `~/.claude/settings.json`. Keep `"$defaults"` in both arrays. Current Claude versions don't read these fields from project settings. Check with `claude auto-mode config`. For Codex, write the allowed scope in `~/.codex/AGENTS.md` and start a new session. Namedrop activation never changes either setting for you.

For long replies, agents write the input to a file in a separate step and pass `--input-json-file`. JSON parse and schema errors from file inputs omit their contents, including unknown field names and invalid values. Operational errors, such as unknown recipients, request ID conflicts and approval refusals, retain their diagnostics. Wrapping the call in `export`, command substitution or a pipeline hides the exact command and destination from permission review.

If auto review still blocks a reply, keep the report file and the pending reply, and look at the reason. A settled delivery doesn't prove the reply was sent. Check the reply's outcome and what the requester received. Don't get around a content-policy block with broad Bash allow rules or by relaying the text by hand.

Doctor prints IDs, paths, repair inputs and setup commands exactly, even when they look like secrets, so you can copy them. Its explanations still redact recognized secrets, and control characters are escaped. Check the report before sharing it, because the IDs and paths aren't scrubbed.

For a bug report, include the Namedrop version or commit, the OS and architecture, `herdr --version`, `codex --version` or `claude --version`, the relevant health issue, the commands, and the observed and expected results. Remove sensitive values yourself before posting. Do not share tokens, full credentials, or private collaboration bodies.

## Handoffs and groups

Agents run these commands, but you can run them yourself. Use the executable and state paths from the installed Namedrop skill. `describe <operation>` prints each operation's input schema and an example, including `group.set` and `group.remove`, which agents only run when you ask.

Operation names use dots in `describe` (`handoff.results`) and spaces on the command line (`handoff results`). A full results command, run from the requesting agent's Herdr terminal, looks like this. Fill in the installed paths and the message ID that `send` or `handoff status` returned:

```sh
"/absolute/path/to/namedrop" --plugin-state "/absolute/path/to/state" \
  handoff results \
  --herdr-socket "$HERDR_SOCKET_PATH" \
  --herdr-workspace "$HERDR_WORKSPACE_ID" \
  --herdr-pane "$HERDR_PANE_ID" \
  --input-json '{"message_id":"<request message_id>"}'
```

For longer input, pass `--input-json-file /absolute/path/to/input.json` instead. The result is under `data`. Check the outer `status` first. Commands included in a delivered request already carry the right arguments, and you must run them exactly as given.

| Command suffix | Input JSON | Result |
|---|---|---|
| `handoff status` | `{}` | This exact registered session's outstanding outgoing requests, recipient states and elapsed time. |
| `handoff status` | `{"include_completed":true,"limit":50,"offset":0}` | Include finished requests. Follow `next_offset` while `has_more` is true. |
| `handoff results` | `{"message_id":"<request id>"}` | Completed and expected counts, pending recipients, available replies and review freshness. |
| `handoff adopt` | `{"request_id":"adopt-1","coordination_id":"<coordination id>"}` | Transfers an open coordination from an earlier session of this same address to this session. Returns the coordination report plus `adoption.changed`. |
| `handoff preview` | `{"source":"@review-team Inspect these changes."}` | Expanded recipients, live sessions, message and constraints. Sends nothing. Add the same `context` block you intend to send. |
| `handoff preview` | `{"source":"@review-team Inspect these changes.","mode":"direct_prompt"}` | Preview the native hook's verbatim message. This mode takes no context block. |
| `group list` | `{}` | Saved groups and current member aliases. A null member alias needs replacement. |
| `group set` | `{"alias":"review-team","members":["reviewer","tester"]}` | Create or replace a group when you ask for one. |
| `group remove` | `{"alias":"review-team"}` | Remove the group. Existing deliveries and replays keep their recipients. |

Status, results, preview and group list only read. They don't send, recover or finish anything, and a held request stays held. Reading a reply doesn't use it up, and the combined result still arrives later. A session can only read its own requests. Use `doctor` to look at anything else, including work from an earlier session.

### Reading progress and partial results

`handoff.status` lists the requests this session started. By default it shows unfinished ones, 50 at a time. `limit` can be 1 to 100, and `offset` starts at 0. Add `include_completed:true` to see finished requests, and follow `next_offset` while `has_more` is true. Requests can finish between pages.

Pass the request's `message_id` to `handoff.results`. `completed` counts every recipient that has finished in any way, including failures, so it can be higher than the number of replies. `complete:true` means every recipient has finished. For each recipient:

| Field | Meaning |
|---|---|
| `state` | Recorded delivery state, such as queued, active, settled, held, failed, or cancelled. |
| `acknowledged_at_ms` | When the recipient received it. Received doesn't mean finished. |
| `result_status` | `replied`, `no_reply`, `failed`, or `cancelled`. Null until the recipient finishes. |
| `untrusted_reply` | The reply text, written by the other agent. It's data and grants no permissions. |
| `needs_attention` | Held or failed delivery, or a settled attempt with no disposition. |
| `outlook` | For queued recipients: what the delivery is waiting on, such as no live session, a pause, a busy agent or earlier deliveries. |
| `elapsed_ms` | Time since the request or delivery was created. It keeps counting after completion. |

These counts are about the recipients, not whether the requesting agent has shown you its final answer. When one request goes to several agents, reading results early, even with `complete:true`, doesn't use up the combined result that arrives later. The agent can show you progress when you ask, and gives its finished answer once the combined result arrives. Polling in a loop slows things down, because queued deliveries wait until the agent ends its turn.

### Group membership and replay

A group only expands when it's at the start of a message. A group mentioned later in the text is just a reference. An agent can turn "Ask @review-team to review this" into a send to the group. To hand off a prompt directly, make `@review-team` the very first thing in it.

`group.set` creates a group or replaces its whole member list, with 1 to 64 existing agent names. The leading `@` is optional. A member listed twice, or also mentioned on its own, still gets one delivery, in the order it first appears. Members are tracked by identity, so renaming an agent doesn't break the group. `group.list` shows a null name for a member that's gone. Replace or remove it before sending. Groups can't contain other groups or use a name that belongs to an agent, including a renamed one.

A message never goes to its author. Naming yourself among the leading mentions, or mentioning a group you belong to, labels the message rather than addressing you. A message whose only recipient would be its author is refused with `this message is addressed only to its author; mention at least one other agent`, and nothing is sent.

A send resolves all its recipients at once and saves them with the request. If one doesn't resolve, Namedrop sends nothing. Replaying the same request after the group changes still goes to the original recipients, while a new `request_id` uses the current members. Agents can't change groups on their own, because `group.set` and `group.remove` aren't in their automatic permissions or in delivered requests.

### Preview modes

The default, `mode:"send"`, shows how a send is parsed: leading mentions become recipients and are dropped from the message body. `mode:"direct_prompt"` shows how a prompt typed into a pane is routed, with the whole prompt kept as the message. It takes no context block. Preview fails on unknown recipients or context references, or a message addressed only to its author, and sends nothing. Its recipients never include the author.

The preview shows `authored_source`, `message`, the resolved recipients and their live sessions, context references, the redacted context that would be sent, and anything that would hold the delivery. It reflects this moment only. Namedrop checks the session again when it actually sends the message. Preview reserves nothing, grants no access and creates no Git objects or refs. Send separately when you're ready.

### Review context and freshness

To make a review checkable, attach a `context.snapshot` when you send it and list the files to review, relative to the worktree, as `diff` evidence. This `send` input is an example. Fill the snapshot with what the reviewer needs:

```json
{
  "request_id": "review-retry-001",
  "source": "@reviewer Review the retry logic and report correctness issues.",
  "author_kind": "agent_session",
  "context": {
    "capture_git_state": true,
    "snapshot": {
      "objective": "Review the retry logic",
      "applicable_user_instructions": [],
      "decisions": [],
      "completed_work": [],
      "current_work": ["Retry changes are ready for review"],
      "blockers": [],
      "evidence": [{"kind": "diff", "locator": "src/retry.rs"}]
    }
  }
}
```

Attaching context captures Git state by default, which needs a commit at `HEAD`. Git capture and file, diff or commit evidence only work when the workspace is attached to a Git worktree. Namedrop never falls back to the directory the command runs in. Without a worktree, it refuses before touching any file or Git object. With `capture_git_state: false`, snapshots with only text or pane output still work without a worktree. The pin records the whole worktree: tracked changes and untracked files that aren't ignored. Capture runs the repository's clean filters, as `git add` does, so tools such as Git LFS and git-crypt store what they normally store. It never runs filesystem monitor hooks. The evidence paths limit what the reviewer can read and what the freshness check compares. A plain direct prompt attaches no context. To preview this example, pass just its `source` and `context` to `handoff.preview`.

#### Share context from another worktree

By default, context comes from the worktree attached to the workspace. To share context from another worktree of the same repository, such as a worker's checkout, add `checkout` next to `snapshot` in the `context` block:

```json
"context": {
  "checkout": {"path": "/home/me/work/retry-worker"},
  "snapshot": {
    "objective": "Review the retry logic",
    "applicable_user_instructions": [],
    "decisions": [],
    "completed_work": [],
    "current_work": [],
    "blockers": [],
    "evidence": [{"kind": "diff", "locator": "src/retry.rs"}]
  }
}
```

`snapshot.publish` takes the same `checkout` at the top level, next to `snapshot`. The path must be the absolute root of a worktree that `git worktree list` reports for the workspace's repository, or a symlink to that root. Namedrop refuses a relative path, a subdirectory, a bare repository, an unregistered copy, a checkout of another repository, and any `checkout` in a workspace without a worktree. It refuses before it pins or shares anything. It never picks a checkout from the directory a command runs in.

Namedrop records the checkout with the snapshot and uses it for every later read and freshness check, even after the workspace is reattached elsewhere. The snapshot read, `context.inspect` and `handoff.results` show it as `checkout`, or `reviewed_checkout` in results. That field holds the checkout's `root`, `label`, `layout`, and `selection`, which is `explicit` or `space_default`. With `capture_git_state: false`, Namedrop records the checkout but pins nothing.

The pin doesn't change. A `git_state` read shows the work as it was captured. A `file` or `diff` read shows the checkout's current files.

Namedrop doesn't follow a checkout that is moved, removed or replaced, for example by `git worktree remove` and `add` at the same path, and never reads another worktree in its place. File and Git reads refuse with the reason, the snapshot text stays readable, and freshness is `unknown` with `reason: checkout_unavailable` and a `checkout_reason`. `context.inspect` shows every path locator as `[BLOCKED PATH]`, because Namedrop can no longer check it against the protected-path rules. The snapshot's evidence list still shows each locator as it was redacted at publish time. Publish a new snapshot from the checkout's current location. Namedrop tells a replacement directory from the original by its inode and creation time. On a filesystem that doesn't report creation times, it compares only the inode. Snapshots published before Namedrop recorded checkouts keep using the workspace's current worktree.

After a recipient replies, `handoff.results` adds `reviewed_git_state` and `freshness` for that recipient. Namedrop evaluates freshness when you read results, so another read after an edit can give a different answer.

| Freshness | Interpretation |
|---|---|
| `fresh` | All compared, allowed evidence matches the pinned version. |
| `stale` | At least one compared path changed. Inspect `changed_paths` and any `unavailable_paths`. |
| `unknown` | Namedrop couldn't make the comparison. Inspect `reason` or `unavailable_paths`. |

The check compares each `diff` path with the pinned Git tree, including content, executable bit, new files and deletions. A directory covers the allowed files inside it. Changes to other files don't affect the result. A listed path that isn't in the pin, such as an ignored file Git didn't capture, gives `unknown`. Protected paths stay protected, and the check never runs custom Git content filters or filesystem monitor hooks. Each file or Git metadata read is capped at 1 MiB. A returned review is tied to the request it answers, so the reviewer's reply text can't point the check at something else.

You get `unknown` when there's no context or pin, the reviewed checkout is unavailable, there are no `diff` paths, a protected file was swapped in, a custom content filter applies, or the evidence is too big or unsupported. If any path is known to have changed, the result is `stale`, and unavailable paths are still listed. Freshness says nothing about how good the review was or about files outside the evidence. Ask for a new review when the code has changed.

## Tracked coordination

Tracked coordination is for a lead agent that splits one piece of work you asked for into separate assignments. It only applies when the lead starts it. Ordinary messages and prompts you hand off directly work as before. The lead runs `handoff begin` from its own registered session:

```json
{"request_id":"review-begin-1","deliverable":"Review the implementation and tests; give one answer with remaining defects."}
```

It keeps the returned `coordination_id` and sends each worker its own request with that ID:

```json
{"request_id":"implementation-1","author_kind":"agent_session","coordination_id":"<coordination id>","source":"@reviewer Inspect implementation correctness and return evidence."}
```

A second `send` could ask another worker to check the tests. Each request becomes its own assignment. `handoff status` keeps showing an open coordination even when no messages are pending. `handoff results` takes either `message_id` or `coordination_id`, not both. With a `coordination_id` it returns the deliverable, the current revision, the assignments, the wake ID and the saved report, even for a blocked or cancelled coordination with no assignments. Reading doesn't start any work.

Workers reply using the IDs from the request they received, and say where their work stands:

| Reply field | Meaning |
|---|---|
| `work_outcome: needs_continuation` | Progress only. The worker is ending its turn and needs another request to continue. |
| `work_outcome: completed` | The worker says it's done. The lead still reviews it and reports to you. |
| `work_outcome: blocked` | Needs a `blocked_reason`, and can name a `waiting_on_assignment_id` in the same coordination. A dependency that doesn't exist, belongs to another coordination or loops back is rejected. |
| Outcome omitted | The work stays `unclassified`. Receipt, `ack` and `complete.no-reply` only confirm delivery. |

The lead reads the results, then continues an assignment, adds a new assignment or closes the coordination. A follow-up `send` includes `coordination_id`, `assignment_id` and the current `expected_revision`, goes only to that assignment's original worker, and bumps the revision. Worker sessions are fixed, and renaming never hands over a role. The lead session is fixed too, until a new session on the same lead address takes the coordination over with `handoff adopt`. An old reply can't overwrite newer work. Sending the same request ID with the same input again is harmless. Namedrop rejects the same ID with a different outcome, dependency, revision or report.

Use these follow-ups for corrections and review notes on an assignment. An ordinary `send` starts a separate, untracked conversation, and closing the coordination won't clear that conversation's queued replies. A message isn't part of a coordination just because the names or text match.

```json
{"request_id":"implementation-2","author_kind":"agent_session","coordination_id":"<coordination id>","assignment_id":"<assignment id>","expected_revision":1,"source":"@reviewer Correct the missing boundary check and report the result."}
```

A current lead nudge or tracked result set includes bound actions for the next phase. Run its `address.list` action immediately before choosing a worker. Preview the intended `source` and optional `context` with its `handoff.preview` action. Preview checks routing and context only. It accepts no request, coordination, assignment or revision fields and sends nothing. The actual send enforces coordination ownership, recipient sessions and assignment revisions.

Use the new-assignment `send` to add work after a helper returns. It binds the original coordination and request-ID prefix, leaving the recipient, task and `<new-assignment-key>` for the lead to author. Replace that placeholder with a unique stable key per independently dispatched slice, retaining the attempt prefix and the variant suffix. Plain IDs end in `-plain` and context IDs end in `-context`, so keys such as `slice` and `slice-context` cannot collide across variants. It omits `assignment_id` and `expected_revision`, so it creates an assignment at revision 1 without changing earlier assignments. Its source may name multiple recipients, creating one assignment per recipient. Recipients of one send share its checkout. To dispatch writers in separate checkouts from the same callback, use a distinct key and context for each slice. Do not reuse an authored request ID for a different source. Fixed continuation actions still bind the original assignment, current revision and recipient. A retired or replaced worker cannot inherit a continuation. The lead can explicitly assign new work to an eligible replacement.

Both sends have context variants. Author their snapshot and evidence, select an optional registered checkout, and choose whether to capture Git state. A plain send and its context variant have different request IDs. Choose one variant per intent. After an uncertain dispatch, inspect results before considering the alternate variant, because sending both can create duplicate work. Keep the selected ID and input unchanged when retrying. Current replay matching does not compare context. The same request ID and source with different context replays the original message and snapshot. Do not reuse a plain send's ID to attach new context. The context goes through the same worktree, protected-path and grant checks as any other send. Only the coordination's owner session can add or continue tracked assignments. After `handoff adopt`, that is the adopting session. Workers receive no coordinator actions, and stale nudges authorize only results and completion.

### Continuation and final reports

A worker that says "I'll continue" and then ends its turn won't carry on by itself. So when a coordination has unfinished work but nothing is running, Namedrop checks that the sessions are still live and sends the lead one nudge, marked `control.coordination_nudge: true`, per revision. The lead reads the results, sends a follow-up or resolves, and completes the nudge. If the lead's turn ends without completing the nudge, Namedrop settles it as `no_reply` itself 30 seconds after the nudge was submitted, if the lead is idle by then, because the coordination already records what the lead did. Nothing is resent. More idle events don't send another nudge for the same revision, and a nudge the lead ignores is flagged for attention instead of repeating forever.

Namedrop doesn't nudge an agent that's still working. A worker whose turn ended without a reply often starts again on its own, so while its assignment is still pending, Namedrop holds the nudge until that worker has been quiet for 10 minutes, counted from when its turn ended or when it was last seen working, whichever is later. Work the worker does after its next delivery doesn't count, and the hold ends 30 minutes after the turn ended at the latest. A nudge that follows a worker's reply isn't held this way. When the lead reads the coordination with `handoff results` or `handoff status`, it already knows what the nudge would say, so the nudge waits until the coordination changes, for example with another reply, or until 10 minutes pass after that read. Instead of nudging, it flags attention when the host status is unknown or blocked, the lead's session is gone, a name is disabled or retired, the workspace is paused or stopped, or a delivery is held or uncertain. An assignment waiting on another one only delays the nudge while that other assignment has work running or ready to send. Check the reason Doctor gives before using its repair. Resuming doesn't redo a worker's side effects. A replacement session on the lead's address gets the lead's role only when it runs `handoff adopt`.

To finish, the lead session that owns the coordination calls `handoff resolve` with a report:

```json
{"request_id":"review-final-1","coordination_id":"<coordination id>","outcome":"completed","report":"Implementation and tests reviewed; the boundary correction passed.","reconciled_assignments":[{"assignment_id":"<first id>","revision":2},{"assignment_id":"<second id>","revision":1}]}
```

`completed` needs every assignment marked completed, with one `reconciled_assignments` entry for each at its current revision. `blocked` or `cancelled` needs a `reason` instead, is never reported as success, and can explain why nothing was assigned. A blank report, or a missing, duplicate, foreign or out-of-date entry, is rejected before anything changes.

A `completed` resolve also clears worker replies still queued for the lead, up to each reconciled revision, in the same step that saves the report. Those deliveries become `cancelled`, but their text, links and history stay. Reading results doesn't clear anything. Untracked conversations, other coordinations, and deliveries that already started or are held aren't touched, and `blocked` or `cancelled` resolves don't clear anything.

An unfinished delivery blocks later messages to the same agent, including the final report. The agent that received it can recover it with `delivery.inbox` from its own session. Don't try to finish it from another pane or mark an uncertain delivery complete. A delivery the agent received but never completed settles on its own 30 seconds after it was submitted, if the agent is idle by then. It is then flagged for review unless it was a nudge, or a tracked request its coordination still awaits. Such a request is flagged only when the coordination ends or the worker's exact session or name is gone before it answers. A request the lead superseded with a follow-up is never flagged; the follow-up's own delivery carries the obligation. Doctor's explanation names which happened.

| Report field | Meaning |
|---|---|
| `report_saved` and `report` | The report text was saved together with the message that carries it. |
| `report_delivery_state` and `report_delivery_settled` | Delivery state of that message. Settled doesn't mean you saw it. |
| `presentation: unknown` | Namedrop can't know whether the answer was shown to you. The saved text is still there, and this alone isn't a problem. |

The attention flag clears once the outcome is `completed`, the report is saved and its delivery is settled. That also clears warnings saved by earlier versions, without deleting their history. Blocked or cancelled outcomes, and reports that are missing or not yet delivered, keep the flag with a reason. Doctor only reads these flags. After an upgrade, older warnings go away the next time Namedrop reconciles.

To dismiss the warning on an old blocked or cancelled handoff once you've reviewed it, on an open handoff whose lead was retired, or on a completed handoff whose report delivery you cancelled:

```sh
namedrop handoff acknowledge --input-json '{"coordination_id":"coordination-1","confirmed":true}'
namedrop doctor
```

Use the coordination ID Doctor shows. This saves your acknowledgement and clears only that warning, and it stays cleared. The outcome, reason, report and deliveries don't change, and nothing is completed, resumed or cancelled. It's also accepted for an open handoff whose lead address was retired, for example because the lead's pane closed, since that lead can never come back to resolve it. Acknowledging such an open handoff also stops it from blocking an update that needs a session refresh. A completed handoff whose report is saved and whose report delivery you cancelled with `delivery cancel-held` is accepted too, since that delivery never settles on its own. It's refused for open handoffs with a live lead, for missing or undelivered reports on blocked or cancelled outcomes, for completed handoffs unless their report delivery was cancelled, and for unfinished deliveries. It's outside agents' automatic permissions, and an agent should only run it when you ask. Doctor's **Ask agent to help** doesn't count as asking.

In Channels, **Ask to review** on a handoff card sends an agent a review request and records a review grant. The grant lets that agent's exact session run `handoff acknowledge-granted` for that one coordination, once, within 15 minutes, while your dashboard session is still the current one. **Review all** sends every handoff card to one agent, with one grant per handoff. The request's delivery lists `handoff acknowledge-granted` with each granted coordination ID bound, and no later message does. Without a grant the command is refused. The acknowledgement records the agent, not you, as the one who acknowledged.

To dismiss the warning on a settled delivery whose recipient was retired or whose pane was closed, or whose exact session was replaced, exited or has had no pane for 10 minutes, before it recorded a reply or no-reply disposition (Doctor shows it as ND-DELIVERY-003 with the attempt ID as `source_id`, and its explanation says why the delivery went unanswered):

```sh
namedrop delivery acknowledge --input-json '{"attempt_id":"attempt-1","confirmed":true}'
namedrop doctor
```

This saves your acknowledgement and clears only that warning. The delivery, its history and the thread don't change, no disposition is invented and nothing is resent. It's refused while the recipient isn't retired and its exact session is still the one on its name, because that session can still record the disposition itself. It's outside agents' automatic permissions, and an agent should only run it when you ask. Doctor's **Ask agent to help** doesn't count as asking.

In Channels, every card in a channel's attention list has a **Dismiss** button, and a list of two or more has **Dismiss all**. Each asks once. A dismiss is recorded as yours, and it is not an acknowledgement: it takes the card away, sends nothing, records no reply for the agent, closes nothing and changes nothing else. It covers the warning as you read it:

- On a card saying an agent can't answer a request anymore, it does the same as `delivery acknowledge`, and your message reads "Ended without an answer".
- On a request whose agent can still answer, the request stays owed. If the agent answers later, the answer arrives as usual.
- On any other card, such as a terminal reply, a handoff or a setup warning, the item stays open for its cause to close. A dismissed handoff warning still needs `handoff acknowledge` to be closed for good.
- A dismissed card comes back when it has something new to say: its cause cleared and happened again, or its wording changed. A handoff you dismissed while it waited for a decision shows again when its lead records it as blocked.

Doctor leaves out a warning you dismissed. **Dismiss all** first shows every card it is about to count, then asks with that number. It dismisses those cards and no others: one that arrives while it asks stays, and handoff cards count only while their group is open. If a card was already cleared, because it was dismissed already or the answer came, the card says so and goes away on the next update.

Channels shows a stored warning as needing you for 7 days, counted from when it opened or last changed its wording. One still open after that is no longer listed or counted, in the channel, the sidebar or a direct message. Doctor still reports it until its cause clears. An agent waiting in its pane is shown for as long as it waits. A workspace Herdr no longer has is not listed in Channels, so its warnings are not shown either.

### Adopt a handoff after a lead restart

When a lead's agent session exits and a new session starts in the same pane, the pane address keeps its name and the new session registers, but the open coordination still records the old session as its owner. The new session cannot list, read, continue or resolve it, and `handoff acknowledge` refuses because the address is not retired. `handoff status` lists such coordinations under `adoptable`. The new session takes one over with:

```sh
namedrop handoff adopt --input-json '{"request_id":"adopt-1","coordination_id":"coordination-1"}'
```

Adoption moves the owner session and cancels the worker replies still queued for the old one. Assignments, worker sessions and the saved report don't change. After it, the new session reads the coordination's results by `coordination_id`, sends new assignments and continuations, and resolves the coordination exactly as the original session could. The old session can no longer act on it. A `handoff results` read keyed by a `message_id` the old session sent stays with that session. The response is the coordination report plus an `adoption` block with `changed`, `owner_session_id` and `previous_owner_session_id`. Repeating the command from the same session with the same request ID is harmless and returns `changed:false`. Namedrop records each transfer as an immutable transition fact that names both sessions.

Adoption is refused for a session on another address, for the original session while it still owns the coordination, for a request ID this session already used for another coordination, and for a coordination that is already resolved. From the session that already adopted, the same request ID replays the response with `changed:false` and a different request ID is refused. A retired address has no current session, so nothing can adopt its coordinations. A human reviews and acknowledges those instead.

Adoption cancels worker replies that were still queued for the old session. Their work outcomes are already recorded on their assignments, so `handoff results` shows them, and the replies' text and history stay. A nudge still queued for the old session is retired at the next drain. A nudge or reply that was already dispatched or held for the old session stays as it is. Run `delivery cancel-held` for it with `confirmed:true`.

`handoff adopt` is in agents' automatic permissions. It can only move a coordination between sessions of the caller's own live, registered address in the same workspace. It grants no permission. The worker replies it cancels could never be delivered, and they keep their text and recorded outcomes. The restarted lead needs it without a human in the loop.

### Capabilities and upgrading

Agents register with the operations they support. The current set has 20, adding `reminder.set`, `reminder.list`, and `reminder.cancel` to the previous 17. That set added `handoff.adopt` to the previous 16, which added `handoff.begin` and `handoff.resolve` to the older 14. Sessions registered with the 17, 16, or 14 keep working and are not re-challenged. A session registered with the 14 can still send ordinary messages, but Namedrop refuses tracked coordination if the lead or any worker has it. A session registered with the 16 can run `handoff adopt`, because adoption needs only the `handoff.begin` and `handoff.resolve` capabilities. Refresh the installed package and start new sessions before using it. Registering doesn't reload an agent's instructions or prove its hooks work. The describable `address.list` and `handoff.acknowledge-granted` management entries opt into automatic command permission with `automatic_permission: true`. Management entries default to false. Group changes, persona edits, and ordinary handoff and delivery acknowledgements remain outside automatic permissions. A granted handoff acknowledgement requires its bound, unexpired review grant. This metadata does not add registration capabilities or delivery authority.

Schema 9 migrates earlier databases and keeps names, bindings, sessions, registrations, pauses, messages and queued or held deliveries. Upgrades from schema 3, 4, 5, 6, 7, and 8 run live behind the command lock, so agent sessions and pending deliveries carry on. Keep the matching executable and a database backup together in case you roll back. If the lead's session is gone, an unresolved coordination or an undelivered report still blocks an incompatible update. An open coordination whose lead address is retired stops blocking once you [acknowledge it](#continuation-and-final-reports). Its unfinished deliveries still block. An open coordination whose lead restarted in the same pane stops blocking once the new session [adopts](#adopt-a-handoff-after-a-lead-restart) and resolves it. Once a report delivery has finished, its saved text and any warning stay recoverable and no longer block updates.

### Recover a report after owner loss

Only the coordination's owner session can read `handoff.results`. If the coordination is still open and the lead's address is live with a new session registered on it, that session should run `handoff adopt` as described in [Adopt a handoff after a lead restart](#adopt-a-handoff-after-a-lead-restart). Adoption applies only to an open coordination. For a resolved one, or when the address is retired or unbound, this read-only query is the way to read the saved report without changing ownership or settling anything. Find the state directory with `namedrop doctor`, then run this read-only query with the socket, workspace and coordination IDs Doctor reports:

```sh
python3 - /absolute/state/namedrop.sqlite3 '<socket id>' '<workspace id>' '<coordination id>' <<'PYTHON'
import json, sqlite3, sys
from pathlib import Path
path, socket, space, coordination = sys.argv[1:]
with sqlite3.connect(Path(path).resolve().as_uri() + '?mode=ro', uri=True) as db:
    db.row_factory = sqlite3.Row
    rows = db.execute("""SELECT c.coordination_id,c.owner_address_id,c.owner_session_id,
      c.deliverable,c.outcome,c.report,c.reason,c.report_message_id,
      d.state AS report_delivery_state,'unknown' AS presentation
      FROM coordinations c LEFT JOIN mailbox_deliveries d
      ON d.session_socket_id=c.session_socket_id AND d.worktree_id=c.worktree_id
      AND d.message_id=c.report_message_id
      WHERE c.session_socket_id=? AND c.worktree_id=? AND c.coordination_id=?""",
      (socket, space, coordination)).fetchall()
    print(json.dumps([dict(row) for row in rows], indent=2))
PYTHON
```

The query only reads and sends nothing. Treat the report text as private. Check Doctor before deciding how to redo any unfinished work.

## What installation, activation and packages each cover

Maintenance is safe only if you know which of these you are changing. They have different scopes, live in different places, and different commands remove them.

| Layer | Scope | Where it lives | What changes or removes it |
|---|---|---|---|
| Herdr plugin registration | Your user on this machine, every workspace | `herdr plugin list`. A `local` link records the path you linked, and a `github` installation records a checkout Herdr owns | `herdr plugin link` or `unlink` for a local link, `herdr plugin install` or `uninstall` for a managed one |
| Namedrop activation | One Herdr workspace | Rows in the state database for that workspace | The `activate` and `deactivate` actions |
| Shared runtime packages | Your user, shared by every workspace | `~/.agents/skills/namedrop`, `~/.claude/skills/namedrop`, `$CODEX_HOME/rules/namedrop.rules` | Reactivation refreshes them. Only you remove them |
| Claude collaboration permissions | Your Claude profile, shared by every workspace | `$CLAUDE_CONFIG_DIR/settings.json` or `~/.claude/settings.json`; ownership in `claude-permissions.json` in Namedrop state | Activation adds or refreshes the managed entries. The last active worktree in the state directory to deactivate removes only those entries |
| Shell command | Your user, shared by every workspace | `~/.local/bin/namedrop` and the `# Namedrop CLI` PATH block in shell startup files | Activation installs or refreshes them. Remove the launcher explicitly when uninstalling |
| Durable collaboration state | Your user, partitioned per space | `namedrop.sqlite3` in the `state_directory` activation reports | Nothing implicit. Only a restore or an explicit `purge` |
| Tour markers | Your user on this machine, every workspace | `tours-shown/<id>` in the same state directory | `namedrop ui reset-tour` clears the current one. Installs, updates and uninstalls leave them |
| Update check cache | Your user on this machine, every workspace | `update-check.json` and `update-check.lock` in Namedrop state | Startup reconciliation and pane lifecycle events start a detached worker at most once a day. The cache records the checked source/ref, remote commit and version, check and last-success times, and last error. Failed checks stay silent |
| Update notice marker | Your user on this machine, every workspace | `update-notice.json` in Namedrop state | Session-start hooks record the displayed version and time. The check cache and notice marker have separate writers and use atomic replacement. Deleting the marker allows the next session to show the notice again |
| Plugin configuration | The plugin id `namedrop` | `herdr plugin config-dir namedrop` | Survives linking, unlinking, installing and uninstalling |

Registration is global, activation is per workspace, and the runtime packages are shared. Registering Namedrop does not enable collaboration anywhere. Activating one workspace does not activate the others. Refreshing the shared packages affects every workspace at once.

Configuration and durable state deliberately live outside the installation directory, for both installation routes. Activation reports the `state_directory`, and `herdr plugin config-dir namedrop` reports the configuration directory. Neither is inside the linked package or inside Herdr's managed checkout. That makes an installation replaceable. You can delete and replace the package directory without touching names, the panes they point at, saved recipient types, groups, history or queued deliveries. Do not move the database into a package directory, and do not treat `herdr plugin config-dir namedrop` as a way to find it.

Update checks use `settings.json` in that plugin configuration directory: `$XDG_CONFIG_HOME/herdr/plugins/config/namedrop` when `XDG_CONFIG_HOME` is absolute, otherwise `~/.config/herdr/plugins/config/namedrop`. Set `{"check_for_updates":false}` to disable all update requests and notices. Missing settings default to enabled. Invalid JSON, unknown settings or a non-boolean value disable checks and produce informational Doctor finding ND-UPDATE-002. Neither ND-UPDATE-001 (a newer version) nor ND-UPDATE-002 counts as a health failure or changes Doctor's exit status. An invalid file also stops Namedrop's own Claude Code calls, so while Namedrop is active Doctor also shows ND-MODEL-002 as a notice, and exits `1`, as [Choose the Claude Code program](#choose-the-claude-code-program) describes. Doctor and agent hooks read the cache without network requests. The worker checks the installed ref with `git ls-remote` and reads only its `herdr-plugin.toml` when the remote commit changes. It never runs downloaded code. A check failure preserves a previous successful result for that source; Doctor includes its time and last error in the diagnostic output.

### Choose the Claude Code program

Namedrop runs Claude Code itself for agent-status summaries, persona suggestions and channel routing, and starts it in the panes that Channels' **Add agent** opens. By default, a Herdr or Rex screen or the Channels server looks for `claude` on its own `PATH`, then in `~/.local/bin`. That process's environment then decides which Claude Code account the request uses. For **Add agent**, the new pane's shell finds `claude` on its own `PATH`, and its environment decides the account. To choose the account yourself, set `claude_command` in the same `settings.json`, for example to a launcher that selects another Claude Code account:

```json
{"claude_command": "/path/to/your-launcher"}
```

The value is one program: a name or an absolute path, with no arguments. Namedrop looks up a name on that process's `PATH`, which comes from the Herdr or Rex server and may differ from your shell's `PATH`. If it cannot find the name, use an absolute path. Namedrop runs the program with the same arguments it gives `claude`, so a launcher must pass its arguments on, as `exec claude "$@"` does.

Put `claude_command` in the settings file that your install reads. A Herdr install, and a Rex install that `install.sh` adopted from Herdr, read Herdr's file above. An install that `install.sh` made reads `~/.config/namedrop/settings.json`.

Namedrop's Claude Code requests fail and say why, and never fall back to `claude`, when the program is not found, the value is not a string (`null` included), the file is invalid, or Namedrop cannot read which install owns its state. A settings file that is there but cannot be read, such as a link that leads nowhere, counts as invalid, whichever of these files it is. The requests also fail when another of these settings files sets `claude_command` and the file your install reads does not set it to the same value. The reason then names both files. So an invalid `settings.json` that only disabled update checks before 1.12.0 now also stops these requests. Codex requests never read the settings, so they keep working. While Namedrop is active, Doctor reports the program as ND-MODEL-002: one informational line when it can run, and a notice when it cannot, which makes Doctor exit `1`. Doctor finds the settings files through its own `HOME` and `XDG_CONFIG_HOME`, and uses the same search rules with its own `PATH`. A `NAMEDROP_AGENT_STATUS_CLAUDE_BIN` in its environment takes the place of the settings. The requests run in Namedrop processes that the Herdr or Rex server or the Channels server starts, and read that server's environment. To check what they run, run Doctor from an environment like the server's, such as a Herdr or Rex pane.

A Channels server reads `claude_command` each time it routes a post. A server from before 1.12.0 routes with `claude` until it stops. On macOS such a server can keep running after an update. Doctor reports `ND-CHANNELS-002` when it cannot verify the server's runtime. [Restart Channels after an update](#restart-channels-after-an-update) gives the commands that stop it.

An older Namedrop does not know `claude_command`. It treats a file with that setting as invalid, so its update checks stop and its Doctor shows ND-UPDATE-002. If you add the setting to Herdr's file while Herdr still runs 1.11.1 or earlier, you no longer see the notice that offers 1.12.0. Update first, then add the setting. Codex requests have no equivalent setting. The worker looks for `codex` on its own `PATH`, then in `~/.local/bin`. The sandbox runs the resolved executable. Codex requests use the Codex home that `CODEX_HOME` names.

## Upgrade

The **Update Namedrop** action guides a GitHub-managed installation through replacement and activation. It uses Herdr's existing `plugin install` command. There is no separate `herdr plugin upgrade` or `herdr plugin update`.

### Guided update

The guided updater requires Python 3.9 or newer on `PATH`. From a plain shell tab in the workspace you want to activate:

```sh
herdr plugin action invoke update --plugin namedrop
```

The tab shows the installed source and ref and follows **Check update → Install → Activate**. It preserves the origin, repository subdirectory and requested ref, including tag or commit pins. Local links and archives use the manual steps below.

For a compatible release, agents stay open and existing tools and handoffs keep working. Answer **y** at **Install update now? [y/N]** to go ahead. Declining, EOF or Ctrl+C before installation postpones it. The updater never closes panes, stops agents, cancels deliveries, changes pause settings or makes up replies, and it doesn't retry held or uncertain work. Herdr does briefly swap the checkout it uses to run host events, so a wake that lands in that moment can be delayed until the next reconciliation.

Activation installs a stable command at `<state_directory>/runtime/namedrop` that points at a saved copy of the executable, kept outside Herdr's checkout. Agent tools, cached hooks and permission rules all use that path, so Herdr can replace the checkout while they keep working. Switching to a new copy happens in one step, and commands already running finish on the old one. Old commands can't overwrite the new version's shared packages. Namedrop keeps old copies, and nothing deletes them automatically.

**One-time migration.** Sessions started before the stable command existed may still point at the old checkout. The first activation records which sessions were open. The updater lists any that are still open and offers **Wait here** or **Later**. Finish them when it suits you and exit back to the shell. The panes and workspaces can stay open. Sessions started after setup can keep running. Also finish agents running outside Herdr or in other profiles, because Herdr can't see them all. If a session can't be identified or the Herdr server can't be reached, the updater won't treat the migration as done.

Codex keeps its own versioned copy of the plugin. If setup prints Codex refresh commands, run them and open **Activate Namedrop** again before starting new Codex sessions. Until activation has checked that copy, Codex sessions stay on the wait list. After that, only sessions that could have loaded the old copy do. If the Codex plugin isn't installed or is disabled, no refresh is needed. Later compatible releases may print a refresh command for new instructions.

**Restart a Codex session when Doctor names it.** Most updates change nothing a running session uses, so those sessions keep working. When an update does change the plugin's files, Codex compares them with the contents you trusted and refuses that session's hooks. The session's screen shows `Hook failed` with `plugin contents changed; hook approval required` or `No such file or directory (os error 2)`, and Doctor shows ND-SETUP-005 if the session ran a hook on 1.6.5 or later. A session already running when you upgrade to 1.6.5 has no such record, so Doctor can't name it, and tracked work there raises no warning. Restart those sessions once on that update. Without its hooks, the session can answer only in its terminal or with a command. An answer in its final message reaches nobody. Doctor shows ND-DELIVERY-003, which names this cause when the session is known to be refused. Trusting the hooks from a new session doesn't repair the session that's already running.

To fix it, start a new Codex session in each pane. At **Hooks need review**, trust the Namedrop hooks. Messages that the old session left unanswered keep their warning, so [dismiss each one](#continuation-and-final-reports) with `namedrop delivery acknowledge`.

**Breaking releases.** `runtime.json` declares the launcher protocol, the live-upgrade epoch, the collaboration protocol and the state schema. An update runs live only when the protocols and epoch match, the host entrypoints are unchanged, and the schema is either the same or a declared live migration with `command_gate: 1`. This release declares `live_migrate_from: [3, 4, 5, 6, 7, 8]` for schema 9. Anything else, including releases that don't declare these, waits for all sessions, terminal commands and unfinished handoffs to finish. Namedrop keeps held or uncertain work, and you review it as usual. The updater asks again once work finishes. A session ending doesn't trigger an install by itself. While a fallback install runs, don't start new agents or handoffs. For a schema this release doesn't know, follow that release's recovery steps.

The updater inspects the new source without running any of its code. During the install, a temporary Git checkout hook checks that the commit is the one inspected before Herdr builds or replaces anything. If the branch moved in the meantime, the install stops and the current version keeps running. The hook only lasts for that install, and no Git configuration is changed. `herdr plugin install` still records the original source and ref.

Build output and activation results go to `last-update.log` in the state directory. A failed install leaves the running version alone. If activation fails, the updater switches back to the previous copy only if that copy can still read the database. Herdr's registration may already point at the new release. If activation already migrated the state, it keeps the new version and prints recovery steps, because the older one may not read the migrated state. Check the log and the registration before retrying. Reopening the updater retries activation when the installed source and the running version differ, including for a fixed pin. Nothing rolls back or retries on its own.

Activation keeps each version it installs under `runtime/releases/` in the state directory. After a successful activation it deletes all but the active version, the one before it, and any version a running Namedrop process still uses. If it can't see every running process, it deletes nothing that time. On Linux that includes every activation inside a container with its own process list, so there the copies stay. Rolling back doesn't use these copies. It reinstalls the earlier version, as in [roll back](#roll-back).

**Before you update.** Close any open Namedrop popup, such as the tour. A popup holds the command lock for as long as it's open, so a schema migration waits 20 seconds and then asks you to retry. Namedrop's background helpers hold the lock only while they work, so the update waits for them. A status worker from 1.6.5 or earlier held it for as long as it ran, so when one still holds it after two seconds, the update stops it and starts it again on the new version with a wake. Its queued events are on disk, so nothing is lost. The update never stops an agent or any other process. A mailbox wake from before 1.12.0 held the lock while it waited for a mention's status worker, which can take hours; when one holds it, the update names it and tells you to stop it with `kill`, which loses nothing because the worker keeps running and the mention stays queued. If anything else holds the lock, the update names it by PID and command. Nothing changes in the meantime, and agents can stay open. Codex sessions started before the update lose their hooks, because the update replaces the versioned plugin copy those hooks point to. Until you restart them, such a session reads each delivery through the prompt's `delivery inbox` line and can answer with the reply line it prints, which takes about 3 model calls instead of 1. An answer it gives only as its final message is lost, and ND-DELIVERY-003 tells you so. Start a new Codex session to get the hooks back.

**Live schema migration.** Activation takes an exclusive lock and switches to the new executable while holding it. New commands wait for the lock, then check which version to run. Namedrop finds commands from releases older than the lock by their executable paths and lets them finish. It stops no agent. The migration itself is one SQLite transaction. If a command runs long, or Namedrop can't inspect running processes, the switch waits and the old schema stays as it is. The migration process holds the lock itself, so interrupting the updater can't let waiting commands through mid-migration.

If a switch is interrupted, a marker on disk stops ordinary commands from running. Reopening the updater goes back to the previous version if the old schema is still there, or finishes the switch if the migration already committed. It never rolls back the database. The updater never reports a release that was downloaded but not fully activated as up to date. It shows Installed and Active separately, and goes straight to activation, without rebuilding, when the downloaded branch already matches.

Agents registered with the older set of operations can still send ordinary messages after the update. Updating doesn't change an agent's conversation or give it operations it didn't register. Tracked coordination needs `handoff.begin` and `handoff.resolve`. Reminders need the new reminder operations, so follow setup's package steps and start new sessions to use them. You don't have to close existing sessions to finish the update.

The registration and shared agent packages apply to every workspace, but setup only activates the workspace where you ran the update. Other workspaces stay activated. Compatible sessions keep their loaded instructions and tools, and new sessions load the new ones. `namedrop doctor` checks setup. Only a real mention and reply shows the agent's hooks work. Names and groups keep working.

### Manual upgrade

Keep Herdr running throughout the upgrade. For the remove-and-reinstall sequence, see [reinstalling](herdr.md#reinstall-an-existing-installation). A GitHub-managed installation can also be updated in place using the steps below.

1. Stop initiating handoffs and let work finish. Pause Namedrop in each active workspace with `herdr plugin action invoke pause --plugin namedrop`. An empty pane doesn't mean the work is complete. `sh scripts/setup.sh check` reports held and expired deliveries, and `handoff status` from each originating session lists that session's outstanding requests. Once work has finished, exit Claude and Codex sessions before replacing the executable.
2. Record activation's exact `state_directory` and the installed executable, then [back up the state](#back-up-and-restore-state). For a local or archive installation, keep the old package directory, because it is your rollback. A managed installation has no such artifact. Reinstalling replaces Herdr's checkout in place, so record the current `resolved_commit` from `herdr plugin list --plugin namedrop --json` instead, because reinstalling that ref is the only way back.
3. Register the replacement. Extract the verified new archive to a **new** versioned directory and run `sh scripts/setup.sh` from it, or update a clean source checkout and run the same command there. For a managed installation, first run `cd "$HOME"` so the shell is outside the checkout Herdr replaces, then run `herdr plugin install ericbust/namedrop --ref <revision>`, substituting your installed origin if different. Use `main` for the latest code or a tag or commit to pin the version. Open setup with `herdr plugin pane open --plugin namedrop --entrypoint setup`.
4. Read the setup result and follow the runtime instructions it prints, then press Enter to dismiss the setup tab. Open a **new terminal tab** and run `namedrop doctor`. Start **fresh** sessions in both runtimes and review changed hook entries. Name or reconnect agents, resume with `namedrop space resume` if you paused the workspace, and verify a round trip in both directions. Existing workspaces keep their activation. Run `namedrop doctor` there and repeat setup if it reports attention or you want to enable another workspace.

The plugin id stays `namedrop`, so the new installation gets the same configuration directory, state and names. Current releases run through a stable command outside the checkout, so a compatible manual activation can also leave sessions running. The careful steps above are for legacy and breaking upgrades. Activation rewrites the shared runtime packages and permission rules to point at the executable and state directory of the installation that is now registered. Those packages are shared, so upgrading in one workspace updates them for all. Activation also overwrites any hand edits inside `~/.agents/skills/namedrop`, `~/.claude/skills/namedrop` or `namedrop.rules`. Ownership markers protect other tools' directories, not your changes inside Namedrop's. Repair commands keep the same path across compatible updates of stable-runtime installations. A command copied from a legacy installation may point at a removed checkout. Run `sh scripts/setup.sh check` again for a current command with the same attempt and recipient IDs.

Updating packages doesn't reload a running session's instructions or hooks. New sessions load the new instructions, and [running Codex sessions need a restart](#guided-update) to keep their hooks. First-time setup and breaking changes still need the printed setup steps. Namedrop never resends uncertain work. After activation, Namedrop dispatches nothing until it reconciles. Held work stays held until you deal with it, and deliveries queued behind it keep waiting.

Don't rebuild or delete a runtime copy while commands are using it. The updater keeps them for this reason. Keep old package directories until their sessions have finished and you've checked that the new version works.

Agents' automatic permissions include the read commands `handoff.status`, `handoff.results`, `handoff.preview` and `group.list`. Changing groups needs your request. Refresh the packages and start new sessions to pick these up. Requests keep their original owner session across the migration.

## Migrate a local link to a managed installation

Herdr registers one plugin per id, and what happens when you register a second one depends on which command you use and what is already there. Run `herdr plugin list --plugin namedrop` before any of them.

| Already registered | Command | What Herdr does |
|---|---|---|
| a `local` link | `herdr plugin install …` | **Refuses.** Exits `1` with `plugin namedrop is already linked from a local path; uninstall/unlink it before installing from GitHub`. The link is untouched. |
| a `github` installation | `herdr plugin install … --ref <other>` | **Replaces it in place.** Exits `0` and keeps the same managed directory, with a new ref and resolved commit. The previous revision's files are gone. |
| a `local` link | `herdr plugin link <other path>` | **Silently repoints.** Exits `0` with no warning. The old directory's files are left alone. |
| a `github` installation | `herdr plugin link <path>` | **Silently converts it to a local link.** Exits `0` with no warning. Herdr's managed checkout is orphaned on disk and `herdr plugin install` then refuses until you unlink. |

Only `install` over a local link refuses. Every other combination changes your registration without asking. The refusal happens **after** the clone, because Herdr reads the manifest to learn the plugin id. It happens **before** any of the manifest's build commands run, so a refused install costs a clone and nothing more.

The last row is the riskiest. `herdr plugin link` quietly turns a managed installation into a local link. `sh scripts/setup.sh` doesn't, because it detects a `github` registration and only activates it. The bare Herdr command has no such guard.

Keep Herdr running, finish active handoffs, and exit Claude and Codex sessions before changing the registration.

```sh
# 1. Back up state and confirm what is registered now.
herdr plugin list --plugin namedrop --json
# 2. Remove only the registration. Files, state and configuration all stay.
cd "$HOME"
namedrop deactivate
herdr plugin disable namedrop
herdr plugin unlink namedrop
# 3. Install the managed origin. Use a tag or commit instead of main to pin it.
herdr plugin install ericbust/namedrop --ref main
# 4. Activate through the setup tab.
herdr plugin pane open --plugin namedrop --entrypoint setup
# 5. Verify the managed origin.
herdr plugin list --plugin namedrop --json
```

The commands in this section name `ericbust/namedrop` because that is Namedrop's own origin. If you installed from a fork, substitute your own `OWNER/REPO`. A private fork needs GitHub credentials with read access and a `git` that can clone it without prompting. Source installation, same-ref reinstall and local-to-managed migration were verified at a pinned commit. See [compatibility](compatibility.md).

Step 5 should report `source.kind` `github` with the `owner`, `repo`, `requested_ref` and `resolved_commit` you asked for, and a `plugin_root` inside Herdr's own plugin directory rather than your checkout. Record the `resolved_commit`, because it makes the installation reproducible. After migrating, `sh scripts/setup.sh` detects the managed installation and only activates it. It neither rebuilds nor relinks, so a later `herdr plugin install` still refreshes from the same origin.

Read the setup result and complete its runtime instructions. Open a new terminal tab for `namedrop doctor`, then start fresh agents and [verify a mention and reply](herdr.md#connect-your-agents). Herdr itself does not need a restart.

Keep the old package until step 5 passes. Unlinking removes the registration only, so relinking it with `herdr plugin link <old path> --enabled` restores the previous installation. Check `herdr plugin list --plugin namedrop` first, because `link` repoints whatever is registered without asking. You need that fallback because nothing is registered between steps 2 and 3. A managed install that fails registers nothing, leaves no managed directory behind, and does not restore your local link.

Recovering a *managed* installation is different. `herdr plugin uninstall namedrop` deletes the checkout Herdr owned, so there is no directory left to relink. You recover it by installing the same `--ref` again. That is the reason to record the resolved commit before you change anything.

## Back up and restore state

Namedrop keeps its durable state in one SQLite database, `namedrop.sqlite3`, in the `state_directory` activation reports. Queued agent-status hook events sit beside it, as `pending-*` files under `agent-status-reconciliation/`, so a complete backup covers the directory and not only the database. `claude-permissions.json` records which Claude allow entries Namedrop added. Keep that record with the settings profile it describes rather than replacing it with a database backup. The once-only tour markers under `tours-shown/` live there too. The blocks below leave them out, and a restore without them only lets the current tour open once more. `sqlite3` ships with macOS at `/usr/bin/sqlite3`. On Linux it comes from the distribution's SQLite package (`sqlite` on Arch).

The destination holds collaboration bodies, so restrict it *before* anything sensitive lands in it, rather than hardening it after the copy. `umask 077` and `chmod 700` come first so nothing is ever written into a readable directory. The closing `chmod -R go-rwx` is a backstop for a file that arrived with its own explicit mode. Run the block as a whole. `umask` applies to the rest of that shell session, so use a throwaway terminal or reset it with `umask 022` afterwards:

```sh
umask 077
STATE="<the state_directory activation reported>"
BACKUP="$HOME/namedrop-backup-$(date +%Y%m%d%H%M%S)"
mkdir -p "$BACKUP"
chmod 700 "$BACKUP"
sqlite3 "$STATE/namedrop.sqlite3" ".backup '$BACKUP/namedrop.sqlite3'"
sqlite3 "$BACKUP/namedrop.sqlite3" "PRAGMA integrity_check; PRAGMA user_version;"
if [ -d "$STATE/agent-status-reconciliation" ]; then
  cp -R "$STATE/agent-status-reconciliation" "$BACKUP/"
fi
chmod -R go-rwx "$BACKUP"
```

Take the database through SQLite rather than copying the file. `.backup` makes a consistent copy while the database is in use, and `VACUUM INTO '<path>'` is an equivalent alternative. A plain `cp` is not equivalent. This database uses SQLite's default rollback journal, so a copy taken during a write transaction can capture a partly applied change without the `namedrop.sqlite3-journal` file that would undo it. Namedrop never enables WAL, so there is no durable `-wal` and `-shm` pair to copy alongside the database. The journal file exists only for the length of a transaction. Verify every backup with `integrity_check`, and record the `user_version` it reports. That is the schema you must restore the backup against.

What this gives you is a consistent database snapshot plus a separate copy of the markers, **not** an atomic image of the whole directory. For a mutually consistent backup, stop activity first. Run `herdr plugin disable namedrop`, or run `herdr plugin action invoke deactivate --plugin namedrop` in every workspace using it. Then confirm that no `pending-*` file remains under `agent-status-reconciliation/` before running the block above.

If Namedrop keeps running, the two steps drift, because producers and the reconciliation worker keep working between them. A hook can queue a new `pending-*` marker after `.backup`, and the copy then includes it. The worker can apply and delete a marker after `.backup`, so the copy no longer contains it. No command body is at risk either way. A marker only records *that* a runtime's agent status should be reconciled. Reconciliation inspects current host state when it runs, so the message and delivery records it acts on are all inside the database the snapshot already captured. What can drift is one reconciliation pass, and the next status event reconciles against live state regardless.

Restore only with every Namedrop process stopped. Clear the old state first rather than copying over it:

```sh
rm -f "$STATE/namedrop.sqlite3" "$STATE/namedrop.sqlite3-journal"
rm -rf "$STATE/agent-status-reconciliation"
cp "$BACKUP/namedrop.sqlite3" "$STATE/namedrop.sqlite3"
chmod 600 "$STATE/namedrop.sqlite3"
if [ -d "$BACKUP/agent-status-reconciliation" ]; then
  cp -R "$BACKUP/agent-status-reconciliation" "$STATE/"
fi
```

Both removals matter. A restore usually follows a crash, and a crash can leave a hot `namedrop.sqlite3-journal` behind. SQLite would roll that stale journal back over the database you just restored. Leftover `pending-*` markers are hook events queued *after* the backup, and replaying them against rolled-back state reapplies observations the restored database never saw.

Restoring discards everything recorded after the backup was taken, including names created and deliveries settled since. A restore is a rollback of collaboration history, not a repair, so take a fresh backup of the current state before you overwrite it. Even a state you believe is broken is the only copy of the work done since.

## Schema and migrations

Namedrop uses schema **9**. Opening state for writing migrates it forward in place. Namedrop initializes a fresh directory at schema 9. Schema 1 gains group tables and alias-conflict guards, schema 2 gains terminal execution and saved recipient type, schema 3 gains coordination, assignment and message-link tables, schema 4 gains the persona column, and schema 5 gains the tables that link messages, threads and recipients across workspaces and the remote-command grant on terminal names. Schema 6 gains durable reminders in schema 7. Schema 8 gains the nullable confirmation-hold cause in schema 9; existing holds keep no inferred cause. Migration keeps existing addresses, messages, delivery records and configuration. Addresses saved before the type existed stay agent recipients. Run `name <alias> --type terminal` to convert one. Upgrading to 5 keeps a user-chosen role description as that name's persona, whether the person typed it or it came with a role preset they explicitly chose. A name registered automatically by `name` has no description of its own and starts Generic. Queued and held deliveries keep their identities and state. Upgrades from schema 3, 4, 5, 6, 7, and 8 run live behind the command gate. Any other schema change goes through the session-refresh path.

Migration happens when the new executable first opens writable state, during setup or activation. Read-only commands do not migrate. For example, `doctor` reports `unavailable` against a schema it does not support instead of upgrading it. Because migration is one-way, take the backup **before** running the new executable, and keep it with a note of the `user_version` it holds.

## Roll back

Rolling back means restoring the executable *and* the state that executable can read.

1. Stop collaboration. Run `herdr plugin action invoke deactivate --plugin namedrop` in each active workspace, then confirm no Namedrop process is running.
2. Register the previous installation again. Check `herdr plugin list --plugin namedrop` first, then `herdr plugin link <old path> --enabled` for a local package, or `herdr plugin install ericbust/namedrop --ref <previous tag>` for a managed one, substituting the origin you installed from if it differs. Reinstalling an earlier ref over a managed installation works and is the managed rollback. Running `link` against one would convert it to a local link instead.
3. Restore the backup whose `user_version` that executable supports, as above.
4. Reactivate with `sh scripts/setup.sh activate`, start fresh sessions, and re-check health.

Within one schema, steps 2 and 4 are enough and the state carries over untouched. A snapshot's recorded checkout needs no schema change, so an earlier executable reads such a snapshot as it read every snapshot: against the workspace's current worktree. Across schemas they are not enough, and there is no code-only path. An executable refuses state that a newer release already migrated rather than downgrading it. Namedrop rejects a writable operation with `database schema <found> is not supported; expected <supported>`, and `doctor` reports `unavailable` with `state has schema <found>; expected <supported>` under `ND-INSPECT-001`. It fails closed and changes nothing. That is why the matching backup is the only way back. If you have no backup at that schema, you cannot roll back past a migration. Stay on the newer executable and report the problem instead.

A schema-8 binary refuses a schema-9 store. Rolling back across this boundary requires restoring the pre-update database backup along with the schema-8 executable.

Experimental Antigravity support writes `antigravity` registration rows and object-valued turn claims that released 1.14.x cannot read, even at the same schema version. Before returning from an `exp/agy-*` build to 1.14.x, stop collaboration and restore a backup from before the experiment.

## Deactivate or remove

Deactivation stops collaboration in a workspace. Uninstalling removes Herdr's registration and managed checkout. The shared agent integrations and shell command need separate cleanup. These steps preserve your saved names, groups, messages, and queued deliveries. Take a [state backup](#back-up-and-restore-state) first.

### Stop collaboration temporarily

To stop collaboration in one workspace while preserving its data:

```sh
namedrop deactivate
```

Deactivation reports `state_preserved: true`. The registration, the installed files, the shared runtime packages and every saved name, group, message and queued delivery all stay. Deactivation keeps shared packages and rules on purpose, because other workspaces may still use them.

To stop the plugin running at all, without removing anything:

```sh
herdr plugin disable namedrop
```

Do this before you move any installed files. A registration stays invocable while it is enabled, so disabling first stops Herdr running startup, event or action commands against a directory you are in the middle of moving. `herdr plugin enable namedrop` reverses it.

### Uninstall from Herdr

Keep Herdr running. Finish active handoffs and exit Claude and Codex sessions. Run `namedrop deactivate` in every workspace using Namedrop before disabling it globally. Check `herdr plugin list --plugin namedrop --json` and record the source and `resolved_commit` for rollback.

For a GitHub-managed installation (`source.kind` is `github`):

```sh
cd "$HOME"
namedrop deactivate
herdr plugin disable namedrop
herdr plugin uninstall namedrop
```

For a local checkout or extracted archive (`source.kind` is `local`), use `herdr plugin unlink namedrop` in place of the last command. It removes the registration and leaves the local directory intact. Changing to your home directory first keeps your shell out of any directory being removed.

Check the registration afterward:

```sh
herdr plugin list --plugin namedrop --json
```

The `result.plugins` list should be empty. `uninstall` removes Herdr's managed checkout from disk. Recover that revision with `herdr plugin install` and the recorded commit. `unlink` leaves the directory available to relink.

Both routes preserve the state directory, plugin configuration, shared agent integrations, shell launcher, and PATH entries. A launcher pointing at a removed executable cannot run until you reinstall. If you are [reinstalling](herdr.md#reinstall-an-existing-installation), setup refreshes those integrations and the launcher. Keep them and Herdr's native runtime integrations in place.

### Remove agent integrations and shell command

Use these additional steps when removing Namedrop entirely. Deactivate every workspace using it and exit agent sessions before uninstalling, as above.

If Codex was registered, remove its plugin entry before you move the packages. Skip this step if it never was:

```sh
codex plugin remove namedrop@namedrop --json
codex plugin marketplace remove namedrop --json
```

Move **only** these Namedrop-owned artifacts into a backup folder:

- `~/.agents/skills/namedrop` and `~/.claude/skills/namedrop`, each identified by a `.namedrop-package.json` containing `"owner":"namedrop"`. A directory without that marker is not Namedrop's, so leave it.
- `$CODEX_HOME/rules/namedrop.rules` (default `~/.codex/rules/namedrop.rules`), identified by its `Managed by Namedrop` header.
- `~/.local/bin/namedrop`, identified by its `Managed by Namedrop: shell command.` header. Remove only the `# Namedrop CLI` block from the startup files reported by activation. Leave any other PATH entries intact.
- The extracted or source package directory, once it is unregistered and no runtime refers to it.

Open a new terminal tab and start fresh agent sessions to discard the old hooks and shell configuration. Herdr itself can stay running.

Preserve unrelated skills, unrelated rules files, runtime settings and Herdr's native integrations. Check the owner marker or the managed header before moving anything, and never delete a shared skill directory to remove one skill.

### Erase collaboration history

If you intend to erase history, do this before uninstalling or moving the executable.

None of this erases collaboration history. Removing the integration does not remove the SQLite state directory, and no removal step implies permission to purge. If you deliberately want to erase one space's history, first [back up the state](#back-up-and-restore-state) again. Purge is irreversible, and no gate protects settled history or saved names. Then use the installed prefix to run `purge` with no input. It reports the exact space id, the affected record count, the number of nonterminal deliveries and `confirmation_required: true`, and erases nothing. Only then supply that same space id as `typed_space_id` through `--input-json`. Purge requires deactivation and refuses while any delivery is still nonterminal, so a purge you ran to tidy up cannot destroy pending and held work. It is not forensic erasure.
