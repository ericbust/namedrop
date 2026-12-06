# Lane D live findings

2026-12-06, round 3. The person's decision supersedes the round 1 refusal of `done`. Scratch herdr-core 0.1.23 and Herdr app 0.1.20 come from `probe.py setup` and run only through `spike/hcx`. Claude runs as `claude-personal`, with `DISABLE_AUTOUPDATER=1` and the real HOME. The real Herdr, Rex, default core and app configuration are untouched.

## The decision

For `done`, Namedrop types only a short, single-line note. The note starts with `: `, the shell no-op builtin. Its bytes are restricted to ASCII letters, digits, spaces, `.`, `,`, `-`, `_`, `@` and `:`. The adapter validates the completed note before sending it. No message body, channel recap, fallback shell wrapper, or agent-authored instruction is typed.

The note says a Namedrop message is waiting and tells the agent to read its hook context, or run `namedrop delivery inbox` if that context is absent. That command is prose inside the no-op line. It cannot execute in a shell. Optional sender names pass Namedrop alias and workspace validation again; any invalid or uncertain name removes the entire sender label. A remote sender reads `from @alias in workspace`. The note never contains `#`, which can trigger zsh pattern expansion.

A SHA-256 digest binds the note to the entire original pointer prompt, including its message body. The UserPromptSubmit hook rebuilds the expected note from an outstanding durable delivery and requires exact byte equality, the same current registered session, an hc host and an unpresented pointer. Altered text, surrounding whitespace, a draft, a wrong or missing session, other hosts and replay do not authenticate or consume the pointer.

For an authenticated note, hook context supplies the trusted details and explicitly untrusted JSON-quoted body and recap. Body space is reserved before command/roster space. Large content gets an explicitly shortened, valid JSON-quoted prefix plus the exact bound inbox command needed to read the full body and recap before replying. Context stays within its host budget. Existing full pointer prompts and hook output on Herdr/Rex are unchanged.

`idle` still sends the full original prompt with `if:"idle"`, which hc checks after any draft hold. Lines, keys, session binding, error-kind mapping and the 65-second input budget retain round 1 behavior.

## The gate and remaining race

Before a `done` send, the adapter builds the inert note, rereads the terminal and requires it to remain live, reported, in `done`, with the same exact `status.app`, program pid and expected agent/session identity. Blocked, error, authentication, null-status and changed-program cases do not type. The adapter then calls plain `terminal.send` with the note, omitting `if`, `force` and `caller`.

There is still a race after the last terminal read and throughout hc's draft hold. The agent can exit after that read, and hc can then paste the note into the login shell. When the shell draft is empty, the note runs only the shell's no-op builtin. No message body or agent-written command can reach that shell. hc appends the note to an existing shell draft and submits the combined line. If the person has typed a shell command, the note's words become that command's arguments. The leading `:` only makes a standalone note a no-op; it does not neutralize a command already in the draft. Draft merging remains unsafe and unobservable. Upstream still needs an atomic expected-program guard checked after every hold, and an explicit held/merged result.

A successful `terminal.send` reply with non-null program status and `started` is `Delivered`, including `started:false`. This records submission and receipt through the same delivery path as Herdr and Rex, so the hook and `delivery inbox` can authenticate the attempt. Our own timeout, transport loss after a write, malformed replies and null status or `started` remain `Ambiguous` and are never retried. Submission does not prove that hc avoided a human draft.

Only a prompt carrying the delivery path's durable `InputOwner::Delivery` can become a done note. Registration, Doctor and other prompts to a done agent return `Declined(OnEvent)` without typing. Registration restores the challenge to `Challenged`; Doctor reports that the prompt was not sent.

## Round 1 findings retained

Claude remains `status.app:claude-code, state:done` after `terminal.get`, `terminal.read`, a timer, setting `herdr.seen`, app focus and actual viewing. The app may display Idle while core still reports done. Esc, Ctrl+U and `terminal.interrupt` do not acknowledge done. `if:"idle"` then returns `status_mismatch`; `if:"done"` and `if:"idle|done"` return `invalid_params`. The 0.1.23 API has no acknowledgement, status-setting or draft-query operation.

Recorded evidence remains in `src/mux/hc/fixtures/d_{done,ack,viewed,schema}.jsonl`. The previous round's delivery/refusal evidence is `d_delivery.jsonl`; it records the old gate, not the new acceptance result. Round 1's full findings and receipts are preserved in commit `8fcf7f34`.

## Proving tests

- `src/pointer/hc_note.rs` tests the validator across every ASCII byte inserted at every note position, rejects Unicode/control/history/metacharacter cases, exercises hostile bodies and names, and proves body changes change the digest. A mutation admitting semicolons must fail the validator test.
- The same Rust tests pass production-built notes to `tests/hc_note_shell.py`. Scratch interactive zsh, bash and sh each execute three generated notes. Each note returns status 0, emits no output, creates no file, and preserves the current directory.
- `src/mux/hc/input/tests.rs` checks unchanged idle bytes, exactly one plain note send after the second read, every unsafe recheck state/program change, ambiguous changed/null replies and timeouts, and no retries.
- The offline `tests/hc_note_live.rs` fixture checks fresh-pointer rejection without presentation, correct-session body injection exactly once, replay, and oversized-body context with the exact inbox command.
- `tests/hc_delivery.py` launches the scratch core/app and real Claude. Live delivery uses the real hc adapter through the real mailbox drain, with a durable delivery owner recorded before typing. The actual UserPromptSubmit input runs through the product hook and `delivery inbox`; the real agent's Stop payload settles its exact attempt. This does not test the installer or the bridge. Exact assistant replies are read from Claude's transcript, independently of screen echoes.

## Round 2 live evidence, superseded

The process-enabled acceptance run exited **0**, retaining `/private/tmp/ndhd-w1r54z9o`. `delivery.jsonl` records the adapter calls and outcomes, `hooks.jsonl` records actual hook input/output, `idle.prompt` and `done.prompt` retain the original full prompts, `done.note` contains only the inert note, and `replies.json` contains exactly `HC_DELIVERY_IDLE_ONCE` and `HC_DELIVERY_DONE_ONCE`, once each. The body was absent from the done note and present in authenticated hook context. Fresh changed-hash, whitespace, draft, wrong-session and foreign-host probes failed authentication; replay failed after presentation.

After Claude reported done, `/exit` returned to a live shell. A delivery against the stale agent was `Declined(OnEvent, "Herdr app terminal has no agent status")`; the sentinel file was absent and its command was not pasted. Those round 2 sends returned `Ambiguous`; that acknowledgement prevented production hook authentication and is superseded by the round 3 results below.

`readlink ~/.local/bin/claude` remained `~/.local/share/claude/versions/2.1.337`. The harness records this in `claude-readlink.txt` after every run. The first sandboxed attempt could not launch the scratch GUI app; it timed out before delivery, retained `/private/tmp/ndhd-83o8xmy3`, and preserved the same symlink. The process-enabled run resolved that environment limitation.

## Round 2 receipts

All checks unset `CODEX_HOME` and `CLAUDE_CONFIG_DIR` and put `/tmp/nd-test-platform-copy-bin` first on PATH. Full tests and live GUI tests use process access. The sandbox-only words run failed its existing Rex process fixture; the process-enabled full-suite result below is authoritative.

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | Exit 0 |
| `cargo clippy --locked --all-targets --all-features -- -D warnings` | Exit 0 |
| `cargo test --locked --lib pointer::hc_note -- --nocapture` | Exit 0; 3 passed, including nine real-shell note executions |
| `cargo test --locked --test binary_door --test hc_note_live` | Exit 0; 6 passed, 1 live helper ignored |
| `cargo test --locked --test words --no-fail-fast` | Exit 0; 26 passed |
| `python3 tests/words_literals.py` | Exit 0; 903 inventory entries |
| `python3 tests/words_literals_regression.py` | Exit 0; 23 mutations rejected plus table/alias/relocation checks |
| `python3 tests/mux_kind_guard.py` | Exit 0 |
| `python3 -B tests/hc_delivery.py` | Exit 0; idle full prompt once, done note once, exact replies once, stale-agent shell refusal |
| `git diff --check` | Exit 0 |
| Diff of `src/mux/herdr{.rs,/}` and `src/mux/rex{.rs,/}` | Empty; all 47 module files and the original pointer builder remain byte-identical |
| `RUST_TEST_THREADS=4 cargo test --locked --all-targets --no-fail-fast` | Exit 0; 81 targets, 2991 passed, 0 failed, 32 ignored |

The semicolon-whitelist mutation failed with exit 101 and was restored before final checks. Independent review reproduced and then verified fixes for wrong-session note authentication and oversized hook context. The broader suite caught a new test helper bypassing the repository's isolated process door; using that door fixed all five guard tests. The new hc-only excerpt wording required one words classification, which was added before the successful words rerun. Earlier full runs were stopped after these corrections so the final run can verify a consistent tree.

Logs are `/tmp/hcd2-{clippy,shell,note-auth,door-auth,mutation,word-regression}.log`, `/tmp/hcd2-final-{live,words}.log`, and `/tmp/hcd2-verified-tests.log`. Round 2 was committed as `6bb6774e`; round 3 changes remain uncommitted.


## Round 3 live evidence

`python3 -B tests/hc_delivery.py` exits 0. The final run retains `/private/tmp/ndhd-q18ep0vx` and `/tmp/hcd3-live.log`. Its core and app checksums match herdr-core 0.1.23 and Herdr app 0.1.20. Claude runs as `claude-personal`, with its real HOME and `DISABLE_AUTOUPDATER=1`.

The real CLI SessionStart hook binds session `8f9dd629-dc63-4bc5-b821-091c170edd5f`. Live dispatch uses actual hc discovery and the real adapter through `send_operator_message` and `drain_mailboxes`, with no seeded successful input outcome. Each state's `pane-effects/*.json` records `InputOwner::Delivery` with the same endpoint, space, binding, attempt and agent session as its durable attempt. The observer forwards the original `PaneInput` unchanged and requires the actual outcome to be `Delivered`.

`idle` receives the full pointer once. `done` receives only the inert note once, with its body absent from the note and present in authenticated hook context. Actual UserPromptSubmit callbacks call the product hook and `delivery.inbox`; both inboxes contain trusted envelopes and no held guidance. Claude's transcript contains exactly `HC_DELIVERY_IDLE_ONCE` and `HC_DELIVERY_DONE_ONCE`, once each. Actual Stop payloads and the production `turn_tasks` transcript parser feed `settle_at_stop`. `settled.jsonl` records both exact attempts as `settled`, with pointer presentation and `no_reply` dispositions, appropriate for operator messages whose final answer is shown to the person.

The real done registration event records `challenged -> dispatching -> challenged`, with no failed transition or typed note. Doctor receives `Declined(OnEvent)` and reports `Not sent, the agent did not accept it`. After `/exit`, the stale agent probe also receives `Declined(OnEvent)` for absent agent status. Its sentinel is absent and its command never appears in the shell. Replay does not authenticate the consumed note.

Evidence files are `delivery.jsonl`, `hooks.jsonl`, `settled.jsonl`, `replies.json`, the two original `.prompt` files, `done.note`, the before/after `.screen` files, and the two scratch state directories. `claude-readlink.txt` records `~/.local/share/claude/versions/2.1.337`; the symlink still points under the real Claude installation.

### Proof limits

The scratch project sets `promptSuggestionEnabled:false`. hc 0.1.23 returns plain screen text, which loses the dim style that distinguishes Claude's initial placeholder from a person's draft. With suggestions enabled, that placeholder held this fixture before any input. This test configuration avoids that separate read limitation without changing the product's draft protection.

Lane E cosmetic effects, including badges and notifications, are recorded as `Unsupported` by the test observer. The installer and bridge are outside this test. UserPromptSubmit, inbox and Stop callbacks invoke the real product functions directly from the integration-test helper; they do not test the installed CLI wrappers for those callbacks. SessionStart uses the real CLI hook.

### Round 3 focused receipts

All checks unset `CODEX_HOME` and `CLAUDE_CONFIG_DIR` and put `/tmp/nd-test-platform-copy-bin` first on PATH.

- `cargo test --locked --lib mux::hc::input::tests -- --nocapture`: exit 0, 15 passed, 1 live helper ignored.
- Forcing accepted prompts back to `Ambiguous` makes `idle_prompt_uses_native_gate_through_mux_input` fail with exit 101, `left: Ambiguous("regression probe")`, `right: Delivered`. The mutation was restored; `/tmp/hcd3-mutation.log` retains the failure.
- `python3 -B tests/hc_note_shell.py`: exit 0, three production notes in each of zsh, bash and sh, all status 0 with no output or cwd/file changes. zsh enables `extendedglob`, `nullglob`, `interactivecomments` and `globsubst`; bash enables `extglob`.
- `cargo test --locked --test hc_note_live -- --nocapture`: exit 0, 1 passed, 1 live helper ignored.
- Herdr and Rex adapter files and the original pointer builder are byte-identical to `6bb6774e`.


The initial parallel full-suite run failed the new helper's forbidden `ThisProcess` construction and the existing hc health fixture's shared `other` directory. The helper now enters the real CLI, preserving the guard. The health test passed in isolation; two existing health tests use the same process-local `root("other")`, so the final suite serializes test runners with `-- --test-threads=1`. Setting inherited `RUST_TEST_THREADS=1` instead hung an existing child-fixture line reader because libtest put its test name before the expected output; that run was stopped. CLI-only serialization leaves child process output unchanged. These verification adjustments do not change those existing tests or the product.


### Round 3 final receipts

The final full-suite command unsets `RUST_TEST_THREADS` as well as `CODEX_HOME` and `CLAUDE_CONFIG_DIR`. Only the parent test runners serialize; subprocess fixtures retain their default output behavior.

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | Exit 0 |
| `cargo clippy --locked --all-targets --all-features -- -D warnings` | Exit 0 |
| `cargo test --locked --all-targets --no-fail-fast -- --test-threads=1` | Exit 0; 81 targets, 2993 passed, 0 failed, 32 ignored |
| `python3 tests/words_literals.py` | Exit 0; 904 inventory entries |
| `python3 tests/words_literals_regression.py` | Exit 0; 23 mutations rejected plus table, alias and relocation checks |
| `python3 tests/mux_kind_guard.py` | Exit 0 |
| `python3 -B tests/hc_delivery.py` | Exit 0; real idle and done replies and settlement, registration and Doctor decline, replay rejection, stale-shell refusal |
| `python3 -B tests/hc_note_shell.py` | Exit 0; nine production-note shell executions |
| `git diff --check` | Exit 0 |
| `readlink ~/.local/bin/claude` | Exit 0; `~/.local/share/claude/versions/2.1.337` |

Logs are `/tmp/hcd3-verified-tests.log`, `/tmp/hcd3-final-{clippy,input,note-auth,shell}.log`, `/tmp/hcd3-live.log`, `/tmp/hcd3-mutation.log` and `/tmp/hcd3-words-regression.log`. The branch remains `exp/hc-d-delivery`, HEAD `6bb6774e`; all round 3 changes remain uncommitted.
