# Lane D live findings

2026-12-06. Scratch herdr-core 0.1.23 and Herdr app 0.1.20 from `probe.py setup`, launched only through `spike/hcx`. The investigation used `/tmp/ndhd`; the acceptance harness creates a fresh short `/tmp/ndhd-*` root. Real agents launched through `~/.local/bin/claude-personal`, with `DISABLE_AUTOUPDATER=1` and the existing HOME. No real Herdr, Rex, default core, or app configuration was used.

## The done gate

The core cannot acknowledge `done` to `idle`. Viewing acknowledges a turn in the app's labels and display only. It does not change the program's root status.

| Experiment | Observed result | Recorded evidence |
|---|---|---|
| Send one tiny prompt to idle Claude | `status:idle, started:true`, then Claude reports `done` | `d_done.jsonl` |
| `terminal.get`, `terminal.read`, 15-second timer | Core remains `status.app:claude-code, state:done` | `d_done.jsonl` |
| Set `herdr.seen` to current turn | Core remains `done` | `d_done.jsonl` |
| Keep terminal in a tab, `agent.focus` | Both app commands succeed; core remains `done` | `d_ack.jsonl` |
| Dismiss Welcome with a background Cua click, actually view the Claude pane | Fresh screenshot shows the pane and app agent list “Idle”; label becomes `herdr.seen:1`; `terminal.get` still reports `done` | `d_viewed.jsonl`; scratch screenshots `/tmp/hcd-window.png` and `/tmp/hcd-window2.png` |
| Esc, Ctrl+U, `terminal.interrupt` | Interrupt says `stopped`; core remains `done` | `d_ack.jsonl` |
| `terminal.send {if:"idle"}` after viewing/interrupt | `error.data.kind:status_mismatch`; nothing typed | `d_ack.jsonl`, `d_viewed.jsonl` |
| `terminal.send {if:"done"}` or `{if:"idle|done"}` | `invalid_params`; nothing typed | `d_schema.jsonl` |

The complete 0.1.23 OpenRPC method list has no acknowledgement or status-setting operation. `terminal.get`, `terminal.list`, `terminal.read`, `events.subscribe` and `terminal.attach` expose no draft field. An empty prompt drawn on the screen cannot prove the absence of hc's tracked draft, or stop somebody from starting one after the read.

## Decision and remaining blocker

Options 1 and 2 are unavailable. Option 3 cannot establish its required “no draft” precondition through this API, and it retains an unsafe window from the final program read through the entire send/draft hold. Claude can exit during that window and hc can run the text in the shell. A shorter timeout does not cancel a server-side send or close that window.

The implementation therefore declines `done` before issuing `terminal.send`. It does not implement an unconditional plain-send fallback. **Prompt delivery to done agents is blocked**, so Lane D does not meet its completion gate. The person must decide whether to accept a best-effort fallback despite the shell race, or require upstream support. A clarification is pending; elapsed time does not authorize that fallback.

Needed upstream behavior is an atomic ready-state/program guard, checked again after every hold, accepting `idle|done` only for the expected program. A no-draft/reject-draft mode or an explicit merged/held result is also needed for clean delivery acknowledgement.

## Idle results and ambiguity

Idle prompts use native `terminal.send {if:"idle"}` with a 65-second adapter budget, tightened by any caller budget. Never send `caller` or `force`. Agent prompts require a live terminal, a foreground program, `reported:true`, matching agent/session identity, and idle status. Working, blocked, error, authentication and null-status cases are explicit refusals or deferrals.

Every transport/protocol failure after attempting input is `Ambiguous`, including our timeout. Nothing retries it. Server errors retain `error.data.kind`, independently of numeric code or prose. Raw lines and keys have separate recipient semantics. The Model the Domain principle shaped the typed `Target` variants, so prompt ambiguity does not change raw line or key acknowledgement.

A successful prompt reply is also `Ambiguous`. hc does not reveal whether a human draft was held and merged. `started:true` is only a hint, and even a short call can merge an old draft whose hold is nearly over. An initial five-second timing heuristic was removed during independent review. The live harness proves actual once-only arrival by reading the real screen, separately from the adapter's acknowledgement.

## Session binding

The SessionStart/context hook verifies `HC_TERMINAL_ID` and its socket through Home, checks process ancestry/runtime, persists a core/terminal binding under `<state>/hc/sessions/`, and mirrors a bounded `namedrop.session` label. Read and input share identity projection. Liveness requires terminal state `live`, unchanged program pid, matching foreground/agent process incarnation and group, and matching reported runtime. A stale label clears session and agent identity. Unbound identity also includes the foreground incarnation so a new agent behind a persistent shell cannot reuse it.

## Validation

`tests/hc_delivery.py` builds a scratch core/app, starts a clean interactive shell and `claude-personal`, and invokes the real locked `MuxInput::deliver` path through an ignored Rust helper. It checks idle arrival exactly once, done refusal without typing, then `/exit` and refusal against the remaining shell. It returns nonzero because prompt delivery to done is an unsatisfied acceptance check. The first harness attempts exposed app snapshot lag before `terminal.keep`; it now waits for the app to learn the terminal.

Final command results and retained live evidence are recorded below after the final verification run. The real Claude symlink was checked after every live run and remained `~/.local/share/claude/versions/2.1.337`.

Final live run: `python3 -B tests/hc_delivery.py` returned **1**, retaining `/private/tmp/ndhd-ftwmxy1y/delivery.jsonl` and `app.log`. Its scrubbed exchange log is `src/mux/hc/fixtures/d_delivery.jsonl`. All Lane D changes remain uncommitted. All three Rust live invocations passed. Idle text appeared exactly once with `Ambiguous`; done returned `Declined(OnEvent)` without typing; after `/exit`, input returned `Declined(OnEvent)` and neither pasted nor executed the sentinel shell command. The final Claude symlink check passed.

The first full test invocation lacked process access and produced sandbox failures outside hc. The required suite is rerun with process access. The independent final hc review passed 30 tests with one live-only test ignored. A separate scratch mutation that allowed `done` through the gate failed `done_boot_busy_auth_error_null_and_stale_identity_never_type` as expected; restoring the source removes the mutation. An independent mapper mutation changing prompt success back to `Delivered` was also caught.

The process-enabled full run encountered one failure in the existing `final_reply::a_tracked_stop_worker_that_hits_its_deadline_warns_the_person` test. Its Herdr-shim warning list was empty after the test's 25-second wait. The isolated command `cargo test --locked --test final_reply a_tracked_stop_worker_that_hits_its_deadline_warns_the_person -- --exact` passed, exit 0, in 11.66 seconds. This is a timing-sensitive test failure; no hc path participates. The full command's result is recorded separately below.

The first process-enabled full run also failed the words target. Insertions moved 27 existing line pins, and the 16 new error literals in `hc/input.rs` needed explicit `hc-home-only` classification. Those metadata updates preserve the existing strings and allowance categories. `cargo test --locked --test words --no-fail-fast` then passed all 26 tests. The final full rerun uses `RUST_TEST_THREADS=4` to reduce contention; its receipt follows below.

The existing conformance subject is private to the Herdr/Fake suite and requires working-agent delivery, which conflicts with hc's documented deferral policy. Lane D adds actual locked `MuxInput::deliver` tests over a fake hc wire instead of changing the existing hosts' conformance expectations.

## Final receipts

All checks unset `CODEX_HOME` and `CLAUDE_CONFIG_DIR` and put `/tmp/nd-test-platform-copy-bin` first on PATH. Full tests and the Rust words target use process access for existing fixtures that invoke `/bin/ps`.

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | Exit 0 |
| `cargo clippy --locked --all-targets --all-features -- -D warnings` | Exit 0 |
| `cargo test --locked --lib mux::hc --no-fail-fast` | Exit 0; 30 passed, 1 live-only test ignored |
| `cargo test --locked --test words --no-fail-fast` | Exit 0; 26 passed |
| `python3 tests/words_literals.py` | Exit 0; 900 inventory entries |
| `python3 tests/words_literals_regression.py` | Exit 0; 23 mutations rejected plus table/alias/relocation checks |
| `python3 tests/mux_kind_guard.py` | Exit 0 |
| `python3 -B tests/hc_delivery.py` | Exit 1; idle once, done refused, exited-agent shell safety pass; done-arrival acceptance blocked |
| `git diff --check` | Exit 0 |
| Diff of `src/mux/herdr{.rs,/}` and `src/mux/rex{.rs,/}` | No changes; delivery source remains byte-identical |
| `RUST_TEST_THREADS=4 cargo test --locked --all-targets --no-fail-fast` | Exit 0; 80 targets, 2983 passed, 0 failed, 31 ignored |

The final full run passed both previously failed targets. The stop-worker deadline test passed within the full run; the words sweep passed with the relocated pins and narrow hc-input classification. Full logs are `/tmp/hcd-verified-tests.log`; clippy is `/tmp/hcd-final-clippy.log`; live acceptance is `/tmp/hcd-final-live.log`. Only the behavioral upstream blockers above remain.
