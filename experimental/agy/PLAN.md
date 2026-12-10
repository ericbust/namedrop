# Antigravity CLI support

Goal: Namedrop supports Google's Antigravity CLI (`agy`) as a third agent beside Claude Code and Codex, on Herdr, Rex and the Herdr app, with the same naming, mentions both ways, final-message replies, Doctor checks, installer guidance and testbed coverage.

Work lands on `experimental` as `exp/agy-*` PRs labeled `no-release`.

## What the 2026-12-10 spike proved

Antigravity CLI 1.5.28 on macOS, run in an isolated `HOME` with a logging hook on every event. Scrubbed payloads are in [fixtures/](fixtures/).

- **Hooks run in the pane.** A hook is `sh -c` started by the `agy` process itself, and it inherits the pane's environment: `HERDR_PANE_ID`, `REX_BLOCK`, `HC_TERMINAL_ID`, plus `ANTIGRAVITY_CONVERSATION_ID`. `agy` has no child processes and no separate server in its default mode. The hook's `sh` leads its own process group; its parent is `agy`, which leads the pane's foreground group.
- **Hosts already report the agent.**
  - Rex: `agy` reports OSC 7501 status with `app` `antigravity` and states such as `idle`.
  - Herdr 0.9.5: built-in integration `herdr integration install antigravity-cli`. Its `SessionStart` hook reports `agent` `agy` and `agent_session_id` = `conversationId` to `pane.report_agent_session`, with `agent_session_path` = `transcriptPath`. Herdr's integration id is `agy` with aliases `antigravity` and `antigravity-cli`.
  - Herdr app: unverified; assume it relays the OSC 7501 `app` word `antigravity`.
- **Hook config.** User hooks live in `~/.gemini/config/hooks.json` as `{ "<hook-name>": { "enabled": true, "<Event>": [ {"type":"command","command":…,"timeout":…} ] } }`. A named entry `namedrop` can sit beside Herdr's own entry. Events: `SessionStart`, `PreInvocation`, `PostInvocation`, `PreToolUse` and `PostToolUse` (with `matcher`), `Stop`.
- **Payloads** (camelCase, every event): `hookEventName`, `conversationId`, `rootConversationId`, `transcriptPath` (`…/brain/<id>/.system_generated/logs/transcript_full.jsonl`), `cwd`, `workspacePaths`, `modelName`, `lastUserInput`. `PreInvocation`/`PostInvocation` add `invocationNum` (0 = first model call of a turn) and `initialNumSteps` (grows per turn: 1, then 3). `Stop` adds `terminationReason` (`NO_TOOL_CALL` for a normal end), `fullyIdle`, `continuationActive`, `executionNum`, `error`. No event carries a turn id or the last assistant message.
- **Context injection works.** `SessionStart` and `PreInvocation` returning `{"injectSteps":[{"systemMessage":{"systemMessage":"…"}}]}` reached the model; it answered with words only the injected text contained. Output is strict: unknown keys such as `additionalContext` invalidate it. `{}` is a valid no-op for these events.
- **Final reply at Stop.** At `Stop`, the transcript already holds the turn's reply: the last `PLANNER_RESPONSE` step with no `tool_calls`; its `content` is the final text.
- **Running `namedrop` from the agent.** In `auto` mode (the default for personal accounts) the agent's `run_command` runs inside a Seatbelt sandbox that refuses Unix socket connections (`Operation not permitted`), so a sandboxed `namedrop` cannot reach Herdr or Rex. The skill text and every bound command tell the agent to set `run_command`'s `BypassSandbox: true`, and a command that bypasses the sandbox prompts for approval unless something allows it. `unsandboxed(...)` rules are for business accounts only.
- **Permission rules can't tell a send from shell tricks (2026-12-10).** `permissions.allow` in `~/.gemini/antigravity-cli/settings.json` matches the command line after removing shell quotes. A `command(regex:…)` rule with a `.*` tail also approves `; x`, `$(x)` and `> f`. A plain `command(<prefix>)` rule approves quoted arguments but also `$(…)` and `> f`; only `;` prompts, and a multi-word prefix never matches single-quoted words. `agy` also remembers a cancel, so repeated similar commands prompt.
- **A `PreToolUse` hook decides instead.** With matcher `run_command`, the hook reads the command from `toolCall.args.CommandLine`. `{"decision":"allow"}` runs it with `BypassSandbox` and no prompt. `{"decision":"ask"}` applies `agy`'s normal policy: a bypassing command prompts, and a sandboxed `ls` still runs. Namedrop's gate answers `allow` only for one literal Namedrop command (installed launcher, exact `--plugin-state`, a collaboration operation, literal arguments) and `ask` for everything else. Its wrapper prints `ask` on any failure, because a hook that exits 1 with no output **fails open**: the command runs with no prompt, chains included. Report this upstream.
- **Turn identity.** Use `(conversationId, initialNumSteps)` from the turn's `PreInvocation` with `invocationNum == 0`; the `Stop` that follows closes it.

## Limits found

1. **Blocking a prompt freezes the session.** `PreInvocation` returning `{"terminationBehavior":"terminate"}` ended that turn without a model call, but the next prompt never ran (spinner kept going for 2 minutes). Namedrop therefore cannot swallow a typed leading `@mention` as it does for Claude Code. It routes the mention and then injects context telling the agent the message was sent and needs no other action. Report the freeze upstream.
2. **`SessionStart` fires at the first prompt, not at launch.** A new `agy` pane has no bound session until someone types in it. Doctor and the roster must say so plainly.
3. **`PreToolUse` returning `{}` denies the tool.** Namedrop's only tool hook is the `run_command` gate above, and it always answers `allow` or `ask`.
4. **A shared server exists behind a flag.** `agy help server` reports it disabled unless `AGY_ENABLE_SHARED_SERVER=1`. `agy remote-control`, `--remote-agent`, `--sandbox` and `agy acp` also move hooks out of the pane. Treat these like Codex's shared app-server: detect, warn in Doctor, and refuse to bind.
5. **One process, several conversations.** `/resume`, `/clear` and `/fork` change `conversationId` inside one pane. Rebind when the hook's `conversationId` differs from the bound one. Hooks also fire inside subagents; act only when `conversationId == rootConversationId`.
6. **Sign-in.** Credentials live in the macOS keychain (service `gemini`, account `antigravity`). A testbed profile must not write that item: run the profile's `agy` with `SSH_CONNECTION`/`SSH_CLIENT`/`SSH_TTY` set, which makes it use file token storage (`~/.gemini/antigravity-cli/antigravity-oauth-token`) under the profile's `HOME`.

## Screen

Idle prompt: a `>` line between two full-width `─` rules, then a footer starting `? for shortcuts` with the mode and model (`auto · Gemini 4 Neon · high`). A typed draft follows the `>`. Working shows a braille spinner with `Working…`/`Loading…`. Permission prompts read `Run this command?`, `Allow access to this URL?`, `Allow calling this tool?`. Text typed while `agy` works is queued (`▸ <text> (alt+m to send immediately)`, footer `Press up to edit queued messages`) and runs after the turn. On Rex, `agy`'s OSC 7501 status gives `idle`, `working` (with `msg`, such as `Run Shell Command Sleep`) and `done`. The empty prompt shows a faint placeholder after `>`; a draft replaces it and hides the `? for shortcuts` footer. Rex-rendered captures of each state are in [fixtures/screens/](fixtures/screens/).

## Plan

| PR | Scope |
|---|---|
| agy-1 | `AgentRuntime::Antigravity` (wire word `antigravity`; accept `agy`, `antigravity`, `antigravity-cli`). Host recognition in Herdr (`wire.rs`), Rex (`app`) and the Herdr app (`read.rs`). Every exhaustive match, the hardcoded two-runtime arrays, `store.rs` router host, `scripts/update.py` `is_codex`. No package yet: Antigravity panes are recognized, and Doctor says support is not installed. This plan and the fixtures. |
| agy-2 | Hooks and package: the `namedrop` entry in `~/.gemini/config/hooks.json` (`SessionStart`, `PreInvocation`, `Stop`), the skill under `~/.gemini/config/skills/namedrop/`, wrappers that set `NAMEDROP_HOOK_RUNTIME=antigravity`, the payload adapter (session bind, roster and delivery context via `injectSteps`, turn identity, Stop settle from the transcript), install, inspection, removal, guidance. |
| agy-3 | Delivery: prompt-box reader and fixtures, busy and permission detection, transcript usage (`context_tokens`), typed-mention handling per limit 1. |
| agy-4 | Doctor (shared server and remote modes, unbound-until-first-prompt, package health), testbed (`agy` pane spec, isolated `HOME` with file token storage, first-run screens, transcript parser), `/verify` skill, docs. |
| later | Namedrop's own model calls through `agy -p` (optional). |
