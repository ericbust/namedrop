- [x] Reproduce it yourself on the matching surface via the driver skill. Supplied hc-f11 receipts confirm the bad expectation. Live reproduction skipped because the user prohibits real agents.
- [x] Binary-search the cause. Product return-to-source provenance and notification boundary traced.
- [x] Plan the fix. Keep agent exchanges unchanged; test one human typed mention and its returned reply. Delegation skipped per user instruction.
- [x] Verify on the same surface. Offline behavioral fixtures now; live command handed back without running agents.
- [x] Stage the commits so the failing repro lands before the fix in git history. skip: user prohibits commits.
- [x] Run Opening a PR. skip: user requests in-place edits only.

Throughput checkpoint: one writer; two code files; offline fixtures and common checks run independently after edits.

Final verification: 106 offline lane tests, 57 self-tests, full Rust suite, fmt, clippy, words, kind guard and diff checks pass. Exact live command is in BLOCKED.md. No real agents or commits.
