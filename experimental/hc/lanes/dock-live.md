# Docking live verification

Round 2, 2026-12-06, branch `exp/hc-dock`. Changes remain uncommitted.

## Isolation

A fresh scratch root and scratch `HERDR_APP_HOME` were used through [hcx](../spike/hcx). [probe.py setup](../spike/probe.py) downloaded and checksum-verified core 0.1.23 and app 0.1.20. [Release manifests](dock-live/versions.json) record both checksums. The person's app, core, Herdr and Rex were not used.

[Commands](dock-live/commands.jsonl) replace the checkout, scratch root and home with `$REPO`, `$ROOT` and `$HOME`. Screenshots and raw GUI trees stay outside the checkout because the terminal prompt shows the username. [Visual observations and screenshot hashes](dock-live/ui.json) retain the review evidence without those images.

## Real CLI

The commands below ran the freshly built `target/debug/namedrop`, through `hcx --exec`, against the scratch app socket. No standalone Rust driver was used.

| Check | Observed result |
|---|---|
| `namedrop hc dock --json --personal-only` on shipped `main` | No change, no clone, docking hint returned. |
| `namedrop hc dock --json` | Cloned and selected `main-namedrop`; added the owned 240 px Namedrop block. |
| Repeat the same command | `changed=false`, `docked=true`; layout bytes identical. |
| `herdr-app do namedrop.status` | The command bound to Alt+Shift+S reached the shown mod as `hc action status --terminal t1`. |
| `namedrop hc dock --json --undock` | Removed the owned block; personal layout remained selected. |
| Shipped layout comparison | `main.json` remained byte-identical. |

[CLI receipt](dock-live/cli.json) records each result. [Shipped-layout hashes](dock-live/shipped-layout.json) independently confirm the before/after equality. The configured probe forwards every `hc dock` invocation to the real binary and records its arguments. It supplies an empty roster and stubs action execution to isolate mod dispatch from the separate action lane. This proves delivery to the mod, not the downstream action implementation.

## Overlay button and confirmation

1. `herdr-app do layout.switch '{"name":"main"}'` selected the shipped layout.
2. `herdr-app do mod.open '{"name":"namedrop"}'` opened the overlay. Its screenshot showed **Dock on the right** and all action buttons.
3. A native window-targeted click on **Dock on the right** changed the button to **Confirm docking**. The screenshot showed one note: "Docking makes a personal copy of the current layout that stops receiving Herdr layout updates."
4. Before confirmation, `main` remained selected, the layout file inventory was unchanged, and no `hc dock` invocation had reached the probe.
5. A second native click confirmed. The probe executed the real `namedrop hc dock`; the app selected `main-namedrop-2`, displayed the owned panel on the right, closed the Namedrop overlay, and reported no errors. The first personal clone remained intact.
6. `--undock` removed the owned panel. The shipped `main.json` remained byte-identical.

Receipts: [before](dock-live/overlay-before.json), [open](dock-live/overlay-open.json), [note with no mutation](dock-live/overlay-note.json), [confirmed layout and argv](dock-live/overlay-after.json), [undock](dock-live/overlay-undock.json). The app's unrelated first-run welcome overlay remained visible behind the Namedrop overlay; it did not prevent either click.

An additional native Alt+Shift+S check used `cua-driver` against the exact scratch process and window. [Before](dock-live/physical-key-before.json) and [after](dock-live/physical-key-after.json) show a new `hc action status --terminal t1` invocation. This supplements `herdr-app do` with the actual binding path.

## Cleanup

[Cleanup receipt](dock-live/cleanup.json) confirms the scratch app process exited, the core socket disappeared, and the stale app socket was removed only after connection refusal. The Claude launcher still pointed under `$HOME/.local/share/claude/`. No agent runtime was launched.

## Automated verification

Final command results are recorded in [checks](dock-live/checks.json). The required combined command `python3 -B tests/hc_install.py tests/install_script.py` is not a valid invocation of these standalone unittest scripts. It exits 1 with `AttributeError: module '__main__' has no attribute 'tests'`. Each file was therefore run separately with `python3 -B`.

## Changes and proving checks

| Change | Proof |
|---|---|
| `src/main.rs` early dispatch, CLI parser, shared docking operation | Seven fake-app docking tests and parser regression; real CLI receipt above. |
| Overlay opening, action buttons, docking note and confirm | 50 Node tests; native button and shortcut checks above. |
| Tests moved beside the existing harness | Both Node entry commands pass 50 tests. Packaging and installer files retain the original regular-files-only contract. |
| Personal-only installer docking and shipped-layout hint | Nine Python installer tests; fake-app Rust docking test; `--personal-only` live receipt. |
| ND-HC-004 checks the current layout and rejects failed reloads | Eleven `health::hc::tests` regressions; the overlay is explicitly distinguished from docking. |
| User documentation and wording pins | Wording inventory and mutation checks; Rust words target. |

The first full run completed 80 targets with 2,977 passed, one failed and 30 ignored. Its only failure was `words`, caused by 14 unchanged literals whose source lines moved. The existing relocation tool refreshed those pins. [First-run results](dock-live/first-full-run.json) preserve that failure rather than replacing it with the final run. The retirement timeout test and all 18 dashboard-peek tests passed, so their conditional three isolated reruns were not needed.

The first focused `words` rerun then exposed two duplicate Doctor key-status pins. The broad Doctor group duplicated entries already owned by the dedicated key-diagnostics group, which prevented automatic relocation. Removing the two duplicate rows and relocating the dedicated entries preserves both messages and their existing classification. The independent reviewer verified the two surviving pins against source lines 354 and 356.

Final full suite: **80 targets; 2,978 passed, 0 failed, 30 ignored; exit 0**. [Per-target results and selected regressions](dock-live/full-suite.json) record the final run. The focused words target also passed all 26 tests. Both earlier flaky areas passed in both full runs, with no isolated retries needed. All source fingerprints remained unchanged during the final run.

Format, clippy, build, both Node commands, both standalone Python installer scripts, the coexistence matrix, wording inventory and mutation regressions, and the host-kind guard all exited 0. The invalid combined Python invocation is recorded separately in `checks.json`.

Independent review by `gpt-6.1-sol` found an obsolete installer directory skip, which was removed. Follow-up review confirmed that protected files match the branch baseline and that the wording classifications remain unchanged. No findings remain open.
