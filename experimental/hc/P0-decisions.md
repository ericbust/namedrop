# P0 host dispatch decisions

Hc means the Herdr app backed by herdr-core. Existing Herdr/Rex branches and authored strings are preserved. These source locations point at the explicit Hc arms; shared arms are intentional.

| file:line | what | hc arm | why |
|---|---|---|---|
| `src/message.rs:2276` | Remote message syntax | Skip remote-host parsing | Remote relay is Rex-only. |
| `src/hook.rs:102` | Codex shared-server hook notice | App notice and advice | App panes use Namedrop identity, not Herdr native integration. |
| `src/locator.rs:142` | Child/envelope locator names | Neutral NAMEDROP names | The app has no Herdr plugin variables. |
| `src/locator.rs:189` | State directory defaults | Same order as Rex | App is standalone: flag, neutral variable, install record, XDG/HOME default. |
| `src/persona.rs:63` | Session roster policy | App spaces and panes | Translate policy prose without changing roster data or authority rules. |
| `src/health.rs:94` | Rex module inspection | Skip | The app has no module.lua or Rex CLI. |
| `src/health.rs:391` | Rex module/package mismatch | Skip | The Rex registration file does not describe app installation. |
| `src/health.rs:444` | Legacy Rex hook wrapper diagnosis | Skip | Rex binding repair and its diagnostic are Rex-specific; app Doctor comes later. |
| `src/health.rs:519` | Remote relay diagnostics | Skip | Relay is Rex-only. |
| `src/naming_ui.rs:318` | Naming-screen activation path | Use standalone screen path | The app has no Herdr plugin; activation itself refuses until support exists. |
| `src/shortcuts.rs:213` | Install host shortcuts | Return unavailable | Neither Herdr config nor Rex Lua belongs to the app. |
| `src/delivery.rs:1317` | Unread prompt screen | Hold as unread | A failed screen read cannot prove a pane is safe to type into. |
| `src/mux.rs:41` | Host connection | MuxError::Unavailable | No app adapter is introduced in P0. |
| `src/install.rs:317` | Missing session advice | App/Namedrop hooks advice | No Herdr native plugin owns app session identity. |
| `src/install.rs:878` | Installed skill prose | App prose | Read the recorded host, not standalone ownership. |
| `src/install.rs:916` | Installed invocation environment | Neutral NAMEDROP variables | Read the recorded host, not standalone ownership. |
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
| `src/cli.rs:249` | Parse-error help | Use app help for hc: endpoint | Home is unavailable in P0 but explicit hc help still needs correct words. |
| `src/deferred_commands.rs:212` | Deferred remote message validation | Use local validation | Remote relay is Rex-only. |
| `src/mux/home.rs:446` | Explicit endpoint home | Return unavailable | No Home::Hc or Rex fallback; reject before contacting a host. |
| `src/mux/home.rs:465` | Neutral endpoint home | Return unavailable | No Home::Hc or Rex fallback; reject before contacting a host. |
| `src/mux/model.rs:43` | Three-way wording | Return hc argument | Every caller must provide all three hosts. |
| `src/mux/model.rs:51` | Complete authored error translation | Use app wording map | Preserve unknown strings and user data verbatim. |
| `src/mux/model.rs:74` | Attribution actor | hc | Persist the host identity without conflating app and TUI. |
| `src/mux/model.rs:103` | Endpoint probe path | Absolute path after hc:, otherwise None | Core IDs are not Unix socket paths; do not send them to Herdr. |
| `src/dashboard/channel_create.rs:488` | Rex remote channel selector | Disable | The remote-host selector is Rex-only. |
| `src/dashboard/live_peek.rs:598` | Live terminal observer | Return Unsupported with app wording | The observer uses Herdr plugin mechanics. |
| `src/rex_ui/sessions.rs:25` | Explicit Rex session survey | Reject non-rex endpoint | Never pass an app endpoint to Rex mechanics. |
| `src/popup_input.rs:40` | Early screen failure | Wait for a key | Standalone screen failures stay visible. |
| `src/mux/model.rs:36` | Endpoint scheme | hc: | Herdr paths, default, and empty values remain unambiguous. |
| `src/daemon.rs:51` | Daemon identity scrub | Remove HC_TERMINAL_ID, HC_TERMINAL_SOCKET, HC_SCOPE, HC_SESSION | Background workers inherit only their explicit neutral scope. |
| `src/installed_runtime/packages.rs:34` | Install host record | Explicit owner wins; standalone reads runtime/host or defaults to Rex | Preserve legacy Herdr takeover, old runtime ownership and rollback. |
| `src/installed_runtime/packages.rs:9` | Package ownership | Hc is standalone with app refusal wording | The app has no Herdr plugin; avoid borrowing Rex ownership identity. |
| `src/installed_runtime/retirement.rs:158` | Runtime gate/removal | Rex and Hc use standalone policy | Both own their runtime; Herdr plugin semantics remain separate. |
| `scripts/runtime.py:1205` | Successful runtime publication | Write real host only after activation succeeds | Keep owner=standalone for old executables and leave rollback metadata unchanged. |
| `scripts/runtime_install.py:19` | Rex install ownership preflight | Refuse hc state | Do not overwrite a future app install with Rex. |
| `scripts/install.sh:57` | Shell installer preview ownership | Refuse hc state | The script remains a Rex installer. |
| `scripts/check-update.py:104` | Update source classification | Treat hc as standalone | The app must not read Herdr plugin manifests. |

## Structural guard

`MuxKind` retains `PartialEq/Eq`: `Endpoint`, home claims and test identities derive equality; identity equality is distinct from host dispatch. `tests/mux_kind_dispatch.rs` scans Rust tokens in every `src/**/*.rs` except `src/mux/model.rs`. It rejects equality/inequality against qualified or unqualified MuxKind variants (including reversed operands), and `matches!` on variants. Its failure names the required exhaustive match and deliberate Hc arm. Strings/comments do not trigger it.

Mutation proof: adding `kind == MuxKind::Rex` in `src/hc_guard_probe.rs` made the real guard exit 101 and identify that file/line; the probe was removed and the clean guard passes.

The checked-out baseline has 33 binary production kind comparisons, including the neutral home path. All were removed or replaced by explicit exhaustive dispatch. Model-level dispatch is exhaustive too.

## Scope

No Home::Hc, adapter, bridge, UI, CLI command/flag, dependency, version, changelog or release change. App tours and shortcuts explicitly refuse/skip until their lanes exist. The source guard is independent of feature flags.

## Compatibility evidence

An audit against pre-P0 HEAD `b282df50125847d5e5494f85fac60542502a9111` found all 30,204 original Rust string literal occurrences retained, and every original literal/constant `text` wording pair unchanged. `runtime/host` carries the new host value while the historical owner record remains unchanged for older binaries and rollback. The installed-package test compares legacy `standalone` and explicit `rex` file payloads byte for byte for both agent runtimes.

## Final verification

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
