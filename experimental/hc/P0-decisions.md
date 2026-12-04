# P0 host dispatch decisions

Hc means the Herdr app backed by herdr-core. Existing Herdr/Rex branches and authored strings are preserved. These source locations point at the explicit Hc arms; shared arms are intentional.

| file:line | what | hc arm | why |
|---|---|---|---|
| `src/message.rs:2276` | Remote message syntax | Skip remote-host parsing | Remote relay is Rex-only. |
| `src/hook.rs:100` | Codex shared-server hook notice | App notice and advice | App panes use Namedrop identity, not Herdr native integration. |
| `src/locator.rs:142` | Child/envelope locator names | Neutral NAMEDROP names | The app has no Herdr plugin variables. |
| `src/locator.rs:189` | State directory defaults | Same order as Rex | App is standalone: flag, neutral variable, install record, XDG/HOME default. |
| `src/persona.rs:63` | Session roster policy | App spaces and panes | Translate policy prose without changing roster data or authority rules. |
| `src/health.rs:94` | Rex module inspection | Skip | The app has no module.lua or Rex CLI. |
| `src/health.rs:391` | Rex module/package mismatch | Skip | The Rex registration file does not describe app installation. |
| `src/health.rs:444` | Legacy Rex hook wrapper diagnosis | Skip | Rex binding repair and its diagnostic are Rex-specific; app Doctor comes later. |
| `src/health.rs:519` | Remote relay diagnostics | Skip | Relay is Rex-only. |
| `src/naming_ui.rs:321` | Naming-screen activation path | Use standalone screen path | The app has no Herdr plugin; activation itself refuses until support exists. |
| `src/shortcuts.rs:213` | Install host shortcuts | Return unavailable | Neither Herdr config nor Rex Lua belongs to the app. |
| `src/delivery.rs:1317` | Unread prompt screen | Hold as unread | A failed screen read cannot prove a pane is safe to type into. |
| `src/mux.rs:41` | Host connection | MuxError::Unavailable | No app adapter is introduced in P0. |
| `src/install.rs:317` | Missing session advice | App/Namedrop hooks advice | No Herdr native plugin owns app session identity. |
| `src/install.rs:880` | Installed skill prose | App prose | Read the recorded host, not standalone ownership. |
| `src/install.rs:918` | Installed invocation environment | Neutral NAMEDROP variables | Read the recorded host, not standalone ownership. |
| `src/codex_app_server.rs:53` | Codex shared-server repair steps | HC_STEPS | Keep app pane names while preserving the actual Codex commands. |
| `src/main.rs:354` | Rex bridge entry | Reject app endpoint | Only the Rex bridge may use Rex event mechanics. |
| `src/main.rs:376` | Rex relay worker entry | Reject app endpoint | Remote relay is Rex-only. |
| `src/main.rs:529` | Rex install endpoint selection | Exclude app endpoint | The Rex installer must not claim the app. |
| `src/main.rs:631` | Herdr shortcut command guard | Do not use Rex-specific refusal | Home resolution already rejects app before plugin config can run. |
| `src/main.rs:785` | Remote bound-message validation | Use local validation | Remote-host syntax is Rex-only. |
| `src/main.rs:1208` | Rex action entry | Reject app endpoint | The Rex palette action entry remains Rex-only. |
| `src/tour.rs:250` | Tour content availability | Return unavailable | App UI and its shortcuts belong to later lanes. |
| `src/tour.rs:256` | Rex palette phrase rewrite | Skip | App availability gate returns before this Rex-only rewrite. |
| `src/tour.rs:492` | Automatic app tour | Skip as unsupported | Do not consume the once-only tour marker for an unavailable UI. |
| `src/tour.rs:499` | Detached Rex block filter | Do not apply | App panes are not Rex blocks; the app gate already skipped. |
| `src/tour.rs:536` | Unsupported Rex popup rollback | Do not apply | The app exits before writing a tour marker. |
| `src/lifecycle.rs:220` | Activation from naming screen | Return unavailable | No app activation/installer exists in P0. |
| `src/lifecycle.rs:544` | Herdr-to-Rex package handoff | Skip | App is standalone and must not run Herdr plugin handoff. |
| `src/lifecycle.rs:625` | Activation host report | Record hc | An app report must not claim Rex; existing Herdr report shape remains unchanged. |
| `src/lifecycle.rs:2364` | Closed Rex block lookup | Return no closed blocks | Rex block retirement is specific to stable Rex block IDs. |
| `src/lifecycle.rs:2397` | Missing-pane reconciliation | Use ordinary unbinding | Do not apply Rex block retirement rules to app panes. |
| `src/integration.rs:346` | Catalog prose | App space wording | Rewrite authored descriptions, preserving protocol fields and examples. |
| `src/integration.rs:381` | Catalog value/invocation prose | Apply app prose to descriptions | Standalone does not imply Rex. |
| `src/integration.rs:2388` | Catalog value/invocation prose | Apply app prose to descriptions | Standalone does not imply Rex. |
| `src/relay.rs:453` | Capture remote relay messages | Skip | Relay addresses and protocol are Rex-only. |
| `src/cli.rs:213` | Host help | Three-column help table | Keep Herdr/Rex columns intact; app hides plugin commands and uses neutral aliases. |
| `src/cli.rs:246` | Parse-error help | Read the selected endpoint even when Home resolution fails | Both explicit hc: flags and inherited NAMEDROP_ENDPOINT need app help before Home::Hc exists. Failed Herdr/Rex home resolution retains its historical Herdr help fallback. |
| `src/deferred_commands.rs:212` | Deferred remote message validation | Use local validation | Remote relay is Rex-only. |
| `src/mux/home.rs:464` | Explicit endpoint home | Return unavailable | No Home::Hc or Rex fallback; reject before contacting a host. |
| `src/mux/home.rs:483` | Neutral endpoint home | Return unavailable | No Home::Hc or Rex fallback; reject before contacting a host. |
| `src/mux/model.rs:60` | Three-way wording | Return hc argument | Every caller must provide all three hosts. |
| `src/mux/model.rs:68` | Complete authored error translation | Use app wording map | Preserve unknown strings and user data verbatim. |
| `src/mux/model.rs:91` | Attribution actor | hc | Persist the host identity without conflating app and TUI. |
| `src/mux/model.rs:120` | Endpoint probe path | Absolute path after hc:, otherwise None | Core IDs are not Unix socket paths; do not send them to Herdr. |
| `src/dashboard/channel_create.rs:488` | Rex remote channel selector | Disable | The remote-host selector is Rex-only. |
| `src/dashboard/live_peek.rs:598` | Live terminal observer | Return Unsupported with app wording | The observer uses Herdr plugin mechanics. |
| `src/rex_ui/sessions.rs:25` | Explicit Rex session survey | Reject non-rex endpoint | Never pass an app endpoint to Rex mechanics. |
| `src/popup_input.rs:40` | Early screen failure | Wait for a key | Standalone screen failures stay visible. |
| `src/mux/model.rs:53` | Endpoint scheme | hc: | Herdr paths, default, and empty values remain unambiguous. |
| `src/daemon.rs:51` | Daemon identity scrub | Remove HC_TERMINAL_ID, HC_TERMINAL_SOCKET, HC_SCOPE, HC_SESSION | Daemon-side hc access must pass the session explicitly; it cannot rely on inherited HC_SESSION. Scrubbing behavior is unchanged. |
| `src/installed_runtime/packages.rs:34` | Install host record | owner is herdr or standalone; standalone reads host rex or hc, defaulting to rex when absent | Owner values rex and hc are invalid for 1.13.0. Herdr ignores stale host metadata during takeover. |
| `src/installed_runtime/packages.rs:9` | Package ownership | Hc is standalone with app refusal wording | The app has no Herdr plugin; avoid borrowing Rex ownership identity. |
| `src/installed_runtime/retirement.rs:158` | Runtime gate/removal | Rex and Hc use standalone policy | Both own their runtime; Herdr plugin semantics remain separate. |
| `scripts/runtime.py:1162` | Runtime publication | Only standalone writes host, before package preparation | Keep owner=standalone for old executables. A first install must select its host before launcher activation prepares packages; Herdr must not add a host write or a new failure after verification. |
| `scripts/runtime_install.py:19` | Rex install ownership preflight | Refuse standalone state with host=hc | Do not overwrite a future app install with Rex. |
| `scripts/install.sh:57` | Shell installer preview ownership | Refuse standalone state with host=hc | The script remains a Rex installer. |
| `scripts/check-update.py:104` | Update source classification | Classify only owner=standalone as standalone | The app must not read Herdr plugin manifests. |
| `src/install.rs:1513` | Generated Codex hook wrappers | Defer Hc notice branches to the hook lane | Preserve all generated Herdr/Rex hook bytes and running-session approval identity. Both notice loops remain Herdr/Rex only. |
| `src/install.rs:585` | Corrupt install-owner wording | Fall back to Herdr | Preserve 1.13 error-path behavior while owner validation rejects rex/hc. |
| `src/installed_runtime/retirement.rs:142` | Busy runtime with corrupt owner | Return the busy message, using the historical Rex fallback | An owner read error must not replace the operation's busy result. Valid hc records still use app busy wording. |
| `scripts/install.sh:69` | Unreadable host metadata | Apply the same read guard as owner metadata | Report a readable-file error for directories or invalid UTF-8 and reject symlinks. |
| `scripts/runtime_install.py:24` | Host metadata preflight | Apply owner-equivalent file/type checks | Both reads propagate OSError/UnicodeDecodeError to the runtime's existing guarded error path. |
| `src/hook.rs:15` | Delivery attestation text | Share the Rex constant | Hc and Rex use the same Namedrop-authored wording; no duplicate constant is needed. |
| `src/popup_input.rs:33` | Failed-screen close policy | Rename the helper to keeps_failed_screen_open | The policy applies to standalone screens, so a Rex identity predicate was misleading. |
| `src/naming_ui.rs:173` | Observing screen pane | Exhaustive Home match | A future Home::Hc must receive an explicit policy. Existing Home arms retain behavior. |
| `src/main.rs:1768` | Mailbox wake host | Exhaustive Home match | A future Home::Hc must receive an explicit policy before inheriting Herdr wake behavior. |
| `tests/words_allowlist.json` | Unchanged plain literals | Remove 19 unnecessary literal rows and three pins for deleted host literals | Words sweep coverage, rather than extra allowances, proves the existing protocol and agent-plugin text remains valid. |

## Structural guard

`MuxKind` has no `PartialEq`, `Eq`, or `Hash`. The compiler rejects equality, equality methods, reference/Option equality and slice membership, including imported variants, aliases and `Self`. `Endpoint` keeps manual equality and hashing through a discriminant confined to `model.rs`; `HookHome` and `RouteRefusal` compare kinds through exhaustive pair matches. Their other identity fields retain their original equality rules.

`tests/mux_kind_dispatch.rs` compiles a valid exhaustive baseline against the real built library, then verifies that all eight equality/membership probes fail with the expected compiler error class. `tests/mux_kind_guard.py` scans lexical Rust tokens outside `src/mux/model.rs` for partial pattern dispatch. It rejects MuxKind patterns in `matches!`, `if let`, and `let ... else`, plus fallback arms in kind matches, including renamed/glob imports, simple local aliases, typed parameters, and braced scrutinees. The scan does not infer cross-call return types, expand macros, or resolve arbitrary destructuring. Its diagnostic names the fix: write an exhaustive match with deliberate host arms. Regression fixtures cover both rejected forms and valid exhaustive matches, strings, comments, and nested unrelated matches.

## Scope

No Home::Hc, adapter, bridge, UI, CLI command/flag, dependency, version, changelog or release change. App tours and shortcuts explicitly refuse/skip until their lanes exist. The source guard is independent of feature flags.

## Compatibility evidence

An audit against pre-P0 HEAD `b282df50125847d5e5494f85fac60542502a9111` found all 30,204 original Rust string literal occurrences retained, and every original literal/constant `text` wording pair unchanged. `runtime/host` carries the new host value while the historical owner record remains unchanged for older binaries and rollback. The installed-package test compares legacy `owner=standalone` with explicit `owner=standalone, host=rex` payloads byte for byte for both agent runtimes. Invalid owner values fall back to the exact Herdr package payload in package preparation.

## Round 1 verification history

These are the original round 1 results. Round 2 verification is recorded below.

All commands used `unset CODEX_HOME CLAUDE_CONFIG_DIR` and `PATH=/tmp/nd-test-platform-copy-bin:$PATH`. The full suite and screen fixtures ran with process access because the existing Words fixture calls `/bin/ps` outside the filesystem sandbox.

| Command | Final result |
|---|---|
| `cargo fmt --all -- --check` | Exit 0 |
| `cargo clippy --locked --all-targets --all-features -- -D warnings` | Exit 0 |
| `cargo test --locked --all-targets --no-fail-fast` | Exit 0; 78 targets; 2,874 passed, 0 failed, 30 ignored |
| `python3 tests/words_literals.py` | Exit 0; 746 inventory entries |
| `NAMEDROP_WORDS_CAPTURE=/tmp/hc-words-screens-final.jsonl python3 tests/words_screens.py "$PWD/target/debug/namedrop"` | Exit 0; 68 captured outputs |
| `python3 tests/words_literals_regression.py` | Exit 0; 23 rejected mutations plus three-arm, alias, replacement-context and relocation regressions |
| Source guard with reintroduced `kind == MuxKind::Rex` | Exit 101; diagnostic names the exhaustive-match fix; restored source exits 0 |
| `git diff --check` | Exit 0 |

Initial failures exposed the daemon's old environment count, the test process-door requirement, stale host metadata overriding a legacy Herdr takeover, and Words classification/pin gaps. These were corrected before the final full run. No flaky-test retry was needed. No baseline production bug was changed. No commits were made.

## Round 2 verification

The final complete run uses the corrected source pins and CLI usage assertion. All commands unset `CODEX_HOME` and `CLAUDE_CONFIG_DIR` and prepend `/tmp/nd-test-platform-copy-bin` to `PATH`. The full suite and standalone screen fixtures require process access for their isolated child-process checks.

| Command | Final result |
|---|---|
| `cargo fmt --all -- --check` | Exit 0 |
| `cargo clippy --locked --all-targets --all-features -- -D warnings` | Exit 0 |
| `cargo test --locked --all-targets --no-fail-fast` | Exit 0; 78 targets; 2879 passed, 0 failed, 30 ignored |
| `python3 tests/words_literals.py && python3 tests/words_literals_regression.py` | Exit 0; 742 inventory entries; 23 rejected mutations plus relocation/alias/three-arm regressions |
| `NAMEDROP_WORDS_CAPTURE=/private/tmp/hc-0r2-evidence/words-screens.jsonl python3 tests/words_screens.py "$PWD/target/debug/namedrop"` | Exit 0; 68 captured outputs |
| `python3 tests/runtime_activation.py` | Exit 0; 17 passed |
| `git diff --check` | Exit 0 |

The generated-hook pin is `1.0.0+codex.0d5fac4beb1c7595` for the fixed test paths. The same test passes in an archived `91a866f2` checkout. Reintroducing both Hc notice-loop entries changes it to `1.0.0+codex.fa9c05fc091b37e4` and fails the pin with exit 101. The `git diff 91a866f2 -- src/install.rs` hunks do not intersect the SessionStart/update-notice generator, whose complete source region also compares byte for byte with the base. Other install.rs changes remain intentional.

Compiler probes reject qualified, glob-imported, aliased, referenced, Option-wrapped, method, slice-membership and Self equality forms. Source fixtures reject partial patterns, fallback matches, local aliases, long grouped imports and braced scrutinees. Independent review rechecked its scanner and CLI findings after the corrections and found them resolved.

Initial verification exposed sandbox process restrictions and a deliberately mutated build; that run was stopped with exit 143. The next full run exited 101 only in Words, exposing stale source pins and an overly strict explicit-flag usage assertion. Those were corrected, three pins for deleted host literals were removed, and the affected Words target passed 26/26 before the final complete run. No production behavior was changed to satisfy the assertion. No commits were made; HEAD remains `37609212`.

Evidence is under `/private/tmp/hc-0r2-evidence/`, including `cargo-test-complete.log`, the baseline hook-pin test, the intentional mutation failure, and the empty `codex-hook-source.diff`. The rerunnable source-region check is `verify_codex_hook_source.py` in that directory.
