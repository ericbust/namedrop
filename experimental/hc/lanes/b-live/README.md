# Lane B live evidence

`integrations/herdr-app/test/live.py` is the rerunnable live check. It uses only `/tmp/ndhc-b`, session `nd-b`, scratch release binaries, `hcx` and the spike's direct socket client. It refuses an existing scratch socket. It closes the app and core it starts in `finally`.

The Node harness executes a real stub binary for all ten action names and verifies the opaque terminal address `t1b`. Fake app tests cover status rendering, scope, errors, refresh spacing, notification limits and cleanup.

The updated runner keeps the scratch `nd-live` dock. After saving `roster.png`, it clears any existing toast, checks that none remains, and changes the named `@idle` terminal's `namedrop.status` from `idle` to `blocked`. It waits one second, saves `needs-you-toast.png` and `needs-you-status.json`, and requires `"toast"` in the status receipt's `overlays` array with no mod errors. The saved app 0.1.20 receipt uses string overlay IDs. The screenshot needs visual inspection to confirm the notification text.

The integrator ran this check after the fix round. `needs-you-status.json` records the toast overlay with no mod errors, and the screenshot showed `@idle needs you`.

Known limit: needs-you notifications track transitions only in the shown space while the Namedrop mod is shown. They do not monitor other spaces in the background.

The app's shipped macOS 0.1.20 keymap was read from the earlier isolated spike home at `/private/tmp/claude-501/ndhc/app-home/keys.json` and copied to the test fixtures. All five proposed shortcuts are collision-free in that keymap. Linux keyboard dispatch has not been checked live.

## Integrator live run (2026-12-05)

`ND_HC_ROOT=/tmp/ndhc-b ND_HC_SESSION=nd-b python3 -I integrations/herdr-app/test/live.py` exited 0 outside the sandbox. All five key commands reached the stub as `hc action <name> --terminal t1`, the Doctor stub's stderr showed as an error toast, and `herdr-app status` listed no mod errors. `argv.jsonl` and `status.json` are its receipts. The runner also writes `roster.png`, `error-toast.png` and raw app logs; they stay local because they show the machine's shell prompt and paths. The screenshots showed every status row docked at the right edge and the toast at the bottom right.

Docking, as observed with app 0.1.20:

- `mod.open {name:"namedrop"}` shows the mod as a centred modal overlay that dims the window. Commands reach it, but it cannot stay open while someone works.
- Herdr never docks a mod into the shipped `main` layout, which is read-only and replaced on every start.
- On a personal layout (`layout.clone`), Herdr docks a mod folder at `mod.json`'s place only the first time it sees that folder. A folder it has already seen is not docked again.
- A `{"type":"block","content":{"mod":"namedrop"},"size":{"px":240}}` child of the personal layout's root row docks it reliably. The runner now does this in a scratch `nd-live` layout.
- Mod commands, and so the default keys, reach only a shown copy. On `main` without the dock the keys do nothing.

Status words follow the TUI exactly: `status_word` feeds `popup_chrome::pill`. The pill has no case for `Done`, `Error` or `No agent`, so the TUI and this mod both show those capitalised with a hollow circle, unlike `● working` and `▲ needs you`. Fix it in `pill` first; the mod's literal test then changes with it.
