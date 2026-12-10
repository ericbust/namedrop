//! The one door through which a test names Namedrop's binary or starts a
//! program that may run it. A test run from a Rex block inherits that block's
//! claim, and a binary that saw it would take the block as its home and reach
//! the developer's own Rex server. A binary that inherited the developer's
//! `HOME` or `XDG_CONFIG_HOME` would write the install record, Herdr's
//! config, or agent packages into the developer's own. So nothing a test
//! starts inherits either.
#![allow(dead_code)]

use std::{
    ffi::{OsStr, OsString},
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Command,
    sync::OnceLock,
};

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
    command.env("PATH", test_path()).env("HOME", scratch_home())
}

fn test_path() -> &'static OsStr {
    static PATH: OnceLock<OsString> = OnceLock::new();
    PATH.get_or_init(|| {
        let tools = scratch_home().parent().unwrap().join("tools");
        fs::create_dir_all(&tools).unwrap();
        if let Some(python) = std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|path| path.join("python3"))
                .find(|path| {
                    fs::metadata(path)
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                })
        }) {
            tool_symlink(&python.canonicalize().unwrap(), &tools.join("python3"));
        }
        std::env::join_paths([
            tools,
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
            PathBuf::from("/usr/sbin"),
            PathBuf::from("/sbin"),
        ])
        .unwrap()
    })
    .as_os_str()
}

fn tool_symlink(source: &std::path::Path, target: &std::path::Path) {
    match std::os::unix::fs::symlink(source, target) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => panic!("{}: {error}", target.display()),
    }
}

#[test]
fn existing_tool_symlink_survives_pid_reuse() {
    let target = scratch_home().join("existing-python3");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    tool_symlink(std::path::Path::new("/usr/bin/python3"), &target);
    tool_symlink(std::path::Path::new("/usr/bin/python3"), &target);
    assert_eq!(
        fs::read_link(&target).unwrap(),
        std::path::Path::new("/usr/bin/python3")
    );
}

pub fn command_with_outer_path(program: impl AsRef<OsStr>) -> Command {
    let mut command = self::command(program);
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
}

#[test]
fn outer_path_is_available_only_when_requested() {
    let command = command_with_outer_path("codex");
    let path = command
        .get_envs()
        .find(|(key, _)| *key == "PATH")
        .unwrap()
        .1
        .unwrap();
    assert_eq!(Some(path), std::env::var_os("PATH").as_deref());
    let isolated = self::command("codex");
    assert_ne!(
        isolated
            .get_envs()
            .find(|(key, _)| *key == "PATH")
            .unwrap()
            .1,
        Some(path)
    );
}

pub fn toolchain_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("original HOME"));
    let mut command = command_with_outer_path(program);
    for (variable, directory) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
        command.env(
            variable,
            std::env::var_os(variable).unwrap_or_else(|| home.join(directory).into()),
        );
    }
    command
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
                .and_then(|pid| pid.parse::<libc::pid_t>().ok())
                .is_some_and(|pid| {
                    let probed = unsafe { libc::kill(pid, 0) };
                    probed == -1
                        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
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
