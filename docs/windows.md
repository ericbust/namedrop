# Namedrop on Windows (beta)

Windows support is **beta** for [Herdr TUI](herdr.md), [Herdr Desktop](herdr-app.md) and [Rex](rex.md). Namedrop 1.15.0 is the first release that includes it, for x86_64 only. Each release has a setup wizard, **Namedrop-Setup.exe**, and a ZIP that supports local installation, background update checks and guided updates.

## Install with the Windows wizard

Download **Namedrop-Setup.exe** from the [latest release](https://github.com/ericbust/namedrop/releases/latest) and double-click it. The executable isn't code-signed yet, so Windows may warn you about it. Compare `Get-FileHash .\Namedrop-Setup.exe -Algorithm SHA256` with the release's `Namedrop-Setup.exe.sha256` to check that the download is intact. The wizard uses the Windows .NET Framework 4.8 desktop runtime. It includes a private Python interpreter and installs for your user under %LOCALAPPDATA%\Programs\Namedrop. You do not need Rust, administrator access or a separate Python installation.

1. Start Rex or Herdr if you want to connect it now. Review the detected apps and select only the ones you want. Connecting an app can change Claude Code permissions and Codex rules and plugin settings. Leave all boxes clear to install just the files.
2. Choose **Install Namedrop**. In Herdr, activate Namedrop in the intended local workspace. Start fresh Claude Code or Codex sessions after setup. Start Codex as `codex --no-daemon`, as [Compatibility](compatibility.md#codex-0162-and-later-the-shared-app-server) explains, and approve Namedrop's hooks in `/hooks` if Codex asks.
3. Use **Settings → Apps → Installed apps → Namedrop** to modify or remove the installation. You can also rerun Setup to add connections or repair missing files. To upgrade, download and run the newer setup executable. Uninstall preserves your state.

A ZIP install such as NamedropBeta is separate. Remove its host registrations before connecting the same apps to a second installation. The wizard does not migrate active sessions.

## Status

| Part | Status |
|---|---|
| Namedrop builds on Windows x86_64 | Done |
| Windows tests | Native tests build. Unix-only tests and unfinished features have limited coverage |
| Herdr TUI | Windows setup and update tabs, plugin activation, native popup launch, workspace and pane queries, input and screen reads |
| Herdr Desktop | Registration, session hooks, local core RPC, event bridge, space and tab actions, popup input |
| Rex: connection over a named pipe | Namedrop opens local pipes and verifies the server PID and primary listener |
| Rex event bridge | Reads lifecycle events. Pipe reads and writes support deadlines and cancellation |
| Standalone Rex registration | Previews changes, installs the Lua module and agent packages, reloads Rex and supports removal |
| Agent hooks for Claude Code and Codex | Generated Windows PowerShell wrappers for installed integration packages |
| Installer, updates and release archive | ZIP builds, offline install, release checks, guided update, rollback, validation and removal |
| Windows in CI | Separate x86_64 job for builds, Rust tests and installer checks |

Herdr Desktop uses a local named pipe for herdr-core and a Windows AF_UNIX socket for window actions. Herdr TUI uses its own named pipe and plugin.

## Developer ZIP build and installation

Use Python 3.11 or later, the Rust MSVC toolchain and Visual Studio C++ build tools. Run these commands in PowerShell from the repository root. The builder uses Cargo offline, so the locked dependencies must already be cached. Choose a fresh output directory for each build.

```powershell
$out = Join-Path $PWD "target\dist-$([guid]::NewGuid())"
python scripts/package_windows.py --output $out
$archive = (Get-ChildItem -LiteralPath $out -Filter '*.zip').FullName
$dest = Join-Path $env:LOCALAPPDATA 'NamedropBeta'
python scripts/install_windows.py verify-archive --archive $archive --require-checksum
python scripts/install_windows.py install --archive $archive --require-checksum --dest $dest
python scripts/install_windows.py validate --dest $dest
& "$dest\bin\namedrop.exe" --version
```

Use archives from a trusted build. The adjacent checksum detects corruption. It does not authenticate the publisher. The installer leaves PATH and host settings alone. It does not register agent integrations or start a server. To connect to a private Rex server, set `REX_SERVER` to its local named-pipe URL in the process launching Namedrop.

### Check for updates

An installed Windows build checks for newer compatible ZIP releases at most once per day when checks are enabled. Only releases with a matching Windows archive and checksum are eligible. Background checks never install software. Use the existing `check_for_updates` setting to opt out.

Run these commands in PowerShell to check or interactively update a ZIP installation. Use an absolute path for `$dest`.

```powershell
python "$dest/scripts/update_windows.py" --dest $dest --check-only
python "$dest/scripts/update_windows.py" --dest $dest
```

The updater connects directly to GitHub over HTTPS. An update that changes runtime compatibility may require fresh sessions. Keep the installation path unchanged.

For an offline update, build another archive, set `$archive` to its path, and run `python scripts/install_windows.py update --archive $archive --require-checksum --dest $dest`. Keep the same destination. A failed update rolls back file replacements. If a crash leaves a transaction marker, inspect the directory and backups before retrying.

To remove managed files, run `python scripts/install_windows.py uninstall --dest $dest`. This preserves state and unrelated files. Modified managed files cause removal to stop.

## Register with Rex

The Windows package includes a windowless palette launcher next to the interactive executable. Keep both files in place. When upgrading from a ZIP that predates this launcher, refresh the Rex registration once using the commands below. A standalone developer binary without the companion can still open a console during palette actions.

Use PowerShell 7.3 or later. Set `REX_SERVER` to the local pipe URL reported by the intended Rex server. Set the state directory explicitly and preview the files that registration would change.

```powershell
$env:REX_SERVER = 'npipe:////./pipe/replace-with-your-pipe-name'
$env:NAMEDROP_STATE_DIR = Join-Path $dest 'state'
$exe = Join-Path $dest 'bin\namedrop.exe'
& $exe --install-preview
```

After reviewing the preview, run `& $exe --json install --input-json '{"confirmed":true}'`. Registration writes the Rex module and configuration line, agent packages, permissions, and a command launcher under `$HOME\.local\bin`. Use `--print-config` with the install command if you want to add the line yourself. Start fresh agent sessions after registration.

Before removing the binaries, use the same environment and run `& $exe --json install --remove --input-json '{"confirmed":true}'` to remove the registration. Namedrop preserves state and configuration lines you added yourself.

## Claude Code

Registration also installs Namedrop's hooks for Claude Code and allows Namedrop's agent commands in its settings. The hooks load in the next Claude Code session, with nothing to approve.

Install [Git for Windows](https://git-scm.com/downloads/win) if you don't have it. The allowed commands cover Claude Code's Bash tool, which needs Git Bash. In its PowerShell tool, Claude Code matches a command with a quoted program path only exactly, so it asks each time an agent runs a Namedrop command there.

## Codex plugin

Registering with Rex or Herdr Desktop, and **Activate Namedrop** in every host, also add Namedrop's plugin to Codex when `codex` is on PATH. Namedrop runs `codex plugin marketplace add` for its local package and then `codex plugin add namedrop@namedrop`. It skips both when the plugin is current, and it never replaces a marketplace that has the same name and another source. It doesn't approve hooks for you, so review them in `/hooks` in a new Codex session.

If this part fails, the rest of the installation stays in place, and `namedrop doctor` lists the commands to run as `ND-HOOK-001`. If you install Codex later, run **Activate Namedrop** again.

## Register with Herdr Desktop

Use [Herdr Desktop for Windows](https://herdr.dev/download/) with its local herdr-core. The tested versions are Desktop 0.1.21 and core 0.1.23. Keep the installation directory in place because the launchers refer to its executable. Run these commands in PowerShell 7.3 or later with the chosen installation directory in `$dest`.

```powershell
$env:NAMEDROP_STATE_DIR = Join-Path $dest 'state'
$exe = Join-Path $dest 'bin\namedrop.exe'
& $exe --json hc install --input-json '{"confirmed":true}'
```

Open or restart Herdr Desktop and run **Namedrop: Activate** from the command palette in a local space. Start fresh agent sessions. If you use a custom app profile, set `HERDR_APP_HOME` to that same local directory before registration. Keep the full path to `herdr-app.sock` under 108 UTF-8 bytes.

To remove the registration before uninstalling, run `& $exe --json hc install --remove --input-json '{"confirmed":true}'` with the same state directory and profile. This preserves Namedrop state.

## Register with Herdr TUI

With the intended TUI server running, use `herdr plugin link "$dest" --enabled` to link the installed directory. Select **Activate Namedrop** in the intended workspace. Use `herdr plugin unlink namedrop` before deleting a linked installation. The Windows fixture uses Herdr TUI 0.9.5.


On Windows, Herdr runs actions, events and startup through `scripts/run.py`. Source builds use `scripts/build.py`. Both scripts require Python 3 on the server's PATH as `python`. Popup panes start `./bin/namedrop.exe` directly because Herdr rebuilds PATH for the terminal and can lose access to Python.

- **Ids.** Herdr refuses two actions or panes with the same id, even for different platforms. So the id of each Windows entry ends in `-windows`, such as `namedrop.name-agent-windows`. Namedrop opens its popups and installs its shortcuts with these ids on Windows.
- **The executable.** `run.py` starts `bin\namedrop.exe` in the checkout, which `build.py` builds and stages. Windows replaces no executable that is running, so `build.py` moves a running copy aside and removes it at a later build.
- **Setup** opens **Namedrop setup** in a tab. It activates the current workspace and reports installation of Claude Code and Codex hooks. Start fresh sessions after setup.
- **Update Namedrop** opens a tab for a ZIP installation. Source checkouts must be rebuilt separately. The update tab asks before checking for releases and again before replacing files.
- **Release archives** for macOS and Linux leave the Windows entries out, so they don't change.

## Channels

Live peek uses the Herdr terminal observer. Namedrop reads frames through an overlapped Windows pipe and monitors the parent connection. Closing the viewer stops observation and leaves the original terminal open. The observer uses Herdr's viewport rows and default terminal width.

During a ZIP update, a running Channels server with subscribers waits for the installer to finish replacing the executable. The successor takes the server lock through a private pipe exchange. It reuses the port and session. An idle local server may exit instead. The next launch starts the new build.

## Agent summaries and persona suggestions

Codex workers require a native Windows executable, AppContainer support and a local filesystem with persistent ACLs. Namedrop creates a temporary AppContainer and job object, blocks child processes, and grants access to the worker directory, CLI resources and selected Codex runtime and credential files. A failure to set up containment stops the worker. Normal teardown removes the temporary grants and profile. Abruptly terminating Namedrop can leave a temporary profile or its permission entries behind. On GitHub's Windows Server 2025 runner, Windows refuses an AppContainer the drive letter of a volume, so a program inside can't resolve its own path to the `C:\` form. A Codex worker may fail to start on such a machine. That has not been tested with a real Codex.

The Claude Code worker uses the CLI's tool restrictions and a Windows job object. Model requests still require a configured provider. Tests use stand-ins and synthetic credentials. To smoke-test a real CLI without submitting a model request, set `NAMEDROP_TEST_CODEX_EXE` to a native Codex executable and run `cargo test --lib installed_codex_copy_reports_version_in_appcontainer`. The test runs a temporary copy with `--version`.

## Known differences on Windows

Windows has no Unix owners, permission bits, or directory handles that open paths beneath them. Namedrop's Windows code handles them as follows. Each one is a candidate to fix before Windows leaves beta.

- **Private files.** On Unix, Namedrop refuses a state file that another user owns or that others can read. Windows has no such bits, and Namedrop's state lives in your user profile, which Windows keeps private to you. So the owner and permission checks pass on Windows.
- **Links.** Namedrop opens a link itself instead of what it names, then refuses it because it isn't a regular file or directory, as on Unix.
- **Opening a file inside a directory that Namedrop holds open.** On Unix, Namedrop opens it relative to the directory's handle, so a directory swapped out after it was opened can't redirect the open. On Windows, Namedrop asks Windows for the open directory's path and opens the file by that path. A path replaced between those two steps isn't detected.
- **File identity.** The executable, Rex bridge lock and Channels index checks compare volume and file IDs from open handles. Other checks that rely on device and inode numbers from metadata still lack those numbers.
- **File locks** are mandatory on Windows. While Namedrop holds a lock on a file, other programs can't read or write the locked file. Namedrop reads and writes its lock files only through the handle that holds the lock.
- **Stopping processes.** Windows has no signals, so asking a process to stop ends it at once. To stop a process and what it started, Namedrop ends each process that started after its parent and names it as its parent. Windows reuses process IDs, so that check keeps Namedrop from stopping a process that only names a reused ID.
- **Process arguments.** Namedrop can identify a running Codex app server by its executable path under `packages/app-server-daemon/releases`. It checks the known process's command-line flags for an opt-out. If Windows denies the query or the arguments are unreadable, Namedrop treats the pane as potentially served by the shared server.
- **Rex input.** Namedrop checks the foreground process ID, creation time and executable path against the bound agent before sending input. Windows lacks Unix foreground process groups, so a shell, an agent behind a launcher or an unverifiable process blocks delivery.
- **Git Bash.** When Git Bash starts one of its own programs, such as `sh` or `timeout`, the program's parent process exits, so Windows can't say what started it. Namedrop then continues from the ancestors that the processes on the same console share, which is how the `namedrop` command finds its pane from Git Bash. An agent's session hook doesn't look past that gap for its agent, so a nested agent can't be mistaken for the one that started it.
- **Rex callers.** The relay checks the SID of a local named-pipe caller against the Windows process token. A Unix UID or a display name cannot establish a Windows account.
- **Installed runtime.** The Windows installer uses a dedicated binary directory. The Windows installer retires a running executable when replacing it. Existing processes may continue using the previous version until restarted.

## Running the tests on Windows

The tests use Python 3 and Git for Windows. Put Python and both Git directories `bin` and `usr/bin` on PATH for the test process. Set `PYTHONUTF8=1` for the source scanners.

Run `cargo test --test dashboard_claim_handoff` to exercise chained handoffs, crash recovery and replacement of a running executable.

Run `python -B tests/herdr_windows_live.py` with `herdr.exe`, `herdr-core.exe` and `herdr-app.exe` on PATH. The fixture starts private servers and a temporary app window with updates and telemetry disabled. It checks an authenticated Channels stream, a live terminal frame and observer shutdown, plugin activation, setup and update tabs, Doctor popup launch, local identity, shell input and screen reads, Desktop registration, bridge ownership, space and tab actions and Doctor keyboard navigation. Pass `herdr` or `herdr-core` to select one host.

Run `python tests/rex_windows_live.py` with Rex on PATH to build Namedrop and test private servers. Each fixture has its own local pipe, temporary configuration and state. The first checks session events, pane and host identity, foreground process lifetime, relay admission, duplicate bridge startup and lock replacement.

The second fixture registers Namedrop with Rex. Python stand-ins for Claude Code and Codex report status to Rex and invoke the installed PowerShell session hooks. The test checks that Namedrop declines a prompt for another session and delivers a single line to the bound session. It uses no model credentials.

Run `python tests/rex_windows_install.py target/debug/namedrop.exe` to exercise registration and removal on a private Rex server. Run `python -B tests/update_windows.py -v` for offline release selection and download tests. Run `python -B tests/install_windows.py -v` for offline packaging, validation, rollback and uninstall checks.

- Tests for a part that Windows doesn't have yet are skipped on Windows, and each one names its reason, such as `Windows has no Unix permission bits (docs/windows.md)` or `not yet ported to Windows`. Use `cargo test -- --ignored --list` to inspect skipped tests. Some entries are subprocess fixtures that need their parent test to supply private state.
- Tests that make symbolic links return early on a Windows account that can't make them. Turn on Developer Mode to run them.
- The repository's `.gitattributes` checks text out with LF line endings on Windows, because Namedrop builds some of its files into the binary and compares them byte for byte.
