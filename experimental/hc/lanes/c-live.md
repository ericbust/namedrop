# Lane C evidence

Worktree `hc-c`, branch `exp/hc-c-install`. Round 2 uses the real CLI and shared runtime publisher. All live commands use `ND_HC_ROOT=/tmp/ndhc-c` and `ND_HC_SESSION=nd-c`. `hcx` supplies the scratch HOME, agent directories, app home, core socket and environment. No real Herdr, Rex or Herdr app installation was used. Changes remain uncommitted.

## Real CLI installation and removal

The existing scratch releases are core **0.1.23** and app **0.1.20**. `probe.py start` succeeded and reported no live terminals. This checkout's newly built `target/debug/namedrop` was staged at the publisher's standard `bin/namedrop` path.

The old round 1 function probe had published a runtime without `runtime/legacy-sessions.json`. The first shell-installer attempt stopped on that missing file. Its state was archived at `/tmp/ndhc-c/round2/probe-state`; the real publisher then created a complete scratch runtime. No product workaround or synthetic migration record was used.

These commands each exited **0**:

```sh
export ND_HC_ROOT=/tmp/ndhc-c ND_HC_SESSION=nd-c
python3 -B experimental/hc/spike/probe.py start
experimental/hc/spike/hcx --exec sh "$PWD/scripts/install.sh" --host hc --yes
experimental/hc/spike/hcx --exec sh "$PWD/scripts/install.sh" --host hc --yes
experimental/hc/spike/hcx --exec /tmp/ndhc-c/state/namedrop/runtime/namedrop hc install --remove --input-json '{"confirmed":true}' --json
python3 -B experimental/hc/spike/probe.py stop
```

`scripts/install.sh --host hc` selects `scripts/hc_install.py`, which runs `scripts/runtime.py --verify install --host hc`. The publisher stages and selects the binary, writes host metadata and mod assets, invokes the installed launcher as `hc install --input-json '{"confirmed":true}'`, and verifies its `hc.install` report and agent packages. Both shell-installer runs completed that real path.

The personal `alt-shift-i = person.action` binding survived and both installs reported its collision. `ctrl-k = person.keep` also survived. SHA256 comparisons found identical `keys.json`, mod `config.json`, hc install record, installed skill and selected binary after the second install. Metadata was `runtime/owner = standalone` and `runtime/host = hc`; mod config pointed at the scratch launcher. `hcx` resolves `/tmp` to `/private/tmp` on this host.

Removal returned:

```json
{"protocol_version":"collab/v1","status":"ok","operation":"hc.install.remove","data":{"packages_removed":true,"removed":true,"state_preserved":true}}
```

After removal, the mod, hc record and unshared skill were absent; both personal keys and the runtime state remained. Stop returned `{"stopped":true}`. No app window was started.

Raw receipts are in `/tmp/ndhc-c/round2/`: `start.stdout`, `install-{1,2}.{stdout,stderr}`, `install-{1,2}.sha256.json`, `remove.json`, `remove.stderr` and `stop.stdout`. The binary CLI tests separately prove scratch Rex registration, configuration and runtime files remain byte-identical, and shared packages remain when a Rex registration exists.

## App checker blocker

The real CLI installed the mod checked by this command:

```sh
ND_HC_ROOT=/tmp/ndhc-c ND_HC_SESSION=nd-c experimental/hc/spike/hcx --app check /tmp/ndhc-c/app-home/mods/namedrop
```

It exited **134** with:

```text
herdr-app: launchd checker submission failed; checking in this process (shares the caller's coalition): Bootstrap failed: 5: Input/output error
Try re-running the command as root for richer errors.
Error received in message reply handler: Connection invalid
Connection Invalid error for service com.apple.hiservices-xpcservice.
```

No sandbox bypass or root retry was attempted. Checking the installed mod and observing ND-HC-004 green in a running app remain blocked. `BLOCKED.md` has the exact rerun commands. Checker receipts are `round2/check.{stdout,stderr}`.

## Historical Doctor evidence

Round 1 called `hc_ui::run_install` and Doctor through `/tmp/ndhc-c/installer-probe`, a small linked Rust caller. That evidence did **not** use `namedrop hc install` or the complete publisher. Its receipts remain at the scratch root as `install-{1,2}.json`, `doctor.json` and `doctor-keys-green.json`. Round 2's real CLI evidence above supersedes its installation claims.

That older Doctor run reported ND-HC-001, ND-HC-002 and ND-HC-003 `info`. ND-HC-004 was `notice` because no window was running. ND-HC-005 reported a personal key collision and became `info` when that scratch binding was changed. These remain historical function-probe observations, not current real-CLI Doctor verification.

## Integration contract

`hc_ui::run_install(state, directories, inherited, remove, input)` runs before pane/home resolution. Operations are `hc.install` and `hc.install.remove`. The CLI applies the same state selection, retirement refusal and removed-state removal exception as Rex. It confirms removal before taking Rex's existing removal gate. Removal returns before acquiring a shared command lock, so it cannot wait on its own lock while taking the exclusive gate.

`diagnose_hc_installation(home, state, endpoint, inherited)` is public and returns no checks for Herdr/Rex. The CLI Doctor appends these checks using the environment captured by `main`, including when an hc runtime cannot connect. ND-HC-004 requires positive shown-mod evidence from status/ls and no status errors; its docked-layout shape still needs live integration verification. Lane E supplies the bridge-alive check.

## Round 2 verification

All checks unset `CODEX_HOME` and `CLAUDE_CONFIG_DIR` and prepend `/tmp/nd-test-platform-copy-bin` to PATH.

| Command | Result |
|---|---|
| `cargo fmt --check` | Exit 0 |
| `cargo clippy --locked --all-targets -- -D warnings` | Exit 0 |
| `cargo test --locked --lib hc` | 45 passed |
| `cargo test --locked --test hc_install` | 3 passed; binary install/repeat/removal, personal keys, Rex coexistence, confirmation, state selection, retirement and exclusive gate |
| `cargo test --locked --test hc_cli --test rex_install` | 6 hc CLI and 7 Rex installer tests passed |
| `cargo test --locked --test words` | Exit 101; 25 passed, `rex_words_sweep` failed at `tests/words.rs:762` spawning `/bin/ps` with PermissionDenied |
| `python3 -B tests/hc_install.py` | 4 passed |
| `python3 -B tests/install_script.py` | 24 passed |
| `python3 -B tests/runtime_activation.py` | 17 passed; existing unclosed SQLite ResourceWarnings |
| `python3 tests/words_literals.py --relocate tests/words_allowlist.json` | Exit 0; moved entries relocated; new hc removal confirmation classified |
| `python3 -B tests/words_literals.py` | Exit 0; inventory emitted |
| `python3 -B tests/words_literals_regression.py` | Exit 0; 23 mutations rejected plus relocation/table checks |
| `python3 -B tests/mux_kind_guard.py` | Exit 0 |
| `git diff --check` | Exit 0 |

Model the Domain keeps install/remove selection in the existing CLI command enum. Prove It Works led to binary-level regression tests and real shell-installer receipts. No new host abstraction, integration-mod edit, commit or push was needed. The full suite belongs to the coordinator and was not run in round 2.

## Round 3: Doctor with canonical core IDs

The old binary reproduced ND-HC-001 `notice` with `No absolute core socket was selected` for the real endpoint `hc:b432c7b446a9ef95a7b9e0e97c5339d9`. A wrong ID produced only the CLI rejection `Herdr app core identity changed`, before Doctor could inspect the installation.

Doctor now resolves the socket through `Inherited` and Lane A's `hc_socket`, then uses Lane A's direct `server.status` transport with a two-second, 64-KiB bound. It reports the version and emits ND-HC-006 for an ID mismatch. The CLI's hc-only fallback returns these installation checks when runtime connection fails, while preserving malformed-input, missing-state, and retirement rejections. Other hosts keep their existing error path.

App discovery uses the requested override, PATH, local symlink, system bundle, and user bundle order. All environment reads use `Inherited`. Missing CLI and closed-window notices differ. Doctor requires a bounded socket peer connection before running `status` or `ls`. The loaded-mod repair uses the command palette, Duplicate layout, and reinstalling or opening Namedrop. It no longer calls a split pane a dock.

The app's generated scratch `AGENTS.md` documents the symlink at lines 1021-1023 and `status` at line 926. It does not explicitly promise no autolaunch. With no socket, this release's `hcx --app status` returned exit 2, `no Herdr window ... No such file or directory`, without opening one. The product retains its own socket gate.

The final binary was built, copied to `bin/namedrop`, and installed through the real `hcx --exec sh scripts/install.sh --host hc --yes`, exit 0. Its SHA256 matched the selected installed binary. Direct core API `terminal.run` created `t4` with `no_parent:true` and space/tab labels `sp-nd-c-round3-live` / `tb-nd-c-round3-live`.

The installed runtime's real CLI returned:

| Input | Result |
|---|---|
| Correct `hc:<id>`, core 0.1.23 | ND-HC-001/002/003 `info`; exit 1 for separate activation, closed-window, and preserved key-collision notices |
| `hc:another-core` | ND-HC-006 `notice`, `Namedrop is pointed at another core`; unavailable report, exit 2 |
| Correct ID after stopping the core | ND-HC-001 `notice`; exit 2; a subsequent direct socket connection still failed, proving Doctor did not restart it |

The scratch terminal was killed and `probe.py stop` returned `{"stopped":true}`. No app window remained open. App launch and the real installed-mod check each exited 134 with macOS XPC errors. Running-window ND-HC-004 remains blocked; [BLOCKED.md](../../../BLOCKED.md) contains exact outside-sandbox commands.

Raw receipts are `/tmp/ndhc-c/round3-{before,after,mismatch,stopped}.json`, `round3-install.log`, `round3-app.log`, `round3-app-check.log`, and `round3-stop.log`.

Regression coverage is in `health::hc::tests` for canonical endpoints, version floor, malformed/status bounds, mismatched IDs, full app candidate order, inherited child settings, missing CLI, and no CLI execution without a socket. `tests/hc_cli.rs` covers mismatch/stopped-core reports and preserved rejection gates. Words relocations classify the new hc-only text and paths. Model the Domain led to typed `CoreStatus`; Fix Root Causes led to shared socket/RPC resolution; Prove It Works led to the installed-runtime checks above.

The full-suite attempt caught environment/spawn boundary violations missed by the hc filter. These were fixed by injecting `Inherited` from `main`, clearing the app child environment, and updating the existing app spawn declaration. Eight focused environment/spawn and executable-publication guard tests then passed. The hc fixture scripts now use the repository's existing executable publisher, preserving their permission-test modes.

All commands below unset `CODEX_HOME` and `CLAUDE_CONFIG_DIR` and prepend `/tmp/nd-test-platform-copy-bin` to PATH.

| Command | Final result |
|---|---|
| `cargo fmt --all -- --check` | Exit 0 |
| `cargo clippy --locked --all-targets --all-features -- -D warnings` | Exit 0 |
| `cargo test --locked --lib hc` | 49 passed |
| `cargo test --locked --test hc_cli --test hc_install` | 11 and 3 passed |
| `cargo test --locked --test executable_writes` | 2 passed |
| Library filters `identity_boundary`, `this_process_boundary`, `every_self_spawn_goes_through_the_daemon_door`, `the_self_spawn_check_catches_a_spawn_outside_the_door` | 2, 2, 1, and 1 passed |
| `cargo test --locked --test words` | Exit 101; 25 passed, known `/bin/ps` PermissionDenied in `rex_words_sweep` |
| `cargo test --locked --test words -- --skip rex_words_sweep` | Final source: 25 passed |
| `python3 -B tests/hc_install.py` | 4 passed |
| `python3 -B tests/install_script.py` | 24 passed |
| `python3 -B tests/runtime_activation.py` | 17 passed; existing SQLite ResourceWarnings |
| `python3 -B tests/words_literals.py --relocate tests/words_allowlist.json` | Exit 0; moved pins relocated and new hc-only literals classified |
| `python3 -B tests/words_literals.py` | Exit 0 |
| `python3 -B tests/words_literals_regression.py` | Exit 0; 23 mutations rejected plus relocation checks |
| `python3 -B tests/mux_kind_guard.py` | Exit 0 |
| `cargo build --locked --bin namedrop` | Exit 0; final installed runtime used above |
| `cargo test --locked --all-targets --no-fail-fast` | Interrupted, exit 130, after failures and a stalled `rex_ui` startup fixture |

The broad attempt was not green. Its log includes process-inspection PermissionDenied errors, nested `sandbox-exec` denial, and cleanup aborts. Other unresolved failures include router result, daemon process-group parsing, read-profile control, terminal-column, server-count, and release archive-count assertions. Their baseline status was not verified; they must not be described as proven sandbox failures. The release assertion observed 29 archive files where its expectation lists 23. The source-boundary and executable-publication failures found in that attempt were subsequently repaired and verified separately. The interrupted broad attempt predates those final fixes and is not a final-source full-suite pass.

Final command receipts are `/tmp/ndhc-c/round3-checks-final.json`, `round3-python-{0,1,2}.log`, `round3-all-targets.log`, and `round3-live-metadata.json`. Outside-sandbox app and broad-suite reruns are in `BLOCKED.md`. All source changes remain uncommitted.

## Round 4: probe the shown mod with ping

ND-HC-004 now calls bounded `status` and `do namedrop.ping '{}'` after the existing app-socket gate. The same executable lookup and inherited child environment serve both calls. A successful `{ "ok": true }` ping and a status errors array without a Namedrop entry produce `info`. Unrelated mod errors do not block this check. The explicit unknown-command/need-the-mod-loaded reply produces the panel-isn't-docked notice with Duplicate layout repair. Other failures remain unconfirmed notices. Diagnostics retain status and ping, replacing the old `ls` layout guess.

The mod consumes bare `ping` without executing Namedrop, raising a toast, redrawing, scheduling a timer, or spawning a task. It adds no palette entry or key. The Node test sends repeated pings without focus and then a normal action to prove the receiver continues.

The fake app CLI reproduction failed on the old code with `left: Notice`, `right: Info`. The fixed code passes. Inverting the ping-success predicate also fails that test with the same mismatch; the predicate was restored before final checks. The fake CLI matrix covers exact argv and app home, unknown command, other nonzero failure, three-second timeout, false/invalid replies, failed status, Namedrop string and structured errors, unrelated errors, and obsolete overlay evidence. The existing missing-socket test proves neither CLI call executes when the window is closed.

Model the Domain kept the two replies in the existing `Result<Value, String>` shape. Prove It Works led to fake executable tests, a mutation check, and a real runtime install. A separate read-only review found no required issues.

All requested checks unset `CODEX_HOME` and `CLAUDE_CONFIG_DIR` and prepend `/tmp/nd-test-platform-copy-bin` to PATH.

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | Exit 0 |
| `cargo clippy --locked --all-targets --all-features -- -D warnings` | Exit 0 |
| `cargo test --locked --lib hc` | 50 passed |
| `cargo test --locked --test hc_install` | 3 passed |
| `cargo test --locked --test hc_cli` | 11 passed |
| `node --test integrations/herdr-app/test/*.test.js` | 43 passed |
| `python3 -B tests/words_literals.py --relocate tests/words_allowlist.json` | 27 pins moved; final rerun 0 moved; new hc-only not-docked summary classified |
| `python3 -B tests/words_literals.py` | Exit 0 |
| `python3 -B tests/words_literals_regression.py` | Exit 0; 23 mutations rejected |
| `python3 -B tests/mux_kind_guard.py` | Exit 0 |
| `cargo build --locked --bin namedrop` | Exit 0 |

`probe.py start` started scratch core 0.1.23. The final binary was staged at `bin/namedrop` and installed with the real `hcx --exec sh scripts/install.sh --host hc --yes`, exit 0. The selected installed binary's SHA256 equals the staged binary's, and the installed mod equals the edited source. After installation, `hcx --app` aborted with signal 6 and `com.apple.hiservices-xpcservice` Connection invalid before creating its socket. The docked/undocked ND-HC-004 checks remain unverified. No app process remained, and `probe.py stop` returned `{ "stopped": true }`. [BLOCKED.md](../../../BLOCKED.md) contains the outside-sandbox commands.

Receipts are `/tmp/ndhc-c/round4/`, including `checks.json`, `doctor-{repro,tests}.log`, `mutation.log`, `node.log`, `words-{relocate-final,regression}.log`, `words-inventory.json`, `install.log`, `installed.json`, `app-installed.log`, `app-installed-launch.json`, and `stop.log`. Changes remain uncommitted.

The shared brief's broader `cargo test --locked --all-targets --no-fail-fast` run failed multiple targets and was terminated with SIGTERM at the 180-second verification limit. The library target reported 1,243 passed, 7 failed, and 13 ignored. Process-inspection denials, nested sandbox denials, and fixture cleanup aborts appear in the log. Router, daemon process-group parsing, and exclusive retirement assertions also failed; their baseline status was not verified. This is not a full-suite pass. `all-targets.{json,log}` records the run, and `BLOCKED.md` lists the observed failed targets and the outside-sandbox rerun.

An additional full Rust Words run stalled in `rex_words_sweep` after the other 25 tests passed and was interrupted with Ctrl-C, exit 130. The nested worker captured its output; the stall's cause is unverified. This differs from the earlier round's observed `/bin/ps` error. `words-rust.log` records this attempt.
`cargo test --locked --test words -- --skip rex_words_sweep` then passed all 25 selected tests. Receipt is `words-rust-filtered.log`.
