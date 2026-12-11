# Run Namedrop with Antigravity CLI

> **Antigravity CLI support is beta and under active development.** You can use `agy` in Herdr, Rex (beta), and the Herdr app (beta). This support is on `experimental`; released Namedrop 1.14.x does not include it. Before trying it, back up your Namedrop state. Returning to 1.14.x requires that backup, even at the same schema version. See [Roll back](operations.md#roll-back).

Namedrop names your agy panes and sends mentions to and from Claude Code and Codex. Agy can also send commands to named terminals. Replies return where you asked. An agy agent's final message answers an incoming Namedrop request through its Stop hook. You do not need a separate reply command for that answer.

## Requirements

- Antigravity CLI installed and signed in. Versions **1.5.28** and **1.5.29** were tested on macOS on Apple silicon. See [Compatibility](compatibility.md#antigravity-cli-beta) for dates and hosts.
- A Namedrop build from `experimental` that includes agy support. A released 1.14.x archive is not enough.
- One supported terminal host. Follow its requirements in the [Herdr guide](herdr.md#install), [Rex guide](rex.md#install-namedrop-for-rex), or [Herdr app guide](herdr-app.md#install-namedrop).

Start `agy` directly at the shell of its own pane. You can use `agy --sandbox`. Remote and server modes cannot bind to a pane. [Doctor checks](#doctor-checks) explain those modes.

## Install and activate

Namedrop installs the agy integration when `~/.gemini/antigravity-cli` exists or an executable `agy` is on the installer's `PATH`. Install agy before activating Namedrop. If you add agy later, activate Namedrop again.

### Herdr

1. Install Herdr's native agy integration:

	```sh
	herdr integration install antigravity-cli
	```

2. Install Namedrop from the experimental branch, then open setup:

	```sh
	herdr plugin install ericbust/namedrop --ref experimental
	herdr plugin pane open --plugin namedrop --entrypoint setup
	```

	Review Herdr's install preview. If you use a local link, follow the [Herdr installation guide](herdr.md#install-the-plugin) for that installation instead of installing over it.
3. Start a new `agy` session in a Herdr pane. Submit one prompt before naming it.
4. Open **Name this pane** with **Prefix**, then **Shift-I**. Give it a name such as `@agy` and keep the **agent** type.

Setup activates the current workspace. Activate each workspace where you want to use Namedrop. The [Herdr guide](herdr.md) covers shell setup, keys, and removal.

### Rex

1. Clone and build the experimental branch. The [Rex installation guide](rex.md#install-namedrop-for-rex) lists the build prerequisites.

	```sh
	git clone --branch experimental https://github.com/ericbust/namedrop.git
	cd namedrop
	sh scripts/build.sh
	```
2. From that checkout, run:

	```sh
	sh scripts/install.sh --host rex
	```

3. Follow the install report, including any `init.lua` and `rex config reload` steps. Open a new Rex pane for the `namedrop` shell command.
4. Run **Activate Namedrop** from Rex's command palette.
5. Start a new `agy` session, submit one prompt, then run **Name this pane** from the palette. Name it `@agy` with type **agent**.

The [Rex guide](rex.md) covers the palette, keys, and shared installations.

### Herdr app

1. Clone and build `experimental` with the commands in the [Rex steps above](#rex). The [Herdr app installation guide](herdr-app.md#install-namedrop) lists the build prerequisites.
2. From that checkout, run:

	```sh
	sh scripts/install.sh --host hc
	```

3. Follow the install report. In the app palette, run **Namedrop: Activate**.
4. Start a new `agy` session in an app terminal. Submit one prompt, then run **Namedrop: Name this pane**. Name it `@agy` with type **agent**.

If Rex or the app adopts an existing Herdr installation, update Herdr's Namedrop to the experimental build and activate it there first. The [Herdr app guide](herdr-app.md#use-namedrop-already-installed-in-herdr) covers adoption and shared ownership.

## Name a new agy pane

A new agy pane has no session identity until you submit its first prompt. Starting the program alone is not enough. Type anything once, then name it. You can also name the pane first and send its first prompt yourself. An incoming Namedrop message cannot establish that first session for you.

For example, submit this in agy:

```text
Say ready.
```

Then name the pane `@agy` with your host's naming action. A second prompt lets the agent see its name in the updated roster.

Namedrop supplies its collaboration policy once per conversation and the roster when it changes. `/resume`, `/clear`, and `/fork` change the conversation, and Namedrop rebinds the pane when the new conversation's hook runs. Subagent hooks are ignored; subagents do not become separately named panes.

## Send mentions and get replies

Name a Claude Code or Codex pane `@reviewer`. In agy's prompt, type:

```text
@reviewer Check the retry logic and report any bugs.
```

Namedrop routes the message and tells agy that it was sent and needs no further action. Unlike Claude Code, agy still receives the prompt. Blocking the prompt freezes agy's session, so Namedrop does not swallow it.

To send in the other direction, type this in the other agent's prompt:

```text
@agy Reply with exactly the word pong.
```

Agy receives the request through Namedrop's hook. Its final message returns to the sender. You can also ask agy in plain words to use Namedrop:

```text
Ask @reviewer to check the retry logic. Use the findings to fix any bugs.
```

Namedrop waits for the receiving pane to be ready before typing. It never types over your draft. Text you submit while agy works is queued by agy for after its current turn. Submit or clear queued text and drafts if they hold a Namedrop delivery.

## Namedrop commands in Auto mode

Leave agy's **Auto** mode on. The agent runs Namedrop commands normally inside its sandbox. Namedrop's `PreToolUse` hook checks that the tool call contains one literal Namedrop command with supported arguments. The hook runs that command outside the sandbox once, then gives agy a sandboxed command that replays its output and exit status. Agy's Auto review therefore does not prompt for these Namedrop commands.

The gate accepts the installed collaboration commands and Doctor. Other commands, shell pipelines, and combined commands get `ask` from the hook and follow agy's own permission policy. Namedrop does not approve arbitrary shell commands. If a Namedrop command reports a socket or permission error, report the error and check the installation. Do not retry it with sandbox bypass.

If the output says execution may have started and the result is unconfirmed, do not resend the operation. Inspect its message state and Doctor first.

## Doctor checks

Run `namedrop doctor` in a shell pane in the same workspace or session, or open your host's Namedrop Doctor action.

| Notice or code | Meaning and next step |
|---|---|
| First-prompt notice, or `ND-SESSION-002` | The pane has no session identity yet. Submit a first prompt, then open Doctor again. If the session is still missing after a turn, check the hooks and activate Namedrop again. In Herdr, also check the native `antigravity-cli` integration. Restart agy after repairing the install. |
| `ND-SESSION-005`, blocked | `remote-control`, an enabled `--remote-agent`, `acp`, or `agy server` runs outside the pane. Namedrop cannot bind that session. Start agy directly in the pane without those modes. Reinstalling hooks or sending more prompts does not fix the mode. `--sandbox` is local and supported. |
| `ND-SESSION-006`, info | `AGY_ENABLE_SHARED_SERVER=1` is set. The variable alone does not prove that agy attached to a server, so Namedrop permits binding. If mentions do not arrive, restart agy directly in the pane without the variable. |

[Operations and recovery](operations.md#when-something-does-not-work) lists the other Doctor checks and delivery problems.

## Known limits

These observations are current as of **2026-12-11 with agy 1.5.29**:

- The first prompt establishes the session. A name alone cannot make a fresh agy pane receive messages.
- Leading typed mentions are routed, but the prompt still reaches agy with a message-sent notice. Blocking it freezes the session.
- With `agy --sandbox`, Namedrop's hooks work. Herdr can be slow to report the pane idle. Namedrop waits for that report before typing a message, so delivery can take longer after agy finishes.
- Text submitted while agy works enters agy's queue. Namedrop waits for queued text and drafts rather than typing over them.
- Auto mode stays on. Namedrop commands pass through the gate without prompts; other commands follow agy's own permission policy.
- Remote and server modes cannot bind to a pane and have not been verified live. The shared-server variable produces an informational notice, not a binding refusal.

Channels' **Add agent** menu and skill lists do not include agy. Namedrop's own model calls, such as summaries and persona suggestions, do not run through agy. Start and name agy in a terminal pane.

Rex and Herdr app live round trips passed on 2026-12-11 with agy 1.5.29. [Compatibility](compatibility.md#antigravity-cli-beta) records the tested scope. Before returning to released Namedrop 1.14.x, follow the [Antigravity downgrade warning](operations.md#roll-back).

## Remove the integration

Namedrop writes these files under your home directory:

| Path | What Namedrop writes |
|---|---|
| `~/.gemini/config/hooks.json` | The `namedrop` entry, with `SessionStart`, `PreInvocation`, `PreToolUse`, and `Stop` hooks. Other hook entries remain. |
| `~/.gemini/config/skills/namedrop/` | The Namedrop skill, tool description, hook scripts, package ownership marker, and cleanup record. |

The current installer does not add a permission rule to `~/.gemini/antigravity-cli/settings.json`. If an earlier experimental install recorded a Namedrop-owned rule there, installation or removal cleans up that rule. It preserves unrelated settings and rules.

Finish handoffs, deactivate the spaces that use Namedrop, and exit your agent sessions before removal. Use your host's removal steps:

- [Remove Namedrop from Rex](rex.md#remove-namedrop-from-rex).
- [Remove app support](herdr-app.md#remove-app-support).
- [Uninstall in Herdr](herdr.md#uninstall).

Removing the last standalone Rex or Herdr app integration removes the shared agent packages. For agy, removal deletes the `namedrop` hook entry and the owned skill directory. It deletes `hooks.json` only if Namedrop created it and no entries remain. It also removes any recorded legacy permission rule, and deletes an empty settings file only if Namedrop created it. If cleanup fails, removal reports that it skipped Antigravity cleanup; resolve the reported conflict before retrying.

Removing one host keeps the shared packages when another host still uses them. Herdr's plugin uninstall also leaves agent integrations in place for a reinstall. To remove agy's integration after leaving Herdr, remove only the `namedrop` entry from `hooks.json` and move the skill directory to a backup after checking its `.namedrop-package.json` contains `"owner":"namedrop"`. Preserve other hooks, skills, agy settings, credentials, and Herdr's native integration. See [remaining Herdr cleanup](operations.md#remove-agent-integrations-and-shell-command) for the shell command and other packages.

## Troubleshooting

| Problem | What to do |
|---|---|
| A new pane is named but receives nothing | Submit one prompt in agy yourself. Run Doctor after the turn. Agy has no session at launch. |
| Hooks are missing | Check that agy is installed before activation. Activate Namedrop again and start a new agy session. In Herdr, run `herdr integration install antigravity-cli` too. |
| Delivery waits after a turn | Submit or clear drafts and agy's queued text. Answer any permission prompt. With `--sandbox` on Herdr, also allow time for Herdr to report idle. |
| A Namedrop command asks for permission | Check Doctor and the install report. The gate handles one supported literal command; combined commands follow agy's policy. Keep the command sandboxed. |
| The installer reports a config conflict | Read the path and reason. Namedrop refuses invalid JSON and links outside your home. Fix the conflict, activate again, and check Doctor. |

When reporting a problem, include `agy --version`, `namedrop --version`, your host version, Doctor's report, and the steps to reproduce. Remove credentials and private conversation text first.

Maintainers can use the [Antigravity testbed instructions](../testbed/README.md#antigravity-cli) and the [verification checklist](../.claude/skills/verify/SKILL.md#antigravity-cli). Those profiles are for testing, not your normal installation.
