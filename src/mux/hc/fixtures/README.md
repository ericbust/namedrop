# hc fixtures

Recorded 2026-12-04 from a scratch herdr-core **0.1.23** (and Herdr app **0.1.20** for `app*`) on macOS arm64, with real Claude Code 2.1.337 and Codex CLI 0.169.0. Recorder: `experimental/hc/spike/probe.py record <scenario> --out src/mux/hc/fixtures`. Findings: `experimental/hc/research/spike.md`.

## Format
JSONL, one object per line: `{"t": ms since the scenario started, "dir": "send" | "recv" | "event" | "note", "conn": connection name, "msg": …}`.
- `send`/`recv`: JSON-RPC 2.0 request and reply, plain (unframed) mode, one message per line on the socket. Errors keep `error.data.kind` (stable) and `message`/`data.hint` (prose; never parse).
- `event`: what an `events.subscribe` connection received after its reply: `{"method": "event", "params": {seq, type, terminal?, data}}`, `{"method": "heartbeat", "params": {seq}}` every 15 s, `{"method": "missed", "params": {seq, terminals}}`.
- `note`: what the probe did or saw (screen text from `terminal.read`, `herdr-app` command replies, timings).
- `conn`: `api` (requests), `events`/`events2`/`docs-only`/`slow` (subscribers), `api2` (after a core restart).

Scrubbed: the real home is `$HOME`, the scratch root `$ND_HC_ROOT`, the core's host name `host`. Label values made of one repeated character are shortened to `<N x>`. Terminal addresses (`t7`, `t1b`) and app ids (`sp…`, `tb…`, `p…`) are as recorded; treat them as opaque strings.

## Scenarios
| File | What it shows |
|---|---|
| `identity.jsonl` | `hello` and `server.status` (core id), a terminal's environment (`HC_TERMINAL_ID`, `HC_TERMINAL_SOCKET`, `HC_SCOPE`, `HC_SESSION`, `HC_SOCKET`, `TERM*`), `terminal.get` by address and by name, `not_found` error. |
| `labels.jsonl` | `terminal.label` set and remove (`key=""`), values up to 4 MiB accepted, keys with spaces and values with newlines accepted, `labels` events carry the whole map, `terminal.list {labels}` filter. |
| `events.jsonl` | Unfiltered subscriber: `created`, `labels`, `title`, `foreground`, `finished` (exit 3), `removed` (`terminal.rm`); a kept terminal killed by signal: `lost` then `restarted` (new `/bin/zsh -l`); `doc.set` / `conflict` error; `doc` events, and a `docs` + label-filtered subscriber. |
| `send_shell.jsonl` | `terminal.send` into `cat` (no 7501): reply `{status: null, turn: 0, started: null}`; `if: "idle"` → `status_mismatch` "silent"; `not_found`; `finished`. |
| `claude.jsonl` | Claude Code under hc: boot send `if: idle` → `status_mismatch` (silent); `idle → working → done`, `turn` events; `if: idle` against `done` and `working` → `status_mismatch`; plain sends; a plain send while working (queued by Claude, one turn); multi-line prompt as one prompt; `terminal.keys` draft merged with the send; permission dialog `blocked/permission` with `msg`; `blocked` error for `if` and plain sends; question dialog `blocked/question`; Esc → `idle`; `terminal.interrupt` → `stopped`; kill. |
| `codex.jsonl` | The same for Codex: boot send waits for the first report and goes in; `done` then `idle` on its own; permission dialog `blocked/permission` without `msg`; `terminal.interrupt` → `still_working`. Many `title` events (spinner). |
| `draft.jsonl` | A person's draft typed through an attached client (`hc attach` in a pty) holds a send for `draft_wait` (60 s) and the text lands after the draft; a draft cleared with ctrl+u lets the send go in 0.2 s. |
| `child.jsonl` | Helpers started by the hc CLI from inside a Claude terminal: default parent → hc types `<hc>t17 … exited …</hc>` into Claude (it starts a turn); `--no-parent` → no note, survives the agent; default-parent long-lived child dies with the agent. |
| `restart.jsonl` | `server.restart` with a subscriber: its connection just closes (no final event); same core id, same address and pid; new subscription starts at `seq` 0. |
| `missed.jsonl` | A subscriber that stops reading during a title flood gets one `missed {seq, terminals}` snapshot (first one recorded in full). |
| `app.jsonl` | Scratch Herdr app: `space.new`/`tab.new` replies, `herdr.space`/`herdr.tab`/`herdr.seen`/`where` labels, `doc.get herdr-app` layout doc, tab rename (`where` only), park (`herdr.space`/`herdr.tab` removed, keep false) and keep-as-tab (new `herdr.tab`), peek, mod command while hidden (error) and shown (toast), `space.close` → `finished`/`killed`. |
| `app_close.jsonl` | Unfiltered subscriber while the app makes a space, two tabs and a split, then `tab.close` (doc event, then `finished` per terminal) and `space.close`. |

## Lane D investigation

Recorded 2026-12-06 with the same core/app versions, using `claude-personal`.
- `d_done.jsonl` records idle submission, persistent done across get/read/timer, and seen-label acknowledgement. Its early app keep/focus attempts failed because that first scratch window had exited; successful app operations are in `d_ack.jsonl`.
- `d_ack.jsonl` records successful app keep/focus, Esc/Ctrl+U/interrupt, and rejected idle sends while still done.
- `d_viewed.jsonl` records the core after Welcome was dismissed and the real agent pane was visibly open. The app displays Idle and the seen label advances; the core still reports done and refuses if:idle.
- `d_schema.jsonl` records invalid_params for if:done and if:idle|done.

The decision and final acceptance results are in `experimental/hc/lanes/d-live.md`.
- `d_delivery.jsonl` records the final real-adapter acceptance run. Idle input arrived once with an ambiguous acknowledgement, done input was not typed, and an agent prompt after `/exit` was never typed into the shell. The harness exits 1 for the unresolved done-delivery requirement.

## Lane R observer regression

`observe.jsonl` records the raw first DATA paint from `terminal.attach` with
`observe:true, history:0` on a scratch core 0.1.23. A shell printed a dim Codex
placeholder and a footer at 120 columns by 40 rows. No real agent ran. The paint
preserves SGR intensity, unlike `terminal.read`, and ends with the core's
`CSI ?9001l` marker. `paint/tests.rs` checks the recording and every partial
prefix; `tests/hc_dispatch.rs` checks Codex done/idle dispatch and draft holds
through a fake framed RPC peer.

## Lane R keyboard-control regression

`composers.json` contains eight shell replays recorded on scratch core 0.1.23.
The composer excerpts come from the existing Herdr ANSI fixtures for Claude
2.1.322 and Codex 0.167.0. Each synthetic variant is labeled. The shell enables
ModifyOtherKeys as the saved Claude 2.1.337 snapshot does. These are not live
Claude or Codex idle captures. The cases cover empty boxes, dim hints, typed
placeholder text, and typed drafts followed by dim hints in both programs.
Each observer requests 80x24 while the terminal stays 120x40 before attach,
in the attach reply, and after detach.

`claude-shutdown.json` reconstructs a core paint from the stopped evidence
snapshot in `/private/tmp/ndhd-uvlqiugg`. It retains the shutdown SIGHUP warning
in the composer and must not be treated as an idle fixture. Its `reference_ansi`
uses Herdr's styled formatter options. Core paint includes `CSI >4;2m` to
restore ModifyOtherKeys; Herdr's styled selection excludes keyboard extras.
The decoder skips that nonvisual control while retaining visual SGR.

`paint/tests.rs` compares the replayed cells, faint attributes, and reverse
attributes with the Herdr reference through the actual draft parser's cell
reader. `tests/hc_dispatch.rs` checks dispatch or holds for every replay in
idle and done, plus malformed paints and the round-4 Codex cases.

Capture a real idle composer on an already running scratch core with
`experimental/hc/spike/capture_composer.py --root <scratch-root> --terminal tX
--agent claude-code --out <capture.json>` (or `--agent codex`). The probe never
starts a program or core and checks that observer attach preserves dimensions.
Real idle-agent captures and the full delivery acceptance run remain with the
coordinator; commands and limits are in `BLOCKED.md`.

## Lane R decoder tolerance

The round-6 decoder tests preserve the round-5 recordings and exercise the
formatter's explicit control list. Keyboard, mouse, focus, cursor-shape,
protection, palette, title, directory, and hyperlink controls retain cell text
and intensity. Insert mode permits formatter appends and its final-cell
reprint; an insertion that would shift existing cells holds the read. Newline
mode resets the column on LF. Unknown modes and OSC commands fail closed.

Scroll margins and charset restoration are accepted after cell content. Later
text or line erasure that depends on these unmodeled settings fails closed.
Origin mode, disabled autowrap, grapheme mode, and cursor restoration also hold
if later text depends on them. DECSTR resets this restriction when the core
paints its alternate screen. These are compatibility limits, including a
pending-wrap reprint after restored margins.

`tests/hc_dispatch.rs` exercises Claude and Codex bindings in idle and done,
including normal-intensity drafts, dim hints, and OSC strings containing an
ESC immediately before BEL. Refused framing and a never-finished first paint
hold without any send or delivery attempt within a bounded observation call.
Kind 7 is explicitly refused before reading its payload; the 8 MiB adapter
limit governs observer frames.

These new protocol tests use synthetic controls and existing recordings.
Genuine live Claude and Codex paints for empty, hinted, and typed composers
are still missing; shell replays do not satisfy that evidence requirement.
