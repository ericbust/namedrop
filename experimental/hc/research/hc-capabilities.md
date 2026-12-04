# hc (herdr-core) + herdr-app as a Namedrop host: capability notes

Installed: hc 0.1.14 (latest upstream 0.1.23, 2026-12-01), herdr-app 0.1.12 (latest 0.1.20, 2026-12-03).
API: JSON-RPC 2.0 on `~/.local/state/herdr-core/<session>/<session>.sock` (or `$XDG_RUNTIME_DIR/herdr-core/`), "preview, protocol generation 1, version 0.x", "The API only grows" (CI test against `schema/released.openrpc.json`; a break needs a new generation).

## INCIDENT during research
**Probe hazard.** Any `hc` client call, even `hc server status`, `hc ls` or `hc schema`, starts a core when none is running. Before 0.1.23 that core copies the caller's environment into every terminal it starts. Probe only with `HC_SESSION=<scratch>`, scratch XDG directories and a minimal `env -i` environment.

## Identity
- Terminal address `t7`. RunResult.address says "this terminal forever on this core". `next_id` in terminals.json only goes up, so addresses are not reused unless the state is wiped. The address survives core restart (records persist; `server.restart` adopts running programs) and app restart (the app is only a client). A kept terminal that loses its program keeps its address and gets a new shell (`lost` then `restarted`). Moving a pane between tabs changes the app layout doc and the `herdr.tab` label, not the address. Remote: `machine/t7`.
- Name: optional, unique among live terminals, 1-32 chars `[a-z0-9-_.]`. Names are reusable, so they are not identity.
- Pane `p<hex>`, tab `tb<hex>`, space `sp<hex>`: app ids stored in the core doc `herdr-app` (`doc.get {name:"herdr-app"}` returns spaces→tabs→row/column tree→`{terminal:"t1"}` blocks).
- Env given to each program (api/run.rs): `HC_TERMINAL_ID`, `HC_TERMINAL_SOCKET`, a sweep scope var (HC_SCOPE), `HC_SESSION` (when set), `PWD`, `TERM=xterm-256color`, `COLORTERM=truecolor`, `TERM_PROGRAM=ghostty`. No space or pane env var.
- Space scope: the label `herdr.space=<sp id>` (and `herdr.tab`), set by the app on the terminals it starts. Also `where` (for example "~ / 1"). Sub-agents carry no space label; they have `parent`. Core identity: `CoreInfo.id` (permanent, from `hello` or `server.status`) is a good `session_socket_id`.

## Listing / metadata
`terminal.list {all?, labels?}` / `terminal.get {terminal}` → Terminal: address, name, argv, cwd, foreground {pid,name,argv,cwd} (live cwd), labels, parent, template, title, state live|finished, status {state, app, kind, msg, progress, title}, records, reported, status_ms, turn, exit_code, reason, keep, notify, identity. Agent kind = `status.app` ("claude-code", "codex", "pi"). There is NO agent session id. The CLI's piped `hc ls` JSON is a condensed view (address, agent, cwd, where, turn); use the API or `hc get`.

## Status
Status comes only from OSC 7501 (the Program Status Protocol), stored verbatim: idle/working/done/blocked/error, and for blocked a `kind` of permission/question/auth. hc answers the `]7501;?` query with its supported states and kinds. "No screen detection, no agent registry, no vendor-specific logic" (core AGENTS.md rule). Claude Code and Codex emit 7501 natively (verified in the Namedrop Rex study). `turn` goes up each time the status leaves working. The app shows `done` until a person looks; it shares that through the label `herdr.seen=<turn>` (app docs/labels.md).

## Events
`events.subscribe {terminal?, children_of?, labels?, docs? (0.1.22+)}` → snapshot {seq, terminals}, then `event` notifications {seq, type, terminal, data}:
created(Terminal) | lost{reason,exit_code,signal} | restarted(Terminal) | keep{keep} | finished{reason,exit_code,signal,finished_ms} | removed{} | status{status,records,reported,status_ms} | turn{turn,state} | title{title} | labels{labels,record?} | size{cols,rows} | foreground{pid,name,argv,cwd}|null | doc{name,version,machine?}.
`heartbeat{seq}` every 15 s. `missed{seq,terminals}` gives a fresh snapshot when a subscriber falls behind. seq restarts with each core process, so take a fresh snapshot after reconnecting. Documents are not replayed: re-read with doc.get after subscribe, reconnect, or missed. The CLI form is `hc events [--terminal|--children-of|--label]`. Remote machines' terminals arrive in the same stream as `m/t7`. On a reconnect, changed terminals come again as `created` and terminals that went away as `removed`.

## Delivery
- `terminal.send {terminal, text, force?, if?: idle|working, wait?, timeout?, caller?}`: pastes the text, then presses Enter once nobody has typed for about 3 s (HC_QUIET_MS). It waits for an unfinished human draft for up to `draft_wait` (60 s). It refuses a blocked program (`blocked`) unless `force`. `if` fails with `status_mismatch` when the status differs, which gives a busy rejection. It returns {turn, status, started (went working within about 5 s; null for programs that report no status)}. Errors include not_found, finished, unavailable (a lost program waiting for its shell), blocked, and status_mismatch.
- Tagging: when the caller and the target are both reported agents, hc wraps the text as `<hc from="t3 name">…</hc>`, plus `reach=` on a worker's first message. The config `notes = false` turns this off. Through the API, omit `caller` to send untagged. The CLI sets caller from HC_TERMINAL_ID, or else from the parent process (`ppid:N`).
- `terminal.keys {keys[]}`: names such as enter, esc, ctrl+c, alt+x; encoded for the program's keyboard mode (kitty). Uses the same quiet rule.
- `terminal.interrupt`: sends esc to a status reporter, ctrl+c otherwise. Outcome: stopped/exited/still_working/unknown.
- `terminal.wait {terminal|children, output?, timeout}` → reason status/exit/output/timeout/not_started/message.
- Plain shell: `send` works (paste + Enter); `if`/`started` are meaningless there.

## Screen
`terminal.read {terminal, lines}` → {text, complete, how: screen|history|stitched, why}. A full-screen app is read by scrolling it ("stitched"), and only its screen is returned while it works. Live view: `terminal.attach {observe:true, cols, rows, history}` in framed mode streams raw bytes, so the client needs a VT; `hc attach --observe`; app `terminal.peek`.

## Labels / docs
`terminal.label {terminal, labels}`: free-form k=v, `key=` removes a label, never interpreted. No size limit is documented. herdr's guidance: labels are for "small values that change at human speed" with the `herdr.` prefix; bigger state goes in docs. `doc.get/doc.set {name, value, version, on?}`: opaque JSON up to 1 MiB, compare-and-swap with `conflict` on a stale version. There is no CLI verb (API only). It emits doc events.

## App UI (mods)
- `~/.config/herdr-app/mods/<name>/main.js` (a gpui-kit View) + `mod.json` {place, size, title, overlay{kind,width,height}, focusable, palette (app 0.1.18+)}. Hot reload on save. Check with `herdr-app check <dir>`, `herdr-app status`, `herdr-app shot`.
- Data, all live with no polling: spaces(), agents() {address, pane, space, tab, status, app, program, title}, terminals() (Terminal + labels + parent), panes() {pane, terminal, tab, title, cwd, branch, status}, focused(), machines().
- Actions: run(cmd,args) for any app command; exec(cmd,args,{cwd,on}) (30 s limit, 8 MiB) to run `namedrop`; hc(args); notify({title, body, level, timeout, action}) for toasts; openOverlay({mod | layout:{…{terminal:"t9"}}, kind: dialog|popup|window, width, height}); an overlay holding a terminal block "Closes itself when its terminal ends"; watchFolder(path) to react to Namedrop state files; shared/setShared; nextCommand() for keys bound `"<mod>.<cmd>"` in keys.json; playSound("done"|"blocked").
- From the CLI: `herdr-app do <cmd>`: terminal.peek {terminal} (a ready popup over the tab), tab.rename, terminal.open, pane.split {mod, props}, mod.open {name}, agent.focus. There is no notify command from the CLI; notifications need a mod.
- Mods have no hc event subscription; they re-render when terminals() changes (labels included). Labels are therefore the transport from the namedrop binary to a mod.
- Badges/titles: the app draws the program title (OSC title), the tab name, and the space name. No per-pane badge API exists, so a Namedrop mod has to render `namedrop.*` labels. Options: clone the `agents` mod, use a custom pane header (`pane` mod in a cloned layout), or float a block.
- Shipped mods and layouts are read-only and replaced on every start, so use mod.clone/layout.clone. Installing means writing a mod folder and merging keys.json, and asking before replacing a key the user already has.

## Parent/child notes
Children are started with `hc run` from inside a terminal (the parent defaults to HC_TERMINAL_ID). When a child blocks, errors, or exits, hc types a note into the parent agent once it can take one (live, reported, not blocked), after `notes_quiet` 3 s. Children die with their parent unless `outlive_parent`. Risks for Namedrop: (a) any helper or popup terminal that Namedrop starts via `hc run` from inside an agent's pane becomes that agent's child. It gets notes typed into the agent and dies with it. Always pass no_parent (or no_notify + outlive_parent). (b) hc's own typing (notes, `<hc>` tags) can land in an agent's input at the same time as a Namedrop delivery. Both honor the quiet and draft rules, but they are not coordinated. `notes = false` is global to the core config, which is the user's setting. Templates (`~/.config/herdr-core/templates/*.md`) are role launchers. They are irrelevant to Namedrop, except that `first_message` is a model for "send once ready".

## Remote
`hc machine add` (ssh or `--via`), `--on m` / `on` params, address `m/t7`, `machine.list` state connecting|connected|needs_login|unreachable. The app's remote spaces carry `machine`; labels on that machine use local ids, and the app shows a `m/` prefix. doc.get with `on: m` reads that machine's layout doc.

## Install/state/versioning
hc has no plugin, hook, or startup mechanism. Its config is `~/.config/herdr-core/config.toml` (shell, notes, notes_quiet, draft_wait, wait_timeout, restore_screen, socket). Sessions are selected with `HC_SESSION`. The state dir `~/.local/state/herdr-core/<session>/` holds terminals.json, docs.json, and screens/. OSC 7577 (0.1.23) lets a program tell a kept terminal how to resume it after reboot, a candidate for a long-lived Namedrop bridge running as a hidden hc terminal. Release cadence: core 0.1.14→0.1.23 and app 0.1.12→0.1.20 in about 5 weeks. The app updates the core on its own update. Schema changes since 0.1.14 are additive only (put_* chunk methods; params docs, features, size_control, size/display, environment).

## Docs
hc --skill; hc schema; hc <cmd> --help; herdr-app --skill / commands / --help; ~/.config/herdr-app/AGENTS.md, herdr.d.ts, gpui-kit.d.ts, mods/*.
github.com/herdrdev/herdr-core: README.md, AGENTS.md, CHANGELOG.md, docs/{commands,machines,templates,security}.md, schema/README.md (connections, framed mode, the event table, docs, status), schema/hc.openrpc.json, schema/released.openrpc.json, crates/herdr-core/src/{notes.rs,input.rs,api/run.rs}.
github.com/herdrdev/herdr-app: CHANGELOG.md, docs/{labels,mods,commands,security}.md, defaults/AGENTS.md.
herdr.dev/core/ (overview only). Local copies are in this dir under web/ and in schema.json (installed 0.1.14).
