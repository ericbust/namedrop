use super::{conflict, replace_if_changed, shell_single_quote};
use crate::installed_runtime::PackageLease;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::ErrorKind,
    os::unix::fs::PermissionsExt,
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
    for (path, text, mode) in &updates {
        fs::create_dir_all(path.parent().expect("startup file has a parent"))
            .map_err(|e| conflict(path, &e.to_string()))?;
        replace_if_changed(lease, path, text, Some(*mode))?;
    }
    Ok(json!({
        "path": launcher,
        "shell_startup_files": startup_files,
        "path_configured": !startup_files.is_empty(),
        "current_shell": "export PATH=\"$HOME/.local/bin:$PATH\"",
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
    Ok(())
}
