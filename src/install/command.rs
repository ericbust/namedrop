use super::{conflict, replace_if_changed, shell_single_quote};
use crate::installed_runtime::PackageLease;
use crate::platform::fs::PermissionsExt;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

const OWNER: &str = "#!/bin/sh\n# Managed by Namedrop: shell command.\n";
const PATH_SETUP: &str = "# Namedrop CLI\ncase \":$PATH:\" in\n  *:\"$HOME/.local/bin\":*) ;;\n  *) export PATH=\"$HOME/.local/bin:$PATH\" ;;\nesac\n";

/// The launcher supplies installation state while preserving the invoking pane's
/// Herdr context. Runtime permissions continue to use the real executable.
pub(crate) fn install_shell_command(
    lease: &PackageLease,
    home: &Path,
    executable: &Path,
    state: &Path,
) -> Result<Value, String> {
    // A runtime an update replaced leaves the command to the selected one.
    if !lease.writable()? {
        return Ok(Value::Null);
    }
    if !home.is_absolute() || !executable.is_absolute() || !state.is_absolute() {
        return Err(
            "shell command installation requires absolute home, executable and state paths".into(),
        );
    }
    let bin = home.join(".local/bin");
    let launcher = bin.join("namedrop");
    let existing = read_target(home, &launcher)?;
    if existing
        .as_ref()
        .is_some_and(|(text, _)| !text.starts_with(OWNER))
    {
        return Err(conflict(
            &launcher,
            "already exists and is not owned by Namedrop; move it before activating",
        ));
    }
    #[cfg(windows)]
    let win_cmd = prepare_windows_command(home, &bin, executable, state)?;
    let startup_files = shell_startup_files(home);
    // Validate every target before changing either the command or shell files.
    let updates = startup_files
        .iter()
        .map(|path| {
            let (mut text, mode) =
                read_target(home, path)?.unwrap_or_else(|| (String::new(), 0o644));
            if !text.contains(PATH_SETUP) {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(PATH_SETUP);
            }
            Ok((path, text, mode))
        })
        .collect::<Result<Vec<_>, String>>()?;
    fs::create_dir_all(&bin).map_err(|e| conflict(&bin, &e.to_string()))?;
    let script = format!(
        "{OWNER}exec {} --plugin-state {} \"$@\"\n",
        shell_single_quote(executable.to_str().ok_or("executable path is not UTF-8")?),
        shell_single_quote(state.to_str().ok_or("state path is not UTF-8")?)
    );
    replace_if_changed(lease, &launcher, &script, Some(0o755))?;
    #[cfg(windows)]
    replace_if_changed(lease, &win_cmd.0, &win_cmd.1, Some(0o644))?;
    for (path, text, mode) in &updates {
        fs::create_dir_all(path.parent().expect("startup file has a parent"))
            .map_err(|e| conflict(path, &e.to_string()))?;
        replace_if_changed(lease, path, text, Some(*mode))?;
    }
    #[cfg(windows)]
    let reported_path = &win_cmd.0;
    #[cfg(not(windows))]
    let reported_path = &launcher;
    #[cfg(windows)]
    let current_shell = if startup_files.is_empty() {
        "$env:PATH = \"$env:USERPROFILE\\.local\\bin;$env:PATH\""
    } else {
        "export PATH=\"$HOME/.local/bin:$PATH\""
    };
    #[cfg(not(windows))]
    let current_shell = "export PATH=\"$HOME/.local/bin:$PATH\"";
    Ok(json!({
        "path": reported_path,
        "shell_startup_files": startup_files,
        "path_configured": !startup_files.is_empty(),
        "current_shell": current_shell,
        "next_step": if startup_files.is_empty() {
            "Add ~/.local/bin to your shell's PATH if needed. Automatic setup requires zsh or bash startup files inside HOME with no symbolic links in their paths."
        } else {
            "Open a new terminal, or run the current_shell command in this terminal."
        }
    }))
}

/// The startup files that get the PATH lines, chosen from `SHELL` and
/// `ZDOTDIR`. The install's confirmation lists these same files.
pub(crate) fn shell_startup_files(home: &Path) -> Vec<PathBuf> {
    let shell = env::var("SHELL").unwrap_or_default();
    let mut startup_files = Vec::new();
    match Path::new(&shell).file_name().and_then(|name| name.to_str()) {
        Some("zsh") => {
            let directory = env::var_os("ZDOTDIR")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.to_path_buf());
            // A custom startup directory outside HOME needs manual PATH setup.
            // Never write into another profile from an isolated activation.
            if directory.is_absolute() && directory.starts_with(home) {
                startup_files.push(directory.join(".zshrc"));
            }
        }
        Some("bash") => {
            startup_files.push(home.join(".bashrc"));
            let login = [".bash_profile", ".bash_login", ".profile"]
                .into_iter()
                // A dangling link still owns this name. Never fall through
                // to a lower-priority login file or create a new one.
                .find(|name| fs::symlink_metadata(home.join(name)).is_ok())
                .unwrap_or(".profile");
            startup_files.push(home.join(login));
        }
        _ => {}
    }
    // Check from HOME outward so we never inspect a link's referent.
    // Keep bash login and interactive setup together, including in the
    // install preview and rollback snapshots.
    for file in &startup_files {
        let mut path = home.to_path_buf();
        for component in file
            .strip_prefix(home)
            .expect("startup file under HOME")
            .components()
        {
            if !matches!(component, std::path::Component::Normal(_)) {
                break;
            }
            path.push(component);
            if path.is_symlink() {
                return Vec::new();
            }
        }
    }
    startup_files
}

fn read_target(home: &Path, target: &Path) -> Result<Option<(String, u32)>, String> {
    let relative = target
        .strip_prefix(home)
        .map_err(|_| conflict(target, "is outside HOME"))?;
    let mut path = home.to_path_buf();
    for component in relative.components() {
        if !matches!(component, std::path::Component::Normal(_)) {
            return Err(conflict(target, "contains a non-local path component"));
        }
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_symlink() => {
                return Err(conflict(
                    &path,
                    "is a symbolic link; use a path without symbolic links",
                ));
            }
            Ok(metadata) if path == target && metadata.is_file() => {
                return fs::read_to_string(&path)
                    .map(|text| Some((text, metadata.permissions().mode() & 0o777)))
                    .map_err(|e| conflict(&path, &e.to_string()));
            }
            Ok(metadata) if path != target && metadata.is_dir() => {}
            Ok(_) => return Err(conflict(&path, "has an unexpected file type")),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(conflict(&path, &e.to_string())),
        }
    }
    Err(conflict(target, "is not a file path"))
}

pub(super) fn remove_shell_command(
    lease: &PackageLease,
    home: &Path,
    state: &Path,
) -> Result<(), String> {
    lease.require_write()?;
    let path = home.join(".local/bin/namedrop");
    if let Some((text, _)) = read_target(home, &path)?
        && text.starts_with(OWNER)
        && text.contains(&format!(
            "--plugin-state {} ",
            shell_single_quote(state.to_str().ok_or("state path is not UTF-8")?)
        ))
    {
        fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    #[cfg(windows)]
    remove_windows_command(home, state)?;
    Ok(())
}

#[cfg(any(windows, test))]
const WINDOWS_OWNER: &str = "@echo off\r\nrem Managed by Namedrop: shell command.\r\n";

#[cfg(any(windows, test))]
fn cmd_quote(value: &str) -> Result<String, String> {
    if value.bytes().any(|b| b < 0x20 || b == b'"') {
        return Err(
            "Windows shell command paths cannot contain quotes or control characters".into(),
        );
    }
    Ok(format!("\"{}\"", value.replace('%', "%%")))
}

#[cfg(any(windows, test))]
fn windows_state_marker(state: &Path) -> Result<String, String> {
    let state = state.to_str().ok_or("state path is not UTF-8")?;
    Ok(format!(
        "{} {} ",
        crate::locator::Locator::StateDir.flag_for(crate::locator::Name::Neutral),
        cmd_quote(state)?
    ))
}

#[cfg(any(windows, test))]
fn windows_command_script(executable: &Path, state: &Path) -> Result<String, String> {
    let executable = executable.to_str().ok_or("executable path is not UTF-8")?;
    Ok(format!(
        "{WINDOWS_OWNER}setlocal DisableDelayedExpansion\r\n{} {}%*\r\n",
        cmd_quote(executable)?,
        windows_state_marker(state)?
    ))
}

#[cfg(any(windows, test))]
fn prepare_windows_command(
    home: &Path,
    bin: &Path,
    executable: &Path,
    state: &Path,
) -> Result<(PathBuf, String), String> {
    let launcher = bin.join("namedrop.cmd");
    let existing = read_target(home, &launcher)?;
    if existing
        .as_ref()
        .is_some_and(|(text, _)| !text.starts_with(WINDOWS_OWNER))
    {
        return Err(conflict(
            &launcher,
            "already exists and is not owned by Namedrop; move it before activating",
        ));
    }
    Ok((launcher, windows_command_script(executable, state)?))
}

#[cfg(any(windows, test))]
fn remove_windows_command(home: &Path, state: &Path) -> Result<(), String> {
    let path = home.join(".local/bin/namedrop.cmd");
    if let Some((text, _)) = read_target(home, &path)?
        && text.starts_with(WINDOWS_OWNER)
        && text.contains(&windows_state_marker(state)?)
    {
        fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempHome(PathBuf);
    impl TempHome {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "nd-cmd-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn windows_cmd_wrapper_quotes_percent_and_rejects_quotes_and_controls() {
        let exe = Path::new(r"C:\Users\me\100% dir\namedrop.exe");
        let state = Path::new(r"C:\Temp\a&b(c)!d%TEMP%\state");
        let script = windows_command_script(exe, state).unwrap();
        assert!(script.starts_with(WINDOWS_OWNER));
        assert!(script.contains("setlocal DisableDelayedExpansion\r\n"));
        assert!(script.contains(r#""C:\Users\me\100%% dir\namedrop.exe""#));
        assert!(script.contains(r#"--plugin-state "C:\Temp\a&b(c)!d%%TEMP%%\state" %*"#));
        assert!(cmd_quote("bad\"quote").is_err());
        assert!(cmd_quote("bad\nline").is_err());
    }

    #[test]
    fn windows_cmd_wrapper_ownership_and_state_scoped_removal() {
        let f = TempHome::new("win-cmd");
        let home = f.0.join("home");
        let bin = home.join(".local/bin");
        let exe = f.0.join("bin/namedrop.exe");
        let state_a = f.0.join("state-a");
        let state_b = f.0.join("state-b");
        fs::create_dir_all(&bin).unwrap();

        // Refuses pre-existing unowned namedrop.cmd.
        let cmd_path = bin.join("namedrop.cmd");
        fs::write(&cmd_path, "@echo off\r\necho mine\r\n").unwrap();
        assert!(
            prepare_windows_command(&home, &bin, &exe, &state_a)
                .unwrap_err()
                .contains("not owned by Namedrop")
        );
        // Removal leaves unowned namedrop.cmd intact.
        remove_windows_command(&home, &state_a).unwrap();
        assert!(cmd_path.is_file());

        // Owned namedrop.cmd is written and removed only for its own state.
        fs::remove_file(&cmd_path).unwrap();
        let (path, script) = prepare_windows_command(&home, &bin, &exe, &state_a).unwrap();
        assert_eq!(path, cmd_path);
        fs::write(&path, &script).unwrap();
        remove_windows_command(&home, &state_b).unwrap();
        assert!(cmd_path.is_file());
        remove_windows_command(&home, &state_a).unwrap();
        assert!(!cmd_path.exists());
    }
}
