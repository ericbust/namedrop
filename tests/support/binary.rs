//! The one door through which a test names Namedrop's binary or starts a
//! program that may run it. A test run from a Rex block inherits that block's
//! claim, and a binary that saw it would take the block as its home and reach
//! the developer's own Rex server. A binary that inherited the developer's
//! `HOME` or `XDG_CONFIG_HOME` would write the install record, Herdr's
//! config, or agent packages into the developer's own. So nothing a test
//! starts inherits either.
#![allow(dead_code)]

use std::{ffi::OsStr, fs, path::PathBuf, process::Command, sync::OnceLock};

/// The names a Rex block gives its programs to say which block they run in.
const HOST_CLAIMS: [&str; 9] = [
    "REX_BLOCK",
    "REX_SESSION",
    "REX_CLIENT",
    "REX_SERVER",
    "HC_TERMINAL_ID",
    "HC_TERMINAL_SOCKET",
    "HC_SOCKET",
    "HC_SESSION",
    "HC_SCOPE",
];

/// The roots of the developer's config and state that Namedrop reads in place
/// of one under `HOME`. Without them each falls back to the door's `HOME`.
const CONFIG_ROOTS: [&str; 7] = [
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "HERDR_CONFIG_PATH",
    "HERDR_PLUGIN_STATE_DIR",
    "NAMEDROP_STATE_DIR",
];

/// The binary's path, for a test that passes it on as data or to a program
/// that runs it. Start such a program with [`command`].
pub fn namedrop_path() -> &'static str {
    env!("CARGO_BIN_EXE_namedrop")
}

/// The binary, isolated as [`isolated`] says.
pub fn namedrop() -> Command {
    command(namedrop_path())
}

/// `program`, which may start the binary itself (a shell, Python, a hook
/// script, a copy of the binary, the test's own re-exec), isolated as
/// [`isolated`] says.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    // Windows has no `/usr/bin/python3`, and its `python3` may be only a
    // Store alias; the `python` on `PATH` stands in.
    #[cfg(windows)]
    let program = if program.as_ref() == "/usr/bin/python3" || program.as_ref() == "python3" {
        OsStr::new("python")
    } else {
        program.as_ref()
    };
    let mut command = Command::new(program);
    isolated(&mut command);
    command
}

/// Removes the Rex claim and the config roots from a command built elsewhere,
/// and gives it the running test's own scratch `HOME`, which nothing reads
/// back. A test that needs its own home or root sets it on the command
/// afterwards, which replaces the door's.
pub fn isolated(command: &mut Command) -> &mut Command {
    for name in HOST_CLAIMS.into_iter().chain(CONFIG_ROOTS) {
        command.env_remove(name);
    }
    // A test's fake `tailscale` is the only one it may reach: the real one
    // changes this machine's tailnet. Unix tests keep the fake first on a
    // PATH they set; Windows also drops the real one from the PATH it
    // inherits.
    #[cfg(windows)]
    if let Some(path) = std::env::var_os("PATH") {
        let kept = std::env::split_paths(&path)
            .filter(|directory| !directory.join("tailscale.exe").exists());
        command.env("PATH", std::env::join_paths(kept).unwrap());
    }
    command.env("HOME", scratch_home())
}

/// `door/<pid>/<test>` under Cargo's directory for test files. Each test runs
/// on a thread named after it. The first call removes the homes of test
/// processes that have exited, which hold only what their programs left.
pub fn scratch_home() -> PathBuf {
    static SWEPT: OnceLock<()> = OnceLock::new();
    let door = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("door");
    SWEPT.get_or_init(|| {
        for entry in fs::read_dir(&door).into_iter().flatten().flatten() {
            let exited = entry
                .file_name()
                .to_str()
                .and_then(|pid| pid.parse::<u32>().ok())
                .is_some_and(|pid| {
                    namedrop::platform::liveness(pid) == namedrop::platform::Liveness::Gone
                });
            if exited {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    });
    let thread = std::thread::current();
    door.join(std::process::id().to_string())
        .join(thread.name().unwrap_or("unnamed"))
}

/// The id of a Herdr plugin action or pane on this system: each Windows entry
/// in `herdr-plugin.toml` adds `-windows` to its id.
pub fn herdr_entry(id: &str) -> String {
    if cfg!(windows) {
        format!("{id}-windows")
    } else {
        id.to_owned()
    }
}

/// The installed hook wrapper script path for `name` (such as
/// `"user-prompt-submit"` or `"session-start"`) inside `package`.
pub fn hook_script(package: &std::path::Path, name: &str) -> PathBuf {
    #[cfg(unix)]
    {
        package.join(format!("scripts/{name}"))
    }
    #[cfg(windows)]
    {
        package.join(format!("scripts/{name}.ps1"))
    }
}

/// Runs an installed hook wrapper script, isolated as [`isolated`] says.
pub fn hook_command(script: impl AsRef<std::path::Path>) -> Command {
    #[cfg(unix)]
    {
        command(script.as_ref())
    }
    #[cfg(windows)]
    {
        let mut cmd = command("powershell.exe");
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(script.as_ref());
        cmd
    }
}

/// Runs a `hooks/hooks.json` command string through the host shell on this
/// platform, isolated as [`isolated`] says.
pub fn hook_manifest_command(manifest_command: &str) -> Command {
    #[cfg(unix)]
    {
        let mut cmd = command("/bin/sh");
        cmd.args(["-c", manifest_command]);
        cmd
    }
    #[cfg(windows)]
    {
        let mut cmd = command("powershell.exe");
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            manifest_command,
        ]);
        cmd
    }
}
