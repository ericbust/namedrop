# Lane F round 9
- [x] Reproduce it yourself on the matching surface via the driver skill (Non-negotiables), even when a debug or instrumentation protocol says to ask the user to reproduce. Supplied live report read; offline regressions reproduce the trigger. Live run skipped per user.
- [x] Binary-search the cause. HOME validation runs through hcx and connect during stop; unregister covers only Herdr.app.
- [x] Plan the fix. Model the Domain uses cached executable roots; cleanup bypasses only the HOME guard while retaining path ownership checks. Compared moving HOME checks entirely out of validate with an explicit cleanup bypass; kept launch checks intact. No agent delegation per user restriction.
- [x] Verify on the same surface. Offline fixtures cover the actual link walker, cleanup subprocesses and report. Live verification remains for coordinator.
- [x] Stage the commits so the failing repro lands before the fix in git history. skip: no commits requested; run failing tests before implementation.
- [x] Run Opening a PR. skip: in-place edits only.
- [x] Run offline lane, self-test and all required common checks; review actual diff.

Verified red to green for the three original defects. Six round 9 regressions pass. The missing-bundle mutation is rejected. No real agents, live hosts, commits or publication.
The required Rust suite exits 101 across 88 targets with 3049 passed, 1 failed and 32 ignored. The pane-effects lock test passes in isolation. A full-library recheck exits 101 on a different unmodified retention test; that test also passes in isolation. Both aggregate failures remain recorded in BLOCKED.md. Live certification is unrun per user.
