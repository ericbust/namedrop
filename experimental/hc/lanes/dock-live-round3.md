# Docking review fixes, round 3

The changes are uncommitted on `exp/hc-dock`, based on `1239072b`.

## Changes and regression coverage

| Item | Change | Proving test |
|---|---|---|
| Personal installer announcement | `scripts/hc_install.py` names the layout and prints `namedrop hc dock --undock`. | Python `test_auto_docking_uses_shared_operation_and_reports_shipped_or_closed_hint_once` checks the exact announcement. |
| Explicit undock intent | `src/hc_ui/dock.rs` stores app-local `.namedrop-dock.json`, which remembers the choice across installs and repairs. Explicit docking clears that choice. An installer check still reports an existing foreign floating panel as shown without changing that preference. | Rust `explicit_undock_survives_repeated_installs_until_explicit_dock` and `undock_preference_preserves_and_reports_a_foreign_floating_panel`. |
| Layout text and mode | `src/hc_ui/dock/layout.rs` uses local raw-value edits to preserve existing key order. The journal stores original text and mode before mutation. Unchanged undock restores exact bytes. Global serde_json features stay unchanged. | Rust `layout_bytes_and_mode_survive_row_and_wrapper_round_trips` compares bytes for row, column, stack, and block roots and checks mode `0640`. |
| Wrapper removal | Undock removes an unchanged owned wrapper and restores moved root fields. Current raw field text survives user edits. Foreign wrapper content keeps its container. | Rust `edited_wrapper_undock_keeps_user_changes_and_removes_wrapper`, `edited_wrapper_undock_preserves_current_raw_option_order`, `reordered_wrapper_children_keep_the_survivors_raw_fields`, and `undock_retains_a_wrapper_with_new_foreign_content`. |
| Shown panels | Dock and Doctor use node visibility, active stack children, saved clicks, and visible floating panels. Hidden owned panels produce guidance without duplication. | Rust `hidden_panels_do_not_prevent_visible_docking_and_floats_do`, `stacks_choose_the_first_effectively_visible_child_when_active_is_hidden`, `hidden_owned_panel_reports_how_to_show_it_without_duplication`, and Doctor visibility tests. |
| Doctor cross-check | `src/health/hc.rs` also requires successful `namedrop.ping` dispatch and attributes status errors to the exact Namedrop mod identity. | Rust `app_visibility_uses_hidden_stack_and_float_state_even_when_ping_succeeds`, `ping_failure_does_not_pass_for_a_visible_panel`, and `mod_errors_are_attributed_by_exact_identity`. |
| Old auto-docked panels | `integrations/herdr-app/mods/namedrop/main.js` uses the app-injected overlay context. A null-props panel has no dock or action buttons. | Node `panel with null props has no overlay controls`. |
| Uninstall and missing mod | `src/hc_ui/install.rs` cleans owned blocks in every layout before deleting the mod. Dock refuses an absent target mod. Failed cleanup retains the mod. | Rust `removal_undocks_owned_blocks_in_every_layout_before_removing_mod`, `failed_layout_cleanup_keeps_the_mod_installed`, and `docking_requires_the_mod_in_the_target_app_home`. |
| Shipped undock | A no-op returns `Nothing to undock`, succeeds, and has no dock hint. | Rust `shipped_undock_is_a_successful_noop_without_dock_hint`. |
| Clone reuse | Dock reuses a shown owned clone with recorded provenance, including clones from earlier rounds. | Rust `shipped_docking_reuses_an_existing_owned_clone` covers both journal and app `cloned_from` provenance. |
| Overlay errors and note | The overlay displays stdout JSON `error.message`, keeps hidden-panel guidance visible, and describes personal edits in place. | Node error tests, `hidden dock keeps the overlay open and displays the binary's show hint`, and `personal layout confirmation says edits in place without claiming a clone`. |

## Live evidence

[Round 3 checks](dock-live/round3-checks.json), [command receipts](dock-live/round3-commands.json), and [release manifests](dock-live/round3-versions.json) record the final rebuilt binary on a fresh scratch root. Core `0.1.23` and app `0.1.20` came from `probe.py setup`, which verified their archive checksums. All core, app, and Namedrop commands ran through `hcx`. Doctor's app executable was explicitly pinned to the scratch bundle.

The live run proved these results:

- Dock from shipped `main` created `main-namedrop`. Repeating dock changed no bytes. Returning to `main` and docking again reused the same clone without creating `main-namedrop-2`.
- Undock restored the personal clone byte for byte, retained mode `0644`, and left shipped `main.json` unchanged.
- A foreign floating panel stayed shown and byte-identical after explicit undock and a personal-only installer check. The undock preference remained set.
- Installer repair after explicit undock kept the layout undocked. Explicit docking restored it. A later repair printed the layout name and undock command.
- A saved active-child click hid Namedrop in a stack. Doctor reported `shown=false`. Dock added a visible block, after which Doctor reported `shown=true` and ping returned `{"ok":true}`.
- Uninstall removed owned blocks from active and inactive layouts. The inactive clone restored exactly. A scratch fixture edit replaced the foreign hidden Namedrop block with a tab before uninstall, so the app restart also proved the remaining layout stayed usable. Dock after removal refused with the install instruction.
- The scratch app exited, the core socket disappeared, and the Claude launcher remained under `$HOME/.local/share/claude/`.

[The saved live runner](dock-live/round3-live.py) produced these receipts. Its setup requires a fresh `ND_HC_ROOT` under `/tmp`, prepared with `probe.py setup`. It uses only scratch app state, closes the app and core in `finally`, and leaves raw receipts outside the checkout. Saved JSON replaces local paths and the machine name.

## Verification

[Final verification receipt](dock-live/round3-verification.json) records all 11 required command checks at exit 0. The full Rust run completed 80 targets with **2,996 passed, 0 failed, and 30 ignored**. The focused groups contain 20 docking tests, 14 Doctor tests, and 8 installer tests.

| Command | Final result |
|---|---|
| `cargo fmt --all -- --check` | Exit 0. |
| `cargo clippy --locked --all-targets --all-features -- -D warnings` | Exit 0. |
| `cargo test --locked --all-targets --no-fail-fast` | 2,996 passed, 0 failed, 30 ignored. |
| `node --test integrations/herdr-app/test/` | 62 passed, 0 failed. |
| `python3 -B tests/hc_install.py` | 9 passed. |
| `python3 -B tests/install_script.py` | 32 passed. |
| `python3 tests/words_literals.py` | Exit 0. |
| `python3 tests/words_literals_regression.py` | Exit 0. |
| `python3 tests/mux_kind_guard.py` | Exit 0. |
| `cargo build` | Exit 0. |
| `python3 -B tests/hc_coexist.py target/debug/namedrop` | Exit 0, after build. |

Checked source hashes stayed unchanged throughout the frozen run. The final built binary matches the live-run binary byte for byte. Cargo dependencies and features, `src/mux/`, and the release packaging files have no changes.

The retirement timeout regression and all 18 dashboard-peek tests passed. Their conditional three isolated reruns were unnecessary. `git diff --check` passed. HEAD remains `1239072b`; changes are uncommitted. No blockers remain. The final source is checked separately from an earlier broad run that overlapped the last review corrections. That earlier run passed every target except Words, whose compiled allowlist still held three old source-line pins. The final run uses the relocated pins.

The first sandboxed Words run failed because `/bin/ps` was denied. The first sandboxed app check failed because launchd and XPC were unavailable. The full checks and live run were rerun outside those restrictions, with the same isolated paths.

Independent review found unsafe wrapper removal, stack fallback mismatches, and edited-wrapper order loss. Each finding received a regression test and a correction. The final scoped review reported no remaining high-confidence findings. Model the Domain shaped the persistent dock journal. Prove It Works shaped the byte comparisons and scratch-app runner.
