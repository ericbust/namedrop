# Lane A live read evidence

2026-12-04. Built `target/debug/namedrop` on `exp/hc-a-read`. Scratch herdr-core 0.1.23 only. No app or agent was started. No person's core or config was contacted.

## Setup

```sh
ND_HC_ROOT=/tmp/ndhc-a ND_HC_SESSION=nd-a python3 -I experimental/hc/spike/probe.py setup
ND_HC_ROOT=/tmp/ndhc-a ND_HC_SESSION=nd-a python3 -I experimental/hc/spike/probe.py start
```

Setup verified core 0.1.23 and app 0.1.20 SHA256s. Only the core was launched. Its initial status reported core `0ac658068cfd37de91085c5c191431bf`, PID `39385`.

A scratch `herdr-app` layout document named space `sp-nd-a`, tab `tb-nd-a`, and folder `/tmp/ndhc-a/work`. Shell terminals were created with `terminal.run`, `no_parent:true`, and exact `herdr.space`/`herdr.tab` labels. No `caller` was supplied. The app was never opened. Earlier runs proved home resolution and returned the expected unactivated-space refusal.

For the final list read, the existing scratch Namedrop SQLite database was seeded offline with one activation record. No Namedrop activation, delivery, effects, hooks or installer ran:

```sql
INSERT INTO worktrees(session_socket_id,worktree_id,activated,paused,deactivated,created_at_ms)
VALUES('hc:0ac658068cfd37de91085c5c191431bf','sp-nd-a',1,0,0,<test timestamp>);
```

The final scratch terminal was `t4`, process `88535` as read directly from `terminal.get`. Its inherited identity was:

```text
HC_TERMINAL_ID=t4
HC_TERMINAL_SOCKET=/private/tmp/ndhc-a/run/herdr-core/nd-a.sock
HC_SESSION=nd-a
```

The script ran these commands **inside that terminal**, with `NAMEDROP_STATE_DIR=/tmp/ndhc-a/namedrop-state`:

```sh
target/debug/namedrop --json address list
target/debug/namedrop --json doctor
```

## Results

`address list` exited 0:

```json
{"protocol_version":"collab/v1","status":"ok","operation":"address.list","data":[]}
```

`doctor` exited 1 with `status=needs_attention`. The only issues were `ND-MODEL-002` (no Claude executable in the intentionally isolated shell) and `ND-SETUP-003` (no supported agents were launched). It successfully inspected the hc space. The earlier false checkout-path warning was reproduced and fixed in `hc/read.rs`; it is absent from the final run. No hc-specific Doctor checks were added by this lane.

The SQLite namespace after the commands was:

```json
[["hc:0ac658068cfd37de91085c5c191431bf", "sp-nd-a", 1]]
```

`terminal.get t4` returned address `t4`, state `live`, and labels `herdr.space=sp-nd-a`, `herdr.tab=tb-nd-a`. Home verifies that this terminal's process is an ancestor of the command before accepting its inherited pane identity. Unit coverage additionally checks nesting, explicit flags, and a different target supplied by an app callback.

## One core and cleanup

Direct JSON-RPC `server.status` before and after the final commands returned the same core ID and PID `39385`. Product code never invokes `hc` or starts a core; a missing socket is Unavailable. This proves reuse of the scratch core. Global process counting was unavailable because the sandbox denies `/bin/ps`; that limitation is recorded in `BLOCKED.md`.

```sh
ND_HC_ROOT=/tmp/ndhc-a ND_HC_SESSION=nd-a python3 -I experimental/hc/spike/probe.py stop
```

Result `{"stopped":true}`. A direct Unix-socket connection afterward returned `FileNotFoundError`; the socket no longer exists. All scratch terminals belonged to that stopped core. No scratch app was started.

## Verification receipts

Final focused commands and comprehensive-check limitations are recorded in `BLOCKED.md` and `.audit/hc-a.tsv`. Runtime logs remain under `/tmp/ndhc-a/work/`, and check logs under `/tmp/ndhc-a-*.log`.

The core read API supplies no soft-wrap metadata. `Wrap::Joined` uses the same returned text as `AsDrawn`; the adapter does not invent an undocumented parameter.

## Focused check results

| Change | Command | Result |
|---|---|---|
| hc RPC, typed fixtures, locality/socket resolution, read conformance | `cargo test --locked --lib mux::hc::` | 13 passed |
| Home resolution, nesting and identity boundaries | `cargo test --locked --lib mux::home::tests` | 22 passed |
| hc command skeleton and explicit target/core replacement | `cargo test --locked --test hc_cli` | 3 passed |
| Existing Rex shared action behavior | `cargo test --locked --bin namedrop rex_action_tests` | 2 passed |
| Host guard/compiler probes, endpoint and binary isolation | `cargo test --locked --test hc_cli --test hc_room --test mux_kind_dispatch --test binary_door --no-fail-fast` | 15 passed |
| Build | `cargo build --locked --bin namedrop` | exit 0 |
| Formatting | `cargo fmt --all -- --check` | exit 0 |
| Lints | `cargo clippy --locked --all-targets --all-features -- -D warnings` | exit 0 |
| Words scanner | `python3 tests/words_literals.py` | exit 0; 794 inventory entries |
| Words scanner regression | `python3 tests/words_literals_regression.py` | exit 0; 23 rejected mutations plus table/relocation checks |
| Host source guard | `python3 tests/mux_kind_guard.py` | exit 0 |
| All targets | `cargo test --locked --all-targets --no-fail-fast` | exit 101; unresolved environment/storage/fixture failures in BLOCKED.md |
| Hc Words help | `cargo test --locked --test words hc_words_do_not_claim_rex_or_tui_integration -- --exact` | exit 101; moved source pin, Lane C integration required |

All Cargo and required scanner checks used `unset CODEX_HOME CLAUDE_CONFIG_DIR` and `PATH=/tmp/nd-test-platform-copy-bin:$PATH`. Final review by `gpt-6.1-sol` found no remaining required issues in its reviewed changes. Review coverage does not clear the failed comprehensive gate.
