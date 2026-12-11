# Compatibility

## Platforms

| Platform | Status |
|---|---|
| macOS on Apple silicon | Supported. Tested with real agents on 2026-12-09. |
| Linux x86_64 (glibc) | Supported. Tested with real agents on 2026-11-08. |
| Linux aarch64 (glibc) | Builds and passes CI, but hasn't been tested by hand yet. |

Nobody has tried musl (Alpine), NixOS or other Linux setups.

## Requirements

- Herdr 0.7.5 or newer. Namedrop needs `agent prompt` and `agent send-keys`, which 0.7.4 doesn't have.
- Codex, Claude Code, or [Antigravity CLI (beta)](#antigravity-cli-beta), and Python 3.9 or newer on `PATH`.
- Rust 1.97 or newer to build from source. The prebuilt archive doesn't need Rust.
- On Linux with Codex, agent-status summaries and persona suggestions also need Landlock and the official static Codex binary. `namedrop doctor` tells you what's missing.

## What has been tested

- **macOS, 2026-09-10**, built from source: Herdr 0.8.2, Codex 0.142.2 with gpt-5.5, and Claude Code 2.1.268 with Opus 5. Mentions went both ways between Claude and Codex, and each reply arrived once. Also covered: replacing an agent session, a recipient waiting at an approval prompt, a terminal recipient returning output and an exit code, and installing from GitHub.
- **Personas**, on macOS 26.5 with Herdr 0.9.1, Codex 0.155.1 and Claude Code 2.1.278: both hosts received the persona list in their model requests.
- **Linux x86_64, 2026-09-26**, on the maintainer's laptop.
- **Linux x86_64 (Omarchy), 2026-10-24**, Namedrop 1.2.0 from ericbust/namedrop at main, commit bc70992: Herdr 0.9.1, Codex 0.162.1 with gpt-6.1-sol, and Claude Code 2.1.296 with claude-opus-5-5. Codex's shared app-server warning appeared and cleared after its fix. Mentions went both ways between Claude and Codex, and each reply arrived once. @shell ran a command for Claude.
- **Linux x86_64 (Omarchy), 2026-10-26**, Namedrop 1.4.0 from the release branch: Herdr 0.9.1, Codex 0.164.0 with gpt-6-sol, and Claude Code 2.1.310 with claude-opus-5-5. Codex's shared app-server warning appeared and cleared after its fix, and a second run used `--no-daemon`. Mentions went both ways between Claude and Codex, and each reply arrived once. @shell ran a command for Claude. Mentions to a second workspace, including `#all`, arrived there and their replies came back. A 1.3.3 installation with saved messages upgraded in place: its state moved from schema 5 to 6 and kept every message, and 1.3.3 then refused the migrated state.
- **Linux x86_64 (Omarchy), 2026-10-28**, Namedrop 1.4.2 from the `chore/remove-dashboard` branch, tested at commit c07f928 before the version bump: Herdr 0.9.1, Codex 0.164.0 with gpt-6-sol, and Claude Code 2.1.310 with claude-opus-5-5. Codex's shared app-server warning appeared and cleared after its fix. Mentions went both ways between Claude and Codex, and each reply arrived once. @shell ran a command for Claude.
- **Linux x86_64 (Omarchy), 2026-11-07**, Namedrop 1.6.0 from the `feat/message-efficiency` branch at commit 7d0aa09: Herdr 0.9.1, Codex 0.167.0 with gpt-6-sol, and Claude Code 2.1.319 with claude-opus-5-5. Codex's shared app-server warning appeared and cleared after its fix. Mentions went both ways between Claude and Codex, and each reply arrived once. @shell ran a command for Claude.
- **Linux x86_64 (Omarchy), 2026-11-09**, Namedrop 1.7.0 from the `feat/pointer-prompts` branch on top of 1.6.5, at commit 13d91ae: Herdr 0.9.1, Codex 0.167.0 with gpt-6-sol, and Claude Code 2.1.319 with claude-opus-5-5. Codex's shared app-server warning appeared and cleared after its fix. Mentions went both ways between Claude and Codex as pointer prompts, each settled by the agent's final message with no settle command, and each reply arrived once. @shell ran a command for Claude. Channels posts, a thread reply, direct messages and posts naming another agent reached both agents, the named agent's answer arriving inside the pointer, and a Codex session with no prompt hook read its details through `delivery inbox`. The daily-use lane at commit 217c60a passed 13 of 14 checks; the held-turn check was inconclusive because the Claude helper answered before Codex's turn ended. A 1.6.5 profile, at commit 1bd27f9, upgraded live with both agents left running; Codex sessions started before the update lost their hooks, as with any plugin change.
- **macOS 26.5 on Apple silicon, 2026-11-16**, Namedrop 1.12.0 from the `exp/merge-main` branch, tested at commit ab7f9cf before the version bump: Herdr 0.9.5, Codex 0.163.0 with gpt-6-sol, and Claude Code 2.1.325 with claude-sonnet-5-5. Codex's shared app-server warning appeared and cleared after its fix. Mentions went both ways between Claude and Codex, and each reply arrived once. @shell ran a command for Claude. The same run passed with Herdr as the program of a pane of Rex preview.19. The daily-use lane passed 13 of 14 checks. In the held-turn check, Claude held its turn and then answered, but the answer never reached the person's thread and nothing warned. The same check failed the same way on `experimental` before the merge of 1.11.1. A run of `main` at 1.11.1, commit eb5b502, also lost the answer with no warning, and then that run's connection to Channels failed. 1.12.0 fixes this. With the fix, at commit c95fbb5 of the `exp/held-turn` branch, the daily-use lane passed all 14 checks on the same versions. In the held-turn check, Claude and Codex each held a turn on the other, posted nothing during the hold, and then answered once in the person's thread, with no warning.
- **macOS 26.5 on Apple silicon, 2026-11-17**, Namedrop 1.12.0 from the `release/1.12.0` branch at commit 1edf94b: Herdr 0.9.5, Codex 0.169.0 with gpt-6-sol, and Claude Code 2.1.327 with claude-sonnet-5-5. Codex's shared app-server warning appeared and cleared after its fix. Mentions went both ways between Claude and Codex, and each reply arrived once. @shell ran a command for Claude. A 1.11.1 profile upgraded live to the same commit with both agents left running. Claude settled the delivery it had open during the update, and it answered a fresh message. The Codex session from before the update lost its hooks and showed `Hook failed`, as the 1.12.0 upgrade notes describe, so it needs a restart. A new Codex session showed the hook review and answered.
- **macOS 27.2.1 on Apple silicon, 2026-12-01**, Namedrop 1.12.0 from the `release/1.12.0` branch at commit 8164133: Herdr 0.9.5, Codex 0.169.0 with gpt-6-sol, and Claude Code 2.1.333 with claude-sonnet-5-5. Codex's shared app-server warning appeared and cleared after its fix, and a second run used `--no-daemon`. Mentions went both ways between Claude and Codex, and each reply arrived once. @shell ran a command for Claude. The daily-use lane passed all 14 checks: Channels questions came back as ordinary replies, tracked work ran through continuation and a nudge to one shown report, held turns answered once in the same thread, compacted and resumed sessions settled their open deliveries, and cross-workspace mentions and reminders arrived. Mentions typed into each agent's prompt and the update notice worked. After Claude Code was restarted in the same pane, a reply to a mention typed into Claude's prompt stayed queued until the prompt box was cleared.
- **macOS 27.2.1 on Apple silicon, 2026-12-09**, Namedrop 1.14.0 from the `experimental` branch at commit 9e00adf: Herdr 0.9.5, Codex 0.175.0 with gpt-6-sol, and Claude Code 2.1.340 with claude-sonnet-5-5. Codex's shared app-server warning appeared and cleared after its fix. Mentions went both ways between Claude and Codex, and each reply arrived once. @shell ran a command for Claude. The typed-mention, cross-workspace and update-notice probes passed, and the final-message probe passed 7 of 8 cases, with the eighth passing twice when rerun alone.

Herdr 0.7.5 was only checked for loading the plugin and parsing commands. The full runs above used 0.8.2, 0.9.1 and 0.9.5.

## Antigravity CLI (beta)

Antigravity CLI support is beta and under active development. It requires a Namedrop build from `experimental`; released 1.14.x does not include it. See [Run Namedrop with Antigravity CLI](antigravity.md) for setup and limits, and [Roll back](operations.md#roll-back) before returning to 1.14.x.

| Agent | Host | Date | Evidence |
|---|---|---|---|
| Antigravity CLI 1.5.28 | Herdr 0.9.5 and Rex | 2026-12-10 | macOS spike checks verified hooks in the pane, context injection, final text at Stop, and Rex agent status. This was not a full Namedrop round trip. |
| Antigravity CLI 1.5.29 | Herdr 0.9.5 | 2026-12-11 | Live mentions to Claude Code and back passed. The first prompt established the agy session. A separate `--sandbox` check verified that hooks ran in the pane and supplied policy and roster. Herdr was slow to report idle. |
| Antigravity CLI 1.5.29 | Rex (beta) | 2026-12-11 | Live round trips between agy and Claude Code passed in both directions. |
| Antigravity CLI 1.5.29 | Herdr app (beta) | 2026-12-11 | Live round trips passed. |

These checks ran on macOS on Apple silicon. Agy support has not been tested live on Linux. The policy arrives once per conversation and the roster when it changes. Leading typed mentions are routed, but the prompt still reaches agy with a message-sent notice. Auto mode stays on; Namedrop commands run through the command gate without permission prompts. Other commands follow agy's own permission policy.

`agy --sandbox` is supported. `remote-control`, `--remote-agent`, `acp`, and `agy server` cannot bind to a pane and have not been verified live. `AGY_ENABLE_SHARED_SERVER=1` alone produces informational `ND-SESSION-006` and permits binding. See [Doctor checks](antigravity.md#doctor-checks).

Maintainers use the [Antigravity testbed instructions](../testbed/README.md#antigravity-cli) and [verification checklist](../.claude/skills/verify/SKILL.md#antigravity-cli).

## Codex 0.162 and later: the shared app-server

Codex runs its sessions through its shared app-server, so Herdr cannot tell which pane each Codex session is in.

Since version 0.162, Codex starts one background app-server for each Codex home (CODEX_HOME) and runs every session's hooks inside it. That server keeps the environment of wherever it was first started, not of the pane you type in. Herdr then files a Codex session under the wrong pane or under none: mentions to that agent stay queued, a second Codex pane's session can be filed under the first, and Namedrop's own Codex hooks go silent. Submitting another prompt or reinstalling the Herdr integration does not help. The server also updates and restarts itself, which can close an open Codex window the next time it saves a setting.

The fix turns the shared app-server off, so each Codex runs inside its own pane, where Herdr can see it. While it is off, the `codex agents` session browser and Codex remote control are unavailable. Namedrop never changes Codex settings: run the steps yourself, or let the agent in the pane run them once you approve.

```sh
codex features disable daemon_auto_start
codex app-server daemon stop
```

Then restart Codex in each of its Herdr panes. The stop is needed because a running server keeps taking new sessions even with the setting off. It disconnects every open Codex window that uses it, including the one whose agent ran these steps for you; relaunch those windows. Run the commands with the same `CODEX_HOME` as the Codex sessions in your panes.

To fix one session only, leave the setting on and start that Codex with `codex --no-daemon`. To undo the fix and turn the shared app-server back on, run `codex features enable daemon_auto_start`.

Namedrop reports this as ND-SESSION-003 in `namedrop doctor`, when you name a Codex pane, during activation, and at the start of an affected Codex session.

## Rex (beta)

Rex support is beta and under active development. Namedrop 1.12.0 is the first release that includes it. Rex Server is itself a preview, so a new Rex preview can change behavior that Namedrop relies on. The table below lists the Rex builds that Namedrop supports, and [What has been tested on Rex](#what-has-been-tested-on-rex) records what each was tested with. On Rex, Namedrop does not need Herdr, and `sh scripts/install.sh` from the release archive installs it. See [Run Namedrop on Rex](rex.md).

Namedrop speaks Rex's control protocol, `rex.control.v1`, at API revisions 12, 13 and 14. It offers revisions 12 to 14, and the server answers with the highest revision that both support. Namedrop refuses any other answer with `the server's welcome is not one for rex.control.v1 revisions 12 to 14`. `rex version` prints a server's revision and the range it supports.

| Rex | API revision | Status |
|---|---|---|
| `0.1.0-preview.14`, commit `7e460d0` | 12, supports 0 to 12 | Supported, at revision 12. The spike and the adapter's design probes ran on it |
| `0.1.0-preview.18`, commit `baf79e0` | 13, supports 0 to 13 | Supported, at revision 13. The installer, the palette actions, both install orders, and agents were tested on it through pre-release round B, and the relay to a Linux host in the remote-host lab. Round C did not run on preview.18 |
| `0.1.0-preview.19`, commit `ad5a836` | 14, supports 0 to 14 | Supported, at revision 14. Tested as preview.18 was, except that the remote-host lab ran it only as B. Also tested with Herdr inside Rex, and in pre-release round C |
| `0.1.0-preview.23`, commit `c67cc2d` | 19, supports 0 to 19 | Supported, at revision 14. The installer, the palette actions, the Rex app's own palette and keys, and agents were tested on it. It sets no `REX_SESSION` in a pane, and it writes a blank run that has a background as an erase before the move. Earlier builds of 1.12.0 could not bind an agent or read Codex's screen on it |

Rex has been tested with real agents only on macOS on Apple silicon. A Linux Rex server was tested only as the receiving machine in the remote-host lab, in a Docker container, with no real agent. The testbed's Rex lanes use the `rex` that the testbed finds, and their logs do not record its version, except where an entry below names it.

### What has been tested on Rex

- **Rex preview.14, 2026-11-11 to 2026-11-13**, in scratch Rex servers: Claude Code 2.1.322 and 2.1.323 on Haiku, and Codex 0.163.0 with and without `--no-daemon`. A prompt pasted into a block arrived as one draft and submitted in both agents, and both agents reported their status to Rex with no integration installed.
- **The adapter and the bridge**, on the testbed's Rex lane. Claude Code on Opus 5.5 and Codex `--no-daemon` were named through the CLI in one session. A mention typed in Claude Code reached Codex, and Codex's answer came back, with no manual command. A closed named block lost its name within a second. A mention queued to a working Codex was delivered a second after Codex reported `idle`. After a server restart, the mail in flight to both replaced agents was held, and a new Claude Code in the same block bound and was named again.
- **The relay**, with two scratch Rex servers on one Mac standing in for two machines. Claude Code on Haiku 5.5 on A mentioned Codex `--no-daemon` on B, and a four-message conversation went back and forth. A retried send was accepted once. With B's bridge stopped, A kept the message until the bridge started again. A refused to type into B's blocks through a forwarded socket. Later checks without a model, up to commit `7c89d9a`, covered `relay/allow-terminals`, the Automatic Reply Limit pausing a relayed thread and holding its replies until `thread continue`, and B and A on different relay builds.
- **Rex preview.14 and preview.18, 2026-11-14**, Namedrop at commit `329c278b`, which offers only revision 12, in scratch Rex servers, without agents. Both servers answered with revision 12. On both, Doctor reported `ND-SETUP-001`, `activate` succeeded, and a terminal block was named.
- **Rex preview.14 and preview.18, 2026-11-14**, Namedrop at commit `a08c40b6`, which offers revisions 12 to 13, in scratch Rex servers, without agents. Rex preview.14 answered with revision 12, and preview.18 answered with revision 13. On both, the four live tests that need no fixture passed, Doctor reported only `ND-SETUP-001`, `activate` succeeded, and a terminal block was named.
- **Rex preview.14, preview.18 and preview.19, 2026-11-14**, Namedrop at commit `02fa5127`, which offers revisions 12 to 14, in scratch Rex servers. The servers answered with revisions 12, 13 and 14. On each, the four live tests passed, Doctor reported only `ND-SETUP-001`, `activate` succeeded, a terminal block was named, and a root status set and cleared after attachment reached the bridge. The testbed's Herdr-inside-Rex lane passed with preview.19. On every build, Rex sometimes sends no startup events for a new session's first block; activation reads the block itself, so nothing is lost. See [Control API revisions](https://github.com/ericbust/namedrop/blob/main/experimental/rex/ADAPTER.md#control-api-revisions).
- **The installer and the palette actions, 2026-11-15**, Namedrop 1.7.9 at commit `a117053e`, on Rex preview.18 and preview.19. The testbed's Rex lane installed the build's release archive with `sh scripts/install.sh --yes`, with no `herdr` on its `PATH`. The server listed the eleven Namedrop actions. `rex do --origin palette namedrop_activate` opened the tour in one floating layer, and `namedrop_name` named Claude Code and Codex from the names typed into each layer. A mention each way between them got its reply back. All 17 checks passed on both builds.
- **Install orders and removal**, on preview.18 at commit `164d7daf` and on preview.19 at commit `35a7abaf`, with real Herdr 0.9.5, Codex 0.163.0 on gpt-6-sol, and Claude Code. With Herdr first, `install.sh` adopted Herdr's install. Beside Namedrop 1.11.1, it refused and changed no file, and adopted after Herdr updated. With Rex first, Herdr's activation took over the Rex install, the old runtime refused, and Doctor's `ND-INSTALL-001` counted the agents from before the move. `install --remove` after each order restored `init.lua` byte for byte. A Codex on a second Rex server, named with `rex do --origin palette namedrop_name`, answered a mention relayed through `rex hosts`. All 92 checks of the five scenarios passed.
- **The remote-host lab, 2026-11-15**, at commit `49c29139`: a scratch macOS Rex server on preview.18 as A, and as B a Debian trixie container on the same Mac, with Superlogical's apt Rex package, reached over `ssh://`. B ran preview.18, and preview.19 in an earlier run with fewer checks. No model ran. The lab showed these:
	- `rex hosts check` reached B, and Rex identified A as B's own user, a local peer.
	- B accepted a message once, and refused unknown, ambiguous, and terminal names with the reasons in [What a sender sees when a relayed message fails](rex-reference.md#what-a-sender-sees-when-a-relayed-message-fails).
	- With `relay/allow-terminals`, a terminal on B ran a relayed command once, and its reply reached A at A's next collect.
	- While B was away in four ways, A kept the message, Rex never answered `not_found`, and B ran the message once after it came back.
	- A retry after a timeout was accepted once.
	- B refused an anonymous `http://` caller, and A refused a second label for B's server.
	- Namedrop's Linux process reads passed on B, and a Codex stand-in bound in a pane on B.
	- Replacing B's executable under a running bridge made B answer every relayed message with a retry until the bridge restarted.
- **Pre-release round C, 2026-11-16**, at commit `376b99c7` on round C's branch, on Rex preview.14 and preview.19 only. No preview.18 build was left on the test machine, because the Rex app had updated itself to preview.19. The scripted install, runtime, and update lanes passed on both. All five install-order scenarios passed with real Codex and Claude Code, including adoption of a Herdr install that Herdr lists and a relayed mention to Codex on a second Rex server. A mention each way between Claude Code and Codex got its reply back. The testbed's Herdr-inside-Rex lane passed 10 of 10 on preview.19.
- **Rex preview.23, 2026-11-24 and 2026-11-25.** In a new macOS account, an operator installed Namedrop 1.12.0 at commit `7fab0cdb` from its release archive into the Rex app's own server. The app's palette listed the eleven Namedrop actions. Activate Namedrop and Name this pane ran from the palette, and the Name this pane, Manage, Agent status and tour keys opened their screens. Doctor confirmed the module. Agents got no session identity, so a mention from Claude Code to Codex was not delivered, and `namedrop doctor` run in a Rex shell failed with `failed to run herdr`. Doctor after Pause Namedrop did not show `ND-SPACE-001`. The testbed's Rex lane showed the binding failure at commit `6d032c2a`: Claude Code's block was named but never bound. At commit `f66ff105` both agents bound, and Namedrop could not read Codex's screen. At commit `75bd0a6e`, with both fixes for preview.23, the lane's step 6 check passed all 17 checks with Claude Code 2.1.332 and Codex 0.169.0, and a mention each way got its reply back. On the lane at that commit, `namedrop address list` and `namedrop doctor` in a shell block read the Rex session with no flags, and Pause Namedrop from the palette added `ND-SPACE-001` and Resume cleared it. On 2026-11-25 the operator reran the agent part and Pause in the same account with the fixed build at commit `ad37eb58`, through a script that ran the actions with `rex do --origin palette`, and all 21 checks passed: `namedrop doctor` and `address list` read the Rex session from a Rex shell with no flags, Pause showed `ND-SPACE-001` and Resume cleared it, Claude Code 2.1.332 and Codex 0.172.0 `--no-daemon` were named and bound to their agent sessions, a mention each way got its reply back within 5 seconds, and `install --remove` removed Namedrop. Pause from the app's own palette was not retried. Doctor wrongly reported `ND-SESSION-003` for the Codex block while a shared app-server was running, because Codex ran as the block's own program with no shell. 1.12.0 fixes that. Rex preview.14, preview.18 and preview.19 were not run again after the fixes, because no build of them was left on the test machine.

These have not been tested on Rex:

- TLS to a remote Rex server, such as through Tailscale, and the Tailscale principal and device name that B shows for A.
- A real Linux host, and a server that `rex server install ssh://` set up.
- Mac to Mac across a network.
- A real Claude Code or Codex on a Linux B, or on a B on another machine.
- sshd's per-source penalties on a real B, which can refuse A for a while after a dropped connection.
- An update of Namedrop on B while B's bridge runs.
- The Rex app's own command palette and keys on Rex builds other than preview.23.
- With real agents: `#label` and `#all` mentions to another Rex session, groups, reminders, tracked coordination, pinned context and freshness checks, and the content of Agent status.
- A restart of the Rex app, as opposed to its server.
- Windows, which is out of scope.

### Herdr inside Rex

You can run Herdr as the program of a Rex block and use Namedrop in Herdr's panes as usual. Herdr's panes inherit the block's `REX_*` variables, so Namedrop chooses between the two. It uses the terminal host whose server is the nearest ancestor of the process. For a Herdr pane, that is Herdr. When Namedrop is in doubt about Herdr, it uses Herdr.

Tested on macOS on 2026-11-14 at commit `3c18cb9`: Herdr 0.9.5 as the program of a block of a scratch Rex server, Codex 0.163.0 with gpt-6-sol, and Claude Code 2.1.325 with claude-sonnet-5-5. The testbed checklist passed 10 of 10, and Namedrop never connected to the Rex server as a client.

## Not tested

- The archives aren't signed or notarized, and nobody has checked how macOS treats a downloaded one.
- Unattended use. Your agent's permission settings can still ask you to approve a command.
- The 2026-09-10 macOS run came before guided updates, tracked coordination and personas. The 2026-11-16 run covered a tracked handoff, and the personas entry covers personas. Automated tests cover guided updates with stand-in agents, not real ones.

## Herdr app (beta)

Herdr app support is beta and under active development. Namedrop 1.14.0 is the first release that includes it. Maintainers can reproduce the checks below with the isolated [testbed hc lane](../testbed/README.md#the-herdr-app-lane).

| Host | Version floor | Evidence |
|---|---|---|
| Herdr app with local herdr-core | Core 0.1.23 or newer; app 0.1.20 or newer | Tested with herdr-core 0.1.23 and Herdr app 0.1.20 on macOS on Apple silicon, with Claude Code 2.1.337, 2.1.340 and 2.1.341, and with Codex 0.169.0 and 0.175.0, via `testbed/testbed hc test` (lane F) and `tests/hc_delivery.py`. Socket/version and app API fixtures: `src/mux/hc/fixtures/`. Installer and Doctor live evidence: `experimental/hc/lanes/c-live.md`. Remote machines are unsupported. |

Namedrop 1.14.0, `testbed/testbed hc test` on 2026-12-07, PASS on every check: archive install and Doctor with no Herdr app issue, naming, a mention each way between Claude Code and Codex delivered and replied once with no retries, all five popup screens opened and removed, an empty backlog, and no writes to the person's own Herdr, Herdr app, Rex or agent files.

Namedrop 1.14.0 with screens as centered dialogs, `testbed/testbed hc test` on 2026-12-08 at commit `9e6651f`, with Claude Code 2.1.340 and Codex 0.169.0. These steps passed: archive install and Doctor with no Herdr app issue, naming, a mention each way delivered and replied once with no retries, and a typed mention. All five screens opened one after another as dialogs of 85 columns by 28 rows (the lane accepts 80 to 100 by 24 to 40), and each was held 10 seconds and closed with Escape. Pause and Resume took effect, Activate's Doctor screen closed, and the backlog was empty. The lane reported FAIL because its safety check found that `~/.config/herdr-app/telemetry/today.json` changed during the run. The lane cannot tell who wrote a protected file. The maintainer's own Herdr app was open and writes that file, and the lane's app wrote its telemetry under its scratch home, so the change is attributed to the maintainer's app. This run therefore does not repeat the 2026-12-07 result of no writes to the person's own files. The later popup lock fix (`5f91c85`) is covered by unit tests only.

Namedrop 1.14.0 from the `experimental` branch, `testbed/testbed hc test` on 2026-12-10 at commit `06ee204`, with Claude Code 2.1.341 and Codex 0.175.0 on herdr-core 0.1.23 and Herdr app 0.1.20. Every step except the safety check passed: archive install and Doctor with no Herdr app issue, naming, a mention each way delivered and replied once with no retries, and a typed mention. All five screens opened as dialogs and closed with Escape. Pause and Resume took effect, Activate's Doctor screen closed, and the backlog was empty. The links in the scratch home pointed only to lane paths, the pinned agent executables and Codex's `auth.json`. The maintainer's Herdr app was closed, and no file under `~/.config/herdr-app` changed. The lane reported FAIL because its safety check found that the `~/.local/bin` directory changed during the run. Only the directory's modification time changed. No entry was added, removed or changed, and the Claude Code and Codex links kept their targets. The lane cannot tell who wrote a protected path. The time changed about two seconds after the maintainer started an unrelated program from that directory. That program had replaced its own executable shortly before the lane saved its baseline, and the lane does not refer to it. The change is attributed to that program, but this is not proven. This run therefore does not repeat the 2026-12-07 result of no writes to the person's own files.

Earlier cores copy the starter's environment into terminals. Update with `hc update` before using Namedrop. See [Run Namedrop on Herdr app](herdr-app.md).

Herdr, Rex, and Herdr app can share Herdr's Namedrop runtime. Herdr app adoption requires a Herdr activation that publishes the app launcher source and a runtime reporting `hc_ui: 1` in `--capabilities`. Scratch-host regression tests in `tests/hc_coexist.py` cover adoption, update repair, and removal with the installed binary. The live agent checks above ran on a standalone install; adoption of Herdr's install is covered by those scratch-host tests.
