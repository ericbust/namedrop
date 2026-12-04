# hc live spike (phase 1): findings

Date 2026-12-04. Scratch core and app only; the person's core, app, Herdr and Rex were not touched. Fixtures: `src/mux/hc/fixtures/` (README there). Tools: `experimental/hc/spike/{hcx,probe.py}`. New core schema: `research/hc-0.1.23.openrpc.json`.

## Versions
- herdr-core **0.1.23** (`releases.herdr.dev/core/0.1.23/herdr-core-macos-aarch64.tar.gz`, sha256 `42627cb9…3d76d09` matches `core/latest.json`), Developer ID signed (`dev.herdr.core`, team 2W9652Q7QR).
- Herdr app **0.1.20** (`app/0.1.20/herdr-app-macos-aarch64.tar.gz`, sha256 `1b674dec…e7cfb` matches `app/latest.json`, `core_min` 0.1.11), `codesign --verify --deep --strict` ok.
- Releases are on `releases.herdr.dev` (manifests `core/latest.json`, `core/<v>/manifest.json`, `app/latest.json`); the GitHub repos publish no release assets. The server answers 403 to Python's default User-Agent.
- Agents: Claude Code 2.1.337 (claude-personal), Codex CLI 0.169.0 (codex-personal).

## Isolation recipe
Every call goes through `spike/hcx` (`ND_HC_ROOT=<root> hcx <hc args> | --app <args> | --exec <cmd> | --env`). It refuses a root that overlaps `~`, `~/.config`, `~/.local`, `~/Library`, refuses `HC_SESSION=default`, and runs the scratch binaries under `env -i` with only:
```
PATH=<root>/bin:/usr/bin:/bin:/usr/sbin:/sbin  HOME=<root>/home  USER LOGNAME  SHELL=/bin/zsh  TERM LANG  TMPDIR=/tmp
HC_SESSION=nd-spike  HC_SOCKET=<root>/run/herdr-core/nd-spike.sock
XDG_CONFIG_HOME=<root>/config  XDG_STATE_HOME=<root>/state  XDG_RUNTIME_DIR=<root>/run  XDG_DATA_HOME=<root>/home/.local/share
HERDR_APP_HOME=<root>/app-home  HERDR_CORE_DIRS=<root>/bin
HERDR_RELEASES_URL=HERDR_TELEMETRY_URL=HERDR_FEEDBACK_URL=http://127.0.0.1:9   (no updates, telemetry or feedback)
```
- Which env selects what (source, herdr-core `paths.rs`, `platform/unix.rs`; herdr-app `mods.rs`, `core_bin.rs`, `control.rs`): socket = `HC_SOCKET` > `socket` in `$XDG_CONFIG_HOME/herdr-core/config.toml` > `$XDG_RUNTIME_DIR/herdr-core/<session>.sock` (or `/run/user/<uid>`) > `$XDG_STATE_HOME/herdr-core/<session>/<session>.sock`; holder socket beside it; state `${XDG_STATE_HOME:-$HOME/.local/state}/herdr-core/<session>`; config `${XDG_CONFIG_HOME:-$HOME/.config}/herdr-core/config.toml`. App home = `HERDR_APP_HOME` > `$XDG_CONFIG_HOME/herdr-app` > `$HOME/.config/herdr-app`; app control socket `<app home>/herdr-app.sock`; the app finds its core in `HERDR_CORE_DIRS` only when set (else PATH, `~/.local/bin`, Homebrew, …, then the login shell's PATH) and talks to it through `hc connect`, so it inherits `HC_SOCKET`/`HC_SESSION`.
- Root must be short: macOS sockets allow 103 bytes and the holder socket is the longest path. The spike used `/private/tmp/claude-501/ndhc`.
- Proof: `hcx server status` → core id `36d750db…`, pid 83095; `lsof -p 83095` → listening on `/private/tmp/claude-501/ndhc/run/herdr-core/nd-spike.sock`, state and log in `<root>/state/herdr-core/nd-spike/`. A terminal's env (identity fixture): `HOME=$ND_HC_ROOT/home`, `HC_SOCKET`/`HC_TERMINAL_SOCKET` = the scratch socket. The person's `~/.local/state/herdr-core/default` was last modified 16:36, before the spike began (17:11).
- 0.1.23 starts a stopped core from the *login* environment: a login shell (`$SHELL -l -c …`, cwd `$HOME`) seeded with HOME/USER/SHELL/LANG plus the core inputs (`HC_*`, `XDG_*`, `HERDR_RELEASES_URL`), then the caller's PATH appended. With `HOME=<root>/home` that shell reads no personal profile. On macOS the core is started as a one-shot launchd job `gui/<uid>/dev.herdr.core.<pid>.<ns>` (ps shows `HOME=$HOME` in its exec env; the real env is restored in-process). It also boots out *finished* `dev.herdr.core.*` jobs older than 60 s and removes stale `/tmp/hc-launchd-*` dirs: upstream housekeeping, harmless to the person's (0.1.14) core.
- Agents ran with the real HOME so they find their logins, through `terminal.run {env}`: Claude `$HOME/.local/bin/claude --setting-sources project,local --permission-mode default` + `CLAUDE_CONFIG_DIR=…/claude-personal` (user settings skipped, so none of the person's hooks ran: moshi push, rex, herdr-agent-state); Codex `codex --no-daemon -c cli_auth_credentials_store="file" -c features.hooks=false -c notify=[] -c sandbox_mode="read-only" -c approvals_reviewer="user"` + `CODEX_HOME=…/codex-personal`. (`approval_policy="untrusted"` is rejected by Codex 0.169.)

## Answers
### 1. Identity (`identity`, `restart`)
- Env of a terminal's program: `HC_TERMINAL_ID=t1`, `HC_TERMINAL_SOCKET=<socket>`, `HC_SCOPE=<sweep id>`, `HC_SESSION`, `HC_SOCKET` (when the core had it), `TERM=xterm-256color`, `COLORTERM=truecolor`, `TERM_PROGRAM=ghostty`, `TERM_PROGRAM_VERSION=1.3.2-dev`, `PWD`, plus the core's login env. No space, tab, pane or agent-session variable.
- `hello` → `{core:{id,name}, version, generation:1, features:[…], methods:[…], login_session}`; `server.status` → `{core:{id,name}, pid, live, finished, holder, holders, version, …}`. `core.id` is stable across `server.restart` **and** `server stop` + start (it lives in `core.json`).
- Address and program pid survive `server.restart` (t14 pid 4133 before and after). Addresses are opaque: after `t19` came `t1b`, `t1c`, … (not decimal), names resolve too (`terminal.get {terminal:"envdump"}`).
- `foreground.name` for Claude is its version string (`"2.1.337"`), for Codex `"codex"`; `status.app` (`claude-code`, `codex`) is the only reliable agent kind.

### 2. OSC 7501 (`claude`, `codex`)
- Claude: first report after ~0.3–4.5 s; in a new folder (first run, not in the fixtures) the folder-trust dialog = `{state:"blocked", kind:"permission", msg:"trust this folder"}`; then `idle`; a turn `working → done`; **stays `done`** (keys, time, nothing moves it to `idle`) until the next prompt; Esc on a dialog or interrupt → `idle`. Permission `{kind:"permission", msg:"approve Bash: touch perm-probe.txt"}`; AskUserQuestion `{kind:"question", msg:"answer: Do you prefer red or blue? (Red · Blue)"}`. `status:null` once the program is killed.
- Codex: reports `idle`, briefly `working` at boot, then per turn `working → done → idle` (idle 0.2–3.5 s later on its own, or when a key arrives; sometimes stays `done` until the next send). Permission `{kind:"permission"}` with **no `msg`**; title becomes `"[ ! ] Action Required | … | codex"`.
- `turn` goes up whenever status leaves `working`, including into `blocked`, and on Esc/interrupt; a plain send queued while working is answered in the same working stretch, so **two prompts can share one turn**. A `turn` event `{state, turn}` follows the `status` event.
- `records` was `{}` for both.

### 3. `terminal.send` (`claude`, `codex`, `send_shell`, `draft`)
- The blocked and `if` checks run inside the same critical section as the paste (`input.rs` `send_message` → `type_in` closure), after hc's quiet/draft wait. So `if:"idle"` is a real atomic gate, and a plain send is atomically "anything but blocked".
- `if` accepts only `idle` | `working` (`"done"` → `invalid_params` "unknown variant `done`, expected `idle` or `working`"). `if:"idle"` against `done` or `working` → `{code:-32000, data:{kind:"status_mismatch", hint:"nothing was typed"}, message:"t10 is done, not idle"}`; against a program that never reported → same kind, "t5 is silent, not idle".
- Blocked (dialog) wins over `if`: both `if:"idle"` and plain → `{kind:"blocked", hint:"typing would answer its dialog; read its screen first (hc read t10), or --force"}`, message "t10 is blocked (permission)".
- Reply `{status, turn, started}`: `status` = the word when the text went in, `turn` = turn then; `started:true` once it went working within ~5 s, `false` when it didn't (reply after ~5.2 s), `null` for a non-reporting program. Typical latency 0.2–1.1 s.
- Booting: hc first waits for the screen to settle (≤ a few s in a terminal's first seconds). Claude had not reported yet → `status_mismatch` "silent" after 0.8 s; Codex had → the send went in (`started:true`) 4.7 s after start.
- Multi-line text arrives as **one** prompt in Claude (`❯ … dash:\n  red\n  blue` → "red-blue") and in Codex (bracketed paste). In `cat` (no bracketed paste) newlines act as Enter.
- Drafts: only keys from an **attached client** count as a person's draft. With "draft" typed via `hc attach`, a send waited **60.0 s** (`draft_wait`) and then typed *after* the draft ("draftfrom-namedrop"); after ctrl+u it took 0.2 s. `terminal.keys` input is not a draft: the send went in at once and merged ("draft reply with the word ok").
- Once, a plain send into a `done` Claude submitted Claude's ghost prompt suggestion (`/auto-mode-setup`) instead of the text, with `started:false` after 5.2 s (first run; not in the fixtures). Not reproduced on a second try; `started:false` is the only signal.
- `caller`: the API tags text only when `caller` names a reported terminal and the target is reported (`api.rs terminal_send` → `notes.rs tagged`); there is no inference from the connection or peer process, so omitting `caller` never adds `<hc from=…>` wherever the sender runs. All spike sends omitted it and arrived verbatim. (The CLI fills `caller` from `HC_TERMINAL_ID` or the parent pid, so never shell out to `hc send`.) `notes = false` in config.toml also disables tags.
- Errors seen: `not_found` ("no terminal \"t999\"", hint "see `hc ls --all`"), `finished` ("t6 has finished", hint "hc read t6"), `name_taken` (run), `conflict` (doc.set), `invalid_params`.

### 4. Events (`events`, `restart`, `missed`, `app_close`)
- Plain mode: the `events.subscribe` reply is the snapshot `{seq, terminals, machines?}`, then the connection carries only `{"method":"event","params":{seq,type,terminal,data}}`, `heartbeat {seq}` every 15 s, and `missed {seq, terminals}`.
- Types and `data` seen: `created` (full Terminal), `labels {labels}` (whole map), `title {title}`, `foreground {pid,name,argv,cwd}` or `null`, `status {status,records,reported,status_ms}`, `turn {state,turn}`, `finished {reason,exit_code,signal,finished_ms}`, `lost {reason:"signaled",signal:9,…}`, `restarted` (full Terminal, argv `/bin/zsh -l`), `removed {}`, `keep {keep}`, `size {cols,rows}`, `doc {name,version}` (no `terminal`). Codex emits a `title` event per spinner frame (hundreds per turn).
- `docs` narrows: `{docs:["herdr-app"]}` alone gives **only** doc events and an empty snapshot (source `events.rs wants_terminals`, schema/README). Unfiltered gets every terminal and every document; docs + a terminal filter gets both.
- `missed`: a subscriber that stopped reading during a title flood got one `missed {seq:15417, terminals:[14]}` full snapshot, then the stream continued.
- `server.restart`: the subscriber's connection simply closes (EOF, no final message); reconnect within ~3 s; `seq` restarts at 0; same core id; terminals unchanged.

### 5. Labels (`labels`, `app`)
- Set `{k:v}`, remove with `k:""`; values of 1 KiB…**4 MiB** accepted, keys with spaces (`"Bad Key"`) and values with newlines accepted: no validation. Every `labels` event carries the whole map to every subscriber (the app included). Labels stay on finished terminals.
- `terminal.list {labels:{k:v}}` filters by exact match.

### 6. Session identity
None anywhere: env, `status` (`app,state,kind,msg`), `records` ({}), `foreground`, `identity` (= "ghostty 1.3.2-dev", the emulated terminal). Plan assumption confirmed: hook-written binding (Rex pattern). Liveness inputs exist: `foreground.pid`, `status` → `null` when the agent exits.

### 7. App (`app`, `app_close`; scratch window shown ~40 s twice, closed with `app.quit`)
- Terminals the app starts: `argv ["/bin/zsh","-l"]`, `keep:true`, labels on `created` `herdr.seen=0`, `herdr.space=sp…`, `herdr.tab=tb…`, then `where="<space name> / <tab name>"` ~0.3 s later.
- Tab rename → only `where` changes (and a `doc` event). Move (`terminal.park` then `terminal.keep {place:"tab"}`): park removes `herdr.space`/`herdr.tab` and sets `keep:false`; keep restores them with the **new tab id** and `keep:true`; the emptied tab disappears from the doc (its id then errors "no tab"). Drag-moving a pane between tabs has no command; park/keep is the scripted equivalent.
- `tab.close {id, confirmed:true}` / `space.close`: `doc` event first, then `finished {reason:"killed"}` per terminal; labels stay; records stay until `terminal.rm`.
- Layout doc `doc.get {name:"herdr-app"}` → `{value:{spaces:[{id,name,folder,tabs:[{id,name,root:{type:"row",children:[{type:"block",id:"p…",content:{terminal:"t1c"}}]}}]}]}, version}`; `null`/version 0 before the first space.
- `herdr-app do` replies: `space.new` → `{space,tab,terminal}`, `tab.new` → `{space,tab,terminal}`, `pane.split` → `{pane,terminal}`, `terminal.park`/`keep` → `{pending:true,…}`, others `{ok:true}`; errors exit 1 with `{error:"…"}`.
- `terminal.peek {terminal}` shows a running terminal over the tab with "keep" and close controls (`shot-peek.png`). `herdr-app status` kept `focused_pane` on the tab's pane and `terminal.send_key` without `terminal` went there, not to the peek. Real keyboard focus inside a peek: **not verified** (needs a person; see Open items).
- Mod from a scratch `HERDR_APP_HOME/mods/ndspike` (place `none`, overlay, palette entry): `herdr-app check` → "check passed". `herdr-app do ndspike.toast` while not shown → rc 1 `unknown command "ndspike.toast": … a mod's are <mod>.<command> and need the mod loaded`; after `mod.open {name:"ndspike"}` the same command reached `nextCommand()`, `notify()` showed a toast (`overlays:["frame-welcome","ndspike","toast"]`), and the mod rendered live `namedrop.*`/`herdr.*` labels (`shot-mod.png`).
- Badge surfaces in 0.1.20: no per-pane badge API. Options: a mod panel/overlay that renders labels (works), a cloned layout with a custom `pane` header mod, the macOS Dock badge (`setBadge`, app 0.1.18+), tab names via `tab.rename`. No CLI notify; toasts need a running mod.
- First run shows a "Welcome to Herdr" overlay; updates/telemetry were pointed at a dead URL (logged warnings only).

### 8. Children and notes (`child`)
- Control (CLI `hc run --bg` from inside a Claude terminal, default parent = `HC_TERMINAL_ID`): when the child exited, hc typed `<hc>t17 helper-default exited (exit 1). Read: hc read t17</hc>` into Claude, which started a turn and asked permission to run `hc read t17`. A long-lived default-parent child was killed with the agent.
- `--no-parent`: no `parent`, no note, and it **outlived the agent** (still live after the agent was killed).

### 9. Versions and schema
- Schema 0.1.14 → 0.1.23 is additive: new methods `terminal.put_begin/put_chunk/put_finish/put_abort`; new optional params `events.subscribe.docs`, `hello.features`, `server.restart.environment`, `terminal.run.size/display`, `terminal.attach.resize_notifications`; new result fields (`HelloResult.login_session/keeps_running_after_logout/logout_linger_user`, `Terminal.first_message`, `AttachResult.automatic_input/resize_notifications` now required, machine linger fields). New error kinds on existing methods: `cancelled` on `terminal.send`; `unavailable` on `label/kill/rm/wait/keep`; `invalid_params` on `server.restart`. `doc.set`'s `internal` error moved from code -32000 to -32603: map by `data.kind`, never by code.
- CHANGELOG items that matter: 0.1.23 terminals no longer inherit the starter's env (stopped cores start from the login env), OSC 7577 resume, `hc send` no longer stalls after program replies; 0.1.22 `docs` subscription filter, full-disk saves; 0.1.21 status after a core crash, `terminal.list` always has `machines`; 0.1.20 drafts hold sends/notes (`draft_wait`, default 60 s), terminal status clears when an agent exits to the shell, `TERM` always xterm-256color, macOS core runs apart from the app; 0.1.19 restart/update keep the core's environment; 0.1.18 macOS core is its own app bundle (Herdr Core.app; local-network and mic prompts), first-message retries; 0.1.17 core runs apart from the app, full-screen read fix. App 0.1.13–0.1.20: palette entries for mods (0.1.18+), layout-chosen toast mod, Dock badge, tab names follow agent session titles, closing a tab spares `--outlive-parent` agents, mods can read rows/send keys/see agent state changes.

## Design consequences (changes to PLAN.md)
1. **Delivery gate is state-split.** `idle` → `terminal.send {if:"idle"}` (atomic). `done` → plain `terminal.send` (atomically "not blocked"; a person's prompt that starts in between gets ours queued behind it). Claude sits in `done` after every turn, so this path is the common one, not an edge. `blocked` → defer (hc refuses anyway). `working` → defer. Never `force`. Upstream ask: `if: "idle|done"` or `if: "ready"`.
2. **Never send before the first report.** `reported:false` = booting: defer (Claude's boot send fails "silent"; Codex's may go in). A startup trust dialog shows as `blocked/permission`.
3. **Outcome mapping by `data.kind`:** `status_mismatch`, `blocked` → busy/deferred (re-read status; don't parse the message); `not_found`, `finished` → `Gone(Pane)`; `unavailable` (lost, waiting for its shell) → temporary; `cancelled` → ambiguous; `invalid_params`, `config`, `machine_unknown` → protocol/definitive. Success with `started:false` on a reported agent → ambiguous (text may be typed but not submitted); `started:null` → delivered to a non-agent.
4. **Delivery budget ≥ 60 s.** A person's draft holds a send up to `draft_wait`, then hc types after the draft (it merges with it). There is no draft query; the adapter must let the call run (or treat its own timeout as ambiguous, never retry blind).
5. **Agent kind from `status.app` only**; never from `foreground.name` (Claude's is its version). `turn` is not a per-prompt counter.
6. **Bridge subscribes unfiltered** (one stream with terminals + all docs; ignore doc names other than `herdr-app`), drops/coalesces `title` and `size` events, resyncs from the snapshot on `missed` and on reconnect (EOF without notice; `seq` back to 0; same core id; re-read `doc.get` after every (re)subscribe).
7. **Moves come from labels, not the doc diff.** `herdr.tab` changes on move; `herdr.space`/`herdr.tab` disappear on park (pane left the window, terminal still live, not gone); `where` carries current space/tab names; tab/space close = `finished` + `doc` event. The layout doc is still needed for tab names (or parse `where`, display text only) and pane ids.
8. **Scope by label:** space = `herdr.space`, tab = `herdr.tab`. A terminal with no `herdr.space` (headless, parked, sub-agent) is outside every app space.
9. **Helpers and popups:** always `terminal.run {no_parent:true}` (API) / `--no-parent`; omit `caller` on every API call that has one; never shell out to the `hc` CLI from inside an agent's terminal (it infers a parent and a caller). hc's own notes still type into agents for children *they* start; we cannot coordinate with them except via `notes = false` (the person's config).
10. **Labels:** keep `namedrop.*` values small (every label write fans out the whole map to every subscriber and the app); hc enforces no limit or key syntax, so validate ourselves.
11. **Mod:** `namedrop.<cmd>` key bindings and palette entries only reach a *shown* copy; dock the roster mod in the layout (or `mod.open` it first) for keys to work. Notify/toasts need that running mod; the binary cannot toast via CLI. Badges = mod-rendered labels (+ optional Dock badge); no native pane badge.
12. **Installer/doctor:** resolve paths exactly like hc and the app (env order above; macOS usually has no `XDG_RUNTIME_DIR`, so the socket is `~/.local/state/herdr-core/<session>/<session>.sock`); inside a terminal prefer `HC_TERMINAL_SOCKET`. Connect to the socket directly; never run `hc` to probe (autostart). Mods go in `<app home>/mods/<name>`, keys in `<app home>/keys.json`. Doctor checks: core reachable without starting it, `version >= 0.1.23` from `hello`, `herdr-app status` `errors` empty.
13. **Live tests** reuse `spike/hcx` + `probe.py`: short root, `HERDR_CORE_DIRS`, dead update URLs, agents via `terminal.run {env}` with hooks off.

## Review corrections (Fable review of PR #261; binding on later lanes)
These override the consequences above where they conflict.
- **(1) `done` → plain send is not safe as written.** hc re-checks only "not blocked" after a draft hold. If the person types `/exit` in a done agent while our send is held, the agent exits, hc clears the status, and our text is pasted and run in the login shell (`send_shell.jsonl` shows the `{status:null, started:null}` reply, which (3) would call delivered). A kept terminal also comes back as a shell at the same address after `lost`. The delivery lane must not send to `done` with an unconditional `send`. Options: ask upstream for `if: "idle|done"` (or an app/program guard) checked after the hold; meanwhile defer `done` or route it through a gate that refuses when the foreground program can change during the call. This is a decision for the person and lane D.
- **(4) No upper bound on the hold.** `draft_wait` counts from the person's last key, so the hold lasts as long as they keep typing. A held send is then appended to their draft and submitted, and the reply looks like a clean success. Treat our own timeout as ambiguous, never retry, and don't call a held-then-merged send clean. Rex's cap is 60 s (`src/mux/rex/control.rs`).
- **(3) `started` is weak evidence.** No fixture has `started:false`. `started:true` also comes back when text lands while the agent is already working, and Codex folded two prompts into one answer. Use it only as a hint.
- **States not covered above:** `Status.state = error`, `kind = auth`, and live terminals with `status: null`. Each needs an explicit arm.
- **Claims without fixture support (verify in lane A or D before relying on them):**
  - the atomic check-and-paste;
  - no `caller` inference when sending from inside an hc terminal;
  - no space/tab/pane env in app-started terminals (only a headless terminal was dumped);
  - the trust dialog showing as `blocked`;
  - `name_taken`/`invalid_params` as seen;
  - core id surviving a stop and start.
- **Smaller corrections:**
  - `SubscribeResult` has no `machines`.
  - Esc on a Claude dialog did not bump `turn`.
  - `where` goes stale while parked.
  - Finished terminals keep their `herdr.*` labels and stay in snapshots, so scope by space and also by `state == live`.

## Open items for the person
- **Peek/overlay keyboard focus.** Steps: `probe.py setup` and `start` on a scratch root, start `hcx run --bg --name tui -- vim`, open the scratch app (`hcx --app`), run `hcx --app do terminal.peek '{"terminal":"tui"}'`, then press `i`, type `abc`, press Esc and `:q!` Enter on the real keyboard. Expected if focused: vim inserts "abc" and quits (the peek closes). Also try a mod `openOverlay({kind:"window", layout:{…{terminal:"tui"}}})`. The same question applies to a Namedrop TUI popup.
- **`done` gate.** Decide whether to accept the plain-send race for `done` (recommended) or ask upstream for `if:"idle|done"`.
- **`notes = false`.** hc's parent notes and `<hc>` tags are a core-wide setting in the person's config; decide whether Namedrop's docs recommend it.
- The single `/auto-mode-setup` mis-submission (first Claude run; that recording was replaced and is not in the fixtures) was not reproduced; watch for `started:false` in the live lane.
