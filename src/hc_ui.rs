//! Herdr app installation. No installer operation starts a core or app.
pub mod install;
pub use install::run_install;
pub mod dock;

use std::{ffi::OsString, fs, os::unix::fs::PermissionsExt, path::PathBuf};

pub(crate) fn app_candidates(get: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    candidates.extend(
        get("HERDR_APP_BIN_PATH")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
    );
    if let Some(path) = get("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|path| path.join("herdr-app")));
    }
    let home = get("HOME").map(PathBuf::from);
    if let Some(home) = &home {
        candidates.push(home.join(".local/bin/herdr-app"));
    }
    candidates.push(PathBuf::from(
        "/Applications/Herdr.app/Contents/MacOS/Herdr",
    ));
    if let Some(home) = home {
        candidates.push(home.join("Applications/Herdr.app/Contents/MacOS/Herdr"));
    }
    candidates
}

pub(crate) fn app_binary(get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    app_candidates(get).into_iter().find(|path| {
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}
