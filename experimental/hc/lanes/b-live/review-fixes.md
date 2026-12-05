# Lane B review fix evidence

The fixes are uncommitted. Only the Herdr app integration, its workflow and Lane B notes changed. No app or core was started during this round.

`python3 experimental/hc/lanes/b-live/review-regressions.py` copies the integration into a temporary directory, verifies current code, then replaces only `main.js`, `model.js` and the workflow with their versions from `94f50709bce7c435a1751abfb4581b6858a3a834`. The same tests produce 15 expected failures against that baseline. The script then removes individual guards and cancellation calls from copies of current code. It leaves the checkout intact.

| Review item | Regression proof against old code |
| --- | --- |
| 1. Duplicate mod copies | Error-toast and collapsed-burst tests expected no action but received `mod.open`. |
| 2. Overlay during render | The timer-deferral test received `notify during render`. First-observation and saved-alias tests also failed at that boundary. |
| 3. Literal status contract and workflow | The literal status test received `✓ done` instead of Rust's `○ Done`. The rendered roster test failed. The workflow test found zero path entries instead of two per Rust source. Reversing the current roster sort separately fails the literal order assertion. |
| 4. Missing and unknown statuses | The absent-status test received `unknown` instead of an empty word. The unknown-word and inherited-property cases failed their literal glyph and word expectations. A named shell without status now renders `○ No agent`, and idle uses `●`. |
| 5. Shown-space notices | The scope-change test received `@writer needs you` after switching away, instead of only the previously delivered `first` toast. Pending notices and their timer now clear on scope changes. The README records the shown-space limit. |
| 6. Context ownership | The render-context test received `init` instead of `render`. Tasks and timers receive their callback context. No context is stored on the view. |
| 7. Refresh and error titles | The focus-only test received two roster reads instead of one. The error-title test received padded stderr instead of trimmed text. It also pins the 160-character cap and action-specific fallback. |

The lifecycle guards and timer cancellation already existed in the baseline. Their new tests pass on the baseline and fail when each protection is removed individually:

| Mutation | Proving test |
| --- | --- |
| Remove receiver guard after `nextCommand()` | `closing while waiting for a command prevents dispatch of a late command` |
| Remove action guard after config resolves | `closing before config resolves prevents an action exec` |
| Remove action guard after exec resolves | `closing during an action exec prevents late success from changing refresh state` |
| Remove `readTimer` cancellation in `close()` | `close cancels the pending roster read timer itself` |
| Remove scope-change `readTimer` cancellation | `changing scopes cancels the old roster timer immediately` |

Model the Domain kept status presentation in the existing map. Prove It Works led to the rerunnable baseline and mutation checks. An independent offline review found no required fixes.

Verification:

- `cd integrations/herdr-app && node --test test/*.test.js` → 33 passed, 0 failed.
- `python3 experimental/hc/lanes/b-live/review-regressions.py` → 15 expected baseline failures, all five lifecycle mutations rejected, reversed roster order rejected.
- `python3 -m py_compile integrations/herdr-app/test/live.py` → exit 0.
- `git diff --check` → exit 0.

The updated live runner has not been run during this round. It preserves `nd-live` docking, saves `needs-you-toast.png` after changing a named idle terminal to blocked, and asserts a toast overlay with no mod errors. The integrator's next check is `ND_HC_ROOT=/tmp/ndhc-b ND_HC_SESSION=nd-b python3 -I integrations/herdr-app/test/live.py`, followed by screenshot inspection.
