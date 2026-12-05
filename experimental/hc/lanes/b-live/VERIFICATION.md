# Lane B verification

Base commit `ba741042a64f3af16982c4b57976f886be4852ff`, branch `exp/hc-b-mod`. All edits are uncommitted, as the common lane brief requires.

| Change | Evidence |
|---|---|
| Ten actions, config path and PATH fallback | `mod.test.js` executes a real stub binary for every action and checks its argv, including focused terminal `t1b`. |
| Raw stderr toasts and launch failures | `nonzero actions toast stderr and rejected execs toast their error`. A temporary mutation removed the exit guard and failed with notification count `0 !== 1`; `mutation.txt` records that failure. |
| Focus capture, local-only scope, finished and headless exclusions | Focus, status-render, missing-space and empty-space regressions. |
| Theme status glyphs, names and row focus | Status-render test checks displayed words, theme color tokens and `pane.focus` arguments. |
| Event-driven refresh | Fake-clock tests enforce 500 ms spacing, single flight, one trailing read, old-scope rejection and no title-driven or idle polling. |
| Needs-you notices | Tests cover first-observation seeding, saved aliases and deduplication. |
| Notification queue | Fake-clock test enforces one per second, collapse above three and preserved error severity. |
| Cleanup and app checker guard | Close regression cancels tasks and suppresses late effects; checking regression permits no subprocess calls. |
| Palette, docking and default keys | Manifest test covers all actions, right docking and collisions against the shipped macOS app 0.1.20 keymap. |
| CI | `.github/workflows/herdr-app.yml` runs the dependency-free Node suite on relevant pull requests and pushes, following the existing Channels workflow's Node setup. |

`node --test integrations/herdr-app/test/*.test.js` passed all 18 tests. `node --check` passed both production modules. `python3 -m py_compile integrations/herdr-app/test/live.py` passed.

`cargo fmt --all -- --check` passed. `cargo clippy --locked --all-targets --all-features -- -D warnings` passed. Both words checks and standalone `tests/mux_kind_guard.py` passed. These commands unset `CODEX_HOME` and `CLAUDE_CONFIG_DIR` and prepend `/tmp/nd-test-platform-copy-bin` to PATH.

The full Cargo suite runs at integration, outside the sandbox. Reply-arrival toasts wait for delivery events from the bridge (phase 3).

An independent final read approved both review fixes and found no additional high-confidence issue. It reviewed scope-generation fencing, single-flight reads, close guards, command focus capture, public app API compatibility and live-runner cleanup. This is source review, not integrated live acceptance.

Model the Domain led to action and status tables. Prove It Works led to actual stub execution, the mutation probe, and explicit separation of Node evidence from the blocked live app check.
