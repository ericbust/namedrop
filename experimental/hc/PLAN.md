# Herdr app + herdr-core as Namedrop's third host: plan

Date 2026-12-04. Research notes in `research/`:
`hc-capabilities.md` (hc/app API map), `port-contract.md` (what a third host touches), `old-branch.md` (the Nov `exp/herdr-app` audit), `schema.json` (hc 0.1.14 OpenRPC).

## Goal
One `namedrop` binary, one store, three hosts: Herdr TUI, Rex (beta), Herdr app on herdr-core (beta). A person can run the Herdr app with Namedrop and still use the TUI or Rex; panes on each host keep their own spaces. Nothing in the Herdr or Rex paths changes behaviour.

## Shape
- `MuxKind::Hc`, endpoint `hc:<core id>`, scope = the app space (`herdr.space` label, read via `terminal.get $HC_TERMINAL_ID`). Pane id = hc address (`t7`), stable for the life of the core's records.
- Adapter `src/mux/hc/` over hc's JSON-RPC socket (no CLI subprocesses; never autostart a core). Port the old `rpc.rs` and `hc.rs` logic, not its `Host` trait.
- Reads: `terminal.list/get/read`, `server.status`. Status from `status{state,app,kind}` (OSC 7501).
- Delivery: `terminal.send {text, if: "idle"}` is hc's own atomic busy check → Herdr-like path, no emulated gate. Omit `caller` so hc adds no `<hc>` tag. Errors map to `MuxError` and `InputOutcome` by `kind`, never by message text.
- Session identity: hc reports none → Rex-style hook-written binding (`mux/rex/binding.rs` pattern; storage in our store, mirrored to a `namedrop.session` label only if useful).
- Events: `hc_bridge` on `events.subscribe` (snapshot, then created/lost/restarted/finished/removed/status/labels/foreground; `missed` and reconnect resync). Moves and space/tab closes come from the `herdr-app` layout doc (`docs` param, core 0.1.22+), diffed by the bridge. Extract the generic loop from `rex_bridge` first.
- Effects: `Identify` + `Badges` → `namedrop.*` labels, drawn by our mod; `RenameTab` → app `tab.rename`; `Notify` → mod toast; `OpenPopup` → `hc run --bg --no-parent namedrop ui run <mode>` shown in a mod overlay (the 1.13 TUI screens, unchanged); `ReloadKeybindings` → keys.json.
- UI: one `namedrop` mod for the app (salvaged from the old branch): keys (shift-s/i/m/d/o equivalents), palette entries (app 0.1.18+), roster panel, toasts, popup overlays. Native JS screens are out of scope for v1.
- Install: `namedrop` installer gains an app step: copy the mod, merge keys.json, install agent hooks; record host in the install record (replaces the "standalone means Rex" switch at install.rs:582). Doctor: ND-HC-* checks (core reachable, version floor, mod loaded per `herdr-app status`, bridge alive).
- Minimum versions: herdr-core 0.1.23 (env-leak fix, OSC 7577 resume), herdr-app 0.1.20. Installed today: 0.1.14 / 0.1.12.
- Remote machines (`m/t7`): out of v1; refuse non-local addresses like Rex's locality rule.

## Safety rules for every agent
- Lane F's agent and installer HOME is the profile's scratch HOME. Personal HOME links may target only regular executable files under the resolved `~/.local/share/claude/versions/` or the resolved Codex release `bin/` directory that the scratch launcher runs, plus Codex's single `auth.json` link. Resolve the executable directories once at startup and use their files read-only. This covers Claude's URL-handler and Codex's arg0 links anywhere under scratch HOME. Directory links into personal HOME always fail. All other links must resolve inside the lane. The HOME check guards startup and appears separately in the final report; it must never block cleanup. Cleanup unregisters every `.app` under the lane root, including Claude's URL handler; LaunchServices `-10814` means not registered for every bundle path, including existing download copies. Claude uses the shared personal-account token wrapper, scratch `CLAUDE_CONFIG_DIR` and `DISABLE_AUTOUPDATER=1`. Codex's account directory is a real directory. Take the initial safety snapshot before starting any host or agent. Cleanup uses the marked lane root even when profile creation or HOME validation failed. Keep the post-run check of the person's Claude launcher link. This supersedes the earlier instruction to retain real HOME for Claude.
- Any `hc` call autostarts a core and (before 0.1.23) leaks the caller's env into it. Always `HC_SESSION=nd-<lane>` with scratch `XDG_STATE_HOME`/`XDG_RUNTIME_DIR` and `HERDR_APP_HOME`; never the default session, never the person's window. Upstream binaries for probes go in a scratch dir, not `~/.local/bin`.
- Never touch the real Herdr socket (existing rule). Rex probes use a scratch Rex server.
- Builds run in their own worktree; CI command `cargo test --locked --all-targets` before hand-back.

## Phases and lanes
Branch base: `experimental` fast-forwarded to `main` after #259 merges. Each lane = `exp/hc-<lane>` worktree → PR into `experimental`, label `no-release`.

### Phase 0 (serial, run in parallel with phase 1)
- **P0 make room** (one Codex build): `MuxKind::Hc` stub (`Unavailable` everywhere), `kind.text` → three-way words table, the 33 `==`/`!=` kind comparisons → exhaustive matches, install-record host field, generic bridge loop extracted from `rex_bridge`, UI action table moved to a neutral module, conformance suite takes a subject. Zero behaviour change; full CI + Rex probe + testbed must pass.
- **P1 live spike** (one agent, no repo src edits): scratch core 0.1.23 + app 0.1.20; answer the open questions in `hc-capabilities.md` (labels on moves, 7501 from Claude/Codex under hc, `send` against a booting Claude and a dialog, `caller` omission, label size, overlay focus for a TUI, reconnect across core restart, `herdr-app do <mod>.<cmd>` on a hidden mod, badge options in the 0.1.19+ layout). Record fixtures to `src/mux/hc/fixtures/`, write findings into PLAN.md.

### Phase 2 (parallel after P0 and P1 land; file sets disjoint)
- **A adapter-read**: `src/mux/hc/{rpc,wire,local}.rs`, `MuxRead`, `Home::Hc` resolution (`HC_TERMINAL_ID`, nearest-ancestor rule), endpoint parse, conformance subject over a fake JSON-RPC wire.
- **B mods**: `hc_ui/mod/` (main.js, mod.json, keys), `herdr-app check` node tests, packaging into the release archive. Talks to the binary only through existing CLI (`ui run`, `name`, `address list --json`).
- **C install + doctor + words**: installer app step, ND-HC-* checks, skill/hook/persona/Codex wording, docs (README, docs/herdr-app.md, beta wording), words-test allowlists.

### Phase 3 (stacked on A)
- **D delivery + binding**: `MuxInput` via `terminal.send if:idle`, error mapping, session binding from SessionStart hook, stale-record liveness.
- **E bridge + effects**: `hc_bridge` (events, layout-doc diff, resync), `MuxAct::apply` for all effects, popup launch with `--no-parent`.

### Phase 4 (serial)
- **F live lane**: `tests/hc_popups.py` + testbed `hc up` lane on a scratch core/app with real Claude Code and Codex: name, mention both ways, popups, Doctor clean.
- **G release**: CHANGELOG, compatibility table, Fable review of the stack, merge `experimental` → `main` on the person's word.

## Who does what
- Coordinator (this Claude session): briefs, worktrees, commits, CI, reviews, merges into `experimental`.
- Builders: Codex Sol high via `scratchpad/codex/build.sh <worktree> <brief> <scratch>` (one per lane). P1 spike: a Claude agent (needs judgement driving a live app).
- Review: one Fable 5.2 high review per PR before merge into `experimental`; an independent second read (Codex) on D and E.
