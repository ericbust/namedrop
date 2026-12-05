# Old Herdr app (hc) branch archaeology — 2026-12-04

Refs: `origin/exp/herdr-app` @ d6d5bb98 (merge-base with main 0c99f038, 364 commits, 4 first-parent merges); `origin/fix/hc-activate-hints-mods-asset` @ 6b368bb1 (+5 commits, open PR #109 → exp/herdr-app). Neither is an ancestor of main. 171 files, +33.8k/-2.2k vs base.

## Plan structure (ha/1..ha/4)
| PR | Branch | Merged | What |
|---|---|---|---|
| #83 | ha/1-host-trait | 10-31 (8112272d) | `Host` trait in `src/host.rs`, `TuiHost` in `src/host/tui.rs`; every Herdr call behind it; `LifecycleRuntime.host`; Deadline/BoundedReads → `Budget`. No behavior change. |
| #82 | ha/3-mod-shell | 10-31 (6450e9c7) | `mods/namedrop` roster + `mods/namedrop-name` dialog, raw `namedrop.name` label only; RECIPE.md, keys.json, `.github/workflows/mod.yml` (node --test). App 0.1.9 / core 0.1.14. |
| #92 | ha/2-hc-host | 11-01 (984baadf) | `HcHost` (`src/host/hc.rs`), events subscriber (`src/host/hc/events.rs`, `events/rpc.rs`), host detection, env snapshot (`src/environment.rs`), hc activation (namedrop-app package/launcher), doctor host line, fixtures. |
| #100 | ha/4-mod-wiring | 11-01 (d6d5bb98) | hidden `roster --json`, `events --ensure`, popup targets via `--hc-terminal/--hc-space`, mods wired to binary, 4 launcher mods, toasts, docs. |
| #109 (open) | fix/hc-activate-hints-mods-asset | — | hc `activate` next-steps text (closes #105), `namedrop-mods-<v>.tar.gz` release asset in `scripts/package-release.sh` + release.yml, README plain-terminal fallback (#106). |

## Architecture
### Transport: two paths
- **Foreground commands → `hc` CLI subprocess** (`HC_BIN_PATH` or `hc`, with `HC_SOCKET` injected; `src/runtime.rs:382,434`). Before each call a raw socket preflight (`connect_hc_socket`) so a missing core is reported instead of autostarted (still racy: #93 "foreground hc commands can race a core stop"; upstream fix wanted: no-autostart/`require_existing` mode).
  - argv used (golden test `src/host/hc.rs:1180-1266`): `ls --json`, `get <t> --json`, `read <t> [--lines N] --json`, `label <t> k=v… --json`, `send <t> <text> [--if idle] --json`, `interrupt <t> --timeout 2 --json`, `server status --json`.
  - Popups: `herdr-app do mod.open --name namedrop-<popup>` (`HERDR_APP_BIN_PATH`; `open_hc_popup`, runtime.rs:653; `naming`→`namedrop-name`).
- **Background subscriber + roster → raw JSON-RPC 2.0 over the Unix socket** (`src/host/hc/events/rpc.rs`, 746 lines). Newline-delimited frames, 8 MiB cap, 25 ms poll. Translates the same CLI argv to methods: `server.status`, `terminal.list {all:false,labels:{}}`, `terminal.get {terminal,caller}`, `terminal.read {terminal,caller,lines}`, `terminal.label {terminal,labels}`, `terminal.send {terminal,text,force:false,if,wait:false,timeout:null,caller}`, `terminal.interrupt {terminal,timeout:2.0}`, `events.subscribe {terminal:null,children_of:null,labels:{}}` (reply = snapshot `{terminals,seq}`; then notifications `event|missed|heartbeat`). Never runs the CLI, so can never start a core.
- Socket path (`hc_socket_path_os`, runtime.rs:216): `HC_SOCKET` → `~/.config/herdr-core/config.toml` `socket` (strict TOML validation) → `$XDG_RUNTIME_DIR` or `/run/user/<uid>` `/herdr-core/<session>.sock` → `${XDG_STATE_HOME:-~/.local/state}/herdr-core/<session>/<session>.sock`. `HC_SESSION` default `default`. On this Mac today: `~/.local/state/herdr-core/default/default.sock` exists (matches), plus a new `default.holder.<id>.sock`.
- State dir: `--plugin-state` > `NAMEDROP_STATE_DIR` > `${XDG_STATE_HOME:-~/.local/state}/namedrop/hc/${HC_SESSION:-default}` (separate store from TUI). Socket id = `hc:<core.id>`.

### Host selection (runtime.rs:74-118)
`--host tui|hc` wins; else TUI flags/`HERDR_SOCKET_PATH`/`HERDR_PANE_ID` → TUI; `--hc-terminal`/`--hc-space`/`HC_TERMINAL_ID` → hc; both set → nearer ancestor process wins (macOS walk via PROC_PIDT_SHORTBSDINFO). Env read once into `EnvironmentSnapshot`.

### Pane identity / agent status (`src/host/hc.rs`, 1270 lines)
- Discovery = `ls` + one `get` per live terminal (expensive; #94). Terminals with `/` (remote machine) rejected: "local hc terminals only".
- Space = label `herdr.space` (else `headless`); tab = `herdr.tab`; space display name from `where` label (`"Space / Tab"`).
- Alias = label `namedrop.name`; naming errors `namedrop.name.error`; counters `namedrop.awaiting`, `namedrop.attention`.
- Session identity: SessionStart hook writes labels `namedrop.session`, `namedrop.session.pid`, `namedrop.session.start` (process start time); valid only if pid alive with same start and runtime (claude/codex from argv/exe). Occupancy: session owner (foreground or background) else foreground program runtime, else Terminal.
- Status: hc `status.state` ∈ idle/working/done/blocked/error (error→blocked; unknown tolerated); background owner → "working". `reported` passed through.
- Caller identity: explicit pane; else inherited `HC_TERMINAL_ID` verified by ancestry; else unique match of agent session label; stale → error suggesting `codex --no-daemon`.

### Delivery
- `prompt`: requires live session owner (else invalidate session labels, TemporaryPreInvocation); requires foreground owner in idle/done (else DeferredUntilSettle with status_ms). idle → `send --if idle`; done → plain `send`; never `--force`. Error `kind` classification: blocked/status_mismatch → deferred; not_found/finished → temporary; `unavailable` with "nothing was typed"/"lost, waiting for its new shell" → temporary; usage/invalid_params/config/machine_unknown → definitive; else ambiguous. Sends run without `HC_TERMINAL_ID`/`HC_TERMINAL_SOCKET` so hc does not wrap text in `<hc>` notes.
- `run_in_pane` (terminal recipient): only a live shell-foreground terminal.
- Locks: `prompt_lock(state, core, pane)`, `label_lock(state)`.
- Store commit + label write are not atomic (declared gap).
- `notify` is a no-op (#93/RECIPE); tab labels unsupported.

### Events subscriber (`src/host/hc/events.rs`, 1705 lines)
Hidden `events` subcommand; one detached process per core × state dir; `launch.lock`, `lifetime.lock`, `subscriber.json`; stops on SIGTERM, stop request, or binary identity change. Handles event kinds created/restarted/lost/finished/removed/status/foreground/turn/labels (+`other` ignored). Coalesced reconcile batches: pane lifecycle (`event.pane-lifecycle` pane_closed/pane_exited, pane_moved), name reconciliation from `namedrop.name` label (label-driven naming from the mod's fallback path), counter publishing, stale session clearing, settle-resume of queued deliveries, owner watches, retry backoff 2 s→30 s. Core loss: 3 reconnects in 15 s then exit; new core → one re-subscribe. Started by `activate`, `name`, and `events --ensure` (only if a space is activated).

### Roster snapshot (`src/store/roster.rs`, 243 lines; hidden `namedrop --host hc roster --json`)
One RPC `server.status` for core id; store opened `mode=ro`; rows: alias, terminal, space, lifecycle, agent_status, waiting_on (≤50), attention, recent_replies (last 5, with message_id/from/at_ms); plus `state_directory`, `core`. Stopped core → `{"core":null,"rows":[]}` exit 0.

### Mods (`mods/`, 2163 lines total incl. tests/fixtures)
- `namedrop/` (main.js 194, model.js 126, roster.js 32, tests ~900, key fixtures for app 0.1.9): kept 300 px window overlay (`mod.json` key `namedrop-roster`, keep:true). Probes `~/.local/bin/namedrop-app --version` then `namedrop`; `exec(bin, ["--host","hc","roster","--json"])`; `watchFolder(state_directory)` filtered to `namedrop.sqlite3*` (leading + ≤1 trailing read/500 ms, watcher backoff 1→30 s); `events --ensure` at start and after read errors (≥30 s apart). Rows merge `terminals()`/`panes()`/`spaces()` with snapshot, sorted blocked>working>done/idle; "waiting on @x" replaces location; click → `run("pane.focus"|"terminal.peek")`; "Agent status" button opens `namedrop-agent-status` overlay. Toasts via `notify({title, action:{name:"agent.focus",args:{terminal}}})` for new replies and blocked transitions; ≤1/s, collapse >3; first read seeds. Missing binary → "Open releases" button.
- `namedrop-name/` (main.js 74, naming.js 59, alias.js 48, tests 244): 360 px dialog; target = props.terminal or focused().terminal; alias normalization + same-space uniqueness precheck; calls `namedrop-app --host hc --hc-terminal T --hc-space <herdr.space|headless> name <alias> --type agent|terminal`; fallback when no binary: `hc(["label", T, "namedrop.name=<alias>"])` (subscriber reconciles).
- `namedrop-{management,doctor,agent-status,tour}/` (launcher.js 49 + main.js 30 each, byte-identical except popup id): `hc run --bg --json --rm --name namedrop-<p> --cwd ~ -- <bin> --host hc --hc-terminal T --hc-space S ui run manage|status|doctor|tour`; name_taken → reuse; open overlay window 720×500 with 28 px title bar block + terminal block; close = `run("terminal.kill")`.
- keys.json (global): alt-n name, alt-shift-s roster, alt-shift-m management, alt-shift-d doctor, alt-shift-o tour. macOS Option-composition caveat in RECIPE.

### Activation / install
`namedrop --host hc activate --input-json '{"confirmed":true}'` from an app terminal: installs separate `namedrop-app` integration package (hooks with `HC_HOOK_PREAMBLE` gating on `HC_TERMINAL_ID`, `--hc-hook`), Claude permission ownership journal `~/.local/state/namedrop-app/claude-permissions.json`, and launcher `~/.local/bin/namedrop-app` → release binary (rejects foreign file there). Popup/shortcut step reports `app_managed`. Mods copied by hand into `~/.config/herdr-app/mods/`, keys merged by hand. PR #109 adds release asset `namedrop-mods-<v>.tar.gz` and hc-specific next steps.

### Docs on branch
RECIPE.md (73, herdr.dev mod-share layout), README "Install in Herdr app" (~56 lines + 24 in #109), docs/operations.md "Herdr app host" (+17), docs/compatibility.md "Herdr app target" (+12), CHANGELOG Unreleased (+9), tests/fixtures/hc/README.md (fixtures recorded from isolated herdr-core 0.1.14, 2026-10-30). Tests pin docs (`tests/hc_documentation.rs`).

## Versions targeted
- Host built against herdr-core/hc **0.1.14** (fixtures recorded there). Mods built against app **0.1.9** (key fixtures). Final live lanes on app **0.1.11** + core **0.1.16** (private sandbox copies). Linux only; "native macOS behavior is unverified".
- Installed now: `hc 0.1.14` (→ `~/.local/bin/herdr-core`), `herdr-app 0.1.12` (`~/Applications/Herdr.app`). Note: installed hc is *older* than the 0.1.16 the lanes ran on — confirm the real current hc version line (maybe 0.1.16 was a prerelease, or numbering differs).

## Stale-assumption checklist (current hc 0.1.14 / app 0.1.12)
Checked statically (strings / d.ts, no live calls):
- Still present in hc binary: `server.status`, `terminal.list/get/read/label/send/interrupt`, `events.subscribe`.
- Still present in app: labels `herdr.space`/`herdr.tab` (persisted terminals carry `herdr.space`, `herdr.tab`, `where`); mod API `exec, hc, home, watchFolder, notify, openOverlay, closeOverlay, terminals, panes, spaces, placement, focused, props, run`; actions `pane.focus`, `terminal.peek`, `terminal.kill`, `agent.focus`, `mod.open`; CLI `herdr-app do`, `herdr-app check`.
- New in hc 0.1.14 that the branch ignores or may mis-handle: `holder` processes (`default.holder.*.sock`; terminal records gained `holder`, `keep`, `restart_*`, `scope`, `news`, `noted`, `seen*`, `program_started_ms`, `last_cwd`), `hc keep` (lost programs replaced by shell — interacts with `lost`/`restarted` handling and session invalidation), remote machines (`machine add`, `--on`, `machine/t7` addresses — branch rejects `/`), `notes` config (`notes=false`), `hc schema` (JSON Schema of the API — use it to regenerate wire types), `hc wait`, `keys`, `put`.
- Risks in code: `StreamLine`'s `Method` enum (event/missed/heartbeat) has no `#[serde(other)]` → any new notification method breaks parsing; `EmptySnapshot` is `deny_unknown_fields`; `hc_config_socket` rejects config if known keys have unexpected types; send error-kind strings and the "nothing was typed"/"is lost, waiting for its new shell" message matching are brittle; `status` assumed object `{state}` from `hc get` (app's `terminals()` exposes plain word + `report`).
- Mods: app d.ts `exec` has a 30 s limit and `{cwd,on}` options; `terminals()` returns `any[]` (shape not typed); key fixtures are for 0.1.9 defaults — re-check collisions on 0.1.12; mod.json overlay schema unverified on 0.1.12 (run `herdr-app check` in an isolated `HERDR_APP_HOME` — note mod init execs the binary and `events --ensure`, so isolate state).

## Open issues / unfinished
- #93 HA-2 follow-ups: rename `src/install/owner_review_tests.rs` (1452 lines), trim TUI churn in main.rs/runtime.rs etc., bare `address list` permission rule, `events --help` under TUI, relative XDG_CONFIG_HOME socket mismatch, doctor restarts subscriber with `current_exe`, foreground CLI autostart race (needs upstream no-autostart).
- #94 per-pane Host read (delivery.rs:476, integration.rs:361/614/703/1152 do full discovery).
- #97 subscriber keeps tick-injected retries across retried snapshot batch.
- #102 hc_core_guard 100 ms preflight flake on macOS. #103 first delivery into fresh Claude session lost. #104 subscriber recreates empty store under deleted state root. #105/#106 fixed by unmerged #109.
- PR #82 gaps: `focused()` after dialog open unproven live; concurrent dialogs can save same name; `preview.png` placeholder.
- `notify` no-op on host; no tab labels; store/label non-atomic; macOS unverified; credential-copy-declined lanes used terminals not agents.

## Salvage vs main (Mux port: `src/mux/{ports,model,effect,input,gate,event,home,processes}.rs`, `herdr/`, `rex/`, `fake/`, `pane_effects.rs`, `experimental/rex/PORT.md`)
| Old piece | Size | Verdict |
|---|---|---|
| `src/host.rs` Host trait, `src/host/tui.rs`, `src/host/runtime.rs` (ha/1) | 163+1079+149 | Discard — superseded by `Mux{Read,Act,Input}` + `HerdrMux`. ("Host" now means agent CLI.) |
| Host-trait caller rewiring in lifecycle/delivery/integration/main/runtime/terminal/health etc. | ~4k lines churn | Discard. |
| `src/host/hc.rs` HcHost | 1270 | Port logic into `src/mux/hc.rs` (+`hc/wire.rs`): Terminal serde, occupancy/session-owner, status mapping, error-kind → `InputOutcome` table (Declined/Refused/Ambiguous), `--if idle` native gate (like Herdr; decide whether `done` without `--if` is acceptable vs `gate::emulate_prompt`), label effects → `Effect`/`Applied::Unsupported` for notify/tab labels, caller identity → `mux/home.rs` `Home::Hc(Place)`. Est. 600-900 lines after port. |
| `src/host/hc/events/rpc.rs` | 746 | Port nearly whole as the hc wire/transport (it already speaks pure JSON-RPC; drop the argv→method shim, call methods directly). Compare with `src/mux/rex/ws.rs`/`channel.rs`. |
| `src/host/hc/events.rs` subscriber | 1705 | Port the reconcile ideas into the main event model: translate hc events → `MuxEvent` (PaneAppeared/PaneClosed/PaneMoved/AgentStatusChanged/Resync) and reuse whatever runs `rex_bridge` (669) instead of bespoke lifecycle calls; keep lock/lifetime/ensure process mgmt (~400 lines). Name-label reconciliation is hc-specific; keep only if label fallback naming is kept. |
| Session labels `namedrop.session{,.pid,.start}` | — | Port as hc `SessionClaim` via the Rex-style binding model (`src/mux/rex/binding.rs`), storing in labels or binding file. |
| runtime.rs socket path / session / state dir / preflight | ~300 | Port nearly as-is into `mux/hc` endpoint resolution. |
| `src/environment.rs` snapshot (233), host detection (runtime.rs) | | Discard/merge into `mux/home.rs` detection (`HC_TERMINAL_ID` claim + ancestor proof, same as REX_BLOCK). |
| `src/store/roster.rs` + `roster --json` CLI | 243+ | Reuse nearly as-is (store-level, mux-agnostic); check against main's store schema (main ≫ schema 6) and `shown_roster.rs`/dashboard. |
| `events --ensure` | small | Port onto whatever main's daemon/bridge lifecycle is (`src/daemon`, `rex_bridge`). |
| Activation: namedrop-app package, `HC_HOOK_PREAMBLE`, launcher, permission journal (install.rs +589, integration.rs, lifecycle.rs) | ~1k | Port selectively; follow `rex_ui::install` (Rex module registration) pattern on main instead. |
| `mods/` (6 folders) | 2163 (≈900 src, ≈1100 tests) | Reuse nearly as-is; update CLI flags (`--host hc` etc. to main's selection), re-verify against app 0.1.12, refresh key fixtures. `ui run manage/status/doctor/tour` still exist on main. |
| keys.json, RECIPE.md, `.github/workflows/mod.yml` | 9+73+21 | Reuse; update versions, beta wording. |
| `tests/fixtures/hc/*` | ~12 files | Reuse as wire fixtures (re-record on current hc; add holder/keep fields). |
| tests/hc_*.rs (hc_subscriber 4424, hc_host 3274, hc_subscriber_burst 861, hc_session_watch 617, hc_core_guard 455, hc_identity 453, hc_partial 391, hc_lifecycle 357, hc_discovery 308, hc_subscriber_lifetime 300, hc_popup_snapshot 292, …) | ~12k | Mostly discard as code (argv-matching against old Host); mine scenarios for a `mux/hc/conformance.rs` run against `FakeMux` + scripted transport, like `mux/herdr/conformance.rs`. |
| `src/install/owner_review_tests.rs`, `src/store/mailbox_tests.rs` | 1452, 581 | Discard / mine only if hc permission ownership is ported. |
| Docs: README section, operations.md "Herdr app host", compatibility "Herdr app target", CHANGELOG lines | ~110 | Reuse prose as a starting point; rewrite flags/paths; add beta wording per house rule. |
| #109 packaging (package-release.sh +27, test +79, release.yml) | ~120 | Reuse nearly as-is. |

## Ever merged / released?
No. `git merge-base --is-ancestor origin/exp/herdr-app origin/main` → false; `git log origin/main -- mods RECIPE.md keys.json src/host/hc.rs tests/fixtures/hc` → empty; main has no `mods/`, `RECIPE.md`, `keys.json`, `src/host/`; main CHANGELOG has no Herdr app/hc/herdr-core mentions; `git log origin/main --grep` for herdr app/hc → nothing. Branch CHANGELOG entries sit under "Unreleased" on the exp branch only.
