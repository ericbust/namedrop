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
    ("alt-shift-i", "name"),
    ("alt-shift-m", "manage"),
    ("alt-shift-d", "doctor"),
    ("alt-shift-s", "status"),
    ("alt-shift-o", "tour"),
];

pub(crate) const LAUNCHER_ACTIONS: &[(&str, &str)] = &[
    ("activate", "Activate"),
    ("name", "Name this pane"),
    ("manage", "Manage"),
    ("doctor", "Doctor"),
    ("status", "Agent status"),
    ("tour", "Tour"),
    ("channels", "Channels"),
    ("pause", "Pause"),
    ("resume", "Resume"),
    ("deactivate", "Deactivate"),
];

pub(crate) fn launcher_actions() -> &'static [(&'static str, &'static str)] {
    LAUNCHER_ACTIONS
}

pub(crate) fn key_binding(action: &str) -> Value {
    json!({"command":"mod.open","args":{"name":format!("namedrop-{action}")}})
}

const LAUNCHER_MANIFEST_TEMPLATE: &str =
    include_str!("../../integrations/herdr-app/launcher/mod.json");
const POPUP_MANIFEST_TEMPLATE: &str = include_str!("../../integrations/herdr-app/popup/mod.json");

fn launcher_main_template() -> &'static str {
    #[cfg(windows)]
    {
        super::windows::LAUNCHER_MAIN_JS
    }
    #[cfg(not(windows))]
    {
        include_str!("../../integrations/herdr-app/launcher/main.js")
    }
}

fn popup_main_template() -> &'static str {
    #[cfg(windows)]
    {
        super::windows::POPUP_MAIN_JS
    }
    #[cfg(not(windows))]
    {
        include_str!("../../integrations/herdr-app/popup/main.js")
    }
}

pub(crate) fn launcher_files(action: &str, launcher: &Path) -> Vec<(&'static str, String)> {
    render_launcher(
        action,
        launcher,
        launcher_main_template(),
        LAUNCHER_MANIFEST_TEMPLATE,
    )
}

pub(crate) fn popup_files(state: &Path) -> Vec<(&'static str, String)> {
    vec![
        ("main.js", popup_main_template().into()),
        ("mod.json", POPUP_MANIFEST_TEMPLATE.into()),
        (
            "config.json",
            format!(
                "{}\n",
                json!({"request":state.join("hc").join("popup-request.json")})
            ),
        ),
    ]
}

fn matches_popup_files(module: &Path, state: &Path) -> bool {
    if !fs::symlink_metadata(module).is_ok_and(|metadata| metadata.is_dir()) {
        return false;
    }
    let files = popup_files(state);
    let Ok(entries) = fs::read_dir(module) else {
        return false;
    };
    let Ok(entries) = entries.collect::<Result<Vec<_>, _>>() else {
        return false;
    };
    entries.len() == files.len()
        && files.iter().all(|(name, text)| {
            let path = module.join(name);
            fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file())
                && fs::read(path).is_ok_and(|bytes| bytes == text.as_bytes())
        })
}

fn module_paths(app: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    LAUNCHER_ACTIONS
        .iter()
        .map(|(action, _)| app.join("mods").join(format!("namedrop-{action}")))
        .chain(std::iter::once(app.join("mods").join("namedrop-popup")))
}

fn render_launcher(
    action: &str,
    launcher: &Path,
    main: &str,
    manifest: &str,
) -> Vec<(&'static str, String)> {
    let title = LAUNCHER_ACTIONS
        .iter()
        .find(|(name, _)| *name == action)
        .unwrap()
        .1;
    let mut manifest: Value = serde_json::from_str(manifest).expect("launcher manifest");
    manifest["palette"] = json!([{"title":format!("Namedrop: {title}"),"command":"mod.open","args":{"name":format!("namedrop-{action}")}}]);
    vec![
        (
            "main.js",
            main.replace("__ACTION__", action)
                .replace("__TITLE__", title),
        ),
        ("mod.json", format!("{manifest}\n")),
        ("config.json", format!("{}\n", json!({"namedrop":launcher}))),
    ]
}

pub(crate) fn app_home(home: &Path, inherited: &dyn Inherited) -> Result<PathBuf, String> {
    app_home_from(home, |name| inherited.var(name))
}

pub(crate) fn app_home_from(
    home: &Path,
    mut var: impl FnMut(&str) -> Option<std::ffi::OsString>,
) -> Result<PathBuf, String> {
    let path = var("HERDR_APP_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            var("XDG_CONFIG_HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"))
                .join("herdr-app")
        });
    #[cfg(windows)]
    let path = super::windows::strip_verbatim_drive(path);
    if !path.is_absolute() {
        return Err("HERDR_APP_HOME must be absolute".into());
    }
    Ok(path)
}

fn record_path(home: &Path) -> PathBuf {
    home.join(".config").join("namedrop").join("hc.json")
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
        let binding = key_binding(action);
        let status = match global.get(key) {
            None if previous.get(key).is_some() => "unmapped",
            None => {
                global.insert(key.into(), binding.clone());
                owned[key] = binding.clone();
                "in_effect"
            }
            Some(value) if previous.get(key) == Some(value) => {
                global.insert(key.into(), binding.clone());
                owned[key] = binding.clone();
                "in_effect"
            }
            Some(value) if value == &binding => "in_effect",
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
    #[cfg(windows)]
    let resolved_home = directories
        .home()
        .map(Path::to_path_buf)
        .or_else(|| super::windows::home_dir(|name| inherited.var(name)))
        .ok_or("Namedrop install needs an absolute HOME or USERPROFILE")?;
    #[cfg(windows)]
    let home = resolved_home.as_path();
    #[cfg(not(windows))]
    let home = directories
        .home()
        .ok_or("Namedrop install needs an absolute HOME")?;
    let app = app_home(home, inherited)?;
    let state = std::path::absolute(state).map_err(|error| error.to_string())?;
    #[cfg(windows)]
    let state = super::windows::strip_verbatim_drive(state);
    let state = state.as_path();
    #[cfg(windows)]
    {
        super::windows::validate_state_path(state)?;
        if remove {
            return uninstall(home, state, &app, directories);
        }
        let launcher = super::windows::resolve_launcher()?;
        install_files_with_source(home, state, &app, &launcher, None, directories)
    }
    #[cfg(not(windows))]
    {
        let launcher = state.join("runtime/namedrop");
        if !remove && !fs::symlink_metadata(&launcher).is_ok_and(|m| m.is_file()) {
            return Err(
                "The installed launcher is missing. Run sh scripts/install.sh --host hc again."
                    .into(),
            );
        }
        if remove {
            return uninstall(home, state, &app, directories);
        }
        let source = state.join("runtime/herdr-app/namedrop");
        install_files_with_source(home, state, &app, &launcher, Some(&source), directories)
    }
}

#[cfg(test)]
#[cfg(unix)]
fn install_files(
    home: &Path,
    state: &Path,
    app: &Path,
    launcher: &Path,
    source: &Path,
    directories: &InheritedDirectories,
) -> Result<Value, String> {
    install_files_with_source(home, state, app, launcher, Some(source), directories)
}

pub(super) fn install_files_with_source(
    home: &Path,
    state: &Path,
    app: &Path,
    launcher: &Path,
    source: Option<&Path>,
    directories: &InheritedDirectories,
) -> Result<Value, String> {
    #[cfg(windows)]
    {
        super::windows::validate_launcher_path(launcher)?;
        super::windows::validate_state_path(state)?;
        if !fs::symlink_metadata(launcher).is_ok_and(|m| m.is_file()) {
            return Err(format!(
                "The Namedrop executable {} is missing or is not a regular file.",
                launcher.display()
            ));
        }
    }
    crate::install::transaction::first(
        home,
        state,
        directories.agent_config(),
        &record_path(home),
        std::iter::once(app.join("keys.json"))
            .chain(std::iter::once(app.join("mods").join("namedrop")))
            .chain(module_paths(app))
            .collect(),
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
    source: Option<&Path>,
    directories: &InheritedDirectories,
    transaction: &mut crate::install::transaction::Transaction,
) -> Result<Value, String> {
    let lease =
        installed_runtime::packages::install_package_guard(Some(home), state, Writer::Activation)?;
    lease.require_write()?;
    let module = app.join("mods").join("namedrop-name");
    let record_file = record_path(home);
    let previous = read_json(&record_file)?;
    let recorded = previous["module"].as_str().map(Path::new);
    for destination in module_paths(app) {
        let managed = previous["modules"].as_array().is_some_and(|paths| {
            paths.iter().any(|path| {
                path.as_str().is_some_and(|path| {
                    installed_runtime::packages::same(Path::new(path), &destination)
                })
            })
        });
        if destination.exists()
            && !managed
            && !(destination == app.join("mods").join("namedrop-popup")
                && matches_popup_files(&destination, state))
        {
            return Err(format!(
                "{} is not managed by Namedrop",
                destination.display()
            ));
        }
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
    let (main, manifest) = match source {
        Some(source) => {
            let main = fs::read_to_string(source.join("main.js")).map_err(|e| {
                format!(
                    "{}: {e}. Run sh scripts/install.sh --host hc again.",
                    source.display()
                )
            })?;
            let manifest =
                fs::read_to_string(source.join("mod.json")).map_err(|e| e.to_string())?;
            (main, manifest)
        }
        None => (
            launcher_main_template().to_owned(),
            LAUNCHER_MANIFEST_TEMPLATE.to_owned(),
        ),
    };
    if !serde_json::from_str::<Value>(&manifest)
        .map_err(|e| e.to_string())?
        .is_object()
    {
        return Err("Namedrop launcher manifest must be an object".into());
    }
    let modules: Vec<_> = module_paths(app).collect();
    let files: Vec<_> = LAUNCHER_ACTIONS
        .iter()
        .map(|(action, _)| {
            (
                app.join("mods").join(format!("namedrop-{action}")),
                render_launcher(action, launcher, &main, &manifest),
            )
        })
        .chain(std::iter::once((
            app.join("mods").join("namedrop-popup"),
            popup_files(state),
        )))
        .collect();
    for (directory, assets) in &files {
        for (name, _) in assets {
            regular(&directory.join(name))?;
        }
    }
    let result = transaction.write(&lease, || {
        crate::locator::write_install_record(&lease, &crate::locator::install_record(home), state).map_err(|error| error.to_string())?;
    directory(app)?;
    directory(&app.join("mods"))?;
    directory(&state.join("runtime"))?;
    if installed_runtime::packages::owner(state)?.is_none() {
        crate::install::replace_if_changed(
            &lease,
            &state.join("runtime").join("owner"),
            "standalone\n",
            Some(0o600),
        )?;
    }
    installed_runtime::retirement::atomic_json(
        &record_file,
        &json!({"module":module,"modules":modules,"state":state,"launcher":launcher,"inserted_keys":applied,"pending_keys":owned}),
    )?;
    crate::install::replace_if_changed(
        &lease,
        &app.join("keys.json"),
        &render_keys(&original_keys(app)?, &keys)?,
        Some(0o600),
    )?;
    installed_runtime::retirement::atomic_json(
        &record_file,
        &json!({"module":module,"modules":modules,"state":state,"launcher":launcher,"inserted_keys":owned}),
    )?;
    for (module, assets) in files {
        directory(&module)?;
        for (name, text) in assets {
            crate::install::replace_if_changed(&lease, &module.join(name), &text, Some(0o600))?;
        }
    }
    remove_legacy_panel(&app.join("mods").join("namedrop"))?;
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
        json!({"host":"hc","state_directory":state,"module":module,"modules":modules,"config":module.join("config.json"),"keys":keys_report,"confirmed":true,"integration_packages":packages,"shell_command":shell,"agent_integration_hook_activation":crate::user_hook_activation_guidance(Some(home),directories.agent_config(),crate::mux::MuxKind::Hc)}),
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
    #[cfg(unix)]
    {
        use crate::platform::fs::MetadataExt;
        installed_runtime::packages::same(left, right)
            || fs::metadata(left)
                .ok()
                .zip(fs::metadata(right).ok())
                .is_some_and(|(left, right)| (left.dev(), left.ino()) == (right.dev(), right.ino()))
    }
    #[cfg(windows)]
    {
        super::windows::same_directory(left, right)
    }
}

fn same_managed_path(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        super::windows::same_path(left, right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn remove_app_files(
    module: &Path,
    record: &Value,
    write_keys: impl FnOnce(&Path, &str) -> Result<(), String>,
) -> Result<(), String> {
    if !module.is_absolute()
        || !(module.ends_with("mods/namedrop") || module.ends_with("mods/namedrop-name"))
    {
        return Err("Invalid recorded Herdr app mod path".into());
    }
    let app = module
        .parent()
        .and_then(Path::parent)
        .ok_or("Invalid recorded Herdr app mod path")?;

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
    if let Some(modules) = record["modules"].as_array() {
        for path in modules {
            let path = Path::new(path.as_str().ok_or("Invalid recorded launcher path")?);
            if !module_paths(app).any(|managed| same_managed_path(path, &managed)) {
                return Err("Invalid recorded launcher path".into());
            }
            remove_owned_mod(path, &["main.js", "mod.json", "config.json"])?;
        }
    }
    for path in std::iter::once(app.join("mods").join("namedrop")).chain(
        record["modules"]
            .as_array()
            .is_none()
            .then(|| module.to_path_buf()),
    ) {
        remove_legacy_panel(&path)?;
    }
    Ok(())
}

const LEGACY_PANEL_FILES: [&str; 5] = [
    "main.js",
    "model.js",
    "keys.json",
    "config.json",
    "mod.json",
];

/// Removes Namedrop's retired panel; a person's own mod named namedrop stays.
/// mod.json goes last, so an interrupted removal is still recognized next time.
fn remove_legacy_panel(module: &Path) -> Result<(), String> {
    let legacy = fs::read_to_string(module.join("mod.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .is_some_and(|manifest| {
            manifest["title"] == "Namedrop"
                && manifest["palette"].as_array().is_some_and(|entries| {
                    // Early panels lacked the mod.open entry but always offered Activate.
                    entries.iter().any(|entry| {
                        (entry["command"] == "mod.open" && entry["args"]["name"] == "namedrop")
                            || entry["command"] == "namedrop.activate"
                    })
                })
        });
    if legacy {
        remove_owned_mod(module, &LEGACY_PANEL_FILES)?;
    }
    Ok(())
}

fn remove_owned_mod(module: &Path, names: &[&str]) -> Result<(), String> {
    match fs::symlink_metadata(module) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    }
    for name in names {
        let path = module.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {
                fs::remove_file(path).map_err(|e| e.to_string())?
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    match fs::remove_dir(module) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        Err(error) => Err(error.to_string()),
    }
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
    let module = record["module"].as_str().map(Path::new).filter(|module| {
        same_managed_path(module, &app.join("mods").join("namedrop-name"))
            || same_managed_path(module, &app.join("mods").join("namedrop"))
    }).ok_or("HERDR_APP_HOME differs from the install record. Use the recorded app home to remove Namedrop.")?;
    let shared = installed_runtime::packages::checked_hosts(home, state)?.rex;
    let lease = installed_runtime::package_guard(Some(home), state, Writer::Removal)?;
    lease.require_write()?;
    remove_app_files(module, &record, |path, text| {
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
        if (!installed_runtime::standalone(state)?
            || installed_runtime::packages::hosts(home, state).rex)
            && record_owner
                .as_deref()
                .is_none_or(|r| installed_runtime::packages::same(r, state))
        {
            #[cfg(windows)]
            let launcher = super::windows::resolve_refresh_launcher(&record)?;
            #[cfg(not(windows))]
            let launcher = state.join("runtime/namedrop");
            for agent in [AgentRuntime::Codex, AgentRuntime::ClaudeCode] {
                crate::install::install_integration_package_with_config(
                    &lease,
                    home,
                    agent,
                    &launcher,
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
#[cfg(unix)]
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
        let config = fs::read(app.join("mods/namedrop-name/config.json")).unwrap();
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
            fs::read(app.join("mods/namedrop-name/config.json")).unwrap(),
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
        assert!(!app.join("mods/namedrop-name").exists());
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
    fn recorded_old_and_typed_bindings_migrate_but_edits_and_deletions_survive() {
        let previous = json!({"alt-shift-i":"namedrop.name", "alt-shift-m":key_binding("manage"), "alt-shift-d":"namedrop.doctor", "alt-shift-s":"namedrop.status"});
        let mut keys = json!({"global":{"alt-shift-i":"namedrop.name", "alt-shift-m":key_binding("manage"), "alt-shift-s":"person.status"}});
        let (owned, report) = merge_keys(&mut keys, &previous).unwrap();
        assert_eq!(keys["global"]["alt-shift-i"], key_binding("name"));
        assert_eq!(owned["alt-shift-i"], key_binding("name"));
        assert_eq!(keys["global"]["alt-shift-m"], key_binding("manage"));
        assert!(keys["global"].get("alt-shift-d").is_none());
        assert_eq!(keys["global"]["alt-shift-s"], "person.status");
        assert!(
            report
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["key"] == "alt-shift-s" && entry["status"] == "shadowed")
        );
        let mut foreign = json!({"global":{"alt-shift-i":"namedrop.name"}});
        let (owned, _) = merge_keys(&mut foreign, &json!({})).unwrap();
        assert_eq!(foreign["global"]["alt-shift-i"], "namedrop.name");
        assert!(owned.get("alt-shift-i").is_none());
    }

    #[test]
    fn launchers_have_one_palette_action_and_no_panel_or_command_receiver() {
        for (action, title) in launcher_actions() {
            let files = launcher_files(action, Path::new("/state/runtime/namedrop"));
            let manifest: Value = serde_json::from_str(&files[1].1).unwrap();
            assert_eq!(manifest["place"], "none");
            assert_eq!(manifest["overlay"], json!({"width":1,"height":1}));
            assert_eq!(
                manifest["palette"],
                json!([{"title":format!("Namedrop: {title}"),"command":"mod.open","args":{"name":format!("namedrop-{action}")}}])
            );
            assert!(
                files[0]
                    .1
                    .contains(&format!("\"hc\", \"action\", \"{action}\""))
            );
            assert!(!files[0].1.contains("nextCommand"));
            assert!(!files[0].1.contains("__ACTION__"));
        }
    }

    #[test]
    fn popup_is_a_separate_hidden_module_without_actions_or_keys() {
        let files = popup_files(Path::new("/state with spaces"));
        assert_eq!(files.len(), 3);
        assert_eq!(
            serde_json::from_str::<Value>(&files[2].1).unwrap(),
            json!({"request":"/state with spaces/hc/popup-request.json"})
        );
        let manifest: Value = serde_json::from_str(&files[1].1).unwrap();
        assert_eq!(
            manifest,
            json!({"place":"none","overlay":{"width":1,"height":1}})
        );
        assert!(
            !launcher_actions()
                .iter()
                .any(|(action, _)| *action == "popup")
        );
        assert!(!DEFAULT_KEYS.iter().any(|(_, action)| *action == "popup"));
    }

    fn legacy_contents(name: &str) -> String {
        if name == "mod.json" {
            json!({"place":"none","title":"Namedrop","palette":[
                {"title":"Namedrop: Open panel","command":"mod.open","args":{"name":"namedrop"}},
                {"title":"Namedrop: Activate","command":"namedrop.activate"}]})
            .to_string()
        } else {
            name.to_owned()
        }
    }

    #[test]
    fn a_personal_mod_named_namedrop_is_left_alone() {
        let root = std::env::temp_dir().join(format!("nd-hc-personal-mod-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let module = root.join("mods/namedrop");
        fs::create_dir_all(&module).unwrap();
        let manifests = [
            json!({"title":"Namedrop","palette":[{"title":"Mine","command":"mine.go"}]}),
            json!({"title":"My namedrop","palette":[{"command":"mod.open","args":{"name":"namedrop"}}]}),
        ];
        for manifest in manifests {
            let manifest = manifest.to_string();
            for name in ["main.js", "model.js", "keys.json", "config.json"] {
                fs::write(module.join(name), name).unwrap();
            }
            fs::write(module.join("mod.json"), &manifest).unwrap();
            remove_legacy_panel(&module).unwrap();
            for name in ["main.js", "model.js", "keys.json", "config.json"] {
                assert_eq!(fs::read_to_string(module.join(name)).unwrap(), name);
            }
            assert_eq!(
                fs::read_to_string(module.join("mod.json")).unwrap(),
                manifest
            );
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_first_docked_panel_is_recognized_by_its_activate_entry() {
        let root = std::env::temp_dir().join(format!("nd-hc-first-panel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let module = root.join("mods/namedrop");
        fs::create_dir_all(&module).unwrap();
        fs::write(module.join("main.js"), "main").unwrap();
        fs::write(
            module.join("mod.json"),
            json!({"place":"right","title":"Namedrop","palette":[{"title":"Namedrop: Activate","command":"namedrop.activate"}]}).to_string(),
        )
        .unwrap();
        remove_legacy_panel(&module).unwrap();
        assert!(!module.exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn legacy_removal_keeps_personal_files_and_layouts() {
        let root = std::env::temp_dir().join(format!("nd-hc-legacy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let module = root.join("mods/namedrop");
        fs::create_dir_all(&module).unwrap();
        for name in [
            "main.js",
            "model.js",
            "mod.json",
            "keys.json",
            "config.json",
            "personal.txt",
        ] {
            fs::write(module.join(name), legacy_contents(name)).unwrap();
        }
        fs::create_dir_all(root.join("layouts")).unwrap();
        fs::write(root.join("layouts/main.json"), "personal layout").unwrap();
        remove_app_files(&module, &json!({}), |_, _| Ok(())).unwrap();
        assert_eq!(
            fs::read_to_string(module.join("personal.txt")).unwrap(),
            "personal.txt"
        );
        assert!(!module.join("main.js").exists());
        assert_eq!(
            fs::read_to_string(root.join("layouts/main.json")).unwrap(),
            "personal layout"
        );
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
            let module = app.join("mods/namedrop-name");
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
                &json!({"module":module,"modules":[module],"state":state}),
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
                assert_eq!(pending["pending_keys"]["alt-shift-i"], key_binding("name"));
            }
            assert_eq!(
                read_json(&record_path(&home)).unwrap()["module"],
                json!(module)
            );
            install_files(&home, &state, &app, &launcher, &source, &dirs).unwrap();
            assert_eq!(fs::read_to_string(module.join("main.js")).unwrap(), "main");
            assert_eq!(
                read_json(&app.join("keys.json")).unwrap()["global"]["alt-shift-i"],
                key_binding("name")
            );
            assert!(record_path(&home).is_file());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn interrupted_legacy_upgrade_retries_or_removes_without_stranding_panel() {
        for recorded_new in [true, false] {
            for failure in ["record", "keys", "modules", "legacy"] {
                for retry in [true, false] {
                    let root = std::env::temp_dir().join(format!(
                        "nd-hc-legacy-retry-{}-{failure}-{retry}-{recorded_new}",
                        std::process::id()
                    ));
                    let _ = fs::remove_dir_all(&root);
                    let home = root.join("home");
                    let state = root.join("state");
                    let app = root.join("app");
                    let legacy = app.join("mods/namedrop");
                    let source = state.join("runtime/herdr-app/namedrop");
                    fs::create_dir_all(&source).unwrap();
                    fs::create_dir_all(&legacy).unwrap();
                    fs::write(source.join("main.js"), "main").unwrap();
                    fs::write(source.join("mod.json"), "{}").unwrap();
                    fs::write(state.join("runtime/owner"), "standalone\n").unwrap();
                    let launcher = state.join("runtime/namedrop");
                    crate::executable::write_executable(&launcher, "#!/bin/sh\n");
                    for name in [
                        "main.js",
                        "mod.json",
                        "model.js",
                        "keys.json",
                        "config.json",
                        "personal.txt",
                    ] {
                        fs::write(legacy.join(name), legacy_contents(name)).unwrap();
                    }
                    let record = if recorded_new {
                        let module = app.join("mods/namedrop-name");
                        json!({"module":module,"modules":[module],"state":state})
                    } else {
                        json!({"module":legacy,"state":state})
                    };
                    installed_runtime::retirement::atomic_json(&record_path(&home), &record)
                        .unwrap();
                    let blocked = match failure {
                        "keys" => app.clone(),
                        "modules" => app.join("mods"),
                        _ => legacy.clone(),
                    };
                    let dirs = InheritedDirectories::default();
                    if failure != "record" {
                        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o500)).unwrap();
                        let failed = install_files(&home, &state, &app, &launcher, &source, &dirs);
                        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o700)).unwrap();
                        assert!(failed.is_err(), "{failure}: {failed:?}");
                    }
                    if retry {
                        install_files(&home, &state, &app, &launcher, &source, &dirs).unwrap();
                        assert_eq!(
                            fs::read_to_string(legacy.join("main.js")).ok(),
                            None,
                            "failure={failure}, recorded_new={recorded_new}"
                        );
                        assert_eq!(
                            read_json(&record_path(&home)).unwrap()["module"],
                            json!(app.join("mods/namedrop-name"))
                        );
                    }
                    uninstall(&home, &state, &app, &dirs).unwrap();
                    let remaining: Vec<_> = [
                        "main.js",
                        "mod.json",
                        "model.js",
                        "keys.json",
                        "config.json",
                    ]
                    .into_iter()
                    .filter(|name| legacy.join(name).exists())
                    .collect();
                    assert_eq!(
                        remaining,
                        Vec::<&str>::new(),
                        "failure={failure}, retry={retry}"
                    );
                    assert_eq!(
                        fs::read_to_string(legacy.join("personal.txt")).unwrap(),
                        "personal.txt"
                    );
                    for (action, _) in LAUNCHER_ACTIONS {
                        assert!(!app.join(format!("mods/namedrop-{action}")).exists());
                    }
                    assert!(!record_path(&home).exists());
                    fs::remove_dir_all(root).unwrap();
                }
            }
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
