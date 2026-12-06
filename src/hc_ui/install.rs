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

// Keys are user-authored; preserve their ordering without changing JSON ordering
// for generated hooks and the rest of the runtime.
#[derive(Default)]
struct OrderedKeys(Vec<(String, Box<serde_json::value::RawValue>)>);

impl<'de> serde::Deserialize<'de> for OrderedKeys {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = OrderedKeys;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a keys object")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<OrderedKeys, M::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(OrderedKeys(entries))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

impl serde::Serialize for OrderedKeys {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in &self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

fn render_keys(original: &str, keys: &Value) -> Result<String, String> {
    fn update(original: &str, updated: &Value, top: bool) -> Result<OrderedKeys, String> {
        let mut ordered: OrderedKeys = serde_json::from_str(original).map_err(|e| e.to_string())?;
        let object = updated.as_object().ok_or("keys.json must be an object")?;
        ordered.0.retain(|(key, _)| object.contains_key(key));
        for (key, raw) in &mut ordered.0 {
            let value = &object[key];
            if top && key == "global" {
                *raw = serde_json::value::to_raw_value(&update(raw.get(), value, false)?)
                    .map_err(|e| e.to_string())?;
            } else if serde_json::from_str::<Value>(raw.get()).map_err(|e| e.to_string())? != *value
            {
                *raw = serde_json::value::to_raw_value(value).map_err(|e| e.to_string())?;
            }
        }
        for (key, value) in object {
            if !ordered.0.iter().any(|(existing, _)| existing == key) {
                ordered.0.push((
                    key.clone(),
                    serde_json::value::to_raw_value(value).map_err(|e| e.to_string())?,
                ));
            }
        }
        Ok(ordered)
    }
    serde_json::to_string_pretty(&update(original, keys, true)?)
        .map(|text| format!("{text}\n"))
        .map_err(|e| e.to_string())
}

fn original_keys(app: &Path) -> Result<String, String> {
    match fs::read_to_string(app.join("keys.json")) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok("{}".into()),
        Err(error) => Err(error.to_string()),
    }
}

pub(crate) fn merge_keys(keys: &mut Value, previous: &Value) -> Result<(Value, Value), String> {
    let object = keys.as_object_mut().ok_or("keys.json must be an object")?;
    let global = object
        .entry("global")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("keys.json global must be an object")?;
    let mut owned = previous
        .as_object()
        .cloned()
        .map(Value::Object)
        .unwrap_or_else(|| json!({}));
    let mut report = Vec::new();
    for &(key, action) in DEFAULT_KEYS {
        let status = match global.get(key) {
            None if previous[key] == action => "unmapped",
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
        report.push(json!({"key":key,"action":action,"status":status,"effective_action":global.get(key),"source":"keys.json"}));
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
        Some(installed_runtime::packages::Owner::Standalone) | None => {}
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
    crate::install::transaction::first(
        home,
        state,
        directories.agent_config(),
        &record_path(home),
        vec![app.join("keys.json"), app.join("mods/namedrop")],
        |transaction| {
            install_files_inner(home, state, app, launcher, source, directories, transaction)
        },
    )
}

fn install_files_inner(
    home: &Path,
    state: &Path,
    app: &Path,
    launcher: &Path,
    source: &Path,
    directories: &InheritedDirectories,
    transaction: &mut crate::install::transaction::Transaction,
) -> Result<Value, String> {
    let lease =
        installed_runtime::packages::install_package_guard(Some(home), state, Writer::Activation)?;
    lease.require_write()?;
    let module = app.join("mods/namedrop");
    let record_file = record_path(home);
    let previous = read_json(&record_file)?;
    let recorded = previous["module"].as_str().map(Path::new);
    if module.exists()
        && !recorded.is_some_and(|old| installed_runtime::packages::same(old, &module))
    {
        return Err(format!("{} is not managed by Namedrop", module.display()));
    }
    let mut keys = read_json(&app.join("keys.json"))?;
    let same_app = recorded.is_none_or(|old| {
        old.parent()
            .and_then(Path::parent)
            .is_some_and(|old| installed_runtime::packages::same(old, app))
    });
    let key_record = if same_app { &previous } else { &Value::Null };
    let mut applied = key_record["inserted_keys"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    for (key, action) in key_record["pending_keys"].as_object().into_iter().flatten() {
        if keys["global"].get(key) == Some(action) {
            applied.insert(key.clone(), action.clone());
        }
    }
    let applied = Value::Object(applied);
    let (owned, keys_report) = merge_keys(&mut keys, &applied)?;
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
    let result = transaction.write(&lease, || {
        crate::locator::write_install_record(&lease, &crate::locator::install_record(home), state).map_err(|error| error.to_string())?;
    directory(app)?;
    directory(&app.join("mods"))?;
    directory(&state.join("runtime"))?;
    crate::install::replace_if_changed(
        &lease,
        &state.join("runtime/owner"),
        "standalone\n",
        Some(0o600),
    )?;
    installed_runtime::retirement::atomic_json(
        &record_file,
        &json!({"module":module,"state":state,"launcher":launcher,"inserted_keys":applied,"pending_keys":owned}),
    )?;
    crate::install::replace_if_changed(
        &lease,
        &app.join("keys.json"),
        &render_keys(&original_keys(app)?, &keys)?,
        Some(0o600),
    )?;
    installed_runtime::retirement::atomic_json(
        &record_file,
        &json!({"module":module,"state":state,"launcher":launcher,"inserted_keys":owned}),
    )?;
    directory(&module)?;
    for (name, text) in files {
        crate::install::replace_if_changed(&lease, &module.join(name), &text, Some(0o600))?;
    }
    crate::install::replace_if_changed(
        &lease,
        &module.join("config.json"),
        &format!("{}\n", json!({"namedrop":launcher})),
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
    })?;
    if !same_app
        && let Some(old_module) = previous["module"].as_str()
        && !Path::new(old_module)
            .parent()
            .and_then(Path::parent)
            .is_some_and(|old| same_directory(old, app))
        && let Err(error) = remove_app_files(Path::new(old_module), &previous, |path, text| {
            crate::install::replace_if_changed(&lease, path, text, Some(0o600))
        })
    {
        eprintln!(
            "Warning: could not clean up the previous Herdr app installation at {old_module}: {error}. The new installation remains installed."
        );
    }
    Ok(result)
}

// A recorded home that was deleted could not be resolved before the
// install, so its spelling is compared again once the new home exists.
fn same_directory(left: &Path, right: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    installed_runtime::packages::same(left, right)
        || fs::metadata(left)
            .ok()
            .zip(fs::metadata(right).ok())
            .is_some_and(|(left, right)| (left.dev(), left.ino()) == (right.dev(), right.ino()))
}

fn remove_app_files(
    module: &Path,
    record: &Value,
    write_keys: impl FnOnce(&Path, &str) -> Result<(), String>,
) -> Result<(), String> {
    if !module.is_absolute() || !module.ends_with("mods/namedrop") {
        return Err("Invalid recorded Herdr app mod path".into());
    }
    let app = module
        .parent()
        .and_then(Path::parent)
        .ok_or("Invalid recorded Herdr app mod path")?;
    super::dock::undock_all(app)?;
    let mut keys = read_json(&app.join("keys.json"))?;
    let before = keys.clone();
    if let Some(global) = keys.get_mut("global").and_then(Value::as_object_mut) {
        for (key, action) in ["inserted_keys", "pending_keys"]
            .iter()
            .flat_map(|field| record[field].as_object().into_iter().flatten())
        {
            if global.get(key) == Some(action) {
                global.remove(key);
            }
        }
    }
    if keys != before {
        write_keys(
            &app.join("keys.json"),
            &render_keys(&original_keys(app)?, &keys)?,
        )?;
    }
    match fs::symlink_metadata(module) {
        Ok(metadata) if metadata.is_dir() => {
            fs::remove_dir_all(module).map_err(|e| e.to_string())?
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    Ok(())
}

fn uninstall(
    home: &Path,
    state: &Path,
    app: &Path,
    directories: &InheritedDirectories,
) -> Result<Value, String> {
    let path = record_path(home);
    let record = read_json(&path)?;
    if !record["state"]
        .as_str()
        .is_some_and(|record| installed_runtime::packages::same(Path::new(record), state))
    {
        return Ok(json!({"removed":false,"state_preserved":true}));
    }
    let module = app.join("mods/namedrop");
    if record["module"] != json!(module) {
        return Err("HERDR_APP_HOME differs from the install record. Use the recorded app home to remove Namedrop.".into());
    }
    let shared = installed_runtime::packages::checked_hosts(home, state)?.rex;
    let lease = installed_runtime::package_guard(Some(home), state, Writer::Removal)?;
    lease.require_write()?;
    remove_app_files(&module, &record, |path, text| {
        crate::install::replace_if_changed(&lease, path, text, Some(0o600))
    })?;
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
    installed_runtime::packages::remove_host_record(&path, &record, || {
        if installed_runtime::packages::hosts(home, state).rex
            && installed_runtime::standalone(state)?
            && record_owner
                .as_deref()
                .is_none_or(|r| installed_runtime::packages::same(r, state))
        {
            for agent in [AgentRuntime::Codex, AgentRuntime::ClaudeCode] {
                crate::install::install_integration_package_with_config(
                    &lease,
                    home,
                    agent,
                    &state.join("runtime/namedrop"),
                    state,
                    directories.agent_config(),
                )?;
            }
        }
        Ok(())
    })?;
    Ok(json!({"removed":true,"state_preserved":true,"packages_removed":remove_packages}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    #[test]
    fn removal_undocks_owned_blocks_in_every_layout_before_removing_mod() {
        let root = std::env::temp_dir().join(format!("nd-hc-undock-remove-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let module = root.join("mods/namedrop");
        fs::create_dir_all(&module).unwrap();
        fs::write(module.join("mod.json"), "{}").unwrap();
        fs::create_dir_all(root.join("layouts")).unwrap();
        let owned = json!({"id":"namedrop-owned-dock","type":"block","content":{"mod":"namedrop","props":{"namedropOwner":"namedrop-dock-v1"}}});
        for name in ["one", "two", "inactive"] {
            fs::write(root.join(format!("layouts/{name}.json")), json!({"type":"row","children":[owned.clone(), {"id":"foreign","type":"block","content":{"mod":"namedrop"}}]}).to_string()).unwrap();
        }
        fs::write(root.join("layouts/root-owned.json"), owned.to_string()).unwrap();
        fs::write(
            root.join("keys.json"),
            json!({"global":{"alt-shift-i":"namedrop.name"}}).to_string(),
        )
        .unwrap();
        remove_app_files(
            &module,
            &json!({"inserted_keys":{"alt-shift-i":"namedrop.name"}}),
            |_, _| {
                assert!(module.is_dir());
                for name in ["one", "two", "inactive", "root-owned"] {
                    let text =
                        fs::read_to_string(root.join(format!("layouts/{name}.json"))).unwrap();
                    assert!(!text.contains("namedrop-owned-dock"));
                    if name != "root-owned" {
                        assert!(text.contains("foreign"));
                    }
                }
                Ok(())
            },
        )
        .unwrap();
        assert!(!module.exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn failed_layout_cleanup_keeps_the_mod_installed() {
        let root = std::env::temp_dir().join(format!("nd-hc-undock-fail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let module = root.join("mods/namedrop");
        fs::create_dir_all(&module).unwrap();
        fs::create_dir_all(root.join("layouts")).unwrap();
        fs::write(root.join("layouts/stray.json"), "{\"id\":\"wip\",}").unwrap();
        fs::write(
            root.join("layouts/broken.json"),
            "{\"content\":{\"props\":{\"namedropOwner\":\"namedrop-dock-v1\"}},",
        )
        .unwrap();
        let error = remove_app_files(&module, &json!({}), |_, _| {
            panic!("must clean layouts first")
        })
        .unwrap_err();
        assert!(error.contains("broken.json"), "{error}");
        assert!(module.is_dir());
        fs::remove_file(root.join("layouts/broken.json")).unwrap();
        assert!(
            super::super::dock::undock_all(&root).is_ok(),
            "an unreadable layout without our block is skipped"
        );
        fs::remove_dir_all(root).unwrap();
    }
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
        fs::write(
            home.join(".config/namedrop/rex.json"),
            json!({"state":state}).to_string(),
        )
        .unwrap();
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
            "rex\n"
        );
        assert_eq!(
            fs::read_to_string(home.join(".config/namedrop/rex.json")).unwrap(),
            json!({"state":state}).to_string()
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
        install_files(&home, &state, &app, &launcher, &source, &dirs).unwrap();
        fs::write(
            crate::locator::rex_registration(&home),
            json!({"state":"/another/rex/state"}).to_string(),
        )
        .unwrap();
        assert_eq!(
            uninstall(&home, &state, &app, &dirs).unwrap()["packages_removed"],
            true
        );
        assert!(!home.join(".agents/skills/namedrop/SKILL.md").exists());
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
    fn deleted_keys_stay_deleted_and_personal_order_survives() {
        let mut keys: Value = serde_json::from_str(
            r#"{"terminal":{"z":"last","a":"first"},"global":{"z":"personal.z","a":"personal.a"}}"#,
        )
        .unwrap();
        let (owned, _) = merge_keys(&mut keys, &json!({})).unwrap();
        keys["global"]
            .as_object_mut()
            .unwrap()
            .remove("alt-shift-i");
        let (owned_again, report) = merge_keys(&mut keys, &owned).unwrap();
        assert!(keys["global"].get("alt-shift-i").is_none());
        assert_eq!(owned_again, owned);
        assert_eq!(report[0]["status"], "unmapped");
        let original =
            r#"{"terminal":{"z":"last","a":"first"},"global":{"z":"personal.z","a":"personal.a"}}"#;
        let rendered = render_keys(original, &keys).unwrap();
        assert!(rendered.find("terminal").unwrap() < rendered.find("global").unwrap());
        assert!(rendered.contains(r#"{"z":"last","a":"first"}"#));
        assert!(rendered.find("personal.z").unwrap() < rendered.find("personal.a").unwrap());
    }

    #[test]
    fn failed_keys_write_or_mod_copy_retries_without_losing_defaults() {
        for failure in ["keys", "mod"] {
            let root =
                std::env::temp_dir().join(format!("nd-hc-retry-{}-{failure}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let home = root.join("home");
            let state = root.join("state");
            let app = root.join("app");
            let module = app.join("mods/namedrop");
            let source = state.join("runtime/herdr-app/namedrop");
            fs::create_dir_all(&source).unwrap();
            fs::create_dir_all(&module).unwrap();
            fs::write(source.join("main.js"), "main").unwrap();
            fs::write(source.join("mod.json"), "{}").unwrap();
            fs::write(state.join("runtime/owner"), "standalone\n").unwrap();
            let launcher = state.join("runtime/namedrop");
            crate::executable::write_executable(&launcher, "#!/bin/sh\n");
            installed_runtime::retirement::atomic_json(
                &record_path(&home),
                &json!({"module":module,"state":state}),
            )
            .unwrap();
            let blocked = if failure == "keys" { &app } else { &module };
            fs::set_permissions(blocked, fs::Permissions::from_mode(0o500)).unwrap();
            let dirs = InheritedDirectories::default();
            let failed = install_files(&home, &state, &app, &launcher, &source, &dirs);
            fs::set_permissions(blocked, fs::Permissions::from_mode(0o700)).unwrap();
            assert!(failed.is_err());
            if failure == "keys" {
                let pending = read_json(&record_path(&home)).unwrap();
                assert!(pending["inserted_keys"].get("alt-shift-i").is_none());
                assert_eq!(pending["pending_keys"]["alt-shift-i"], "namedrop.name");
            }
            assert_eq!(
                read_json(&record_path(&home)).unwrap()["module"],
                json!(module)
            );
            install_files(&home, &state, &app, &launcher, &source, &dirs).unwrap();
            assert_eq!(fs::read_to_string(module.join("main.js")).unwrap(), "main");
            assert_eq!(
                read_json(&app.join("keys.json")).unwrap()["global"]["alt-shift-i"],
                "namedrop.name"
            );
            assert!(record_path(&home).is_file());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn removal_leaves_untouched_keys_bytes_and_missing_app_home_alone() {
        let root = std::env::temp_dir().join(format!("nd-hc-remove-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let state = root.join("state");
        let app = root.join("app");
        fs::create_dir_all(state.join("runtime")).unwrap();
        fs::write(state.join("runtime/owner"), "standalone\n").unwrap();
        fs::create_dir_all(&app).unwrap();
        let original = "{ \"global\": {\"z\":\"keep\", \"a\":\"also.keep\"} }\n";
        fs::write(app.join("keys.json"), original).unwrap();
        for missing in [false, true] {
            if missing {
                fs::remove_dir_all(&app).unwrap();
            }
            installed_runtime::retirement::atomic_json(&record_path(&home), &json!({"state":state,"module":app.join("mods/namedrop"),"inserted_keys":{"alt-shift-i":"namedrop.name"}})).unwrap();
            let result = uninstall(&home, &state, &app, &InheritedDirectories::default()).unwrap();
            assert_eq!(result["removed"], true);
            if missing {
                assert!(!app.exists());
            } else {
                assert_eq!(fs::read_to_string(app.join("keys.json")).unwrap(), original);
            }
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
