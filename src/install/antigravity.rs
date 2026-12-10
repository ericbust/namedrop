use super::object::OrderedObject as Object;
use super::{PackageLease, conflict, replace_if_changed};
use serde_json::{Value, json};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

const RECORD: &str = ".antigravity-permission.json";

pub(super) fn paths(home: &Path) -> (PathBuf, PathBuf) {
    (
        home.join(".gemini/config/hooks.json"),
        home.join(".gemini/antigravity-cli/settings.json"),
    )
}

fn read(home: &Path, path: &Path) -> Result<Object, String> {
    let mut current = home.to_owned();
    for component in path
        .strip_prefix(home)
        .map_err(|e| e.to_string())?
        .components()
    {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.is_symlink() => return Err(conflict(&current, "is a symbolic link")),
            Ok(_) => (),
            Err(error) if error.kind() == ErrorKind::NotFound => break,
            Err(error) => return Err(conflict(&current, &error.to_string())),
        }
    }
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| conflict(path, &e.to_string())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Object::default()),
        Err(error) => Err(conflict(path, &error.to_string())),
    }
}

fn permissions(settings: &Object) -> Result<(Object, Vec<Value>), String> {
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

pub(super) fn rule(executable: &Path) -> Result<String, String> {
    let path = executable
        .to_str()
        .ok_or("Antigravity command path is not UTF-8")?;
    if !executable.is_absolute() || path.contains(['(', ')', '*', '\n', '\r']) {
        return Err(
            "Antigravity command permission requires an absolute path without pattern characters"
                .to_owned(),
        );
    }
    Ok(format!("command({path})"))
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
    hooks_path: PathBuf,
    settings_path: PathBuf,
    hooks: String,
    settings: String,
    pub record: String,
}

pub(super) fn prepare(
    home: &Path,
    directory: &Path,
    executable: &Path,
) -> Result<Prepared, String> {
    let (hooks_path, settings_path) = paths(home);
    let mut hook_config = read(home, &hooks_path)?;
    hook_config.set("namedrop", &hooks(directory)?)?;
    let mut settings = read(home, &settings_path)?;
    let (mut permissions, mut allow) = permissions(&settings)?;
    let rule = rule(executable)?;
    let record = read(home, &directory.join(RECORD))?;
    let previous = record
        .get("rule")
        .and_then(|value| serde_json::from_str::<String>(value.get()).ok());
    let owned = record
        .get("owned")
        .is_some_and(|value| value.get() == "true");
    if owned && let Some(previous) = previous.as_ref().filter(|previous| *previous != &rule) {
        allow.retain(|item| item.as_str() != Some(previous));
    }
    let inserted = !allow.iter().any(|item| item.as_str() == Some(&rule));
    if inserted {
        allow.push(json!(rule));
    }
    permissions.set("allow", &allow)?;
    settings.set("permissions", &permissions)?;
    Ok(Prepared {
        hooks_path,
        settings_path,
        hooks: format!(
            "{}\n",
            serde_json::to_string(&hook_config).map_err(|e| e.to_string())?
        ),
        settings: format!(
            "{}\n",
            serde_json::to_string(&settings).map_err(|e| e.to_string())?
        ),
        record: format!(
            "{}\n",
            json!({"rule":rule,"owned": inserted || (owned && previous.as_deref() == Some(&rule))})
        ),
    })
}

impl Prepared {
    pub(super) fn install(self, lease: &PackageLease, directory: &Path) -> Result<(), String> {
        replace_if_changed(lease, &directory.join(RECORD), &self.record, Some(0o600))?;
        for (path, contents) in [
            (&self.hooks_path, &self.hooks),
            (&self.settings_path, &self.settings),
        ] {
            fs::create_dir_all(path.parent().expect("config directory"))
                .map_err(|e| e.to_string())?;
            replace_if_changed(lease, path, contents, Some(0o600))?;
        }
        Ok(())
    }
}

pub(super) fn inspect(home: &Path, directory: &Path, executable: &Path) -> Result<(), String> {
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
    if !allow.contains(&json!(rule(executable)?)) {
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
    let record = read(home, &directory.join(RECORD))?;
    let (hooks_path, settings_path) = paths(home);
    let mut config = read(home, &hooks_path)?;
    if config.remove("namedrop").is_some() {
        replace_if_changed(
            lease,
            &hooks_path,
            &format!(
                "{}\n",
                serde_json::to_string(&config).map_err(|e| e.to_string())?
            ),
            Some(0o600),
        )?;
    }
    let mut settings = read(home, &settings_path)?;
    let (mut permissions, mut allow) = permissions(&settings)?;
    if record
        .get("owned")
        .is_some_and(|value| value.get() == "true")
        && let Some(rule) = record
            .get("rule")
            .and_then(|value| serde_json::from_str::<String>(value.get()).ok())
    {
        let before = allow.len();
        allow.retain(|item| item.as_str() != Some(&rule));
        if allow.len() != before {
            permissions.set("allow", &allow)?;
            settings.set("permissions", &permissions)?;
            replace_if_changed(
                lease,
                &settings_path,
                &format!(
                    "{}\n",
                    serde_json::to_string(&settings).map_err(|e| e.to_string())?
                ),
                Some(0o600),
            )?;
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
            "#!/bin/sh\nNAMEDROP_HOOK_RUNTIME=antigravity {executable} hook stop --state-directory {state} >/dev/null 2>&1\nprintf '%s' '{{}}'\nexit 0\n"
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

    #[test]
    fn permission_already_allowed_by_the_user_is_not_removed() {
        let root =
            std::env::temp_dir().join(format!("namedrop-agy-permission-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (_, path) = paths(&root);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"permissions":{"allow":["command(/test/namedrop)"]},"model":"keep"}"#,
        )
        .unwrap();
        let directory = super::super::install_integration_package(
            &root,
            crate::AgentRuntime::Antigravity,
            Path::new("/test/namedrop"),
            &root.join("state"),
        )
        .unwrap();
        remove(
            &crate::installed_runtime::test_package_lease(),
            &root,
            &directory,
        )
        .unwrap();
        let settings: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            settings["permissions"]["allow"],
            json!(["command(/test/namedrop)"])
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_or_linked_configuration_is_refused_without_writes() {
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
            assert!(prepare(&root, &directory, Path::new("/test/namedrop")).is_err());
            assert_eq!(fs::read_to_string(&hooks_path).unwrap(), contents);
        }
        assert!(!settings.exists());
        fs::remove_file(&hooks_path).unwrap();
        let foreign = root.join("foreign");
        fs::write(&foreign, "{}").unwrap();
        symlink(&foreign, &hooks_path).unwrap();
        assert!(prepare(&root, &directory, Path::new("/test/namedrop")).is_err());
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
