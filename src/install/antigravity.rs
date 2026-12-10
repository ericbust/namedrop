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
    hooks["PreToolUse"] = json!([{"matcher":"run_command","hooks":[{
        "type":"command", "command":format!("{} || printf '%s' '{{\"decision\":\"ask\"}}'", super::shell_single_quote(directory.join(super::PRE_TOOL_SCRIPT_FILE).to_str().ok_or("Antigravity hook path is not UTF-8")?)), "timeout":10
    }]}]);
    Ok(hooks)
}

fn owned_rules(record: &Object) -> Vec<String> {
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
    owned
}

fn legacy_settings(home: &Path, record: &Object) -> Result<Option<Config>, String> {
    let owned = owned_rules(record);
    if owned.is_empty()
        && !["created_settings", "created_permissions", "created_allow"]
            .iter()
            .any(|key| record.get(key).is_some_and(|v| v.get() == "true"))
    {
        return Ok(None);
    }
    let mut settings = Config::read(home, &paths(home).1)?;
    let (mut permissions, mut allow) = permissions(&settings.value)?;
    allow.retain(|v| {
        !owned
            .iter()
            .any(|rule| serde_json::from_str::<String>(v.get()).ok().as_deref() == Some(rule))
    });
    let created = |key| record.get(key).is_some_and(|v| v.get() == "true");
    if allow.is_empty() && (created("created_allow") || created("created_settings")) {
        permissions.remove("allow");
    } else if permissions.get("allow").is_some() || !allow.is_empty() {
        permissions.set("allow", &allow)?;
    }
    if permissions.is_empty() && (created("created_permissions") || created("created_settings")) {
        settings.value.remove("permissions");
    } else if settings.value.get("permissions").is_some() || !permissions.is_empty() {
        settings.value.set("permissions", &permissions)?;
    }
    Ok(Some(settings))
}

fn save_cleanup(config: &Config, created: bool, lease: &PackageLease) -> Result<(), String> {
    config.unchanged()?;
    if config.before.is_some() && config.value.is_empty() && created {
        fs::remove_file(&config.path).map_err(|e| e.to_string())
    } else {
        config.write(lease)
    }
}

pub(super) struct Prepared {
    hooks: Config,
    settings: Option<Config>,
    created_settings: bool,
    pub record: String,
    pending_record: String,
}

pub(super) fn prepare(
    home: &Path,
    directory: &Path,
    _executable: &Path,
    _state: &Path,
) -> Result<Prepared, String> {
    let mut hooks_config = Config::read(home, &paths(home).0)?;
    hooks_config.value.set("namedrop", &hooks(directory)?)?;
    let mut record = read_record(home, directory)?;
    let settings = legacy_settings(home, &record)?;
    let created_settings = record
        .get("created_settings")
        .is_some_and(|v| v.get() == "true");
    let created_hooks = record
        .get("created_hooks")
        .is_some_and(|v| v.get() == "true")
        || hooks_config.before.is_none();
    record.set("created_hooks", &created_hooks)?;
    Ok(Prepared {
        hooks: hooks_config,
        settings,
        created_settings,
        record: format!("{}\n", json!({"created_hooks":created_hooks})),
        pending_record: format!("{}\n", record.pretty()?),
    })
}
impl Prepared {
    pub(super) fn install(self, lease: &PackageLease, directory: &Path) -> Result<(), String> {
        self.hooks.unchanged()?;
        if let Some(settings) = &self.settings {
            settings.unchanged()?;
        }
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
        if let Some(settings) = &self.settings {
            save_cleanup(settings, self.created_settings, lease)?;
        }
        replace_if_changed(lease, &directory.join(RECORD), &self.record, Some(0o600))
    }
}

pub(super) fn inspect(
    home: &Path,
    directory: &Path,
    _executable: &Path,
    _state: &Path,
) -> Result<(), String> {
    let hooks_path = paths(home).0;
    let config = read(home, &hooks_path)?;
    let actual = config
        .get("namedrop")
        .map(|value| serde_json::from_str::<Value>(value.get()))
        .transpose()
        .map_err(|e| e.to_string())?;
    if actual.as_ref() != Some(&hooks(directory)?) {
        return Err(conflict(&hooks_path, "Namedrop hooks need activation"));
    }
    let owned = owned_rules(&read_record(home, directory)?);
    if !owned.is_empty() {
        let settings_path = paths(home).1;
        let (_, allow) = permissions(&read(home, &settings_path)?)?;
        if allow.iter().any(|value| {
            serde_json::from_str::<String>(value.get()).is_ok_and(|rule| owned.contains(&rule))
        }) {
            return Err(conflict(
                &settings_path,
                "Namedrop permissions need activation",
            ));
        }
    }
    Ok(())
}

pub(super) fn remove(lease: &PackageLease, home: &Path, directory: &Path) -> Result<(), String> {
    let record = if directory.exists() {
        super::verify_ownership(directory)?;
        read_record(home, directory)?
    } else {
        Object::default()
    };
    let mut hooks = Config::read(home, &paths(home).0)?;
    hooks.value.remove("namedrop");
    let settings = legacy_settings(home, &record)?;
    save_cleanup(
        &hooks,
        record
            .get("created_hooks")
            .is_some_and(|v| v.get() == "true"),
        lease,
    )?;
    if let Some(settings) = &settings {
        save_cleanup(
            settings,
            record
                .get("created_settings")
                .is_some_and(|v| v.get() == "true"),
            lease,
        )?;
    }
    Ok(())
}

pub(super) fn script(
    script: super::HookScript,
    executable: &Path,
    state: &Path,
) -> Result<String, String> {
    if matches!(script, super::HookScript::PreTool) {
        let executable = super::shell_single_quote(
            executable
                .to_str()
                .ok_or("hook executable path is not UTF-8")?,
        );
        let state =
            super::shell_single_quote(state.to_str().ok_or("hook state path is not UTF-8")?);
        return Ok(format!(
            r#"#!/bin/sh
exec 3<&0
output=$(
  NAMEDROP_HOOK_RUNTIME=antigravity {executable} --antigravity-pre-tool-use {executable} {state} <&3 3<&- 2>/dev/null &
  child=$!
  (/bin/sleep 5; kill -KILL "$child" 2>/dev/null) </dev/null >/dev/null 2>&1 &
  timer=$!
  wait "$child"
  status=$?
  kill "$timer" 2>/dev/null
  wait "$timer" 2>/dev/null
  exit "$status"
) || output=''
case "$output" in
  '{{"decision":"allow"}}'|'{{"decision":"ask"}}') printf '%s' "$output" ;;
  *) printf '%s' '{{"decision":"ask"}}' ;;
esac
exit 0
"#
        ));
    }
    let command = match script {
        super::HookScript::Prompt => "user-prompt-submit",
        super::HookScript::Session => "session-start",
        super::HookScript::Stop => "stop",
        super::HookScript::PreTool => unreachable!(),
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
    fn tool_gate_wrapper_falls_back_to_ask_on_every_failure() {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        let root = fixture("gate-wrapper");
        let executable = root.join("fake namedrop");
        let wrapper = root.join("gate");
        fs::write(
            &wrapper,
            script(super::super::HookScript::PreTool, &executable, &root).unwrap(),
        )
        .unwrap();
        for shell in ["/bin/sh", "dash", "bash", "ksh"] {
            match Command::new(shell).args(["-c", "exit 0"]).status() {
                Ok(status) => assert!(status.success(), "{shell}"),
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => panic!("{shell}: {error}"),
            }
            for (body, expected) in [
                ("printf '%s' '{\"decision\":\"allow\"}'", "allow"),
                ("printf '%s' '{\"decision\":\"ask\"}'", "ask"),
                ("printf '%s' '{\"decision\":\"allow\"}'; exit 1", "ask"),
                ("exit 0", "ask"),
                ("printf '%s' garbage", "ask"),
                ("printf '%s' '{\"decision\":\"deny\"}'", "ask"),
                (
                    "printf '%s' '{\"decision\":\"allow\",\"extra\":true}'",
                    "ask",
                ),
                (
                    "printf '%s' '{\"decision\":\"allow\"}{\"decision\":\"ask\"}'",
                    "ask",
                ),
                ("kill -KILL $$", "ask"),
                ("exec sleep 30", "ask"),
                (
                    "[ \"$NAMEDROP_HOOK_RUNTIME\" = antigravity ] && [ \"$1\" = --antigravity-pre-tool-use ] && IFS= read -r input && [ \"$input\" = gate-input ] && printf '%s' '{\"decision\":\"allow\"}'",
                    "allow",
                ),
            ] {
                crate::executable::write_executable(&executable, format!("#!/bin/sh\n{body}\n"));
                let start = std::time::Instant::now();
                let mut child = Command::new(shell)
                    .arg(&wrapper)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(b"gate-input\n")
                    .unwrap();
                let output = child.wait_with_output().unwrap();
                assert!(output.status.success(), "{shell}: {body}");
                assert_eq!(
                    serde_json::from_slice::<Value>(&output.stdout).unwrap(),
                    json!({"decision":expected}),
                    "{shell}: {body}"
                );
                assert!(
                    start.elapsed() < std::time::Duration::from_secs(9),
                    "{shell}: {body}"
                );
            }
            fs::remove_file(&executable).unwrap();
            let output = Command::new(shell).arg(&wrapper).output().unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, br#"{"decision":"ask"}"#);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_package_still_asks_and_can_be_unregistered() {
        let root = fixture("missing-gate");
        let directory = super::super::install_integration_package(
            &root,
            crate::AgentRuntime::Antigravity,
            Path::new("/test/namedrop"),
            &root,
        )
        .unwrap();
        let path = paths(&root).0;
        let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        config["other"] = json!({"enabled":true});
        fs::write(&path, config.to_string()).unwrap();
        let command = config["namedrop"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        fs::remove_dir_all(&directory).unwrap();
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", command])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, br#"{"decision":"ask"}"#);
        remove(
            &crate::installed_runtime::test_package_lease(),
            &root,
            &directory,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap(),
            json!({"other":{"enabled":true}})
        );
        assert!(!directory.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn upgrade_cleans_both_owned_rule_formats_without_touching_user_rules() {
        for created in [false, true] {
            let root = fixture(if created {
                "migrate-created"
            } else {
                "migrate-existing"
            });
            let exe = Path::new("/test/namedrop");
            let directory = super::super::install_integration_package(
                &root,
                crate::AgentRuntime::Antigravity,
                exe,
                &root,
            )
            .unwrap();
            let settings = paths(&root).1;
            fs::write(&settings, json!({"permissions":{"allow":["command(/old/namedrop)","command(regex:^old$)","command(/user)"]},"model":"keep"}).to_string()).unwrap();
            fs::write(directory.join(RECORD), json!({"owned":true,"rule":"command(/old/namedrop)","rules":["command(regex:^old$)"],"created_settings":created,"created_hooks":true,"created_allow":created,"created_permissions":created}).to_string()).unwrap();
            prepare(&root, &directory, exe, &root)
                .unwrap()
                .install(&crate::installed_runtime::test_package_lease(), &directory)
                .unwrap();
            let expected = json!({"permissions":{"allow":["command(/user)"]},"model":"keep"});
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read(&settings).unwrap()).unwrap(),
                expected
            );
            assert!(owned_rules(&read_record(&root, &directory).unwrap()).is_empty());
            remove(
                &crate::installed_runtime::test_package_lease(),
                &root,
                &directory,
            )
            .unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read(&settings).unwrap()).unwrap(),
                expected
            );
            fs::remove_dir_all(root).unwrap();
        }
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
        fs::write(&settings, "{\"model\":\"keep\"}").unwrap();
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
        {
            let path = &hooks;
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
        assert!(!settings.exists());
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
        let legacy_rules = vec!["command(/old/namedrop)", "command(regex:^old-owned-rule$)"];
        fs::write(
            &settings,
            json!({"permissions":{"allow":legacy_rules}}).to_string(),
        )
        .unwrap();
        fs::write(
            directory.join(RECORD),
            json!({"rules":legacy_rules, "created_settings":true,"created_hooks":true}).to_string(),
        )
        .unwrap();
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
            legacy_rules
                .iter()
                .all(|rule| owned.iter().any(|r| r == rule))
        );
        assert!(
            inspect(&root, &directory, old, &root)
                .unwrap_err()
                .contains("permissions need activation")
        );
        remove(
            &crate::installed_runtime::test_package_lease(),
            &root,
            &directory,
        )
        .unwrap();
        let after: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        assert_eq!(after, json!({"model":"concurrent save"}));
        prepare(&root, &directory, old, &root)
            .unwrap()
            .install(&crate::installed_runtime::test_package_lease(), &directory)
            .unwrap();
        inspect(&root, &directory, old, &root).unwrap();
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
        for relative in [".gemini", ".gemini/config/hooks.json"] {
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
        let rule = "command(regex:^previous-namedrop-rule$)";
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
    fn legacy_owned_blanket_permission_is_removed() {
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
        assert_eq!(allow.len(), 1);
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
