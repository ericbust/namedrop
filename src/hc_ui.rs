//! Herdr app installation. No installer operation starts a core or app.
pub mod install;
#[cfg(any(windows, test))]
pub(crate) mod windows;
pub use install::run_install;

use std::{ffi::OsString, fs, path::PathBuf};

#[cfg(unix)]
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
    #[cfg(windows)]
    {
        windows::app_binary(get)
    }
    #[cfg(not(windows))]
    {
        use crate::platform::fs::PermissionsExt;
        app_candidates(get).into_iter().find(|path| {
            fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    }
}

const SHORTCUT_REPAIR: &str = "Run namedrop hc install --input-json '{\"confirmed\":true}'.";

pub(crate) fn shortcuts(home: Option<&std::path::Path>) -> serde_json::Value {
    shortcuts_with(home, |name| std::env::var_os(name))
}

pub(crate) fn shortcuts_with(
    home: Option<&std::path::Path>,
    get: impl Fn(&str) -> Option<OsString>,
) -> serde_json::Value {
    #[cfg(windows)]
    let resolved_home = home
        .map(std::path::Path::to_path_buf)
        .or_else(|| windows::home_dir(&get));
    #[cfg(windows)]
    let home = resolved_home.as_deref();
    let inspected = home
        .ok_or_else(|| {
            if cfg!(windows) {
                "No HOME or USERPROFILE is available".to_owned()
            } else {
                "No HOME is available".to_owned()
            }
        })
        .and_then(|home| {
            let app = install::app_home_from(home, &get)?;
            shortcut_report(&app)
        });
    match inspected {
        Ok(report) => report,
        Err(error) => {
            serde_json::json!({"status":"unavailable", "error":error, "repair":SHORTCUT_REPAIR})
        }
    }
}

fn shortcut_report(app: &std::path::Path) -> Result<serde_json::Value, String> {
    let module = app.join("mods").join("namedrop-name");
    if install::launcher_actions().iter().any(|(action, _)| {
        let directory = app.join("mods").join(format!("namedrop-{action}"));
        !fs::symlink_metadata(&directory).is_ok_and(|m| m.is_dir())
            || !fs::symlink_metadata(directory.join("main.js")).is_ok_and(|m| m.is_file())
            || !fs::symlink_metadata(directory.join("mod.json")).is_ok_and(|m| m.is_file())
    }) {
        return Ok(serde_json::json!({"status":"hc_no_module", "repair":SHORTCUT_REPAIR}));
    }
    let keys = install::read_json(&app.join("keys.json"))?;
    let object = keys.as_object().ok_or("keys.json must be an object")?;
    let global = object
        .get("global")
        .map(|value| {
            value
                .as_object()
                .ok_or("keys.json global must be an object")
        })
        .transpose()?;
    let keys = install::DEFAULT_KEYS
        .iter()
        .map(|(key, action)| {
            let effective = global.and_then(|keys| keys.get(*key));
            let status = match effective {
                Some(value) if *value == install::key_binding(action) => "in_effect",
                Some(_) => "shadowed",
                None => "unmapped",
            };
            serde_json::json!({"key":key, "action":action, "status":status,
            "effective_action":effective, "source":"keys.json"})
        })
        .collect::<Vec<_>>();
    Ok(
        serde_json::json!({"status":"hc_module", "path":module, "keys":keys,
        "scope":"saved_configuration", "repair":SHORTCUT_REPAIR}),
    )
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;

    #[test]
    fn missing_app_mod_activation_names_the_app_and_its_repair() {
        let app = std::env::temp_dir().join(format!("nd-hc-missing-mod-{}", std::process::id()));
        assert!(!app.exists());
        let shortcuts = shortcut_report(&app).unwrap();
        let rendered =
            crate::output::render_command_result_to_text(&crate::CommandResult::success(
                "activate",
                serde_json::json!({"host":"hc", "shortcuts":shortcuts}),
            ));
        assert!(
            rendered.contains(&format!(
                "  Shortcuts: Namedrop's Herdr app mod is not installed. {SHORTCUT_REPAIR}"
            )),
            "{rendered}"
        );
        assert!(!rendered.contains("Rex"), "{rendered}");
        assert_eq!(shortcuts["status"], "hc_no_module");
    }

    #[test]
    fn inspection_preserves_missing_conflicting_and_personal_keys() {
        let root =
            std::env::temp_dir().join(format!("nd-hc-shortcut-report-{}", std::process::id()));
        let app = root.join("app");
        for (action, _) in install::launcher_actions() {
            let module = app.join(format!("mods/namedrop-{action}"));
            fs::create_dir_all(&module).unwrap();
            fs::write(module.join("main.js"), "module").unwrap();
            fs::write(module.join("mod.json"), "{}").unwrap();
        }
        let original = r#"{"global":{"alt-shift-i":"personal.action","alt-shift-m":{"command":"mod.open","args":{"name":"namedrop-manage"}},"personal":"keep"}}"#;
        fs::write(app.join("keys.json"), original).unwrap();
        let report = shortcut_report(&app).unwrap();
        assert_eq!(report["status"], "hc_module");
        assert_eq!(report["keys"][0]["status"], "shadowed");
        assert_eq!(report["keys"][1]["status"], "in_effect");
        assert_eq!(report["keys"][2]["status"], "unmapped");
        assert_eq!(fs::read_to_string(app.join("keys.json")).unwrap(), original);
        fs::remove_file(app.join("keys.json")).unwrap();
        assert!(
            shortcut_report(&app).unwrap()["keys"]
                .as_array()
                .unwrap()
                .iter()
                .all(|key| key["status"] == "unmapped")
        );
        assert!(!app.join("keys.json").exists());
        fs::remove_file(app.join("mods/namedrop-name/main.js")).unwrap();
        assert_eq!(shortcut_report(&app).unwrap()["status"], "hc_no_module");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_home_reports_unavailable_shortcuts_with_repair() {
        let report = shortcuts_with(None, |_| None);
        assert_eq!(report["status"], "unavailable");
        assert_eq!(report["repair"], SHORTCUT_REPAIR);
    }
}
