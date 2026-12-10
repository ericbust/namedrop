# Adding a third host (Herdr app + herdr-core `hc`) to Namedrop: port contract and touch list

Researched at `main` ac95ac73 (Namedrop 1.12). Read-only. Paths are relative to the repository root.

## 1. The port contract

### Traits (src/mux/ports.rs)
- `MuxRead` (43-55): `endpoint`, `survey(Scope, Depth)`, `screen(pane, ScreenRequest)`, `process(pane)`, `tab_label(tab)`, `integration_root()`, `within(Allowance)`. Read-only, so functions bounded on it cannot type (PORT.md "Ports").
- `MuxAct: MuxRead` (57-69): `apply(&Effect) -> Applied`, `open_space(cwd,label)`, `open_tab(space,cwd,label)`, `close(Closing)`. Rex returns `Unavailable` for the last three (src/mux/rex.rs:854-866) and nothing breaks.
- `MuxInput: MuxRead` (71-77): `deliver(PaneInput) -> InputOutcome`. Doc contract (71-74): send a prompt only if the pane is admitted at send time; any failure after the first byte is `Ambiguous`; no unclassified error escapes; hosts without a native gate implement it via `gate::emulate_prompt`.
- `Mux` = `MuxAct + MuxInput` (79-81); `Arc<dyn Mux>` forwards (85-137).
- `MuxConnector::connect(endpoint: &str, Budget, cancelled)` (139-148). Production impl `mux::Connector` (src/mux.rs:46-67) calls `mux::connect`, which matches `endpoint.kind` (src/mux.rs:32-42).
- `MuxError` (ports.rs:21-29): `Gone(Gone::{Space,Tab,Pane}, text) | Timeout | TooLarge | Unavailable | Protocol`. Keep the host's own words (Display prints them unchanged).
- `PaneInput` is sealed in src/pane_effects.rs (constructed only under the pane lock); an adapter only reads `input.pane()`/`input.kind()` (herdr.rs:239-243).

### Gate (src/mux/gate.rs), for hosts with no native busy rejection
- `RawChannel` (13-25): `facts(pane) -> (Option<AgentIdentity>, Option<AgentState>)`; `tap(pane) -> Tap` reporting only changes after it opens; `paste_submit(pane, text)` paste + Enter on one connection.
- `StatusTap::next_change(within) -> Option<TapChange>` (35-39); `TapChange::{Status(AgentState), Program}` (27-33). `Program` = the program that the facts named may be gone.
- `admits` (45-53): same `AgentKind` and `SessionClaim` as the caller verified, and state `Idle|Done` (`AgentState::accepts_prompt`, model.rs:219).
- `emulate_prompt` (55-130) owns the order: tap → facts → admit → zero-wait tap check → paste_submit → wait ≤ `CONFIRM_WINDOW` (5 s, line 4) for `Status(Working)` = Delivered; a pre-paste change or error = `Declined`; any post-paste fault/Program/timeout = `Ambiguous`.
- Herdr does not use it: `agent prompt` refuses a busy agent natively (herdr.rs:117-143, error mapping in herdr/wire.rs `input_failure`). If hc's JSON-RPC has a native "prompt agent, reject if busy" call, the hc adapter can map errors like Herdr does. If not, implement `RawChannel` like `src/mux/rex/channel.rs` (114, 283). The tap, facts, paste, and Enter must be ordered on ONE connection with sequence numbers (ADAPTER.md "Problem" bullet 3; rex/channel.rs docs). Rex screen faults hold mail (`PromptBox::Unread` → `AgentWait::ScreenUnread`, delivery.rs:1190, 1230, branch at 1313 on `MuxKind::Rex`).

### Effects (src/mux/effect.rs)
`Effect` (44-65): `Identify{pane, alias, texts: StateTexts}`, `Badges{pane, Vec<Badge>}`, `RenameTab`, `Notify{title, body, sound}`, `OpenPopup(Box<PopupSpec>)`, `ReloadKeybindings`. Each is safe to repeat after a crash. `Applied` (68-75): `Done | Opened(json reply) | Unsupported` (callers ignore Unsupported). `PopupSpec` (31-39) = screen, target `PaneFacts`, `state_dir`, `socket` (= `session_socket_id`). `PopupScreen` (22-28) = Name/Manage/Doctor/Status/Tour. The enum is closed on purpose, so a new host must match every effect (PORT.md "Tradeoffs").

### Events (src/mux/event.rs)
`PaneSlot{space, pane, tab: Option}` (6-10). `MuxEvent` (16-34): `PaneAppeared, PaneClosed, PaneMoved{from,to}, TabClosed{space,tab}, AgentDetected, AgentStatusChanged, Resync(space), SpaceClosed(space)`. IDs only: handlers rediscover. They enter via `lifecycle::handle_mux_event` (lifecycle.rs:979; `EventError` 938: Definitive vs Retry) through `status_queue::Marker::Event` (status_queue.rs:49-61). This is host-generic. `Marker::Herdr(Value)` is Herdr's raw path.

### Model (src/mux/model.rs)
- `Endpoint{kind, key}` (19-22). `MuxKind{Herdr, Rex}` (25-28). `REX_SCHEME = "rex:"` (33). `Endpoint::parse` decides the kind from the value prefix only (78-88). Herdr keys are absolute paths, `default`, or empty, so a new `hc:` prefix is safe and needs no migration. `unix_socket()` (92-101).
- `MuxKind::text(herdr, rex)` (36-41), `authored_error` (44-57), `title` (59), `word` (65-70, recorded as the attribution actor).
- `Budget` (106-125) is fixed at connect time. `Allowance`/`within` (146-186) give per-call deadlines and cancellation. Every adapter call must honour the budget and the cancelled flag.
- `PaneFacts` (270-290): `agent: None` exactly when the host reports neither an agent kind nor a session (a free terminal). `reports_session` semantics are in the doc comment. `AgentIdentity{kind: AgentKind, label, session: SessionClaim}` (232-257). `SessionClaim::{Reported(id), Unreported{incarnation}, None}`. `resolve_session` (259) resolves Reported only.
- `Scope{Space, PanesOf, CheckoutOf, All}` × `Depth{Spaces, Panes}` (324-343): each pair has defined semantics (what is read and what stays unread). `CheckoutOf` must error on 0 or >1 spaces.

### Rules from PORT.md / ADAPTER.md the adapter must honour
1. Scope = space. Herdr workspace = space. Rex session = space, keyed on the session ID because labels change (PLAN.md:30-33). Pane IDs must be stable. Rex `block:<uuid>` is never reused, and store columns are plain TEXT, so any string works (PLAN.md:61). An hc "workspace/session" maps to `SpaceId`, a tab to `TabId`, and a pane to `PaneId` plus `TerminalId`.
2. Identity. Delivery compares the stored session with `pane.agent` from the survey. If hc reports an agent session per pane (like Herdr `agent_session`), emit `SessionClaim::Reported`. If not, copy Rex's model: the hook binds the session (`<state>/rex/sessions/<block>.json`, rex/binding.rs; `Place::bind`, home.rs `context_hook_on` 135-163), with `pane_agent` liveness rules (ADAPTER.md "The adapter" table). That costs ~1.4 k lines plus tests.
3. Readiness gate. Admit only Idle/Done, and never type into a busy agent. After the first byte, a failure is Ambiguous and is never resent (PORT.md "Delivery").
4. Liveness. A status record can outlive its program, so the facts must verify the record's owner is the live foreground (ADAPTER.md Problem bullet 2). This matters only if hc's status is self-reported like Rex's OSC 7501.
5. Locality. Type only into a host proven local: peer pid == server pid, canonical endpoint from the server's primary listener (ADAPTER.md "The endpoint string carries the kind", rex/local.rs `prove_local`). One canonical endpoint string per server, or the store, locks, and queues split.
6. Screen. `screen()` must return the port's ANSI shape (text + SGR + OSC 8). Rex converts with `port_ansi` (rex/wire.rs). Lines/wrap/style per `ScreenRequest`.
7. Line input. `InputKind::Line` with `\n`/`\r` is `Refused` on Rex. Pastes turn control characters into spaces (ADAPTER.md "A paste never runs without Enter").
8. Daemons start with no identity. Every background spawn goes through `daemon::command` (daemon.rs:67) with `Scope` (19) and `scrub` (97). The scrub lists each host's identity vars (daemon.rs:51-62), so hc's vars must be added.
9. Every identity read goes through `mux::home` (ADAPTER.md "Every identity site takes the home"). A boundary test forbids direct env reads of the location names.
10. Nearest server wins. Each host passes the other's env vars through, so home resolution probes each claimed socket's peer pid against the ancestor chain (home.rs `choose` 323-336, table in ADAPTER.md). A third host makes this an N-way table.

## 2. Host-kind dispatch: where a third variant lands

Central points:
- `MuxKind` enum + `text/title/word/authored_error/parse/unix_socket` (model.rs:25-101).
- `mux::connect` (mux.rs:38-41).
- `Home{Herdr, Rex(Place), RexDeferred(Deferral)}` (home.rs:25-33), `Home::kind` (71-76), `location` (81-106), `resolve` (434-479: flags → `REX_BLOCK` → neutral names), `nearest`/`choose`/`probe`/`rex_claim`/`herdr_claim` (290-420+), `Inherited::peer/claimed` (224-240), `ThisProcess` (244-272, calls rex::peer_within/claimed).
- `locator.rs`: `Name{Herdr, Neutral}` + `Name::of(kind)` (Rex→Neutral), `state_directory` (Herdr vs Rex arms), `rex_registration`, the install record. The neutral names `NAMEDROP_STATE_DIR/ENDPOINT/SPACE_ID/PANE_ID` are already host-generic.
- CLI flags (cli.rs:48-80): `--endpoint` (alias `--herdr-socket`), `--space` (`--herdr-workspace`), `--pane` (`--herdr-pane`), `--plugin-state`. Help text per host (cli.rs:84-200, `command_for(kind)` at 197-199). `Command::Rex{Bridge, Ensure, Action, Sessions}` (cli.rs:259, 395-420). main.rs dispatch: 61-67 capabilities `{"rex_ui":1}`, 252, 295-315, 340-366 (`rex bridge`), 383-458 (install/remove), 1180-1240 (`rex action`), 1475-1497 (runtime builder: `Home::Herdr` → `with_herdr_runtime`, `Home::Rex` → `rex_bridge::ensure` + `mux::connect`).
- Env detection: Herdr `HERDR_SOCKET_PATH/WORKSPACE_ID/PANE_ID/PLUGIN_STATE_DIR` (locator.rs `herdr_var`). Rex `REX_BLOCK`, `REX_SERVER` (`REX_SESSION` no longer read), default socket `~/Library/Application Support/rex/server.sock` or `$XDG_RUNTIME_DIR/rex/server.sock` (home.rs rex_claim).

Counts (production code, test files excluded):
- 139 lines name `MuxKind::Rex|Herdr`, `Home::Rex|Herdr|RexDeferred`, or `REX_SCHEME`, across 32 files: locator 19, main 16, model 14, home 14, codex_app_server 8, deferred_commands 7, spaces 6, health 6, lifecycle 5, install 5, cli 4, tour 3, popup_input 3, output 3, persona 2, naming_ui 2, rex/local 2, rex/live 2, herdr 2, mux.rs 2, integration 2, hook 2, and 1 each in shortcuts, rex_ui/sessions, rex_ui/install, relay, herdr/process, fake, message, delivery, dashboard/live_peek, dashboard/channel_create.
- About 89 `kind.text(herdr, rex)` wording sites across 23 files (health 17, output 9, naming_ui 7, lifecycle 6, agent_status_ui 6, persona 5, spaces 4, message/integration/handoff/context/codex_app_server/agent_status 3 each, ...). Changing `text`'s arity makes the compiler list all of them.
- 33 binary `== / != MuxKind::X` comparisons. The compiler does not flag these. Each needs review, because `!= Rex` silently includes hc and `== Rex` silently excludes it: health.rs:91,384,433,503; lifecycle.rs:215,528,605,2341,2371; delivery.rs:1313; message.rs:2273; naming_ui.rs:158,329; shortcuts.rs:210; integration.rs:365,2365; relay.rs:450; tour.rs:249,483,516; popup_input.rs:37; deferred_commands.rs:209; dashboard/channel_create.rs:485; dashboard/live_peek.rs:590; rex_ui/sessions.rs:22; install.rs:315; cli.rs:225; main.rs:347,363,511,612,764,1183.
- Exhaustive `match` on kind (compiler-flagged): mux.rs:38, model.rs:36/65/93, home.rs:71/443, locator.rs:140/185, cli.rs:197, hook.rs:94, persona.rs:47, codex_app_server.rs:50, main.rs:1482, deferred_commands.rs:383/974.
- Not keyed on MuxKind: install.rs:582 picks the Rex wording of the installed SKILL.md and catalog when `state/runtime/owner == "standalone"`, so "standalone" currently means Rex. A third host needs a real host field here.

## 3. Rex's non-port pieces

| Piece | Where | What | Generic or Rex-only |
|---|---|---|---|
| Bridge | src/rex_bridge.rs (669) + tests (1808) | One per server. Holds `<state>/rex-bridge/<sha256(endpoint)>.lock`. Opens `RexEvents` (rex/events.rs `classify`: Rex event → MuxEvent table, ADAPTER.md), coalesces (50 ms quiet / 250 ms max), enqueues `Marker::Event` per activated space, spawns status workers, Resync on reconnect, host_id guard, relay receive. Backoff 100 ms…5 s, gives up after 120 s. Exits on SIGTERM, on lock loss, or when the state dir is replaced | Loop shape is generic (status_queue, daemon, handle_mux_event). Code is Rex-typed (`RexEvents`, Socket) |
| Bridge start | `rex_bridge::ensure` (145-167) | Called by the Rex runtime builder (main.rs:1497), so any command or hook starts it. Also started by module.lua at server load (`rex ensure --from-server`, guarded by peer pid == parent) | Rex-only |
| UI | src/rex_ui.rs: `ACTIONS` table (35-96: activate, name, manage, doctor, status, tour, channels, pause, resume, deactivate, with alt+shift+cmd keys); `module_text` renders src/rex_ui/module.lua (rex.action + rex.bind + rex.exec `namedrop rex action <name> --endpoint --space --pane`). main.rs `rex_action_in` (1195-1215) maps Action → `naming_ui::launch_in_runtime`, activate, dashboard, pause, resume, deactivate | ACTIONS table and `rex_action_in` are host-neutral data and logic. Lua template is Rex-only |
| Labels | `Effect::Identify` → `session.set_block_label "@alias"`; RenameTab → `set_window_label`; Badges/Notify/ReloadKeybindings → Unsupported (rex.rs:813-851) | Adapter |
| Installer | scripts/install.sh (285, embedded Python, Rex-only: requires `rex`), rex_ui/install.rs (748: module, init.lua line, registration `~/.config/namedrop/rex.json`, backups, remove), rex_ui/handoff.rs (420: Herdr-to-standalone handoff), install record `~/.config/namedrop/state-directory` (locator.rs) | Install record and standalone runtime are generic. Module and init.lua are Rex-only |
| State dir | locator `state_directory` Rex arm: `NAMEDROP_STATE_DIR` → install record → `$XDG_STATE_HOME/namedrop` | Reusable for any non-Herdr host |
| Doctor | health.rs: 84 (predecessor warnings), 91-93 + 1877-1990 (ND-REX-001 module confirmed via `client.action namedrop_about`, rex/ui.rs), 384-399 (module/package mismatch), 433-443 (wrapper lacks `--runtime`), 611-645 (bind refusals), many `kind.text` | Wording sites are generic. Module checks are Rex-only |
| Agent hooks | Hooks are the same wrappers for all hosts (install.rs; SessionStart/UserPromptSubmit pass `--runtime`, `NAMEDROP_HOOK_RUNTIME` in home.rs:120). On Rex the hook learns the pane from inherited `REX_BLOCK` + `REX_SERVER`, verified by ancestry and a peer-pid probe plus `server.status`, `session.attach`, and `process` (home.rs `nearest`), then binds the session (`Place::bind`). Sandboxed Codex: `Home::RexDeferred` from the binding file | Wrappers generic. Detection, verification, and binding are Rex-only |
| Envelope `tool_environment` | integration.rs:415-434 writes `Locator::{StateDir,Endpoint,Space,Pane}.var(Name::for_endpoint(...))` → `NAMEDROP_STATE_DIR/ENDPOINT/SPACE_ID/PANE_ID` for any non-Herdr endpoint | Generic once `Name::of(Hc) = Neutral` |
| Skill text | integrations/SKILL.md (Herdr-worded, `include_str!` integration.rs:237); install.rs:874-917 rewrites it to Rex wording when the runtime owner is "standalone" | Needs a host parameter |
| Session policy / notices | persona.rs:47-60 (`.replace` Herdr→Rex), codex_app_server.rs:46-60 (REX_* texts), hook.rs:94-104 | Per-host copies |
| Relay (remote hosts) | src/relay*.rs (~6.9 k) | Rex-only. Out of scope for hc v1 |

## 4. Tests

- `FakeMux` (src/mux/fake.rs 2097 + fake/tests 2123 + strict 239+571 + fake/wire 207): a world builder (`FakeMux::world().endpoint("rex:/…").space().pane().claude().session().idle().build()`, endpoint at 1775 uses `Endpoint::parse`, so `hc:` works). `emulated()` (596) runs the real `gate::emulate_prompt` (1206). It also offers scripted outcomes, effect logs, `strict_reads/surveys`. Host-generic, and every core test runs on it.
- Conformance: src/mux/herdr/conformance.rs (845) runs the same checks via `agree()` on `FakeMux` and `HerdrMux<Wire>`, where `Wire` answers Herdr argv from the fake world (fake/wire.rs). Herdr-only. Rex has no fake-vs-adapter conformance. It uses scripted-`Wire` request-pinning tests (rex/tests.rs 1607, channel/tests 1093, control/tests 901, events/tests 749, binding/tests 926, local/tests 311, ws/tests 406). For hc: add an `hc` subject to `agree` with a fake JSON-RPC wire answering from the `FakeMux` world (like fake/wire.rs), plus request-pinning tests.
- gate.rs unit tests (175+) use a scripted `RawChannel`. A new channel can be tested the same way.
- Fixtures: `src/mux/rex/fixtures/{vt,process,hooks,events}` hold captured wire replies and event JSONL. `tests/fixtures/` holds cross-host fixtures (between-turns, final-reply, live_peek, `rex_ui.lua` pinned module).
- Live: `src/mux/rex/live.rs` (448, `#[ignore]`, `NAMEDROP_REX_LIVE` scratch server). `tests/rex_popups.py` (296) drives U5 on a scratch Rex server, opens every popup, and checks for stray helpers. Also `tests/rex_ui_live.py` (380), `rex_install_live.py` (1427), `rex_install.rs` (752), `rex_popup.rs` (312), `rex_ui.rs` (194), `rex_installer.py` (187), `rex_ensure.py` (97), `mutate_rex_install.py` (85). `tests/words_*.py` classify every host-word literal and every `kind.text` pair, so their allowlists need hc entries.
- Testbed: `./testbed rex up/down` lane (testbed/lib/rex_lane.py 239, rex_live.py 399), testbed/rex-{step6,orders,cross-session}-live.py (590/1137/953), rex-remote lab (Docker). `--inside-rex` runs Herdr in a Rex block (nesting). A hc lane would copy rex_lane.py with an isolated hc socket (memory: probes never touch real Herdr).

## 5. Popups and TUI

- Callers build `PopupSpec` via `lifecycle::apply_popup` (lifecycle.rs:1541-1553) from `naming_ui::launch_in_runtime` (naming_ui.rs:70-103) or tour/activation. The screen itself is always the same `namedrop ui run <mode>` TUI, which reads `NAMEDROP_TARGET_WORKSPACE/PANE/TERMINAL/SESSION` (naming_ui.rs:176, agent_status_ui.rs:95-114) plus the state dir and endpoint.
- Herdr: `plugin pane open --plugin namedrop --entrypoint <naming|management|doctor|agent-status|tour> --placement popup --width --height --env …` (herdr/wire.rs:788-840). The manifest `[[panes]]` run `scripts/run.sh ui run <mode>`.
- Rex: `session.new_layer` with a shell block whose command is `/usr/bin/env NAMEDROP_TARGET_*=… NAMEDROP_STATE_DIR=… <launcher> --endpoint rex:… ui run <mode>` (rex/popup.rs:6-116). It refuses when the target is in no window, runs Herdr, or already runs Namedrop. Bounds 0.6 or 0.7. popup_input.rs makes a Rex layer wait for a key on early failure.
- So hc with JS mods can either (a) have `OpenPopup` ask hc to open a floating or terminal pane running that same argv (cheapest; the whole TUI is reused, copy rex/popup.rs `popup_argv`), or (b) render natively in a JS mod reading `namedrop … --output json` (address list, doctor, status). Option (b) is new UI work outside the port, and the `Applied::Opened(reply)` contract still applies.

## 6. Size yardstick (lines, wc -l)

| Area | Prod | Tests |
|---|---|---|
| src/mux/rex.rs + rex/{agent,binding,channel,control,events,local,popup,ui,wire,ws} | 870 + 3,806 = ~4,680 (popup and ui include inline tests) | 5,993 + live.rs 448 |
| src/mux/home.rs (mostly Rex detection) + processes.rs | 583 + 359 | 1,058 + 166 |
| src/rex_bridge.rs | 669 | 1,808 |
| src/rex_ui.rs + rex_ui/{install,handoff,sessions,module.lua} | 340 + 748 + 420 + 101 + 53 = 1,662 | 372 |
| Installer scripts/install.sh (+ runtime_install.py) | 285 (+171) | tests/rex_install*.{rs,py}, rex_installer.py: ~2,450 |
| Popup/UI tests (tests/rex_popup.rs, rex_popups.py, rex_ui.rs, rex_ui_live.py) | – | ~1,180 |
| Testbed Rex lanes (excluding remote) | – | ~3,320 |
| Relay (remote, Rex-only) | ~6,900 | 676 |
| For comparison: Herdr adapter src/mux/herdr* | ~1,130 | ~2,680 incl. conformance |

A thin hc adapter, if hc has a native busy-rejecting prompt and reports sessions (Herdr-like), is about 1-1.5 k prod lines. A Rex-like adapter (emulated gate, bindings, liveness, own wire) is about 4-5 k prod plus 6 k tests. The bridge, UI, and installer add about 2.5 k more.

## Recommended layout for hc

- `src/mux/model.rs`: `MuxKind::Hc`, `HC_SCHEME = "hc:"` (prefix of the canonical daemon socket). Replace `text(herdr, rex)` with a 3-arm `text(herdr, rex, hc)` or a `Words { herdr, rex, hc }` table.
- `src/mux.rs`: `pub(crate) mod hc;` and a `connect` arm.
- `src/mux/hc.rs` (`HcMux<W>`, `connect`, impls) + `src/mux/hc/{wire.rs` (JSON-RPC client, method names, error→MuxError, ANSI conversion)`, rpc.rs` (transport over the Unix socket, budget, cancellation, the Wire/Control traits)`, events.rs` (subscribe + `classify` → MuxEvent)`, channel.rs` (RawChannel/StatusTap, only if no native gate)`, local.rs` (prove_local, canonical endpoint)`, popup.rs, binding.rs` (only if hc reports no session)`, tests.rs, fixtures/, live.rs}`.
- `src/mux/home.rs`: `Home::Hc(Place)`, `hc_claim` (hc's pane env var + socket), generalize `choose` to N candidates. Make `Place.caller` host-specific or optional.
- `src/hc_bridge.rs`: copy rex_bridge with `HcEvents`. Better: first extract a generic `bridge` loop (lock, coalesce, flush, reconnect) parameterized by an event source, and make Rex and hc both instances. A bridge is needed because hc runs headless without the GUI app, so a JS mod cannot be the event source.
- `src/hc_ui.rs` + `src/hc_ui/{install.rs, mod.js}`: reuse `rex_ui::ACTIONS` (move it to a neutral `ui_actions.rs`) and `rex_action_in` (rename to `host_action_in`). Add CLI `Command::Hc{Bridge, Ensure, Action, Sessions}` or generalize `Command::Rex` into `host <kind> …`.
- `locator.rs`: `Name::of(Hc) = Neutral`. `state_directory`: treat every non-Herdr kind like Rex. `daemon.rs`: scrub hc vars.
- `install.rs` / `integration.rs` / `persona.rs` / `hook.rs` / `codex_app_server.rs` / `health.rs`: hc wording and Doctor checks (mod installed, daemon reachable). Replace the "standalone ⇒ Rex" skill switch with a host field.
- Tests: an `hc` subject in the conformance suite, a fake JSON-RPC wire over the `FakeMux` world, `tests/hc_popups.py` modelled on `rex_popups.py`, a testbed `hc up` lane, and the words allowlists.
