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

`diagnose_hc_installation(home, state, endpoint)` is public and returns no checks for Herdr/Rex. It can report a stopped hc core before pane resolution succeeds. The regular collaboration Doctor includes these checks for hc. ND-HC-004 requires positive shown-mod evidence from status/ls and no status errors; its docked-layout shape still needs live integration verification. Lane E supplies the bridge-alive check.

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
