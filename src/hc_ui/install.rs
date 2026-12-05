use crate::{
    AgentRuntime, InheritedDirectories,
    installed_runtime::{self, Writer},
    mux::home::Inherited,
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) const DEFAULT_KEYS: &[(&str, &str)] = &[
    ("alt-shift-i", "namedrop.name"),
    ("alt-shift-m", "namedrop.manage"),
    ("alt-shift-d", "namedrop.doctor"),
    ("alt-shift-s", "namedrop.status"),
    ("alt-shift-o", "namedrop.tour"),
];

pub(crate) fn app_home(home: &Path, inherited: &dyn Inherited) -> Result<PathBuf, String> {
    app_home_from(home, |name| inherited.var(name))
}

pub(crate) fn app_home_from(
    home: &Path,
    mut var: impl FnMut(&str) -> Option<std::ffi::OsString>,
) -> Result<PathBuf, String> {
    let path = var("HERDR_APP_HOME").map(PathBuf::from).unwrap_or_else(|| {
        var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("herdr-app")
    });
    if !path.is_absolute() {
        return Err("HERDR_APP_HOME must be absolute".into());
    }
    Ok(path)
}

fn record_path(home: &Path) -> PathBuf {
    home.join(".config/namedrop/hc.json")
}

pub(crate) fn read_json(path: &Path) -> Result<Value, String> {
    regular(path)?;
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e.to_string()),
    }
}

fn regular(path: &Path) -> Result<(), String> {
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err(format!("{} is not a regular file", path.display()));
    }
    Ok(())
}

fn directory(path: &Path) -> Result<(), String> {
    if fs::symlink_metadata(path).is_ok_and(|m| !m.is_dir()) {
        return Err(format!("{} is not a directory", path.display()));
    }
    fs::create_dir_all(path).map_err(|e| e.to_string())
}

pub(crate) fn merge_keys(keys: &mut Value, previous: &Value) -> Result<(Value, Value), String> {
    let object = keys.as_object_mut().ok_or("keys.json must be an object")?;
    let global = object
        .entry("global")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("keys.json global must be an object")?;
    let mut owned = json!({});
    let mut report = Vec::new();
    for &(key, action) in DEFAULT_KEYS {
        let status = match global.get(key) {
            None => {
                global.insert(key.into(), json!(action));
                owned[key] = json!(action);
                "in_effect"
            }
            Some(value) if value == action => {
                if previous[key] == action {
                    owned[key] = json!(action);
                }
                "in_effect"
            }
            Some(_) => "shadowed",
        };
        report.push(json!({"key":key,"action":action,"status":status,"effective_action":global[key],"source":"keys.json"}));
    }
    Ok((owned, json!(report)))
}

/// CLI integration calls this before resolving a pane. Installation needs no running core.
/// `remove` removes the app integration; ordinary `deactivate` remains space-scoped.
pub fn run_install(
    state: &Path,
    directories: &InheritedDirectories,
    inherited: &dyn Inherited,
    remove: bool,
    input: Value,
) -> Result<Value, String> {
    if input["confirmed"] != true {
        return Err(
            "Herdr app installation or removal requires --input-json '{\"confirmed\":true}'".into(),
        );
    }
    let home = directories
        .home()
        .ok_or("Namedrop install needs an absolute HOME")?;
    let app = app_home(home, inherited)?;
    let launcher = state.join("runtime/namedrop");
    if !remove && !fs::symlink_metadata(&launcher).is_ok_and(|m| m.is_file()) {
        return Err(
            "The installed launcher is missing. Run sh scripts/install.sh --host hc again.".into(),
        );
    }
    if remove {
        return uninstall(home, state, &app, directories);
    }
    match installed_runtime::packages::owner(state)? {
        Some(installed_runtime::packages::Owner::Herdr) => return Err(
            "Herdr owns this runtime. Install Herdr app support in a standalone state directory."
                .into(),
        ),
        Some(installed_runtime::packages::Owner::Rex | installed_runtime::packages::Owner::Hc)
        | None => {}
    }
    let source = state.join("runtime/herdr-app/namedrop");
    install_files(home, state, &app, &launcher, &source, directories)
}

fn install_files(
    home: &Path,
    state: &Path,
    app: &Path,
    launcher: &Path,
    source: &Path,
    directories: &InheritedDirectories,
) -> Result<Value, String> {
    let module = app.join("mods/namedrop");
    let record_file = record_path(home);
    let previous = read_json(&record_file)?;
    if module.exists() && previous["module"] != json!(module) {
        return Err(format!("{} is not managed by Namedrop", module.display()));
    }
    let mut keys = read_json(&app.join("keys.json"))?;
    let (owned, keys_report) = merge_keys(&mut keys, &previous["inserted_keys"])?;
    let mut files = Vec::new();
    for entry in fs::read_dir(source).map_err(|e| {
        format!(
            "{}: {e}. Run sh scripts/install.sh --host hc again.",
            source.display()
        )
    })? {
        let entry = entry.map_err(|e| e.to_string())?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_file() {
            return Err("Namedrop mod assets must be regular files".into());
        }
        let name = entry.file_name();
        if name == "config.json" {
            continue;
        }
        let text = fs::read_to_string(entry.path()).map_err(|e| e.to_string())?;
        regular(&module.join(&name))?;
        files.push((name, text));
    }
    if !files.iter().any(|(n, _)| n == "main.js") || !files.iter().any(|(n, _)| n == "mod.json") {
        return Err("Namedrop mod is missing main.js or mod.json".into());
    }
    regular(&module.join("config.json"))?;
    let lease = installed_runtime::package_guard(Some(home), state, Writer::Activation)?;
    lease.require_write()?;
    directory(app)?;
    directory(&app.join("mods"))?;
    directory(&module)?;
    directory(&state.join("runtime"))?;
    // Host must be durable before any shared package is prepared.
    crate::install::replace_if_changed(
        &lease,
        &state.join("runtime/owner"),
        "standalone\n",
        Some(0o600),
    )?;
    crate::install::replace_if_changed(&lease, &state.join("runtime/host"), "hc\n", Some(0o600))?;
    installed_runtime::retirement::atomic_json(
        &record_file,
        &json!({"module":module,"state":state,"launcher":launcher,"inserted_keys":owned}),
    )?;
    for (name, text) in files {
        crate::install::replace_if_changed(&lease, &module.join(name), &text, Some(0o600))?;
    }
    crate::install::replace_if_changed(
        &lease,
        &module.join("config.json"),
        &format!("{}\n", json!({"namedrop":launcher})),
        Some(0o600),
    )?;
    crate::install::replace_if_changed(
        &lease,
        &app.join("keys.json"),
        &format!(
            "{}\n",
            serde_json::to_string_pretty(&keys).map_err(|e| e.to_string())?
        ),
        Some(0o600),
    )?;
    let shell = crate::install::install_shell_command(&lease, home, launcher, state)?;
    crate::install::codex_sandbox::activate(
        &lease,
        &directories.agent_config().codex(home),
        state,
    )?;
    let mut packages = json!({});
    for agent in [AgentRuntime::Codex, AgentRuntime::ClaudeCode] {
        let path = crate::install::install_integration_package_with_config(
            &lease,
            home,
            agent,
            launcher,
            state,
            directories.agent_config(),
        )?;
        packages[agent.as_str()] = json!({"installed":true,"path":path});
    }
    Ok(
        json!({"host":"hc","state_directory":state,"module":module,"config":module.join("config.json"),"keys":keys_report,"confirmed":true,"integration_packages":packages,"shell_command":shell,"agent_integration_hook_activation":crate::user_hook_activation_guidance(Some(home),directories.agent_config(),crate::mux::MuxKind::Hc)}),
    )
}

fn uninstall(
    home: &Path,
    state: &Path,
    app: &Path,
    directories: &InheritedDirectories,
) -> Result<Value, String> {
    let path = record_path(home);
    let record = read_json(&path)?;
    if record["state"] != json!(state) {
        return Ok(json!({"removed":false,"state_preserved":true}));
    }
    let module = app.join("mods/namedrop");
    if record["module"] != json!(module) {
        return Err("HERDR_APP_HOME differs from the install record. Use the recorded app home to remove Namedrop.".into());
    }
    let mut keys = read_json(&app.join("keys.json"))?;
    if let Some(global) = keys.get_mut("global").and_then(Value::as_object_mut) {
        for (key, action) in record["inserted_keys"].as_object().into_iter().flatten() {
            if global.get(key) == Some(action) {
                global.remove(key);
            }
        }
    }
    let lease = installed_runtime::package_guard(Some(home), state, Writer::Removal)?;
    lease.require_write()?;
    crate::install::replace_if_changed(
        &lease,
        &app.join("keys.json"),
        &format!("{}\n", keys),
        Some(0o600),
    )?;
    if fs::symlink_metadata(&module).is_ok_and(|m| m.is_dir()) {
        fs::remove_dir_all(&module).map_err(|e| e.to_string())?;
    }
    // Rex on the same machine continues using these shared agent packages.
    let shared = crate::locator::rex_registration(home).exists();
    let record_owner =
        crate::locator::read_install_record(&directories.agent_config().install_record(home));
    let remove_packages = !shared
        && installed_runtime::standalone(state)?
        && record_owner
            .as_deref()
            .is_none_or(|r| installed_runtime::packages::same(r, state));
    if remove_packages {
        crate::install::remove_all(&lease, home, state, directories.agent_config())?;
    }
    fs::remove_file(path).map_err(|e| e.to_string())?;
    Ok(json!({"removed":true,"state_preserved":true,"packages_removed":remove_packages}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    #[test]
    fn install_twice_preserves_keys_and_rex_then_removes_only_owned_keys() {
        let root = std::env::temp_dir().join(format!("nd-hc-install-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let state = root.join("state");
        let app = root.join("app");
        let source = state.join("runtime/herdr-app/namedrop");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&app).unwrap();
        fs::create_dir_all(home.join(".config/namedrop")).unwrap();
        fs::write(home.join(".config/namedrop/rex.json"), "{\"keep\":true}\n").unwrap();
        fs::write(source.join("main.js"), "export default class Namedrop {}\n").unwrap();
        fs::write(source.join("mod.json"), "{\"place\":\"none\"}\n").unwrap();
        fs::write(state.join("runtime/owner"), "standalone\n").unwrap();
        fs::write(state.join("runtime/host"), "rex\n").unwrap();
        let launcher = state.join("runtime/namedrop");
        crate::executable::write_executable(&launcher, "#!/bin/sh\n");
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(app.join("keys.json"), "{\"global\":{\"alt-shift-i\":\"person.action\",\"ctrl-k\":\"keep\"},\"terminal\":{\"ctrl-c\":\"copy\"}}").unwrap();
        let dirs = InheritedDirectories::default();
        let first = install_files(&home, &state, &app, &launcher, &source, &dirs).unwrap();
        let keys = fs::read(app.join("keys.json")).unwrap();
        let config = fs::read(app.join("mods/namedrop/config.json")).unwrap();
        let package = fs::read(home.join(".agents/skills/namedrop/SKILL.md")).unwrap();
        assert!(
            String::from_utf8(package.clone())
                .unwrap()
                .contains("Herdr app terminals")
        );
        assert!(
            first["keys"]
                .as_array()
                .unwrap()
                .iter()
                .any(|k| k["key"] == "alt-shift-i" && k["status"] == "shadowed")
        );
        install_files(&home, &state, &app, &launcher, &source, &dirs).unwrap();
        assert_eq!(fs::read(app.join("keys.json")).unwrap(), keys);
        assert_eq!(
            fs::read(app.join("mods/namedrop/config.json")).unwrap(),
            config
        );
        assert_eq!(
            fs::read(home.join(".agents/skills/namedrop/SKILL.md")).unwrap(),
            package
        );
        assert_eq!(
            fs::read_to_string(state.join("runtime/owner")).unwrap(),
            "standalone\n"
        );
        assert_eq!(
            fs::read_to_string(state.join("runtime/host")).unwrap(),
            "hc\n"
        );
        assert_eq!(
            fs::read_to_string(home.join(".config/namedrop/rex.json")).unwrap(),
            "{\"keep\":true}\n"
        );
        let mut keys = read_json(&app.join("keys.json")).unwrap();
        keys["global"]["alt-shift-m"] = json!("person.changed");
        fs::write(app.join("keys.json"), keys.to_string()).unwrap();
        let report = uninstall(&home, &state, &app, &dirs).unwrap();
        assert_eq!(report["packages_removed"], false);
        let keys = read_json(&app.join("keys.json")).unwrap();
        assert_eq!(keys["global"]["alt-shift-i"], "person.action");
        assert_eq!(keys["global"]["alt-shift-m"], "person.changed");
        assert_eq!(keys["global"]["ctrl-k"], "keep");
        assert_eq!(keys["terminal"]["ctrl-c"], "copy");
        assert!(keys["global"].get("alt-shift-d").is_none());
        assert!(!app.join("mods/namedrop").exists());
        assert!(state.join("runtime/namedrop").exists());
        assert_eq!(
            uninstall(&home, &state, &app, &dirs).unwrap()["removed"],
            false
        );
        fs::remove_file(home.join(".config/namedrop/rex.json")).unwrap();
        install_files(&home, &state, &app, &launcher, &source, &dirs).unwrap();
        assert_eq!(
            uninstall(&home, &state, &app, &dirs).unwrap()["packages_removed"],
            true
        );
        assert!(!home.join(".agents/skills/namedrop").exists());
        assert!(state.exists());
        for foreign_owner in [true, false] {
            install_files(&home, &state, &app, &launcher, &source, &dirs).unwrap();
            if foreign_owner {
                fs::write(state.join("runtime/owner"), "herdr\n").unwrap();
            } else {
                fs::write(crate::locator::install_record(&home), "/another/state\n").unwrap();
            }
            assert_eq!(
                uninstall(&home, &state, &app, &dirs).unwrap()["packages_removed"],
                false
            );
            assert!(home.join(".agents/skills/namedrop").exists());
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn hc_app_home_precedence_and_absolute_paths() {
        let home = Path::new("/home/person");
        assert_eq!(
            app_home_from(home, |_| None).unwrap(),
            home.join(".config/herdr-app")
        );
        assert_eq!(
            app_home_from(home, |key| (key == "XDG_CONFIG_HOME")
                .then(|| "/xdg".into()))
            .unwrap(),
            Path::new("/xdg/herdr-app")
        );
        assert_eq!(
            app_home_from(home, |key| Some(
                if key == "HERDR_APP_HOME" {
                    "/app"
                } else {
                    "/xdg"
                }
                .into()
            ))
            .unwrap(),
            Path::new("/app")
        );
        assert!(
            app_home_from(home, |key| (key == "HERDR_APP_HOME")
                .then(|| "relative".into()))
            .is_err()
        );
    }

    #[test]
    fn malformed_keys_and_symlinks_are_refused() {
        assert!(merge_keys(&mut json!([]), &json!({})).is_err());
        assert!(merge_keys(&mut json!({"global":[]}), &json!({})).is_err());
        let root = std::env::temp_dir().join(format!("nd-hc-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        symlink("missing", root.join("keys.json")).unwrap();
        assert!(read_json(&root.join("keys.json")).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
