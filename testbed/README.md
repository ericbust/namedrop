# Namedrop testbed

Test a fresh Namedrop install before you merge a runtime change. One command
gives you a Herdr profile of its own, its own Herdr server, Namedrop installed
from the branch, pull request or checkout you name, and three named panes:
`@shell`, `@claude` and `@codex`. Your normal Herdr, Claude Code and Codex
settings are never read or changed by the agents. The [Herdr app lane](#the-herdr-app-lane)
documents its personal billing and separate isolation rules.

Namedrop's [releasing guide](https://github.com/ericbust/namedrop/blob/main/docs/releasing.md#publish)
asks for this test in step 3. [CHECKLIST.md](CHECKLIST.md) is that test as
numbered steps.

## Requirements

Both platforms need Python 3.9 or newer, Git, Herdr, Claude Code, Codex, and
Rust 1.97 or newer, because Herdr builds Namedrop from source. Sign into Codex
once in your normal setup. The testbed links its login file into each profile
and never copies it. Claude Code needs a token file of its own, as
[The Claude Code account](#the-claude-code-account) explains.

- **Linux.** x86_64 or aarch64 with glibc. A C compiler (`cc`) must be on PATH.
- **macOS.** Apple silicon. Install the command-line developer tools with
  `xcode-select --install`. Homebrew tools in `/opt/homebrew/bin` are found
  automatically.

## The Claude Code account

Every Claude Code session the testbed starts uses one long-lived token. The
testbed never uses this machine's default Claude Code login, so test runs bill
the account you chose and not, for example, a team organization you are signed
in to for work. Create the token once, under the account that pays for test
runs:

1. In your browser, sign in to claude.ai with the account to bill.
2. Run `claude setup-token` and approve the request in the browser. It prints
   the token.
3. Save the token with no echo, so it never reaches your shell history or a
   command line:

   ```sh
   mkdir -p ~/.namedrop-testbed
   (umask 077 && read -rs token && printf '%s\n' "$token" > ~/.namedrop-testbed/claude-oauth-token)
   chmod 600 ~/.namedrop-testbed/claude-oauth-token
   ```

   Paste the token at the silent prompt and press Enter.

The token file is `$TESTBED_HOME/claude-oauth-token`. Set
`NAMEDROP_TESTBED_CLAUDE_TOKEN_FILE` to use another file. The testbed refuses
a token file that other users can read.

The profile's `claude` is a small wrapper. It reads the token file when Claude
Code starts and sets `CLAUDE_CODE_OAUTH_TOKEN` for Claude Code and the
commands and hooks it runs. The testbed never puts the token on a command
line, in `env.sh`, in the profile's `state.json`, or in a log or report. An
agent that prints its environment can still show it in its transcript. A token
profile links neither `~/.claude/.credentials.json` nor the login keychain,
and `up` removes those links from a profile an earlier version made. Every
Claude Code start in the profile goes through the wrapper: the Herdr lane,
`--inside-rex`, `rex up` and the `rex` lines it prints, the daily-use and
upgrade lanes, and the verify skill's probe scripts. They start it by its full
path, `PROFILE/bin/claude`, because a pane's login shell can put
`/usr/local/bin` and the system directories ahead of the profile's `bin`,
where another `claude` would start without the token. The profile's
`home/.bashrc` puts `bin` first again, so a `claude` you type in a pane is the
wrapper too.

Before the first prompt, `up`, `test` and `rex up` run `claude auth status
--json` in the profile. For a token, they check that Claude Code signs in with
it (`authMethod` is `oauth_token`). Claude Code shows no plan or organization
for a token, so the testbed asks the OAuth profile endpoint Claude Code reads,
`https://api.anthropic.com/api/oauth/profile`. It sends the token to that
address only and follows no redirect.

A token from `claude setup-token` carries only the inference scope, and the
endpoint refuses it with HTTP 403 and a `permission_error`. So for such a
token, which is the usual case, the account line always reads `plan and
organization unreadable with this token's scope, signed in with the testbed
token`, and the run goes on. Neither Claude Code nor the testbed can name the
account the token belongs to. Confirm it once, out of band: after the first
run, check that its usage shows on your personal account and not on a team
organization.

HTTP 401 means the token was revoked or mistyped. The run stops: create a new
token with `claude setup-token` and save it as above. Any other lookup
failure, a redirect or a 403 without `permission_error` included, stops the
run too. The token file must hold the token alone on one line.

The plan check works only when the plan is readable: for a token that has the
profile scope, and for `--claude-default-login`, whose `claude auth status`
names the plan. A Max or Pro plan runs, with an account line such as `max
plan, personal account, signed in with the testbed token`. A team or
enterprise plan, or an account whose plan is unknown, runs only when
`--claude-org NAME` names its organization, and an account with no
organization never runs. A personal account's organization is named after its
email address, so neither the line nor a refusal shows that name. The account
line heads the `test` report and follows the `Ready` line of `up` and `rex
up`.

A profile has Claude Code only when its run starts Claude Code. A run
without it, such as `up --agents codex`, needs no token and no check, and
leaves no `claude` in the profile's `bin` and no link to the default login.
A profile that has either one is trusted only after its account check
passed, and a refused check removes the default login's links again.
`attach`, `shell` and `reset` refuse such a profile with no passed check.
That includes a profile an older testbed made, which has both even for
`--agents codex`. Run `up` on it first, with `--agents codex` if it needs no
Claude Code. The verify skill's probe scripts refuse any profile with no
passed check. `up`, `test` and `rex up` also refuse to change how a running
profile's Claude Code signs in, because a Claude Code already running keeps
its login. Run `./testbed stop --profile NAME` first, and the next start
launches Claude Code again.

With no token file, the testbed refuses to start Claude Code and prints these
steps. A maintainer who wants this machine's default login passes
`--claude-default-login`. A run that starts Claude Code then links the default
login as before and still checks the account, so a team organization still
needs `--claude-org`. A run without Claude Code links nothing for it.

What the token setup does not cover yet:

- Claude Code passes `CLAUDE_CODE_OAUTH_TOKEN` on to the commands, hooks and
  agents it starts. `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB` would remove it there,
  but it also forces the default permission mode, so the lanes would stop at
  permission prompts. The testbed does not set it.
- `CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR` might keep the token out of every
  environment. It is untested.
- Codex still signs in through a link to this machine's `~/.codex/auth.json`.

Run the check first. It lists each tool with its version and runs a self-test
that needs no network:

```sh
./testbed check
```

## Test a change with real agents

```sh
./testbed test --pr 27 --fresh --yes
```

`test` does CHECKLIST.md for you, with no prompts to answer. It builds the
profile `test-pr-27` the way `up` does, starts Claude Code and Codex, gets
through their first-run screens, sends the mentions, and checks every result
in Namedrop's own records and in the agents' transcripts. Allow 10 to 20
minutes. The first build takes most of that.

| Option | What it does |
| --- | --- |
| `--ref BRANCH`, `--pr N` or `--link PATH` | The source, as for `up` |
| `--fresh --yes` | Rebuild from nothing, with no typed confirmation |
| `--codex plain` or `--codex no-daemon` | How Codex starts. The default is `plain` on Namedrop 1.2.0 and later, and `no-daemon` before that |
| `--keep` | Keep the profile after a pass |
| `--daily-use` | Run the daily-use lane instead of CHECKLIST.md |
| `--upgrade-check`, optionally with `--upgrade-from REF` | Activate `--link` over the previous release with deliveries open |
| `--inside-rex` | Run the profile's Herdr server in a block of a scratch Rex server, which keeps the block's `REX_*` names in Herdr's environment |
| `--claude-org NAME` | Allow Claude Code to bill this team or enterprise organization. `up` and `rex up` take it too |
| `--claude-default-login` | With no token file, use this machine's default Claude Code login. `up` and `rex up` take it too |
| `--agents claude,codex,agy` | Add an isolated Antigravity CLI pane to `test`, `up`, or `rex up` |

A pass prints the compatibility line to paste into `docs/compatibility.md`
and deletes the profile. The report itself stays in
`~/.namedrop-testbed/reports/`. A failure keeps the profile and its server
running, so you can look at it with `./testbed attach --profile test-pr-27`.
On `--inside-rex`, a failure stops both servers and deletes the profile
instead, and the profile's logs stay in `reports/<profile>-<time>-failed/`.
The evidence for every step is in the directory the report names. Running
`test` again on the same profile keeps the build and starts new panes and new
agent sessions. The exit code is 0 on a pass and 1 otherwise.

`test` uses only profiles whose names start with `test-`, so it never drives
or deletes a profile you work in. It answers the first-run screens it
recognizes and stops with the screen text on any other screen. It never
approves an agent's tool prompt: a pane that waits on one for 30 seconds
fails the step. With `--codex plain`, the run also checks Namedrop's
shared app-server warning (`ND-SESSION-003`), runs the two commands that
Doctor gives as the fix, and checks that the warning clears.

### Daily-use lane

```sh
./testbed test --link . --fresh --yes --daily-use
```

The lane tests what a person's day runs through: Channels posts, thread replies
and DMs to each agent, recaps, warnings, tracked handoffs and nudges, a turn held
on a helper, compaction, exit and resume, a crash, a second workspace, reminders,
and an empty backlog at the end. Each check runs even after an earlier one
failed, so a run on a buggy build reports everything it finds. The exit code is
0 only when every check passed. `--upgrade-check` is a separate run of a
person's update with agents working. The
[verify skill](../.claude/skills/verify/SKILL.md#daily-use-lane) lists what each
step asserts.

To judge another commit, point this kit at a detached worktree of it:

```sh
git worktree add --detach ../nd-old <commit>
./testbed test --link ../nd-old --fresh --yes --daily-use
```

## Test a branch

The commands are the same on Linux and macOS. `attach` needs a plain
terminal outside Herdr. Every other command also works from a Herdr pane.

1. Create the profile and install Namedrop from the branch:

   ```sh
   ./testbed up --ref fix/token-cost
   ```

   The first run builds Namedrop and takes several minutes.
2. Open the profile's Herdr:

   ```sh
   ./testbed attach
   ```

3. Finish the first-run prompts yourself. Claude asks for a theme and asks
   you to trust the folder. Codex asks you to trust the folder and to review
   new hooks in `/hooks`. Read each prompt before you accept it.
4. Follow [CHECKLIST.md](CHECKLIST.md).
5. Close the terminal window that shows Herdr, then stop the profile's server:

   ```sh
   ./testbed stop
   ```

6. When you no longer need the profile, delete it:

   ```sh
   ./testbed destroy
   ```

   `destroy` asks you to type the profile name. Pass `--yes` to skip that.

## Start over

To throw the profile away and build it again from the same source, run:

```sh
./testbed up --fresh --yes
```

Then run `./testbed attach` again. When an agent exits, its pane keeps a shell
with the error on screen. `./testbed up` starts that agent again and recreates
a pane that was closed.

## Pick the source

`up` takes one source. A profile remembers its source, so later commands need
only the profile name.

| Source | Command | Default profile name | How Namedrop gets installed |
| --- | --- | --- | --- |
| Branch or tag | `./testbed up --ref BRANCH` | `ref-BRANCH`, with `/` as `-` | `herdr plugin install ericbust/namedrop --ref BRANCH`, the path users take |
| Pull request | `./testbed up --pr 27` | `pr-27` | From the PR's branch like `--ref`. A PR from a fork is cloned, fetched as `pull/27/head`, built and linked |
| Local checkout | `./testbed up --link ~/Projects/namedrop` | `link-namedrop` | Cloned into the profile, built and linked. Your checkout gets no build files |

`--repo OWNER/REPO` changes the GitHub repository for `--ref` and `--pr`. The
default is `ericbust/namedrop`. With no source and no `--profile`, `up`
resumes the only profile, or installs `--ref main` when no profile exists.

A pull request is looked up through the GitHub API. Without a token, GitHub
allows 60 lookups an hour. If you hit that limit, set `GITHUB_TOKEN`:

```sh
GITHUB_TOKEN=$(gh auth token) ./testbed up --pr 27
```

A `--link` test uses the checkout's last commit. Commit your work first. The
testbed warns when the checkout has uncommitted changes.

## Test several sources at once

Each profile has its own directory, server and socket, so profiles run side by
side. Name the profile on every command when more than one exists:

```sh
./testbed up --pr 27
./testbed up --ref main
./testbed list
./testbed attach --profile pr-27
```

With exactly one profile, every command picks it without `--profile`.

## Commands

| Command | What it does |
| --- | --- |
| `check` | Lists the tools and their versions, checks Python and the socket path, and runs the self-test |
| `up` | Creates or resumes a profile. Safe to run again: it starts what stopped and creates what is missing |
| `test` | Runs CHECKLIST.md against real Claude Code and Codex in a `test-` profile and prints the compatibility line on a pass |
| `attach` | Opens the profile's Herdr. Refuses inside another Herdr pane |
| `status` | Shows the source, server, Namedrop plugin, panes, names and `namedrop doctor` |
| `stop` | Stops the profile's server and keeps its files |
| `reset` | Restores the seed repository and starts new panes and agent sessions with the same install |
| `destroy` | Stops the server and deletes the profile |
| `list` | Lists every profile with its server state, Namedrop version and source |
| `report` | Prints one line for Namedrop's [compatibility page](https://github.com/ericbust/namedrop/blob/main/docs/compatibility.md) |
| `shell` | Opens a Bash shell with only the profile's environment |
| `rex up`, `rex down` | Installs the build with its archive's `install.sh`, with no Herdr, and runs Claude Code and Codex in blocks of a scratch Rex server, in a `rex-` profile. See [The Rex lane](#the-rex-lane), and [Step 6's live check](#step-6s-live-check) for the palette check |
| `rex-remote up`, `check`, `down` | Runs the relay between a scratch Rex server here and a Linux Rex server in Docker, over `ssh://`. See [The remote-host lab](#the-remote-host-lab) |

Options for `up`:

- `--agents claude,codex` picks the agent panes. The default is both.
- Add `agy` to that list to opt in to Antigravity CLI. See [Antigravity CLI](#antigravity-cli).
- `--no-launch` creates and names the panes but does not start the CLIs. Run
  `up` again without it to start them.
- `--fresh` destroys the profile first and installs the same source again. It
  asks for the same confirmation as `destroy`, which `--yes` skips.

To start an agent with other arguments, set its launch command before `up` or
`reset`:

```sh
TESTBED_CLAUDE_CMD='claude --model haiku' ./testbed reset
```

The command must start with `claude`, because only the profile's `claude`
sets the token. The testbed refuses any other command for `@claude`. It types
the command as `PROFILE/bin/claude` followed by the other words, each quoted, so
shell syntax such as `;` or `$VAR` reaches Claude Code as plain arguments.
`TESTBED_CODEX_CMD` sets the Codex command. A changed command takes effect
when `up` or `reset` starts the agent again.

### Antigravity CLI

Install `agy` on PATH. Sign in once to a separate file login:

```sh
testbed/testbed agy-login
```

From inside `testbed/`, use `./testbed agy-login`. Complete the sign-in flow,
then exit agy normally. The command creates a temporary HOME and sets
`SSH_CONNECTION`, `SSH_CLIENT`, and `SSH_TTY`. Antigravity then uses file token
storage instead of the macOS keychain. The command saves these files with mode
0600 in `$TESTBED_HOME/antigravity`, normally `~/.namedrop-testbed/antigravity`:

- `antigravity-oauth-token`
- `credential-user-scope`
- `onboarding.json`

Set `TESTBED_AGY_AUTH_DIR` for both login and test commands to select another
directory. Missing or empty files stop profile setup and name `agy-login` as
the remedy. If you sign in again, use `--fresh` so the profile gets the new login.

Run the Herdr checklist with agy:

```sh
testbed/testbed test --link . --profile test-agy --fresh --yes --keep --agents claude,codex,agy
```

The profile copies the login files into its own HOME. It never links them,
reads the person's `~/.gemini`, or links the login keychain. Its full-path agy
wrapper pins HOME and all three SSH variables on every launch, including Rex
launches. An agy profile refuses `--claude-default-login`, which would link
the person's keychain. Keep the separate Claude test token for these runs.
Antigravity stays in its default `auto` mode.

Setup merges the workspace's real path into `trustedWorkspaces` in the profile's
`.gemini/antigravity-cli/settings.json`. Namedrop's installer only removes
recorded legacy Namedrop permission rules from that file. The Herdr lane also
installs `herdr integration install antigravity-cli` inside the profile. The test sends
a first prompt before naming agy because SessionStart fires at the first
prompt. A second prompt checks the roster after naming. Hook evidence comes
from `SYSTEM_MESSAGE` records with source `SYSTEM_SDK` in
`.gemini/antigravity-cli/brain/<conversationId>/.system_generated/logs/transcript_full.jsonl`.
The policy must occur once per session, and the roster must identify `@agy`.

Each agy round trip requires one request, one reply, one delivery and
acknowledgement per hop, settled claims, matching transcript answers, and idle
agents. `Run this command?` or any other agy permission prompt fails
the step. The driver never approves it. Only the first-run auto-mode notice
gets Esc; unexpected login or trust screens fail.

Antigravity rewrites its token on refresh. The test returns that token to the
auth directory atomically with mode 0600 at run completion, including failed
runs, and after profile shutdown. Stop a kept profile before you reuse its
login in another run. Use one active profile per agy login to avoid competing
token refreshes. `stop`, `destroy`, `rex down`, and `hc down` copy back after stopping
the profile's processes.

`TESTBED_AGY_CMD='agy --model MODEL'` selects another launch command in the
Herdr and Rex lanes. It must
start with `agy`; arguments are quoted and the profile's wrapper is always
used. `up --agents claude,codex,agy` launches agy for manual testing. Send its
first prompt, then name its pane from `@shell` using
`namedrop name @agy --pane PANE_ID --type agent`.

`rex up --agents claude,codex,agy` supports isolated agy startup, a first prompt,
and hook proof. The Rex step 6 driver names all configured agents from the
palette and checks agy's first-prompt session binding. With agy present it runs
agy to Claude (`pong`) and Claude to agy (`ping`), and applies the Herdr
judges for once-only deliveries, settled claims, and transcript replies to
all four round trips. It also checks agy's once-only policy and self roster. The
cross-session driver names agy in session A and includes it in roster,
address-list and nonrecipient checks. Its routes still use Claude and Codex.
The [Herdr app lane](#the-herdr-app-lane) also supports agy with
`hc test --agents claude,codex,agy`. The daily-use and upgrade lanes reject
agy until they have matching checks.

To run only offline checks without tool-version calls or scratch Rex servers:

```sh
testbed/testbed check --offline
```

This includes fake-file auth, login and wrapper checks, the agy screen table,
recorded transcript parsing, and delivery gating. The default `check` also
checks host tool versions and runs its existing scratch Rex probes when Rex
is available.

### The Rex lane

```sh
./testbed rex up --link /path/to/namedrop --fresh --yes
./testbed rex down --link /path/to/namedrop
```

`rex up` installs Namedrop as a machine with Rex and no Herdr does. The
profile gets no `herdr`: its `bin` links none, and the lane's `PATH` drops each
host directory that holds one, such as Homebrew's. `rex up` prints that `PATH`
and stops if a `herdr` is still on it or beside the lane's `rex`, whose
directory the Rex server puts on every block's `PATH`. A `herdr` in `/usr/bin`,
`/bin`, `/usr/sbin` or `/sbin` stops the lane with an error that says so,
because the build and the install need those directories. Every command the
testbed runs in a `rex-` profile, `env.sh` and `testbed shell` included, gets
the lane's environment. It starts a scratch Rex server under
`env -i`, with the profile's environment minus its `HERDR_*` names and with
`REX_SERVER` and `REX_HOME` naming the server. So a block's only location names are the
`REX_*` the server gives it, and the server's own files stay in the profile's
`HOME`. It then clones the source into the profile, builds the release archive
with the source's own `scripts/package-release.sh`, checks the archive's
checksum, unpacks it, and runs its `scripts/install.sh --yes` with the
lane's `rex` first on `PATH`, so the install takes that `rex` and no other. The install's report follows: it puts
the state in `PROFILE/state/namedrop`, the module and the `require` line in
the scratch server's `init.lua`, and the Claude Code and Codex packages into
the profile with every hook baked to that state directory. A profile installs
once, so a new build needs `--fresh`. A profile that an older testbed
activated in a profile Herdr is refused. The release build and the install
log to `logs/package-release.log` and `logs/install.log`. Claude Code in a
block starts as `PROFILE/bin/claude`, the profile's token wrapper, named in
full because a block's shell can put another `claude` ahead of the profile's
`bin`. A scratch server started by hand needs the same wrapper and its own
`HOME`, with no keychain link, as the probe recipe in
[ADAPTER.md](../experimental/rex/ADAPTER.md#reproduce-the-probes) shows.

The lane runs the first `rex` on `PATH`, and a profile keeps the one it first
ran. To run another Rex build, put its `rex` first on `PATH` and pass `--fresh`.

A login shell runs `/etc`'s `path_helper`, which puts the host's directories,
such as Homebrew's through `/etc/paths.d/homebrew`, back on `PATH`. Codex's and
Claude Code's tool shells are login shells. So `rex up` writes a `PATH` filter
first in the profile `HOME`'s `.zprofile`, `.bash_profile` and `.profile`,
and keeps the rest of each file. It then runs `command -v herdr` in a login
`zsh`, `bash` and `sh` in the lane's environment, and each must find none.

The session `testbed-rex` gets a shell block and one block per agent. The
shell block runs `bash --noprofile` with the profile's `.bashrc`, and `up`
types a `herdr` lookup into it, which must find none. On a repeat `up`, a saved
shell block whose foreground is a program gets nothing typed, and `up` says so.
A saved shell block at its prompt has its typed line cleared first. Claude Code runs as
`PROFILE/bin/claude` and Codex as `codex --no-daemon`, whose model settings are in
the profile's `codex/config.toml`. The lane answers the first-run prompts the
Herdr lane knows, starts Codex again after it trusts its hooks, and sends Codex
the Herdr lane's warm-up prompt, because Codex runs its hooks only from its
first prompt. It is ready once each agent ran a Namedrop hook from a script
that passes the profile's state directory: Codex's hook run is recorded in
`<state>/hook-runs`, and Claude Code's SessionStart hook shows in
`logs/claude-hooks.log`, because Claude Code gives its hooks no `PLUGIN_ROOT`
and Namedrop records no hook run for them. `up` then prints the `rex` lines
that start more of the profile's agents, with Claude Code's wrapper named in
full. `rex down` kills every session, stops the server and
any Codex app server, and keeps the profile. No Herdr runs on this lane.

### The Herdr app lane

```sh
./testbed hc up --link /path/to/namedrop --fresh --yes
./testbed hc down --profile hc-namedrop
./testbed hc test --link /path/to/namedrop --fresh --yes
./testbed hc test --link /path/to/namedrop --fresh --yes --agents claude,codex,agy
python3 -B ../tests/hc_popups.py --link /path/to/namedrop --fresh --yes
```

Run the `./testbed` commands from `testbed/`. The default profile is
`hc-<checkout basename>`; `--profile hc-NAME` selects another. This lane needs
Python 3.12 or newer, macOS Apple silicon, a GUI login session, Claude Code at
`~/.local/bin/claude`, and a signed-in `codex-personal` launcher under `~/.local/bin`.
Claude uses the same testbed token wrapper as the Herdr and Rex lanes. Create
the token under the personal account, as described in [The Claude Code account](#the-claude-code-account).
It reads `~/.namedrop-testbed/claude-oauth-token`, or `NAMEDROP_TESTBED_CLAUDE_TOKEN_FILE`.
Both `up` and `test` require `claude auth status --json` to report `oauth_token`
before any prompt. There is no default-login fallback. Allow 10 to 20 minutes for a cold release
build and the real-agent exchanges. Every run bills a few real turns.

`hc up` and `hc test` accept `--agents`. The default is `claude,codex`.
An existing profile remembers its selection. `hc test` requires both Claude
and Codex; add agy with `--agents claude,codex,agy`. Changing a running
profile's selection requires `hc down` first or `--fresh --yes`.
Adding agy to an existing install requires `--fresh --yes`, even after `hc down`.
Changing `TESTBED_AGY_AUTH_DIR` also requires `--fresh --yes`.
For agy, install its executable on PATH and create the separate file login
with `testbed/testbed agy-login` from the repository root. See
[Antigravity CLI](#antigravity-cli) for `TESTBED_AGY_AUTH_DIR` and login setup.

`up` downloads and verifies herdr-core 0.1.23 and Herdr app 0.1.20 through
`experimental/hc/spike/probe.py setup`, builds the checkout's release archive,
checks its checksum, and runs its `install.sh --host hc --yes`. Unlike the
older `--link` lanes, this builds the current working files, including
uncommitted changes; `source.json` records HEAD and the tracked diff hash.
An installed profile refuses a different checkout HEAD with `was built from <old>; pass --fresh`.
Use `--fresh` after changing working files too. No Herdr or Rex executable is on
the install's PATH. The driver uses its own checkout's test helpers even when
`--link` selects another product checkout; popup coverage checks that product's enum.

The marked profile lives under `~/.namedrop-testbed/profiles/`; its core,
socket, app home, install HOME, XDG directories and working folder live in a
short marked `/tmp/nh-UID-HASH` root. All core/app CLI calls pass through
`hcx`. The session is unique to the profile. Paths resolving outside that
root or into personal hosts are refused before startup. The scratch GUI app
starts hidden with `open -g -j -n`; the driver uses `herdr-app do` and never
focuses it. This is a command-driven GUI check, not a headless renderer test.
The scratch app uses a personal `hc-testbed` layout with a 12-pixel terminal
font. Namedrop actions open their launchers through `mod.open`. Each agent
gets a separate tab through
`terminal.keep`; initial terminal labels identify the space for early hooks
and leave the tab unset so the app gives each agent its own tab.
The core receives `size: {cols: 120, rows: 40}` at launch. Before startup
handling, and on subsequent agent metadata reads, `terminal.get` must report
at least 120 columns and 40 rows. A smaller pane fails immediately with its
address, actual size and scratch layout path. `agent-sizes.jsonl` retains
successful size observations. No personal window or layout is resized.

Claude and Codex use personal billing with `DISABLE_AUTOUPDATER=1`.
Claude uses the profile's scratch HOME and scratch `CLAUDE_CONFIG_DIR` under the lane root,
through the same personal-account token wrapper as the Herdr lane.
Its theme, onboarding and work-folder trust are seeded with the shared testbed helpers.
A trust dialog is fatal and receives no keypress. Claude never uses the personal
Claude configuration or `~/.claude`. The token is neither copied nor logged.
Codex uses its personal launcher with the same scratch HOME and a symlink to the personal account login file.
Its `CODEX_HOME` is the real directory `home/.config/agent-accounts/codex-personal`, so Namedrop can install its rules there. The driver
never copies credentials or explicitly writes the login file. Codex itself can refresh
credentials through this symlink. OpenAI's [file auth backend](https://github.com/openai/codex/blob/main/codex-rs/login/src/auth/storage.rs)
resolves the auth path with [resolve_auth_file](https://github.com/openai/codex/blob/main/codex-rs/login/src/auth/storage_file.rs),
then replaces the resolved file when saving. This can update the personal login file;
it is not credential write isolation. The snapshot retains only its hash and metadata,
and reports any change as information with a token-refresh note. No token is copied
into evidence. This source check describes upstream main, not a version guarantee
for the locally installed Codex. Installation uses the same HOME and Codex directory as the agents,
so `home/.config/namedrop/state-directory`, agent packages and hooks select the same scratch install.
Before any agent starts, the driver walks every link under the lane's HOME, including internal directory aliases.
Personal HOME links may target regular executable files under the resolved
`~/.local/share/claude/versions/` or the resolved Codex release `bin/` directory.
The driver resolves both directories once at startup and uses these inputs read-only.
This covers Claude's URL-handler app and Codex's arg0 helpers regardless of link location.
With agy selected, its exact resolved executable is also allowed as a file
link. `agy-isolation.json` pins that executable and its scratch wrapper.
Codex's single `auth.json` link is the only credential-link allowance.
Directory links into personal HOME always fail, including links to `~/.local/bin`,
`~/.claude`, `~/.gemini`, and the allowed executable directories themselves.
Even executable files under the real `~/.gemini` are refused. All other link targets
must stay inside the lane. `codex-isolation.json` records the resolved executable
that the scratch Codex launcher runs, so a personal launcher update cannot change the pin.
The driver saves its safety baseline before starting any core, app, bridge or agent.
`started.json` records resource paths and observed owned PIDs after launches, including
failed launch commands. Cleanup uses the marked lane root and current process ownership,
even without a profile marker or usable HOME. The HOME guard cannot block cleanup;
the final report checks HOME links separately after cleanup. Cleanup unregisters every
`.app` under the lane root, including the scratch Herdr app and Claude's URL handler.
LaunchServices `-10814` means the bundle is not registered, including existing download copies.
Other unregister errors remain failures and do not skip other bundles.
Saved PIDs never authorize a signal
without current ownership evidence.
This is the safety invariant; retaining the person's HOME is not a safety measure.
The historical Claude relink incident involved scratch paths leading into personal HOME.
The post-run check still verifies the person's `~/.local/bin/claude` link and never repairs it.
Claude loads the archive-installed Namedrop directory as an enabled plugin through
scratch marketplace and installation records. Its `hooks/hooks.json`, scripts,
matchers, timeouts and async flags remain unchanged. Separate settings hooks record
inputs only, with no plugin variables or product commands. The lane reads product
`additionalContext` from the native transcript under scratch `projects/` and uses
the store's settled claims to verify final replies. A visible `hook failed` line
fails startup immediately and is retained in `claude-startup.txt`.
Its scratch skills directory links to that archive install. Codex loads the archive-installed scratch plugin and runs without its shared
daemon. Its plugin cache, hook trust, transcripts and SQLite files remain in
the scratch root. Claude transcripts remain under scratch `CLAUDE_CONFIG_DIR`.
Startup classification also checks text with whitespace and line breaks
collapsed, including wraps inside words. A clipped Codex hook-review title
can also match its focused review menu. Line-anchored composer patterns stay
line-local. This applies only to the Herdr app lane. Codex's initial hook review
receives Down then Enter to select "Trust all and continue". The driver parks
and kills that terminal, restarts Codex in a new tab, and records
`codex-trust-restart.json`. A second hook review fails instead of looping.

With agy selected, setup copies its three file-login files into the lane's
own `home/` before the archive installer runs. It seeds `trustedWorkspaces`
for the scratch work folder. The full-path wrapper pins that HOME and
`SSH_CONNECTION`, `SSH_CLIENT`, and `SSH_TTY` so agy uses file storage.
No Gemini configuration or keychain is linked. The refreshed token returns
atomically with mode 0600 after shutdown, on a pass, failure, interrupt, or
`hc down`. After a successful return, the scratch token is deleted. The next
start copies the current login, so another stop cannot overwrite a newer login.
A copy-back failure keeps the scratch token for retry and fails cleanup.
The lane checks for a complete, nonempty login before `--fresh` removes a
profile or starts the core.
Stop a kept `hc up` profile before reusing its login elsewhere.
The real `~/.gemini` is snapshotted. Any change to its `config` directory,
`antigravity-cli/settings.json` or `antigravity-cli/antigravity-oauth-token`
fails safety, as does a lane marker in changed paths or content elsewhere in it.
Logs and other files that
your own running agy writes are reported as information. Snapshots retain
hashes and metadata without credential contents and include resolved targets
of symlinked protected paths. Changes to the real
`~/Library/Application Support/antigravity/credential-user-scope` also fail
safety. Its parent directory is shared with the Antigravity IDE and is not
protected as a group. Every agy lane sets
`AGY_CLI_DISABLE_AUTO_UPDATE=true`, so agy never updates the shared executable in
`~/.local/bin` during a run.

The driver submits each prompt with the app's `terminal.send`, the call
Namedrop's own Herdr app delivery uses.

`test` names every selected agent with `namedrop name` and immediately fails on any open
`attention-integration-package-*` item, printing its summary and saving `integration-attention.json`.
It requires all selected agents to have registered
sessions in `address list`, then checks launcher files, pane Doctor and fresh
bridge heartbeat. Doctor entries at severity `info` print as information; any
other severity fails, including `ND-HC-*`. It sends the CHECKLIST `pong` and
`ping` mentions both ways,
checks one delivery/attempt/ack/reply, no retry, settled claims and the real
Stop hook's final-message reply. The reverse hop must hit a `done` Claude;
its shell-inert note must get exactly one body from the actual prompt hook.
The note's digest must equal SHA256 of that hop's full pointer and JSON-quoted body,
as `src/pointer/hc_note.rs` computes it. A Claude Stop must occur after that delivery's
recorded prompt and before the next prompt; the warm-up Stop does not count.
The captured note is also executed in isolated interactive zsh, bash and sh.
With agy selected, its first prompt binds the session before `namedrop name`
names `@agy`. A second prompt checks its own name. The extra checks read its
scratch `transcript_full.jsonl`: `SYSTEM_MESSAGE` records from `SYSTEM_SDK`
must contain one policy and a roster with `@agy (you)`, with no repeated
unchanged roster. The lane runs agy to Claude (`pong`) and Claude to agy
(`ping`) through the same delivery, final-message, settled-claim, and no-retry
checks. The final backlog check requires agy to be idle or done too.
`ScreenWatch` handles agy's startup and exchange screens. Login, trust, and
permission dialogs fail without approval. Only the "Auto is now the default
agent mode" notice receives Esc. A transient automatic sign-in gets the
shared three-second grace period.

It focuses the target pane and opens every popup through `mod.open` of
`namedrop-<action>`. Each case reads its first screen and checks that closing
removes the terminal and process. No panel is required.
A typed human mention to Codex must produce one stored request and one
`return_to_source` reply. The lane checks human and agent provenance, exactly
one delivery, attempt and acknowledgement per message, and no retry or duplicate
during the 45-second watch after settlement. `typed-mention.json` retains this
evidence. The Herdr app owns agent notifications and sounds.
It then checks an empty backlog,
no live claims and healthy Doctor. Safety retains before/after mtimes and hashes.
A changed real path fails if its path or content contains a lane root, core,
endpoint, session id, session-id SHA256, app home, or scratch plugin/runtime path.
New personal Claude trust keys naming the lane also fail. Any change under
`~/.config/herdr-app`, `~/.config/herdr-core`, `~/.local/state/herdr-core`,
the default hc socket, or `~/.local/bin` fails regardless of attribution.
The same applies to `~/.local/state/herdr/plugins/namedrop/runtime/`, Herdr's
`plugins.json`, `~/.claude/settings.json`, `~/.codex/config.toml`, and the
codex-personal `config.toml`. Deletions, truncations and mode changes in this
always-protected set fail. Other snapshot paths require a lane marker, including
deleted paths and files whose pre-run content carried a marker. The pre-run
snapshot retains only a boolean for a content match, never the content.
The snapshot also hashes files under `~/.claude/skills` and `~/.agents/skills`,
and immediate files in `~/.claude/projects` and `~/.local/share/claude`; the latter
two directories are shallow snapshots. Personal file contents are never saved.
Other changed paths, including concurrent personal Herdr logs and hook receipts,
are counted as information. `safety-attribution.json` records violations and
other drift; `safety-changed.json` retains the full changed-path list. The real
Claude symlink must be unchanged and still point under `~/.local/share/claude/`.

`python3 -B tests/hc_testbed.py` from the checkout root proves isolation with
executable fixtures and tests safety attribution without starting agents or hosts.
It also checks plugin enablement, unchanged plugin bytes, plugin-root command
placement, immediate startup failure, and exact transcript body delivery once.
It also covers wrapped screens, narrow panes before startup and after readiness,
the scratch layout, and the bounded Codex hook-trust restart.

Both passing and failing runs write `.txt` and `.json` reports under
`~/.namedrop-testbed/reports/`, or `$TESTBED_HOME/reports/`. They retain the
scratch evidence and stop their app, terminals and core. A prerequisite failure
is reported as `BLOCKED`, never as a pass. `up` leaves its agents running;
`down` stops them and keeps all evidence. Cleanup attempts every stage despite
stale sockets or removed terminals, always reaches server stop and a process sweep,
and reports collected errors. The sweep signals only this uid's processes with
an executable or cwd under the marked lane root, or the exact lane `HC_SESSION`
in their readable kernel environment. TERM has a grace period before KILL;
survivors fail cleanup. Stop and destroy unregister the scratch `Herdr.app` with
`lsregister -u`. SIGTERM and SIGINT trigger cleanup and a failed test report.
Popups can also run standalone with
the final command above. No check focuses or drives a personal host.

### Install orders

```sh
python3 -I testbed/rex-orders-live.py --link . --rex PATH/TO/rex --out DIR rex-first
python3 -I testbed/rex-orders-live.py --out DIR down
```

`rex-orders-live.py` runs UI.md's U13: a machine with both hosts, installed in
either order, `install --remove` after each, and the relay between two Rex
lanes. Each scenario makes its own `rex-u13-*` profiles fresh. A profile with
both hosts runs a profile Herdr and a scratch Rex server from one `HOME`: the
Rex lane's environment comes from Herdr's, without its `HERDR_*` names and
without a host directory that holds a `herdr`. The profile links `herdr` only
after the Rex lane's install, so that install still runs with no `herdr` on
`PATH`. Herdr installs from the build's release archive, as a person does, by
`sh ARCHIVE/scripts/setup.sh install --json` typed into a Herdr pane.

| Scenario | What it runs |
| --- | --- |
| `herdr-first` | Herdr installs the build, then `install.sh` adopts Herdr's runtime, and `install --remove` takes the Rex half away |
| `old-herdr` | Herdr runs Namedrop 1.11.1, and `install.sh` refuses and changes nothing. Herdr then updates to the build, `install.sh` adopts, and `install --remove` follows |
| `rex-first` | The Rex lane installs, real Claude Code and Codex bind and are named, and Herdr's install hands off. It checks the old bridge, the module, the old runtime's refusal, Doctor's `ND-INSTALL-001` before and after every Namedrop process stops, Codex's next turn, a Rex server restart, and `install --remove` |
| `stopped-server` | The Rex lane installs, its server stops, Herdr hands off, and the server's next start loads the module baked to Herdr's launcher |
| `two-lanes` | A and B install with `install.sh` only. B's server restarts with no session, a Codex starts on B and is activated and named from Rex's palette actions, and a terminal on A mentions it through A's `rex hosts` entry for B, which a pass-through forwarder in the driver serves |

Every `rex` call names the lane's server with `-S` and `--autostart=false`.
Claude Code starts only as the profile's token wrapper. Each scenario logs
every command to `DIR/SCENARIO/commands.log`, writes
`DIR/SCENARIO/evidence.json`, prints one `ok` or `FAIL` line per check, and
brings its profiles down at the end unless `--keep`. `down` stops every
`rex-u13-*` profile, deletes its build directories, and keeps its files.

### Step 6's live check

```sh
./testbed rex up --link /path/to/namedrop --profile rex-step6 --fresh --yes
python3 -I rex-step6-live.py --profile rex-step6 --out /tmp/step6
sleep 10
./testbed rex down --profile rex-step6
```

With the default Claude and Codex profile, the driver waits for each reply
to be acknowledged. The `sleep` lets the last delivery settle before `down`
stops the lane, which otherwise leaves it `cancelled` in the store. Add
`--agents claude,codex,agy` to `rex up` to include agy: the driver then names
all three blocks and runs four round trips, requiring once-only settled
deliveries and matching transcript replies before continuing.

[rex-step6-live.py](rex-step6-live.py) runs UI.md's U14 on a lane that
`rex up --fresh` just installed, before anything names a block. It checks that
the server lists the module's eleven actions and that About Namedrop names the
module, launcher and state the install wrote, and that no pane is named and the
session is not activated yet. It then runs
`rex do namedrop_activate --origin palette` in the Claude Code block, and
checks that exactly one floating layer opens, that the session is activated,
and that Esc closes the layer. It runs `rex do namedrop_name --origin palette`
in the Claude Code block and in the Codex block, types `claude` and `codex`
into each name screen, presses Enter on the pane type and persona screens, and
checks each block's label and its agent's binding in the store. Last, a mention
typed into Claude Code reaches Codex and the reply comes back, and then the same
from Codex to Claude Code. Each screen check needs a delivery prompt
(`Namedrop message <nonce> from @<sender>`) that was not on the screen before
the driver typed, and whose nonce the store drew for that exchange's message,
so an earlier exchange's prompt never counts. The driver runs no Namedrop
command during the exchanges, and a last check reads its own command list to
show it: it types into the agents, reads their screens, and reads the store
read-only, and the agents' Namedrop hooks carry each mention and reply. Each
check prints one line. Every command is logged in
`OUT/commands.log`, and `OUT/evidence.json` holds the screens, the store rows
and the timings. The driver leaves the lane up. To run another Rex build, put
its `rex` first on `PATH` for `rex up`, as [The Rex lane](#the-rex-lane) says.

`--stress N` then sends N more mentions from Claude Code to Codex, one at a
time. A round is delivered when the reply's delivery to Claude Code is
acknowledged, as the exchanges judge it, held when the store holds an attempt
of the mention or of its reply, or timed out after 180 s. For a held attempt,
the driver records the agent's screen and the reason the store kept on the
attempt's attention item, deletes the pointer from the agent's box with
Ctrl-U, and then runs `delivery cancel-held` for it as Doctor's repair does, so
the next round starts clean. It never presses Enter for a held prompt. Before each
round it checks that neither box holds a pointer and that the store holds no
held attempt, and a round that does not end clean (a time-out, a cancel that
failed, a pointer left in a box) stops the run. It prints
`STRESS <N> rounds: <D> delivered, <H> held, <T> timed out` and why it
stopped, keeps the rounds under `stress` in `OUT/evidence.json` however the
run ends, and fails its check unless every round was delivered. Run it on a
build before and after a delivery fix to compare the rates:

```sh
python3 -I rex-step6-live.py --profile rex-step6 --out /tmp/step6 --stress 20
```

### Cross-session mentions on Rex

```sh
./testbed rex up --link /path/to/namedrop --profile rex-xsession --fresh --yes
python3 -I rex-cross-session-live.py --profile rex-xsession --out /tmp/xsession
./testbed rex down --profile rex-xsession
```

[rex-cross-session-live.py](rex-cross-session-live.py) runs on a lane that
`rex up --fresh` just installed. When the lane's session, A, has no names
yet, it first runs step 6's palette checks, so A has `@claude` and `@codex`.
It renames A to `alpha` and starts session B, labelled `beta`, on the same
lane server, in its own Git directory `PROFILE/beta`. B gets a shell block,
Claude Code as `PROFILE/bin/claude` and `codex --no-daemon`, with their
first-run prompts answered as `rex up` answers them. The driver activates B
and names its agents `@claude` and `@codex` from the palette, the same names as
A's. It then types these into the agents and judges the store and the screens:

- `#beta @codex` from A's Claude Code, and `#alpha @codex` from B's Claude
  Code. Each must reach only the named agent, once, as a bridged copy in the
  recipient's session, with a delivery prompt that names the sender as
  `#label @name`. The reply must come back to the sender in the same thread.
- `#all @claude` from A's Codex. It must reach `@claude` in both sessions, the
  sender's own included, as the docs say, and both replies must come back.
- A bare `@codex` from B's Claude Code. Though A has a `@codex` too, only B's
  gets it and replies, and nothing is bridged or shown in A.
- `#nosuch @codex`, a label no session has, typed into A's Claude Code. A `#`
  word that names no session stays part of the prompt, so the hook must add
  nothing and nothing may be sent. The driver then asks that Claude Code to
  run Namedrop's `send` with the same source, and its transcript must show
  the refusal
  `no Rex session is labelled #nosuch; activated Rex sessions: #alpha, #beta`.

Each delivery of a mention and of its replies must settle after one attempt,
and nothing may repeat afterwards. The driver then reads each Claude Code
transcript for the roster line
`Other Rex sessions: 1 other Rex session has named agents (…)`, which must
list the other session's names. It also runs `address list` with
`{"workspaces":"all"}` from A's Claude Code, which must name `alpha` and
`beta` with each session's own `@claude` and `@codex` blocks.

Next, it types `namedrop channels --no-open` into A's shell block, opens the
printed link as a person does, and reads the page's own routes. The page must
load, and `/api/spaces` must list both sessions with their labels once the
page's event stream has subscribed. Each channel must show its `@claude` and
`@codex`, and a composer post to `@claude` in A and to `@codex` in B must each
get one answer in their thread. New channel and Add agent must refuse with
501 and the documented Rex text. Their bodies name a channel and a name that
already exist, and Add agent asks for a terminal, so they create nothing even
on a Rex that accepts them. Last, nothing
may be left awaiting in either session, and Doctor must report `healthy` with
no item above `info` in each.

`--skip-channels` leaves the Channels part out. `--channels-only` skips the
mentions on a lane a full run set up, and still runs the roster, address list,
Channels, backlog and Doctor checks. A failed check does not stop the run.
Each check prints one line, and the checks of A's and B's palette steps start
with `A:` and `B:`. `OUT/commands.log` logs every command, and
`OUT/evidence.json` holds the store rows, the screens and the timings. A rerun
reuses B and its names. The driver leaves the lane up.

### The remote-host lab

```sh
./testbed rex-remote up --rex-bin "/Applications/Rex Beta.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex"
./testbed rex-remote check
./testbed rex-remote down
```

The lab tests Namedrop's relay between two Rex servers over `ssh://`, with no
model and no machine outside this one. A is a scratch Rex server on this
machine. B is a Debian container that runs Superlogical's signed apt Rex
package and an sshd. A reaches B as the host `labb`, with
`rex hosts add labb ssh://nd@127.0.0.1:PORT`. Each side runs its own
Namedrop: a macOS build on A, and a Linux build made in Docker's `rust:1.97.0`
image on B.

It needs Docker, Git, Cargo, and a macOS `rex`. `--rex-bin` names A's `rex`,
otherwise `REX_BIN` or the `rex` on PATH. B runs A's Rex version unless
`--b-rex 0.1.0-preview.19` names another. `--link PATH` names the checkout to
build, by default this kit's own, and the lab builds its last commit.

`up` does these steps. Each step does only what is missing, so `up` on a
running lab changes nothing, and `up` after `down`, after a stopped or paused
container, or with another `--b-rex` brings back only what stopped or changed:

1. Makes the lab's directory and its marker `ndrp-rexlab.json`. `up`, `check`,
   and `down` refuse a directory that holds files and no marker, so `--dir`
   and `--fresh` never write into or delete from another directory.
2. Makes an ed25519 key, an ssh config, and an empty known_hosts in the lab's
   `ssh/` directory, and copies [rex-remote/ssh](rex-remote/ssh) to `bin/ssh`.
   That wrapper runs `/usr/bin/ssh -F ssh/config`, and the
   [config](rex-remote/ssh_config) names only that key and that known_hosts,
   with no agent and no global known_hosts. Rex's ssh transport passes its own
   `ControlMaster` and `ControlPath` on the command line, which win over the
   config: its tunnels pass `ControlMaster=no`, and its first probe of a host
   opens a control socket under `/tmp/rex-UID/<hash>/ssh/` and closes it with
   `-O exit`. None is under `~/.ssh`. Each ssh run is logged to
   `logs/ssh-calls.log`.
3. Builds Namedrop for both sides, and B's image from
   [rex-remote/Dockerfile](rex-remote/Dockerfile). The Dockerfile pins the
   Debian base image by digest, the Rex package version, and the fingerprint
   of Superlogical's signing key. The build stops when the downloaded keyring
   holds another key. The apt source's `Signed-By` names that key, so apt
   installs only packages that key signed. The build also stops when the
   installed `rex` does not name Superlogical as its maintainer. A package
   declares its own maintainer, so that check only tells Superlogical's `rex`
   from Debian's unrelated `rex`.
4. Starts B's container with sshd and Rex ports on `127.0.0.1` only. The
   public key is mounted read-only. The image holds no user key, no client key
   and no authorized key, but it does hold sshd's host keys, made when the
   image is built, so each container of one image has the same host keys. `up`
   starts a stopped container and unpauses a paused one. A new Rex version
   for B replaces the container. It starts B's Rex server as the user `nd`,
   because a container has no systemd.
5. Copies B's Namedrop into the container when B lacks that build. A
   Namedrop running on B is stopped first, because a bridge whose binary was
   replaced answers every relay call `retry`.
6. Starts A's server on `/tmp/nd-tb-rexremote-UID-HASH.sock` with
   `HOME=LAB/home-a`, and lists B as `labb`. When a new container has another
   port, `up` runs `rex hosts edit labb --endpoint`. It names a terminal
   `@lead` on A once, and a terminal `@bterm` on B once per container, opts B
   in to terminal recipients with `relay/allow-terminals`, and starts both
   bridges. A's server restores `@lead`'s session after `down`.
7. When A's relay still pins `labb` to the `host_id` of an earlier container,
   sends one item to `@bterm@labb`. A's relay takes a `host_id` only from a
   live `server.status` in a worker round, so that round records the new B.
   Items still pinned to the old B fail as `labb now answers as another Rex
   server`.

Every `rex` that A runs starts from `env -i` with the lab's `HOME`, the lab's
`bin` first on PATH, `REX_HOME` naming A's socket, `--autostart=false`, and an
explicit `-S`. So no lab call reaches your own Rex server, your Rex hosts list,
or `~/.ssh`.

`check` runs the lab checks that `experimental/rex/PORT.md` lists for PLAN #11
and prints `ok`, `FAIL`, or `known` for each, with the evidence it read. A
`known` result is a behavior that PORT.md records as a caveat. `--only 2,3`
runs some of them. Each check that stops, pauses, or restarts B, or lists
`labb-http`, puts the lab back before it ends, even when it fails. The report
is in `LAB/reports/`.

`down` stops the lab's processes and removes B's container and the tunnel
directory under `/tmp/rex-UID` that A's ssh log names. A process is the lab's
when its command starts with the lab's Namedrop binary or with `/usr/bin/ssh -F
LAB/ssh/config`, or when it is A's server with the pid, start time, and
command line that `up` recorded. `down` never signals itself or its ancestors,
and a process that only names the lab's socket or directory in its arguments
is not the lab's. `down` keeps the lab's directory, so the next `up` reuses
its builds, A's state, and `@lead`. `up --fresh` after `down` starts from a
new key, hosts list, names, and state, and still reuses the builds.
The lab's directory is `TESTBED_HOME/rex-remote` unless `--dir` names
another. The images, `ndrp-rexlab:rex-VERSION`, stay for the next run.

## Where profiles live

Profiles live in `~/.namedrop-testbed/profiles/NAME`. Set `TESTBED_HOME` to
use another directory. They live outside this repository so that `git clean`
here can never delete a running profile.

Each profile holds its own HOME, XDG directories, `CODEX_HOME`, Herdr
configuration and Namedrop state. Every Herdr, Namedrop, Git, Cargo, Claude
and Codex command the testbed runs starts from an empty environment with
those paths. The profile's socket is `/tmp/nd-tb-UID-HASH.sock`.

The workspace opens `repo/` in the profile, a small Git repository copied from
[seed/](seed). Its `AGENTS.md` and `CLAUDE.md` tell agents to reply briefly
and to leave files alone.

Before Codex starts, the testbed adds four settings to the profile's
`codex/config.toml` when they are missing:

- `approvals_reviewer = "auto_review"`: Codex reviews the approval a Namedrop
  reply needs, while the sandbox and hook trust prompts stay on.
- `model = "gpt-6-sol"` and `model_reasoning_effort = "high"`: every run uses
  the same model, whatever Codex's default is. `gpt-6.1-sol` answered only 5
  requests per 10 minutes on a Pro account in October 2026, fewer than one run
  sends, and then left Codex waiting minutes on `429 Too Many Requests`.
- `check_for_update_on_startup = false`: suppresses Codex's startup update
  check, which otherwise writes beside its shared executable in `~/.local/bin`.

Agy's wrapper and pane environment set `AGY_CLI_DISABLE_AUTO_UPDATE=true`
to keep its background updater from changing the shared executable in
`~/.local/bin`. Use the literal `true`; agy 1.5.29 ignores `1`.

To try another model, pass it in the launch command, which wins over the file:
`TESTBED_CODEX_CMD='codex -m gpt-5.6-sol'`.

The testbed starts Codex as `codex --no-daemon`. A plain `codex` hands its work
to a shared background server that runs outside the pane. That server's hooks
cannot see which Herdr pane they serve, so Herdr never learns the Codex
session and mentions to `@codex` stay queued. The server also updates itself
every hour and restarts, and a running Codex then fails to save settings with
`remote app-server worker channel is closed`. Keep `--no-daemon` when you set
`TESTBED_CODEX_CMD`.
`test` builds its own Codex command from `TESTBED_CODEX_CMD`, or `codex`, and
adds or removes `--no-daemon` to match `--codex`.

To run your own command in a profile's environment, for example `codex login`
when `up` warns that a login is missing:

```sh
./testbed shell --profile pr-27
```

Run `exit` to leave. Bash users can also `source ~/.namedrop-testbed/profiles/NAME/env.sh`.

## Which Herdr runs

The testbed runs your installed `herdr` with a fresh profile. To test another
Herdr build, point `HERDR_BIN` at it before `up`:

```sh
HERDR_BIN=~/src/herdr/target/release/herdr ./testbed up --ref main --profile herdr-dev
```

The profile remembers `HERDR_BIN`. For every other tool, `up` looks up the
host's copy again on each run, so a profile follows your upgrades.
