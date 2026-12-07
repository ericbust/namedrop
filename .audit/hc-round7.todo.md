- [x] Reproduce it yourself on the matching surface via the driver skill (Non-negotiables), even when a debug or instrumentation protocol says to ask the user to reproduce. Replayed the supplied store and native transcripts without agents.
- [x] Binary-search the cause. Codex done-note rejected by the Claude-only fallback; account directory symlink rejected by policy; observer source differs from shipped mod.
- [x] Plan the fix. One canonical scratch HOME and real Codex account directory; boundary checks before launch; exact digest and hook-body matching for both agents.
- [x] Verify on the same surface. Offline native transcript fixtures and saved evidence replay. Live agents prohibited by user.
- [x] Stage the commits so the failing repro lands before the fix in git history. skip: user prohibits commits.
- [x] Run Opening a PR. skip: user requests in-place edits only.
Throughput checkpoint: fix and test HOME topology, then transcript matching, then documentation and full offline checks. No agent launch or publication.

- [x] Offline lane suite. 79 tests pass with process access.
- [x] Testbed self-test. 57 checks pass.
- [x] Format, clippy, wording regressions and kind guard. All exit 0.
- [x] Full Rust suite. Exit 0, 88 targets, 3050 passed, 32 ignored. /tmp/nd-hc-f-r7-tests.log.
- [x] Saved exchange replay. Complete judge and three-shell inertness pass without hosts or agents.
