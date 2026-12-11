# Native recipes

`control-namedrop.py` drives the cross-workspace, tracked-handoff, remote-terminal and dashboard features in a disposable
native Herdr with no model: it fakes agent sessions, so it proves routing, envelopes and
database state, not how a real agent reads them. Pair it with a real-agent drive on a
kept testbed profile. For cross-workspace mentions that drive is two scripts,
`.claude/skills/verify/scripts/second-workspace.py` and then
`.claude/skills/verify/scripts/cross-workspace-probe.py`; **What the harness does not
reach** in [../SKILL.md](../SKILL.md) says what they check.

From the repository root:

```sh
cargo build --locked --bin namedrop
.claude/skills/verify/native/control-namedrop.py --feature cross-workspace --binary target/debug/namedrop
.claude/skills/verify/native/control-namedrop.py --feature cross-workspace-tracked --binary target/debug/namedrop
.claude/skills/verify/native/control-namedrop.py --feature remote-terminal --binary target/debug/namedrop
.claude/skills/verify/native/control-namedrop.py --feature dashboard
```

Requires Python 3.9+, Git, Bash, `rustc` (it compiles the simulated Codex) and native Herdr
on PATH. It reads processes from `/proc` on Linux and from `ps` elsewhere. On macOS with
1.14.0 plus Antigravity support and Herdr 0.9.5 (2026-12-11), `remote-terminal`, `dashboard`,
`groups`, `controls` and `stale-runtime` pass with cleanup verified. `cross-workspace` and
`cross-workspace-tracked` pass every requirement but fail their cleanup check: Namedrop's
`hook agent-status-worker`, `hook mailbox-wake` or `--deferred-worker` processes were still
running 15 seconds after the Herdr server exited, and the helper stopped them. This is not
triaged. The helper stages `setup.sh`, `run.sh`,
`runtime.py`, `runtime_install.py` and `update.py`; activation fails with
`ModuleNotFoundError` when a script it imports is missing from that list. The helper starts its own
`herdr server` with an isolated home, configuration, state and socket under
`/tmp/nd-verify-*`, links the candidate as a disposable plugin, and tears everything down
in `finally`, failing the run if a leftover process had to be stopped. It then keeps the
`/tmp/nd-verify-*` fixture (it prints `Fixture retained for cleanup:`); delete it once you
have read the evidence. One of three `cross-workspace` runs on 2026-12-09 stopped after step f
with no `outcome` in `summary.json`, although all three leads had received the `#all`
message; it is not triaged. Evidence and the
JSON summary land under `.scratch/verify/`. It never touches the real `~/.herdr`,
`~/.claude`, `~/.codex` or `~/.gemini`. With `agy` on `PATH`, activation also installs the
Antigravity hooks, into the fixture's own `home/.gemini`.

- [cross-workspace.md](cross-workspace.md): `#label @name`, `#all`, `#repo`, the pickers
  and replies across workspaces.
- [cross-workspace-tracked.md](cross-workspace-tracked.md): `handoff begin` in one
  workspace, a tracked send to `#label @name`, the worker's bound reply, `handoff results`
  and `resolve` in the lead's workspace, and coordination rows that stay there.
- [remote-terminal.md](remote-terminal.md): a named terminal that refuses another
  workspace's command until a person there runs `address allow-remote`, the allowed run
  with its result home in the sender's `handoff results`, and `address deny-remote`.
- [dashboard.md](dashboard.md): the live dashboard server.

The helper's other features (`names`, `groups`, `controls`, `tour`, `handoffs`,
`shared-checkout`, `stuck-wake`, `idle-worker` and `stale-runtime`) have no recipe file here.
Read their assertions in `control-namedrop.py` before you trust a pass.
