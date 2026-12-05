# Lane C evidence

Worktree `hc-c`, branch `exp/hc-c-install`. Scratch root `/tmp/ndhc-c`, core session `nd-c`. The real app home, core, Rex installation and Herdr installation were not used.

## Installation and Doctor

`ND_HC_ROOT=/tmp/ndhc-c ND_HC_SESSION=nd-c python3 experimental/hc/spike/probe.py setup` fetched the scratch releases: core **0.1.23**, app **0.1.20**, both reported `sha256 ok`.

`ND_HC_ROOT=/tmp/ndhc-c ND_HC_SESSION=nd-c python3 experimental/hc/spike/probe.py start` started the scratch core; `server.status` reported version `0.1.23` and no live terminals.

Lane A's `hc install` CLI is not in this checkout. The real `hc_ui::run_install` function was therefore exercised through a small Rust caller at `/tmp/ndhc-c/installer-probe.rs`, linked against this checkout's built library. The caller and its JSON reports remain in the scratch root. Runtime publication used the existing `stage`, `switch`, `write_owned` and `LAUNCHER` primitives, with the actual built Namedrop binary. This proves installation behavior, not the pending CLI wiring or the entire publisher verification path.

The mod source was read from sibling Lane B at `../hc-b/integrations/herdr-app/mods/namedrop/` and copied into the scratch runtime's `herdr-app/namedrop`. Lane C did not edit Lane B's files.

Commands, all under `hcx --exec` with `NAMEDROP_STATE_DIR=/tmp/ndhc-c/state/namedrop`:

```sh
/tmp/ndhc-c/installer-probe > /tmp/ndhc-c/install-1.json
/tmp/ndhc-c/installer-probe > /tmp/ndhc-c/install-2.json
/tmp/ndhc-c/installer-probe doctor > /tmp/ndhc-c/doctor.json
```

Both installs succeeded. The custom `alt-shift-i = person.action` binding remained and was reported `shadowed`; the other four keys were `in_effect` on both runs. Installed metadata:

```text
runtime/owner: standalone
runtime/host: hc
mods/namedrop/config.json: {"namedrop":"/tmp/ndhc-c/state/namedrop/runtime/namedrop"}
```

Doctor reported ND-HC-001, ND-HC-002 and ND-HC-003 `info`. ND-HC-004 was `notice` because no app window was running. ND-HC-005 correctly reported the custom key collision. After changing only that scratch binding to `namedrop.name`, `/tmp/ndhc-c/doctor-keys-green.json` reported ND-HC-005 `info`. Doctor did not open a window or start another core.

## GUI blocker

```sh
ND_HC_ROOT=/tmp/ndhc-c ND_HC_SESSION=nd-c \
  experimental/hc/spike/hcx --app check /tmp/ndhc-c/app-home/mods/namedrop
```

Exit **134**, stderr:

```text
herdr-app: launchd checker submission failed; checking in this process (shares the caller's coalition): Bootstrap failed: 5: Input/output error
Try re-running the command as root for richer errors.
Error received in message reply handler: Connection invalid
Connection Invalid error for service com.apple.hiservices-xpcservice.
```

No sandbox bypass or root retry was attempted. No app window was opened, and the scratch `herdr-app.sock` was absent. Checking the installed mod and observing ND-HC-004 green in a running app remain blocked. `BLOCKED.md` contains the exact integration commands and expected results.

## Cleanup

`ND_HC_ROOT=/tmp/ndhc-c ND_HC_SESSION=nd-c python3 experimental/hc/spike/probe.py stop` returned `{"stopped":true}`. No scratch app was started beyond the checker process, which aborted.

## Integration contract

Wire `hc_ui::run_install(state, directories, inherited, remove, input)` before pane/home resolution. Installation reports use operation `hc.install`, removal `hc.install.remove`. Match Rex's removal/retirement gate in the CLI before calling removal, without holding a shared command lock while taking the exclusive gate.

`diagnose_hc_installation(home, state, endpoint)` is public and returns no checks for Herdr/Rex. It can report a stopped hc core before pane resolution succeeds. The regular collaboration Doctor also includes these checks for hc. ND-HC-004 requires positive shown-mod evidence from status/ls and no status errors; its real docked-layout shape still needs live integration verification. Lane E supplies the bridge-alive check.

## Local verification

All Rust commands unset `CODEX_HOME` and `CLAUDE_CONFIG_DIR` and prepend `/tmp/nd-test-platform-copy-bin` to PATH. Later builds used `CARGO_INCREMENTAL=0` after disk exhaustion.

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | Exit 0 |
| `cargo clippy --locked --all-targets --all-features -- -D warnings` | Exit 0 |
| `cargo test --locked --lib hc` | 10 passed, including installer repeat/removal/coexistence, app-home precedence, socket/version/files/keys Doctor checks, and hc notice forwarding |
| `cargo test --locked --lib codex_hook_bytes_match_1_13_for_herdr_and_rex` | 1 passed; legacy wrapper bytes preserved |
| `cargo test --locked --test integrations` | 66 passed; legacy base skill content and compactness preserved |
| `cargo test --locked --test words hc_words_do_not_claim_rex_or_tui_integration` | 1 passed |
| Three structural tests: `every_self_spawn_goes_through_the_daemon_door`, `the_self_spawn_check_catches_a_spawn_outside_the_door`, `only_fn_main_builds_this_process` | Each passed |
| `python3 -B tests/hc_install.py` | 4 passed |
| `python3 -B tests/runtime_activation.py` | 17 passed |
| `python3 -B tests/install_script.py` | 24 passed, including archive checksums and corrupt-host fallback |
| `python3 -B tests/words_literals.py` | Exit 0; inventory emitted |
| `python3 -B tests/words_literals_regression.py` | Exit 0; 23 mutations rejected |
| `python3 -B tests/mux_kind_guard.py` | Exit 0 |
| `git diff --check` | Exit 0 |

The full suite is **not green**. Its first run hit disk exhaustion while copying executable fixtures and process-denied setup in several integration targets; it was interrupted at the hanging Rex fixture. A serial library rerun completed with 1196 passed, 11 failed, 13 ignored. Three structural failures were fixed and rechecked. The remaining failures, including a fake CLI routing failure and a Rex relay retry-envelope mismatch whose causes were not established here, are listed in `BLOCKED.md`. An unrestricted integration run remains required.

The design follows Model the Domain for explicit owner/host dispatch and Make Operations Idempotent for key ownership records and repeatable writes. No commit was made, as the shared brief requires.

A scratch combined source tree at `/tmp/ndhc-c/package-source` used Lane C's packager and scripts with Lane B's mod. Packaging with the actual built arm64 Namedrop binary succeeded. Inspection of `/tmp/ndhc-c/archive/namedrop-1.13.0-aarch64-apple-darwin.tar.gz` found `scripts/hc_install.py`, `docs/herdr-app.md`, and the mod files; every entry in its SHA256SUMS matched. The additional `herdr_words_are_unchanged` and `host_pair_sites_are_reached` tests each passed.
