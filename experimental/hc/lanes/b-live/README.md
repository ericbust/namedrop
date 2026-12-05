# Lane B live evidence

`integrations/herdr-app/test/live.py` is the rerunnable live check. It uses only `/tmp/ndhc-b`, session `nd-b`, scratch release binaries, `hcx` and the spike's direct socket client. It refuses an existing scratch socket. It closes the app and core it starts in `finally`.

The Node harness executes a real stub binary for all ten action names and verifies the opaque terminal address `t1b`. Fake app tests cover status rendering, scope, errors, refresh spacing, notification limits and cleanup.

The app's shipped macOS 0.1.20 keymap was read from the earlier isolated spike home at `/private/tmp/claude-501/ndhc/app-home/keys.json` and copied to the test fixtures. All five proposed shortcuts are collision-free in that keymap. Linux keyboard dispatch has not been checked live.

## Integrator live run (2026-12-05)

`ND_HC_ROOT=/tmp/ndhc-b ND_HC_SESSION=nd-b python3 -I integrations/herdr-app/test/live.py` exited 0 outside the sandbox. All five key commands reached the stub as `hc action <name> --terminal t1`, the Doctor stub's stderr showed as an error toast, and `herdr-app status` listed no mod errors. `argv.jsonl` and `status.json` are its receipts. The runner also writes `roster.png`, `error-toast.png` and raw app logs; they stay local because they show the machine's shell prompt and paths. The screenshots showed every status row docked at the right edge and the toast at the bottom right.

Docking, as observed with app 0.1.20:
- `mod.open {name:"namedrop"}` shows the mod as a centred modal overlay that dims the window. Commands reach it, but it cannot stay open while someone works.
- Herdr never docks a mod into the shipped `main` layout, which is read-only and replaced on every start.
- On a personal layout (`layout.clone`), Herdr docks a mod folder at `mod.json`'s place only the first time it sees that folder. A folder it has already seen is not docked again.
- A `{"type":"block","content":{"mod":"namedrop"},"size":{"px":240}}` child of the personal layout's root row docks it reliably. The runner now does this in a scratch `nd-live` layout.
- Mod commands, and so the default keys, reach only a shown copy. On `main` without the dock the keys do nothing.
