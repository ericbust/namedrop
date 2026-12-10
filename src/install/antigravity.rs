use super::object::OrderedObject as Object;
use super::{PackageLease, conflict, replace_if_changed};
use serde_json::{Value, json};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

const RECORD: &str = ".antigravity-permission.json";

#[cfg(test)]
thread_local! {
    static CONCURRENT_SAVE: std::cell::RefCell<Option<(PathBuf, String)>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn installed(home: &Path) -> bool {
    home.join(".gemini/antigravity-cli").exists()
        || std::env::var_os("PATH").is_some_and(|paths| {
            std::env::split_paths(&paths).any(|path| {
                fs::metadata(path.join("agy"))
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
        })
}

pub(super) fn paths(home: &Path) -> (PathBuf, PathBuf) {
    (
        home.join(".gemini/config/hooks.json"),
        home.join(".gemini/antigravity-cli/settings.json"),
    )
}

pub(super) fn resolved(home: &Path, path: &Path) -> Result<PathBuf, String> {
    fn follow(path: &Path) -> Result<PathBuf, String> {
        match fs::symlink_metadata(path) {
            Ok(_) => path
                .canonicalize()
                .map_err(|e| conflict(path, &e.to_string())),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let parent = path.parent().ok_or("config path has no parent")?;
                Ok(follow(parent)?.join(path.file_name().ok_or("config path has no name")?))
            }
            Err(e) => Err(conflict(path, &e.to_string())),
        }
    }
    let target = follow(path)?;
    if !target.starts_with(follow(home)?) {
        return Err(conflict(
            path,
            "is reached through a symbolic link that leads outside HOME",
        ));
    }
    Ok(target)
}

struct Config {
    original: PathBuf,
    home: PathBuf,
    path: PathBuf,
    before: Option<Vec<u8>>,
    value: Object,
    mode: u32,
}
impl Config {
    fn read(home: &Path, path: &Path) -> Result<Self, String> {
        let target = resolved(home, path)?;
        if fs::metadata(&target).is_ok_and(|m| !m.is_file()) {
            return Err(conflict(path, "is not a regular file"));
        }
        let before = match fs::read(&target) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(conflict(path, &e.to_string())),
        };
        let value = match before.as_deref() {
            None | Some([]) => Object::default(),
            Some(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => Object::default(),
            Some(bytes) => {
                serde_json::from_slice(bytes).map_err(|e| conflict(path, &e.to_string()))?
            }
        };
        let mode = fs::metadata(&target)
            .map(|m| m.permissions().mode() & 0o7777)
            .unwrap_or(0o600);
        Ok(Self {
            original: path.to_owned(),
            home: home.to_owned(),
            path: target,
            before,
            value,
            mode,
        })
    }
    fn unchanged(&self) -> Result<(), String> {
        let current = match fs::read(&self.path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(conflict(&self.path, &e.to_string())),
        };
        if resolved(&self.home, &self.original)? != self.path || current != self.before {
            return Err(conflict(
                &self.original,
                "changed during Namedrop configuration; activate again",
            ));
        }
        Ok(())
    }
    fn write(&self, lease: &PackageLease) -> Result<(), String> {
        self.unchanged()?;
        let after = self.value.pretty()?;
        let before = self
            .before
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<Object>(bytes).ok())
            .unwrap_or_default()
            .pretty()?;
        if after == before {
            return Ok(());
        }
        fs::create_dir_all(self.path.parent().ok_or("config path has no parent")?)
            .map_err(|e| e.to_string())?;
        self.unchanged()?;
        replace_if_changed(lease, &self.path, &format!("{after}\n"), Some(self.mode))
    }
}
fn read(home: &Path, path: &Path) -> Result<Object, String> {
    Ok(Config::read(home, path)?.value)
}

fn read_record(home: &Path, directory: &Path) -> Result<Object, String> {
    let path = directory.join(RECORD);
    if fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
        return Err(conflict(&path, "ownership record is a symbolic link"));
    }
    read(home, &path)
}

fn permissions(
    settings: &Object,
) -> Result<(Object, Vec<Box<serde_json::value::RawValue>>), String> {
    let permissions: Object = settings
        .get("permissions")
        .map(|value| serde_json::from_str(value.get()))
        .transpose()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let allow = permissions
        .get("allow")
        .map(|value| serde_json::from_str(value.get()))
        .transpose()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    Ok((permissions, allow))
}

fn allows(allow: &[Box<serde_json::value::RawValue>], rule: &str) -> bool {
    allow
        .iter()
        .any(|value| serde_json::from_str::<String>(value.get()).is_ok_and(|s| s == rule))
}

fn shell_safe(word: &str) -> bool {
    !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
}

fn escape_regex(word: &str) -> String {
    let mut escaped = String::new();
    for ch in word.chars() {
        if ch == '(' || ch == ')' {
            escaped.push_str(if ch == '(' { r"\x28" } else { r"\x29" });
            continue;
        }
        if "\\.^$|?*+[]{}".contains(ch) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

pub(super) fn rules(executable: &Path, state: &Path) -> Result<Vec<String>, String> {
    if executable.to_str().is_none() || state.to_str().is_none() {
        return Err("Antigravity permission paths must be UTF-8".to_owned());
    }
    if !executable.is_absolute() || !state.is_absolute() {
        return Err("Antigravity command permission requires absolute paths".to_owned());
    }
    super::collaboration_permission_patterns(executable, state)
        .into_iter()
        .map(|argv| {
            let words = argv
                .iter()
                .map(|word| {
                    if word.contains(['\n', '\r']) {
                        return Err("Antigravity permission path contains a newline".to_owned());
                    }
                    let bare = escape_regex(word);
                    let quoted = escape_regex(&super::shell_single_quote(word));
                    Ok(if shell_safe(word) { format!("(?:{bare}|{quoted})") } else { quoted })
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok(format!(
                r#"command(regex:^{}(?:[ \t]+(?:[A-Za-z0-9_@%+=:,./-]|'[^'\r\n]*'|"'")+)*$(?![\s\S]))"#,
                words.join("[ \t]+")
            ))
        })
        .collect()
}

pub(super) fn hooks(directory: &Path) -> Result<Value, String> {
    let mut hooks = json!({"enabled": true});
    for (event, script) in [
        ("SessionStart", super::SESSION_START_SCRIPT_FILE),
        ("PreInvocation", super::HOOK_SCRIPT_FILE),
        ("Stop", super::STOP_SCRIPT_FILE),
    ] {
        let path = directory.join(script);
        let path = path.to_str().ok_or("Antigravity hook path is not UTF-8")?;
        hooks[event] = json!([{"type":"command", "command": super::shell_single_quote(path), "timeout": if event == "Stop" { 1 } else { 10 }}]);
    }
    Ok(hooks)
}

pub(super) struct Prepared {
    hooks: Config,
    settings: Config,
    pub record: String,
    pending_record: String,
}

pub(super) fn prepare(
    home: &Path,
    directory: &Path,
    executable: &Path,
    state: &Path,
) -> Result<Prepared, String> {
    let (hooks_path, settings_path) = paths(home);
    let mut hooks_config = Config::read(home, &hooks_path)?;
    hooks_config.value.set("namedrop", &hooks(directory)?)?;
    let mut settings = Config::read(home, &settings_path)?;
    let (mut permissions, mut allow) = permissions(&settings.value)?;
    let record = read_record(home, directory)?;
    let previous: Vec<String> = record
        .get("rules")
        .and_then(|v| serde_json::from_str(v.get()).ok())
        .unwrap_or_default();
    let mut owned = Vec::new();
    if record.get("owned").is_some_and(|v| v.get() == "true")
        && let Some(old) = record
            .get("rule")
            .and_then(|v| serde_json::from_str::<String>(v.get()).ok())
    {
        allow.retain(|v| serde_json::from_str::<String>(v.get()).ok().as_deref() != Some(&old));
    }
    let rules = rules(executable, state)?;
    allow.retain(|v| {
        !previous.iter().any(|old| {
            serde_json::from_str::<String>(v.get()).ok().as_deref() == Some(old)
                && !rules.contains(old)
        })
    });
    for rule in rules {
        if !allows(&allow, &rule) {
            allow.push(serde_json::value::to_raw_value(&rule).map_err(|e| e.to_string())?);
            owned.push(rule);
        } else if previous.contains(&rule) {
            owned.push(rule);
        }
    }
    let created_permissions = record
        .get("created_permissions")
        .is_some_and(|v| v.get() == "true")
        || settings.value.get("permissions").is_none();
    let created_allow = record
        .get("created_allow")
        .is_some_and(|v| v.get() == "true")
        || permissions.get("allow").is_none();
    permissions.set("allow", &allow)?;
    settings.value.set("permissions", &permissions)?;
    let created_hooks = record
        .get("created_hooks")
        .is_some_and(|v| v.get() == "true")
        || hooks_config.before.is_none();
    let created_settings = record
        .get("created_settings")
        .is_some_and(|v| v.get() == "true")
        || settings.before.is_none();
    let next = json!({"rules":owned, "created_hooks":created_hooks,"created_settings":created_settings,
        "created_permissions":created_permissions, "created_allow":created_allow});
    let mut pending = next.clone();
    let mut pending_rules = previous;
    for rule in owned {
        if !pending_rules.contains(&rule) {
            pending_rules.push(rule);
        }
    }
    pending["rules"] = json!(pending_rules);
    for key in ["rule", "owned"] {
        if let Some(raw) = record.get(key) {
            pending[key] = serde_json::from_str(raw.get()).map_err(|e| e.to_string())?;
        }
    }
    Ok(Prepared {
        hooks: hooks_config,
        settings,
        record: format!("{next}\n"),
        pending_record: format!("{pending}\n"),
    })
}
impl Prepared {
    pub(super) fn install(self, lease: &PackageLease, directory: &Path) -> Result<(), String> {
        self.hooks.unchanged()?;
        self.settings.unchanged()?;
        replace_if_changed(
            lease,
            &directory.join(RECORD),
            &self.pending_record,
            Some(0o600),
        )?;
        self.hooks.write(lease)?;
        #[cfg(test)]
        CONCURRENT_SAVE.with(|save| {
            if let Some((path, text)) = save.borrow_mut().take() {
                fs::write(path, text).unwrap();
            }
        });
        self.settings.write(lease)?;
        replace_if_changed(lease, &directory.join(RECORD), &self.record, Some(0o600))
    }
}

pub(super) fn inspect(
    home: &Path,
    directory: &Path,
    executable: &Path,
    state: &Path,
) -> Result<(), String> {
    let (hooks_path, settings_path) = paths(home);
    let config = read(home, &hooks_path)?;
    let actual = config
        .get("namedrop")
        .map(|value| serde_json::from_str::<Value>(value.get()))
        .transpose()
        .map_err(|e| e.to_string())?;
    if actual.as_ref() != Some(&hooks(directory)?) {
        return Err(conflict(&hooks_path, "Namedrop hooks need activation"));
    }
    let (_, allow) = permissions(&read(home, &settings_path)?)?;
    if !rules(executable, state)?
        .iter()
        .all(|rule| allows(&allow, rule))
    {
        return Err(conflict(
            &settings_path,
            "Namedrop command permission needs activation",
        ));
    }
    Ok(())
}

pub(super) fn remove(lease: &PackageLease, home: &Path, directory: &Path) -> Result<(), String> {
    if !directory.exists() {
        return Ok(());
    }
    super::verify_ownership(directory)?;
    let record = read_record(home, directory)?;
    let (hooks_path, settings_path) = paths(home);
    let mut hooks = Config::read(home, &hooks_path)?;
    let mut settings = Config::read(home, &settings_path)?;
    hooks.value.remove("namedrop");
    let (mut permissions, mut allow) = permissions(&settings.value)?;
    let mut owned: Vec<String> = record
        .get("rules")
        .and_then(|v| serde_json::from_str(v.get()).ok())
        .unwrap_or_default();
    if record.get("owned").is_some_and(|v| v.get() == "true")
        && let Some(old) = record
            .get("rule")
            .and_then(|v| serde_json::from_str::<String>(v.get()).ok())
    {
        owned.push(old);
    }
    allow.retain(|v| {
        !owned
            .iter()
            .any(|rule| serde_json::from_str::<String>(v.get()).ok().as_deref() == Some(rule))
    });
    let created_settings = record
        .get("created_settings")
        .is_some_and(|v| v.get() == "true");
    let created_allow = created_settings
        || record
            .get("created_allow")
            .is_some_and(|v| v.get() == "true");
    let created_permissions = created_settings
        || record
            .get("created_permissions")
            .is_some_and(|v| v.get() == "true");
    if allow.is_empty() && created_allow {
        permissions.remove("allow");
    } else if permissions.get("allow").is_some() || !allow.is_empty() {
        permissions.set("allow", &allow)?;
    }
    if permissions.is_empty() && created_permissions {
        settings.value.remove("permissions");
    } else if settings.value.get("permissions").is_some() || !permissions.is_empty() {
        settings.value.set("permissions", &permissions)?;
    }
    for (config, key) in [(&hooks, "created_hooks"), (&settings, "created_settings")] {
        config.unchanged()?;
        if config.before.is_none() {
            continue;
        }
        if config.value.is_empty() && record.get(key).is_some_and(|v| v.get() == "true") {
            if config.path.exists() {
                fs::remove_file(&config.path).map_err(|e| e.to_string())?;
            }
        } else {
            config.write(lease)?;
        }
    }
    Ok(())
}

pub(super) fn script(
    script: super::HookScript,
    executable: &Path,
    state: &Path,
) -> Result<String, String> {
    let command = match script {
        super::HookScript::Prompt => "user-prompt-submit",
        super::HookScript::Session => "session-start",
        super::HookScript::Stop => "stop",
        super::HookScript::Subagent => return Err("Antigravity has no subagent hooks".to_owned()),
    };
    let executable = super::shell_single_quote(
        executable
            .to_str()
            .ok_or("hook executable path is not UTF-8")?,
    );
    let state = super::shell_single_quote(state.to_str().ok_or("hook state path is not UTF-8")?);
    if matches!(script, super::HookScript::Stop) {
        return Ok(format!(
            "#!/bin/sh\nNAMEDROP_HOOK_RUNTIME=antigravity NAMEDROP_HERDR_TIMEOUT_MS=250 NAMEDROP_REX_TIMEOUT_MS=250 {executable} hook stop --state-directory {state} >/dev/null 2>&1\nprintf '%s' '{{}}'\nexit 0\n"
        ));
    }
    let output = crate::hook_adapter::HookAdapter::Antigravity
        .render(Some(
            json!({"hookSpecificOutput":{"additionalContext":"NAMEDROP_CONTEXT"}}),
        ))
        .expect("Antigravity output")
        .to_string();
    let (prefix, suffix) = output
        .split_once("NAMEDROP_CONTEXT")
        .expect("context marker");
    Ok(format!(
        "#!/bin/sh\noutput=$(NAMEDROP_HOOK_RUNTIME=antigravity {executable} hook {command} --state-directory {state} 2>/dev/null) || output='{{}}'\ncase \"$output\" in\n  {}*{}) printf '%s' \"$output\" ;;\n  *) printf '%s' '{{}}' ;;\nesac\nexit 0\n",
        super::shell_single_quote(prefix),
        super::shell_single_quote(suffix)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn fixture(label: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("namedrop-agy-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".gemini/antigravity-cli")).unwrap();
        root
    }

    #[test]
    fn empty_dotfile_configs_follow_links_and_preserve_modes() {
        let root = fixture("dotfiles");
        let home = root.join("home");
        let target = home.join("dotfiles");
        fs::create_dir_all(&home).unwrap();
        fs::rename(root.join(".gemini"), &target).unwrap();
        symlink(&target, home.join(".gemini")).unwrap();
        fs::create_dir_all(target.join("config")).unwrap();
        let hooks_file = target.join("user-hooks.json");
        fs::write(&hooks_file, "").unwrap();
        symlink(&hooks_file, target.join("config/hooks.json")).unwrap();
        let settings = target.join("antigravity-cli/settings.json");
        fs::write(&settings, "").unwrap();
        fs::set_permissions(&settings, fs::Permissions::from_mode(0o640)).unwrap();
        let package = super::super::install_integration_package(
            &home,
            crate::AgentRuntime::Antigravity,
            Path::new("/test/namedrop"),
            &root,
        )
        .unwrap();
        assert!(package.join("SKILL.md").exists());
        assert!(target.join("config/hooks.json").is_symlink());
        assert!(
            fs::read_to_string(&hooks_file)
                .unwrap()
                .contains("\n  \"namedrop\"")
        );
        assert_eq!(
            fs::metadata(&settings).unwrap().permissions().mode() & 0o777,
            0o640
        );

        inspect(&home, &package, Path::new("/test/namedrop"), &root).unwrap();
        let prepared = prepare(&home, &package, Path::new("/test/namedrop"), &root).unwrap();
        let original = fs::read(&hooks_file).unwrap();
        let next = target.join("another-hooks.json");
        fs::write(&next, "{}").unwrap();
        fs::remove_file(target.join("config/hooks.json")).unwrap();
        symlink(&next, target.join("config/hooks.json")).unwrap();
        assert!(
            prepared
                .install(&crate::installed_runtime::test_package_lease(), &package)
                .is_err()
        );
        assert_eq!(fs::read(&hooks_file).unwrap(), original);
        assert_eq!(fs::read_to_string(&next).unwrap(), "{}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn semantic_noop_and_concurrent_save_preserve_user_bytes() {
        let root = fixture("save");
        let exe = Path::new("/test/namedrop");
        let directory = super::super::install_integration_package(
            &root,
            crate::AgentRuntime::Antigravity,
            exe,
            &root,
        )
        .unwrap();
        let (hooks, settings) = paths(&root);
        for path in [&hooks, &settings] {
            let value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            let compact = value.to_string();
            fs::write(path, &compact).unwrap();
            let time = fs::metadata(path).unwrap().modified().unwrap();
            prepare(&root, &directory, exe, &root)
                .unwrap()
                .install(&crate::installed_runtime::test_package_lease(), &directory)
                .unwrap();
            assert_eq!(fs::read_to_string(path).unwrap(), compact);
            assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), time);
        }
        for path in [&hooks, &settings] {
            let prepared = prepare(&root, &directory, exe, &root).unwrap();
            fs::write(path, "{\"concurrent\":true}").unwrap();
            assert!(
                prepared
                    .install(&crate::installed_runtime::test_package_lease(), &directory)
                    .unwrap_err()
                    .contains("changed during")
            );
            assert_eq!(fs::read_to_string(path).unwrap(), "{\"concurrent\":true}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn uninstall_removes_only_owned_rules_and_created_empty_configs() {
        let root = fixture("empty-remove");
        let exe = Path::new("/test/namedrop");
        let directory = super::super::install_integration_package(
            &root,
            crate::AgentRuntime::Antigravity,
            exe,
            &root,
        )
        .unwrap();
        let (hooks, settings) = paths(&root);
        assert_eq!(
            fs::metadata(&settings).unwrap().permissions().mode() & 0o777,
            0o600
        );
        remove(
            &crate::installed_runtime::test_package_lease(),
            &root,
            &directory,
        )
        .unwrap();
        assert!(!hooks.exists());
        assert!(!settings.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn aborted_executable_refresh_keeps_ownership_of_previous_rules() {
        let root = fixture("aborted-refresh");
        let old = Path::new("/old/namedrop");
        let directory = super::super::install_integration_package(
            &root,
            crate::AgentRuntime::Antigravity,
            old,
            &root,
        )
        .unwrap();
        let (_, settings) = paths(&root);
        let mut saved: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        saved["model"] = json!("concurrent save");
        let text = saved.to_string();
        let prepared = prepare(&root, &directory, Path::new("/new/namedrop"), &root).unwrap();
        CONCURRENT_SAVE.with(|save| *save.borrow_mut() = Some((settings.clone(), text.clone())));
        assert!(
            prepared
                .install(&crate::installed_runtime::test_package_lease(), &directory)
                .unwrap_err()
                .contains("changed during")
        );
        assert_eq!(fs::read_to_string(&settings).unwrap(), text);
        let record = read_record(&root, &directory).unwrap();
        let owned: Vec<String> = serde_json::from_str(record.get("rules").unwrap().get()).unwrap();
        assert!(
            rules(old, &root)
                .unwrap()
                .iter()
                .all(|rule| owned.contains(rule))
        );
        remove(
            &crate::installed_runtime::test_package_lease(),
            &root,
            &directory,
        )
        .unwrap();
        let after: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        assert_eq!(after, json!({"model":"concurrent save"}));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn uninstall_restores_absent_containers_and_never_creates_missing_settings() {
        for (label, original) in [
            ("model", r#"{"model":"x"}"#),
            ("permissions", r#"{"permissions":{"deny":[]},"model":"x"}"#),
            ("allow", r#"{"permissions":{"allow":[]},"model":"x"}"#),
        ] {
            let root = fixture(label);
            let (_, settings) = paths(&root);
            fs::write(&settings, original).unwrap();
            let directory = super::super::install_integration_package(
                &root,
                crate::AgentRuntime::Antigravity,
                Path::new("/test/namedrop"),
                &root,
            )
            .unwrap();
            let lease = crate::installed_runtime::test_package_lease();
            remove(&lease, &root, &directory).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read(&settings).unwrap()).unwrap(),
                serde_json::from_str::<Value>(original).unwrap()
            );
            fs::remove_dir_all(settings.parent().unwrap()).unwrap();
            remove(&lease, &root, &directory).unwrap();
            assert!(!settings.exists());
            assert!(!settings.parent().unwrap().exists());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn install_preserves_nested_key_order_and_number_spelling() {
        let root = fixture("ordered");
        let (hooks, settings) = paths(&root);
        fs::create_dir_all(hooks.parent().unwrap()).unwrap();
        fs::write(&hooks, r#"{"herdr":{"enabled":true,"SessionStart":[]},"z":1.2300e+04,"a":[{"z":18446744073709551616,"a":-0.00}],"huge":1e400,"string":"braces { [ , : \" ; \\ end"}"#).unwrap();
        fs::write(
            &settings,
            r#"{"z":1.2300e+04,"permissions":{"deny":[],"allow":[]},"a":18446744073709551616}"#,
        )
        .unwrap();
        super::super::install_integration_package(
            &root,
            crate::AgentRuntime::Antigravity,
            Path::new("/test/namedrop"),
            &root,
        )
        .unwrap();
        let text = fs::read_to_string(hooks).unwrap();
        assert!(
            text.find("\"enabled\"").unwrap() < text.find("\"SessionStart\"").unwrap(),
            "{text}"
        );
        assert!(text.contains("1.2300e+04"), "{text}");
        assert!(text.contains("18446744073709551616"), "{text}");
        assert!(text.contains("-0.00"), "{text}");
        assert!(text.contains("1e400"), "{text}");
        assert!(
            text.contains(r#""string": "braces { [ , : \" ; \\ end""#),
            "{text}"
        );
        assert!(text.contains("\n    \"enabled\": true,"), "{text}");
        let text = fs::read_to_string(settings).unwrap();
        assert!(text.find("\"z\"").unwrap() < text.find("\"permissions\"").unwrap());
        assert!(text.find("\"deny\"").unwrap() < text.find("\"allow\"").unwrap());
        assert!(text.contains("1.2300e+04"), "{text}");
        assert!(text.contains("18446744073709551616"), "{text}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn outside_home_config_links_refuse_the_entire_package_without_writes() {
        for relative in [
            ".gemini",
            ".gemini/config/hooks.json",
            ".gemini/antigravity-cli/settings.json",
        ] {
            let root = fixture(&relative.replace('/', "-"));
            let home = root.join("home");
            fs::create_dir_all(home.join(".gemini/config")).unwrap();
            fs::create_dir_all(home.join(".gemini/antigravity-cli")).unwrap();
            let outside = root.join("outside");
            if relative == ".gemini" {
                fs::rename(home.join(".gemini"), &outside).unwrap();
            } else {
                fs::write(&outside, r#"{"untouched":true}"#).unwrap();
            }
            symlink(&outside, home.join(relative)).unwrap();
            let package = super::super::package_directory(&home, crate::AgentRuntime::Antigravity);
            assert!(
                prepare(&home, &package, Path::new("/test/namedrop"), &root)
                    .err()
                    .unwrap()
                    .contains("outside HOME")
            );
            super::super::install_integration_package(
                &home,
                crate::AgentRuntime::Antigravity,
                Path::new("/test/namedrop"),
                &root,
            )
            .unwrap();
            assert!(!package.exists());
            assert!(!home.join(".config").exists());
            if outside.is_file() {
                assert_eq!(
                    fs::read_to_string(&outside).unwrap(),
                    r#"{"untouched":true}"#
                );
            } else {
                assert!(!outside.join("config/hooks.json").exists());
                assert!(!outside.join("antigravity-cli/settings.json").exists());
            }
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn scoped_rules_match_shipped_commands_without_authorizing_other_operations() {
        for (exe, state) in [
            ("/test/namedrop", "/state"),
            ("/a path/(name)*'drop", "/state path/[mine]"),
            ("/a path/name)drop", "/state/(mine"),
            ("/bin/echo namedrop", "/state"),
        ] {
            let rules = rules(Path::new(exe), Path::new(state)).unwrap();
            let prefixes =
                super::super::collaboration_permission_patterns(Path::new(exe), Path::new(state));
            assert_eq!(rules.len(), prefixes.len());
            let commands: Vec<String> = prefixes
                .iter()
                .map(|argv| {
                    argv.iter()
                        .map(|s| super::super::shell_single_quote(s))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect();
            let bare: Vec<String> = prefixes
                .iter()
                .filter(|argv| {
                    argv.iter().all(|s| {
                        s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
                    })
                })
                .map(|argv| argv.join(" "))
                .collect();
            let mut bad = vec![
                format!("{exe} --plugin-state {state} deactivate"),
                format!("{exe} --plugin-state {state} hook stop"),
                format!("{exe} --plugin-state {state} send-other"),
                format!("{exe}-other --plugin-state {state} send"),
            ];
            for command in &commands {
                for tail in [
                    "; x",
                    " && x",
                    " || x",
                    " | x",
                    " $(x)",
                    " `x`",
                    " > file",
                    "\n",
                    " arg\n x",
                    " '$(x)' ; x",
                ] {
                    bad.push(format!("{command}{tail}"));
                }
            }
            if exe.contains(' ') {
                bad.extend(prefixes.iter().map(|argv| argv.join(" ")));
            }
            let valid: Vec<String> = commands
                .iter()
                .flat_map(|c| {
                    [
                        c.clone(),
                        format!("{c} --input-json '{{\"body\":\"hello; $(x) | >\"}}'"),
                        format!("{c} --input-json-file '/tmp/a path/input.json'"),
                        format!("{c} --input-json '{{\"body\":\"it'\"'\"'s done\"}}'"),
                    ]
                })
                .collect();
            let input = json!({"rules":rules,"commands":valid,"bare":bare,"bad":bad});
            let mut child = std::process::Command::new("python3").args(["-c", "import json,re,sys; x=json.load(sys.stdin); rs=[re.compile(r[len('command(regex:'):-1]) for r in x['rules']]; assert all(any(r.fullmatch(c) for r in rs) for c in x['commands']+x['bare']); assert not any(r.search(c) for r in rs for c in x['bad']), [c for c in x['bad'] if any(r.search(c) for r in rs)]; assert all(r.count('(')==r.count(')') for r in x['rules'])"]).stdin(std::process::Stdio::piped()).spawn().unwrap();
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.to_string().as_bytes())
                .unwrap();
            assert!(child.wait().unwrap().success());
        }
    }

    #[test]
    fn absent_runtime_is_quiet_and_configuration_errors_never_block_other_packages() {
        let root = fixture("isolation");
        if std::env::var_os("NAMEDROP_TEST_AGY_ISOLATION").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap()).env_clear().env("PATH", &root).env("NAMEDROP_TEST_AGY_ISOLATION", "1").args(["--exact", "install::antigravity::tests::absent_runtime_is_quiet_and_configuration_errors_never_block_other_packages"]).output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            fs::remove_dir_all(root).unwrap();
            return;
        }
        fs::remove_dir_all(root.join(".gemini")).unwrap();
        let exe = Path::new("/test/namedrop");
        let state = root.join("state");
        let directory = super::super::install_integration_package(
            &root,
            crate::AgentRuntime::Antigravity,
            exe,
            &state,
        )
        .unwrap();
        assert!(!directory.exists());
        let report = super::super::IntegrationPackageInstallation {
            outcomes: vec![(crate::AgentRuntime::Antigravity, Ok(directory.clone()))],
            module: None,
        }
        .report(
            Some(&root),
            &state,
            super::super::AgentConfigDirectories::default(),
        );
        assert!(report.get("antigravity").is_none());
        assert!(!root.join(".gemini").exists());
        assert!(
            super::super::package_targets(&root, super::super::AgentConfigDirectories::default())
                .iter()
                .all(|(_, path)| !path.starts_with(root.join(".gemini")))
        );
        assert!(
            !super::super::disclosed_user_package_targets(
                Some(&root),
                super::super::AgentConfigDirectories::default()
            )
            .contains(".gemini")
        );
        super::super::inspect_integration_package(
            Some(&root),
            crate::AgentRuntime::Antigravity,
            &state,
            super::super::AgentConfigDirectories::default(),
            None,
        )
        .unwrap();
        fs::create_dir_all(root.join(".gemini/antigravity-cli")).unwrap();
        fs::create_dir_all(root.join(".gemini/config")).unwrap();
        let hooks = root.join(".gemini/config/hooks.json");
        for text in ["invalid", "{\"x\":1,\"x\":2}"] {
            fs::write(&hooks, text).unwrap();
            for runtime in crate::AgentRuntime::PACKAGED {
                super::super::install_integration_package(&root, *runtime, exe, &state).unwrap();
            }
            assert_eq!(fs::read_to_string(&hooks).unwrap(), text);
            assert!(!directory.exists());
            assert!(prepare(&root, &directory, exe, &state).is_err());
        }
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("foreign"), "keep").unwrap();
        super::super::remove_all(
            &crate::installed_runtime::test_package_lease(),
            &root,
            &state,
            super::super::AgentConfigDirectories::default(),
        )
        .unwrap();
        assert!(directory.join("foreign").exists());
        for runtime in [crate::AgentRuntime::ClaudeCode, crate::AgentRuntime::Codex] {
            assert!(!super::super::package_directory(&root, runtime).exists());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn permission_already_allowed_by_the_user_is_not_removed() {
        let root = fixture("user-rules");
        let exe = Path::new("/test/namedrop");
        let rule = rules(exe, &root).unwrap().remove(0);
        let (_, path) = paths(&root);
        let original =
            json!({"permissions":{"allow":[rule, "command(/test/namedrop)"]},"model":"keep"});
        fs::write(&path, original.to_string()).unwrap();
        let directory = super::super::install_integration_package(
            &root,
            crate::AgentRuntime::Antigravity,
            exe,
            &root,
        )
        .unwrap();
        remove(
            &crate::installed_runtime::test_package_lease(),
            &root,
            &directory,
        )
        .unwrap();
        let settings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(settings, original);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ownership_record_links_do_not_authorize_permission_removal() {
        let root = fixture("record-link");
        let exe = Path::new("/test/namedrop");
        let directory = super::super::install_integration_package(
            &root,
            crate::AgentRuntime::Antigravity,
            exe,
            &root,
        )
        .unwrap();
        let (_, path) = paths(&root);
        let original = json!({"permissions":{"allow":["command(user)"]}}).to_string();
        fs::write(&path, &original).unwrap();
        let foreign = root.join("foreign-record");
        fs::write(&foreign, json!({"rules":["command(user)"]}).to_string()).unwrap();
        fs::remove_file(directory.join(RECORD)).unwrap();
        symlink(&foreign, directory.join(RECORD)).unwrap();
        assert!(
            remove(
                &crate::installed_runtime::test_package_lease(),
                &root,
                &directory
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(prepare(&root, &directory, exe, &root).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_owned_blanket_permission_is_replaced_by_operation_rules() {
        let root = fixture("legacy-rule");
        let exe = Path::new("/test/namedrop");
        let directory = super::super::install_integration_package(
            &root,
            crate::AgentRuntime::Antigravity,
            exe,
            &root,
        )
        .unwrap();
        let (_, path) = paths(&root);
        fs::write(
            &path,
            json!({"permissions":{"allow":["command(/test/namedrop)","command(other)"]}})
                .to_string(),
        )
        .unwrap();
        fs::write(
            directory.join(RECORD),
            json!({"rule":"command(/test/namedrop)","owned":true}).to_string(),
        )
        .unwrap();
        prepare(&root, &directory, exe, &root)
            .unwrap()
            .install(&crate::installed_runtime::test_package_lease(), &directory)
            .unwrap();
        let settings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let allow = settings["permissions"]["allow"].as_array().unwrap();
        assert!(!allow.contains(&json!("command(/test/namedrop)")));
        assert!(allow.contains(&json!("command(other)")));
        assert_eq!(allow.len(), rules(exe, &root).unwrap().len() + 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_configuration_is_refused_and_linked_configuration_resolves() {
        let root = std::env::temp_dir().join(format!(
            "namedrop-agy-config-conflict-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let (hooks_path, settings) = paths(&root);
        fs::create_dir_all(hooks_path.parent().unwrap()).unwrap();
        let directory = root.join(".gemini/config/skills/namedrop");
        for contents in ["invalid JSON", r#"{"herdr":{},"herdr":{"enabled":true}}"#] {
            fs::write(&hooks_path, contents).unwrap();
            assert!(prepare(&root, &directory, Path::new("/test/namedrop"), &root).is_err());
            assert_eq!(fs::read_to_string(&hooks_path).unwrap(), contents);
        }
        assert!(!settings.exists());
        fs::remove_file(&hooks_path).unwrap();
        let foreign = root.join("foreign");
        fs::write(&foreign, "{}").unwrap();
        symlink(&foreign, &hooks_path).unwrap();
        assert!(prepare(&root, &directory, Path::new("/test/namedrop"), &root).is_ok());
        assert_eq!(fs::read_to_string(&foreign).unwrap(), "{}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn wrappers_forward_only_antigravity_context_and_always_answer_json() {
        let root =
            std::env::temp_dir().join(format!("namedrop-agy-wrappers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let executable = root.join("namedrop");
        let wrapper = root.join("wrapper");
        let adapter = crate::hook_adapter::HookAdapter::Antigravity;
        let injected = adapter
            .render(Some(
                json!({"hookSpecificOutput":{"additionalContext":"Namedrop roster: names"}}),
            ))
            .unwrap();
        for script in [
            super::super::HookScript::Prompt,
            super::super::HookScript::Session,
            super::super::HookScript::Stop,
        ] {
            fs::write(&wrapper, super::script(script, &executable, &root).unwrap()).unwrap();
            for output in [
                json!({}),
                json!({"decision":"block","reason":"Collaboration message sent."}),
                json!({"hookSpecificOutput":{"additionalContext":"wrong protocol"}}),
                injected.clone(),
                json!({"injectSteps":[{"systemMessage":{"systemMessage":"unmarked output"}}]}),
            ] {
                let text = output.to_string();
                crate::executable::write_executable(
                    &executable,
                    format!(
                        "#!/bin/sh\nprintf '%s' {}\n",
                        super::super::shell_single_quote(&text)
                    ),
                );
                fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
                let result = std::process::Command::new("/bin/sh")
                    .arg(&wrapper)
                    .output()
                    .unwrap();
                assert!(result.status.success());
                if matches!(script, super::super::HookScript::Stop) {
                    let contents = fs::read_to_string(&wrapper).unwrap();
                    assert!(contents.contains("NAMEDROP_HERDR_TIMEOUT_MS=250"));
                    assert!(contents.contains("NAMEDROP_REX_TIMEOUT_MS=250"));
                }
                let expected =
                    if output == injected && !matches!(script, super::super::HookScript::Stop) {
                        &text
                    } else {
                        "{}"
                    };
                assert_eq!(String::from_utf8(result.stdout).unwrap(), expected);
            }
        }
        fs::remove_dir_all(root).unwrap();
    }
}
