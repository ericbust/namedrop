use super::{HealthIssue, HealthRepairKind, HealthSeverity, issue};
use crate::{
    hc_ui::{
        app_binary,
        install::{DEFAULT_KEYS, read_json},
    },
    mux::{Endpoint, home::Inherited},
};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command, sync::atomic::AtomicBool, time::Duration};

#[cfg(windows)]
const REINSTALL: &str = "Run namedrop hc install --input-json '{\"confirmed\":true}', then run Namedrop: Activate from the command palette.";
#[cfg(unix)]
const REINSTALL: &str =
    "Run sh scripts/install.sh --host hc, then run Namedrop: Activate from the command palette.";

fn check(code: &str, good: bool, summary: &str, detail: &str, repair: &str) -> HealthIssue {
    issue(
        code,
        if good {
            HealthSeverity::Info
        } else {
            HealthSeverity::Notice
        },
        summary,
        detail,
        HealthRepairKind::HumanDecision,
        repair,
    )
}

use {crate::mux::Budget, std::sync::Arc};
const CORE_BUDGET: Budget = Budget {
    timeout: Duration::from_secs(2),
    max_output_bytes: 65536,
};

#[derive(serde::Deserialize)]
struct CoreStatus {
    core: crate::mux::hc::wire::Core,
    version: String,
}

fn core_status(endpoint: &Endpoint, inherited: &dyn Inherited) -> Result<CoreStatus, String> {
    let path = match endpoint.unix_socket() {
        Some(path) => path.to_owned(),
        None => crate::mux::home::hc_socket(inherited)?,
    };
    let status =
        crate::mux::hc::rpc::Socket::new(path, CORE_BUDGET, Arc::new(AtomicBool::new(false)))
            .call("server.status", json!({}), CORE_BUDGET, None)
            .map_err(|error| error.to_string())?;
    serde_json::from_value(status).map_err(|error| format!("Invalid core status: {error}"))
}

fn at_floor(version: &str) -> bool {
    semver::Version::parse(version).is_ok_and(|v| v >= semver::Version::new(0, 1, 23))
}

fn launchers_current(app: &Path, launcher: &Path, state: &Path) -> bool {
    let launchers = crate::hc_ui::install::launcher_actions()
        .iter()
        .map(|(action, _)| {
            (
                app.join(format!("mods/namedrop-{action}")),
                crate::hc_ui::install::launcher_files(action, launcher),
            )
        });
    launchers
        .chain(std::iter::once((
            app.join("mods/namedrop-popup"),
            crate::hc_ui::install::popup_files(state),
        )))
        .all(|(target, files)| {
            fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir())
                && files.iter().all(|(name, shipped)| {
                    let path = target.join(name);
                    fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
                        && fs::read(path).is_ok_and(|bytes| bytes == shipped.as_bytes())
                })
        })
}

fn app_call(
    binary: &Path,
    app: &Path,
    args: &[&str],
    inherited: &dyn Inherited,
) -> Result<Value, String> {
    let mut command = Command::new(binary);
    command.env_clear().args(args).env("HERDR_APP_HOME", app);
    for name in [
        "HOME",
        "PATH",
        "XDG_CONFIG_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_STATE_HOME",
        "TMPDIR",
        "LANG",
        "USER",
    ] {
        if let Some(value) = inherited.var(name) {
            command.env(name, value);
        }
    }
    #[cfg(windows)]
    for name in [
        "SystemRoot",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
    ] {
        if let Some(value) = inherited.var(name) {
            command.env(name, value);
        }
    }
    let output = crate::runtime::output_bounded(
        command,
        Duration::from_secs(3),
        &AtomicBool::new(false),
        1024 * 1024,
    )?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())
}

fn loaded_state(status: Result<Value, String>) -> HealthIssue {
    let errors = status
        .as_ref()
        .ok()
        .and_then(|status| status["errors"].as_array());
    let namedrop_launcher = |name: &str| {
        name == "namedrop-popup"
            || crate::hc_ui::install::launcher_actions()
                .iter()
                .any(|(action, _)| name == format!("namedrop-{action}"))
    };
    let mod_errors = errors.is_some_and(|errors| {
        errors.iter().any(|error| {
            error.as_str().is_some_and(|message| {
                message
                    .strip_prefix("mod ")
                    .and_then(|message| message.split_once(':'))
                    .is_some_and(|(name, _)| namedrop_launcher(name))
            }) || ["mod", "id", "folder"]
                .iter()
                .filter_map(|key| error[*key].as_str())
                .any(namedrop_launcher)
        })
    });
    let good = errors.is_some() && !mod_errors;
    let mut result = check(
        "ND-HC-004",
        good,
        if good {
            "Herdr app is running without Namedrop launcher errors."
        } else if mod_errors {
            "Herdr app's Namedrop launchers have errors."
        } else {
            "Herdr app's status could not be checked."
        },
        "Doctor reads the running app's status and checks errors for Namedrop's action launchers and popup module.",
        #[cfg(windows)]
        REINSTALL,
        #[cfg(unix)]
        "Open this Herdr app window. Repair the launchers with sh scripts/install.sh --host hc, then run namedrop doctor again.",
    );
    result.diagnostic = json!({"status":status.unwrap_or_else(|e| json!({"error":e}))});
    result
}

pub(super) fn diagnose(
    home: Option<&Path>,
    state: &Path,
    endpoint: &Endpoint,
    inherited: &dyn Inherited,
) -> Vec<HealthIssue> {
    let mut issues = core_checks(endpoint, inherited);
    let bridge_alive = crate::hc_bridge::alive(state, endpoint);
    issues.push(check(
        "ND-HC-007",
        bridge_alive,
        if bridge_alive {
            "Namedrop's Herdr app bridge is alive."
        } else {
            "Namedrop's Herdr app bridge is not connected."
        },
        "A recent core heartbeat or event confirms the subscription is running; startup has a short grace period.",
        "Run namedrop hc ensure with this endpoint and state directory, then run Doctor again.",
    ));
    let Some(home) = home else {
        return issues;
    };
    let app = match crate::hc_ui::install::app_home(home, inherited) {
        Ok(app) => app,
        Err(error) => {
            issues.push(check(
                "ND-HC-003",
                false,
                "Herdr app's launcher location is invalid.",
                &error,
                REINSTALL,
            ));
            return issues;
        }
    };
    issues.push(installed_mod_issue(state, &app));
    issues.push(app_issue(
        &app,
        app_binary(|name| inherited.var(name)).as_deref(),
        inherited,
    ));
    issues.push(keys_issue(&app));
    issues
}

fn app_issue(app: &Path, binary: Option<&Path>, inherited: &dyn Inherited) -> HealthIssue {
    let Some(binary) = binary else {
        return check(
            "ND-HC-004",
            false,
            "Herdr app's CLI could not be found.",
            "Doctor needs the Herdr app executable to read its status.",
            "Set HERDR_APP_BIN_PATH to the Herdr app executable, then run namedrop doctor again.",
        );
    };
    // Desktop uses AF_UNIX on Windows, unlike the TUI's named pipe.
    // The status subcommand only contacts an existing window.
    #[cfg(unix)]
    if inherited.peer(&app.join("herdr-app.sock")).is_err() {
        return check(
            "ND-HC-004",
            false,
            "Herdr app's window isn't running.",
            "The app's status cannot be checked while its window is closed.",
            "Open this Herdr app window, then run namedrop doctor again.",
        );
    }
    loaded_state(app_call(binary, app, &["status"], inherited))
}

fn core_checks(endpoint: &Endpoint, inherited: &dyn Inherited) -> Vec<HealthIssue> {
    let status = core_status(endpoint, inherited);
    let reachable = status.is_ok();
    let detail = match &status {
        Ok(status) => format!("Core {} at version {}.", status.core.id, status.version),
        Err(error) => error.clone(),
    };
    let mut issues = vec![check(
        "ND-HC-001",
        reachable,
        if reachable {
            "Herdr app's core is reachable."
        } else {
            "Herdr app's core could not be reached."
        },
        &detail,
        "Open the Herdr app for this session, then run namedrop doctor again. Doctor never starts a core.",
    )];
    if let Ok(status) = status {
        let version = &status.version;
        let good = at_floor(version);
        issues.push(check("ND-HC-002", good, if good { "Herdr app's core meets the version floor." } else { "Herdr app's core needs an update." }, &format!("Core {}; Namedrop requires 0.1.23 or newer. Older cores copy the starter's environment into terminals, which can bind agents to the wrong pane.", version), "Run hc update for this session, then check that the running core is at least 0.1.23."));
        if endpoint.unix_socket().is_none()
            && (status.core.id.is_empty()
                || Some(status.core.id.as_str()) != endpoint.key.strip_prefix("hc:"))
        {
            issues.push(check(
                "ND-HC-006",
                false,
                "Namedrop is pointed at another core.",
                &format!("Expected {}; {}", endpoint.key, detail),
                "Open the intended Herdr app session and run namedrop doctor again.",
            ));
        }
    }
    issues
}

fn installed_mod_issue(state: &Path, app: &Path) -> HealthIssue {
    let good = std::path::absolute(state).is_ok_and(|state| {
        #[cfg(windows)]
        let Ok(launcher) = crate::runtime_executable() else {
            return false;
        };
        #[cfg(windows)]
        let launcher = crate::hc_ui::windows::strip_verbatim_drive(launcher);
        #[cfg(unix)]
        let launcher = state.join("runtime/namedrop");
        launcher.is_file() && launchers_current(app, &launcher, &state)
    });
    check(
        "ND-HC-003",
        good,
        if good {
            "Herdr app's Namedrop launchers are current."
        } else {
            "Herdr app's Namedrop launchers need repair."
        },
        &format!(
            "Compare Namedrop action launchers and popup module in {} with the installed runtime and check launcher config.json paths.",
            app.join("mods").display()
        ),
        REINSTALL,
    )
}

fn keys_issue(app: &Path) -> HealthIssue {
    let keys = read_json(&app.join("keys.json"));
    let bindings: Vec<_> = DEFAULT_KEYS
        .iter()
        .map(|(default_key, action)| {
            let effective_keys: Vec<_> = keys
                .as_ref()
                .ok()
                .and_then(|value| value["global"].as_object())
                .into_iter()
                .flatten()
                .filter(|(_, value)| **value == crate::hc_ui::install::key_binding(action))
                .map(|(key, _)| key.clone())
                .collect();
            let effective_action = keys.as_ref().ok()
                .and_then(|value| value["global"].get(*default_key))
                .filter(|value| value.is_object() || value.as_str().is_some_and(|action| !action.is_empty()));
            json!({"key":default_key,"action":action,"effective_action":effective_action,"effective_keys":effective_keys})
        })
        .collect();
    let legacy_bindings: Vec<_> = keys
        .as_ref()
        .ok()
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .flat_map(|(context, bindings)| {
            bindings
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(move |(key, binding)| {
                    let old_action = binding.as_str()?;
                    let action = old_action
                        .strip_prefix("namedrop.")
                        .filter(|action| !action.is_empty())?;
                    Some(json!({"context":context,"key":key,"action":old_action,
                    "replacement":crate::hc_ui::install::key_binding(action)}))
                })
        })
        .collect();
    let all_mapped = bindings.iter().all(|binding| {
        !binding["effective_action"].is_null()
            || !binding["effective_keys"].as_array().unwrap().is_empty()
    });
    let mut detail = bindings
        .iter()
        .map(|binding| {
            if !binding["effective_action"].is_null() {
                let action = binding["effective_action"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| binding["effective_action"].to_string());
                return format!("{}: {}", binding["key"].as_str().unwrap(), action);
            }
            let mapped = binding["effective_keys"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{}: {}",
                binding["action"].as_str().unwrap(),
                if mapped.is_empty() {
                    "unmapped"
                } else {
                    &mapped
                }
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    for binding in &legacy_bindings {
        detail.push_str(&format!(
            "; {} {}: replace {} with {}",
            binding["context"].as_str().unwrap(),
            binding["key"].as_str().unwrap(),
            binding["action"].as_str().unwrap(),
            binding["replacement"]
        ));
    }
    let mut check = check(
        "ND-HC-005",
        all_mapped && legacy_bindings.is_empty(),
        if !legacy_bindings.is_empty() {
            "Some Herdr app keys use retired Namedrop actions."
        } else if all_mapped {
            "Herdr app keys retain their effective bindings."
        } else {
            "Some Herdr app keys are unmapped."
        },
        &detail,
        "Edit Herdr app keys.json to choose keys for the listed Namedrop actions. Keep any existing binding you want.",
    );
    check.diagnostic =
        json!({"keys":bindings,"legacy_bindings":legacy_bindings,"path":app.join("keys.json")});
    check
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::hc_ui::app_candidates;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::{
        collections::BTreeMap,
        ffi::OsString,
        io::{self, BufRead, BufReader, Read, Write},
        os::unix::net::UnixListener,
        time::Instant,
    };

    #[derive(Default)]
    struct Environment {
        vars: BTreeMap<String, OsString>,
        running: bool,
    }
    impl Environment {
        fn set(&mut self, name: &str, value: impl Into<OsString>) {
            self.vars.insert(name.into(), value.into());
        }
    }
    impl Inherited for Environment {
        fn var(&self, name: &str) -> Option<OsString> {
            self.vars.get(name).cloned()
        }
        fn id(&self) -> u32 {
            1
        }
        fn ancestors(&self) -> Vec<u32> {
            vec![]
        }
        fn peer(&self, _: &Path) -> io::Result<u32> {
            if self.running {
                Ok(1)
            } else {
                Err(io::ErrorKind::NotFound.into())
            }
        }
        fn claimed(&self, _: &Path, _: &str) -> Result<crate::mux::home::Claimed, String> {
            unreachable!()
        }
        fn incarnation(&self, _: u32) -> Option<String> {
            None
        }
    }
    fn root(label: &str) -> PathBuf {
        let root = PathBuf::from(format!("/tmp/nd-doc-{}-{label}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }
    fn fixture() -> Value {
        include_str!("../mux/hc/fixtures/identity.jsonl")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|entry| entry["dir"] == "recv" && entry["msg"]["id"] == 2)
            .unwrap()["msg"]
            .clone()
    }
    fn serve(root: &Path, response: Option<Value>) -> (Environment, std::thread::JoinHandle<()>) {
        let path = root.join("core.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let mut env = Environment::default();
        env.set("HC_TERMINAL_SOCKET", path.into_os_string());
        env.set("HC_SOCKET", root.join("wrong.sock").into_os_string());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "server.status");
            assert_eq!(request["params"], json!({}));
            if let Some(mut response) = response {
                response["id"] = request["id"].clone();
                response["result"]["pid"] = json!(std::process::id());
                let _ = writeln!(stream, "{response}");
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let _ = stream.read(&mut [0]);
            } else {
                std::thread::sleep(Duration::from_millis(2200));
            }
        });
        (env, server)
    }
    #[test]
    fn personal_legacy_action_keys_report_replacements_without_changes() {
        let root = std::env::temp_dir().join(format!("nd-hc-legacy-keys-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let mut keys = json!({});
        crate::hc_ui::install::merge_keys(&mut keys, &json!({})).unwrap();
        keys["global"]["ctrl-personal"] = json!("namedrop.activate");
        keys["terminal"] = json!({"ctrl-legacy":"namedrop.channels", "ctrl-other":"person.action"});
        let original = keys.to_string();
        fs::write(root.join("keys.json"), &original).unwrap();
        let issue = keys_issue(&root);
        assert_eq!(issue.code, "ND-HC-005");
        assert_eq!(
            issue.severity,
            HealthSeverity::Notice,
            "legacy actions require replacement"
        );
        assert_eq!(
            issue.diagnostic["legacy_bindings"],
            json!([
                {"context":"global","key":"ctrl-personal","action":"namedrop.activate","replacement":{"command":"mod.open","args":{"name":"namedrop-activate"}}},
                {"context":"terminal","key":"ctrl-legacy","action":"namedrop.channels","replacement":{"command":"mod.open","args":{"name":"namedrop-channels"}}}
            ])
        );
        assert!(issue.explanation.contains("ctrl-personal"));
        assert!(issue.explanation.contains("ctrl-legacy"));
        assert!(
            issue
                .explanation
                .contains(r#"{"args":{"name":"namedrop-activate"},"command":"mod.open"}"#)
        );
        assert_eq!(
            fs::read_to_string(root.join("keys.json")).unwrap(),
            original
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn explicit_socket_wins_over_inherited_socket_without_id_mismatch() {
        let root = root("explicit");
        let (mut env, server) = serve(&root, Some(fixture()));
        env.set(
            "HC_TERMINAL_SOCKET",
            root.join("wrong-terminal.sock").into_os_string(),
        );
        let endpoint = Endpoint::parse(&format!("hc:{}", root.join("core.sock").display()));
        let checks = core_checks(&endpoint, &env);
        assert_eq!(
            checks[0].severity,
            HealthSeverity::Info,
            "{}",
            checks[0].explanation
        );
        assert_eq!(checks[1].severity, HealthSeverity::Info);
        assert!(!checks.iter().any(|issue| issue.code == "ND-HC-006"));
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn core_socket_identity_version_and_malformed_status() {
        for (name, version, id, severity) in [
            (
                "current",
                "0.1.23",
                "36d750db1824d808f38e43fbee6f45a7",
                HealthSeverity::Info,
            ),
            (
                "old",
                "0.1.22",
                "36d750db1824d808f38e43fbee6f45a7",
                HealthSeverity::Notice,
            ),
            ("other", "0.1.23", "other-core", HealthSeverity::Info),
            (
                "bad-version",
                "bad",
                "36d750db1824d808f38e43fbee6f45a7",
                HealthSeverity::Notice,
            ),
        ] {
            let root = root(name);
            let mut reply = fixture();
            reply["result"]["version"] = json!(version);
            reply["result"]["core"]["id"] = json!(id);
            let (env, server) = serve(&root, Some(reply));
            let checks = core_checks(
                &Endpoint::parse("hc:36d750db1824d808f38e43fbee6f45a7"),
                &env,
            );
            assert_eq!(
                checks[0].severity,
                HealthSeverity::Info,
                "{}",
                checks[0].explanation
            );
            assert_eq!(checks[1].severity, severity);
            assert!(checks[0].explanation.contains(version));
            assert_eq!(
                checks.iter().any(|issue| issue.code == "ND-HC-006"),
                name == "other"
            );
            if name == "old" {
                assert!(checks[1].explanation.contains("environment"));
            }
            server.join().unwrap();
            fs::remove_dir_all(root).unwrap();
        }
        assert!(!at_floor("0.1.23-beta.1"));
        assert!(at_floor("0.1.24"));
        let root = root("malformed");
        let (env, server) = serve(&root, Some(json!({"jsonrpc":"2.0","result":{}})));
        let checks = core_checks(&Endpoint::parse("hc:expected"), &env);
        assert_eq!(checks[0].severity, HealthSeverity::Notice);
        assert!(checks[0].explanation.contains("Invalid core status"));
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn core_unavailable_and_stalled_reply_are_bounded() {
        let root = root("bounds");
        let mut env = Environment::default();
        env.set(
            "HC_TERMINAL_SOCKET",
            root.join("absent.sock").into_os_string(),
        );
        let endpoint = Endpoint::parse("hc:expected");
        assert_eq!(
            core_checks(&endpoint, &env)[0].severity,
            HealthSeverity::Notice
        );
        let (env, server) = serve(&root, None);
        let start = Instant::now();
        assert_eq!(
            core_checks(&endpoint, &env)[0].severity,
            HealthSeverity::Notice
        );
        assert!(start.elapsed() < Duration::from_secs(3));
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
    fn executable(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::executable::write_executable(path, "#!/bin/sh\nexit 0\n");
    }
    #[test]
    fn app_lookup_uses_inherited_precedence_and_executables() {
        let root = root("lookup");
        let mut env = Environment::default();
        env.set("HOME", root.clone().into_os_string());
        let local = root.join(".local/bin/herdr-app");
        executable(&local);
        assert_eq!(app_binary(|name| env.var(name)), Some(local.clone()));
        let path = root.join("bin/herdr-app");
        executable(&path);
        env.set("PATH", path.parent().unwrap().as_os_str().to_owned());
        assert_eq!(app_binary(|name| env.var(name)), Some(path.clone()));
        let override_path = root.join("override");
        executable(&override_path);
        env.set("HERDR_APP_BIN_PATH", override_path.clone().into_os_string());
        assert_eq!(
            app_binary(|name| env.var(name)),
            Some(override_path.clone())
        );
        let second = root.join("second/herdr-app");
        executable(&second);
        env.set(
            "PATH",
            std::env::join_paths([path.parent().unwrap(), second.parent().unwrap()]).unwrap(),
        );
        assert_eq!(
            app_candidates(|name| env.var(name)),
            vec![
                override_path.clone(),
                path.clone(),
                second.clone(),
                local.clone(),
                PathBuf::from("/Applications/Herdr.app/Contents/MacOS/Herdr"),
                root.join("Applications/Herdr.app/Contents/MacOS/Herdr")
            ]
        );
        fs::set_permissions(&override_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(app_binary(|name| env.var(name)), Some(path.clone()));
        fs::remove_file(path).unwrap();
        assert_eq!(app_binary(|name| env.var(name)), Some(second.clone()));
        fs::remove_file(second).unwrap();
        assert_eq!(app_binary(|name| env.var(name)), Some(local));
        let app = root.join("custom-app");
        env.set("HERDR_APP_HOME", app.clone().into_os_string());
        assert_eq!(crate::hc_ui::install::app_home(&root, &env).unwrap(), app);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn missing_app_cli_is_distinct_and_child_uses_inherited_environment() {
        let root = root("app-env");
        let mut env = Environment::default();
        for running in [false, true] {
            env.running = running;
            assert!(
                app_issue(&root, None, &env)
                    .summary
                    .contains("CLI could not be found")
            );
        }
        let binary = root.join("herdr-app");
        executable(&binary);
        crate::executable::write_executable(
            &binary,
            "#!/bin/sh\n[ \"$HOME\" = \"$HERDR_APP_HOME\" ] || exit 7\n[ \"$PATH\" = '/scratch/bin' ] || exit 8\n[ -z \"${XDG_CONFIG_HOME+x}\" ] || exit 9\nprintf '%s\\n' '{\"layout\":\"personal\",\"errors\":[],\"ok\":true}'\n",
        );
        env.set("HOME", root.clone().into_os_string());
        env.set("PATH", "/scratch/bin");
        assert_eq!(
            app_issue(&root, Some(&binary), &env).severity,
            HealthSeverity::Info
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn absent_app_socket_never_executes_cli() {
        let root = root("no-launch");
        let binary = root.join("herdr-app");
        executable(&binary);
        let marker = root.join("invoked");
        crate::executable::write_executable(
            &binary,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        );
        let mut env = Environment::default();
        env.set("HERDR_APP_BIN_PATH", binary.into_os_string());
        let issue = app_issue(&root, app_binary(|name| env.var(name)).as_deref(), &env);
        assert!(issue.summary.contains("window isn't running"));
        assert!(!marker.exists());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn file_checks_detect_stale_mod_wrong_launcher_and_key_collisions() {
        let root = std::env::temp_dir().join(format!("nd-hc-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let state = root.join("state");
        let app = root.join("app");
        fs::create_dir_all(state.join("runtime")).unwrap();
        fs::create_dir_all(&app).unwrap();
        let mut issue = installed_mod_issue(&state, &app);
        assert_eq!(issue.code, "ND-HC-003");
        assert_eq!(issue.severity, HealthSeverity::Notice);
        #[cfg(windows)]
        let Ok(launcher) = crate::runtime_executable() else {
            return false;
        };
        #[cfg(windows)]
        let launcher = crate::hc_ui::windows::strip_verbatim_drive(launcher);
        #[cfg(unix)]
        let launcher = state.join("runtime/namedrop");
        fs::write(&launcher, "launcher").unwrap();
        for (action, _) in crate::hc_ui::install::launcher_actions() {
            let module = app.join(format!("mods/namedrop-{action}"));
            fs::create_dir_all(&module).unwrap();
            for (name, contents) in crate::hc_ui::install::launcher_files(action, &launcher) {
                fs::write(module.join(name), contents).unwrap();
            }
        }
        let popup = app.join("mods/namedrop-popup");
        fs::create_dir_all(&popup).unwrap();
        for (name, contents) in crate::hc_ui::install::popup_files(&state) {
            fs::write(popup.join(name), contents).unwrap();
        }
        assert_eq!(
            installed_mod_issue(&state, &app).severity,
            HealthSeverity::Info
        );
        for name in ["main.js", "mod.json", "config.json"] {
            fs::write(popup.join(name), "stale").unwrap();
            assert_eq!(
                installed_mod_issue(&state, &app).severity,
                HealthSeverity::Notice
            );
            for (name, contents) in crate::hc_ui::install::popup_files(&state) {
                fs::write(popup.join(name), contents).unwrap();
            }
        }
        fs::remove_file(popup.join("main.js")).unwrap();
        assert_eq!(
            installed_mod_issue(&state, &app).severity,
            HealthSeverity::Notice
        );
        for (name, contents) in crate::hc_ui::install::popup_files(&state) {
            fs::write(popup.join(name), contents).unwrap();
        }
        let module = app.join("mods/namedrop-name");
        fs::write(module.join("main.js"), "old").unwrap();
        assert_eq!(
            installed_mod_issue(&state, &app).severity,
            HealthSeverity::Notice
        );
        for (name, contents) in crate::hc_ui::install::launcher_files("name", &launcher) {
            fs::write(module.join(name), contents).unwrap();
        }
        fs::write(
            module.join("config.json"),
            json!({"namedrop":"/wrong/launcher"}).to_string(),
        )
        .unwrap();
        assert_eq!(
            installed_mod_issue(&state, &app).severity,
            HealthSeverity::Notice
        );
        let mut keys = json!({});
        crate::hc_ui::install::merge_keys(&mut keys, &json!({})).unwrap();
        fs::write(app.join("keys.json"), keys.to_string()).unwrap();
        issue = keys_issue(&app);
        assert_eq!(issue.code, "ND-HC-005");
        assert_eq!(issue.severity, HealthSeverity::Info);
        keys["global"][DEFAULT_KEYS[0].0] = json!("person.action");
        fs::write(app.join("keys.json"), keys.to_string()).unwrap();
        let personal = keys_issue(&app);
        assert_eq!(personal.severity, HealthSeverity::Info);
        assert!(personal.explanation.contains("alt-shift-i: person.action"));
        assert!(
            personal.diagnostic["keys"][0]["effective_keys"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        keys["global"]
            .as_object_mut()
            .unwrap()
            .remove(DEFAULT_KEYS[0].0);
        fs::write(app.join("keys.json"), keys.to_string()).unwrap();
        assert_eq!(keys_issue(&app).severity, HealthSeverity::Notice);
        keys["global"]["ctrl-custom"] = crate::hc_ui::install::key_binding("name");
        fs::write(app.join("keys.json"), keys.to_string()).unwrap();
        let replacement = keys_issue(&app);
        assert_eq!(replacement.severity, HealthSeverity::Info);
        assert!(replacement.explanation.contains("name: ctrl-custom"));
        keys["global"]
            .as_object_mut()
            .unwrap()
            .remove("ctrl-custom");
        fs::write(app.join("keys.json"), keys.to_string()).unwrap();
        assert!(keys_issue(&app).explanation.contains("name: unmapped"));
        for endpoint in ["/unused/herdr.sock", "rex:/unused/rex.sock"] {
            assert!(
                crate::diagnose_hc_installation(
                    Some(&root),
                    &state,
                    &Endpoint::parse(endpoint),
                    &Environment::default()
                )
                .is_empty()
            );
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn app_status_failures_and_launcher_errors_remain_diagnostic() {
        for (status, expected) in [
            (Err("status failed".into()), "status could not be checked"),
            (Ok(json!({})), "status could not be checked"),
            (Ok(json!({"errors":null})), "status could not be checked"),
            (
                Ok(json!({"errors":[{"mod":"namedrop-name","error":"broken"}]})),
                "launchers have errors",
            ),
            (
                Ok(json!({"errors":["other mod failed"]})),
                "running without Namedrop launcher errors",
            ),
        ] {
            let issue = loaded_state(status.clone());
            assert!(issue.summary.contains(expected), "{}", issue.summary);
            assert_eq!(
                issue.diagnostic["status"],
                status.unwrap_or_else(|error| json!({"error":error}))
            );
        }
    }

    #[test]
    fn running_app_needs_no_shown_mod_and_only_checks_status() {
        let root = root("launcher-status");
        let binary = root.join("herdr-app");
        crate::executable::write_executable(
            &binary,
            r#"#!/bin/sh
[ "$HERDR_APP_HOME" = "$HOME" ] || exit 8
printf '%s\n' "$#" "$@" >> "$HERDR_APP_HOME/argv"
[ "$*" = status ] || exit 9
printf '%s\n' '{"errors":[],"overlays":[]}'
"#,
        );
        let mut env = Environment {
            running: true,
            ..Environment::default()
        };
        env.set("HOME", root.clone().into_os_string());
        assert_eq!(
            app_issue(&root, Some(&binary), &env).severity,
            HealthSeverity::Info
        );
        assert_eq!(
            fs::read_to_string(root.join("argv")).unwrap(),
            "1\nstatus\n"
        );
        assert!(!root.join("layouts").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn status_timeout_and_failed_status_remain_bounded() {
        for (name, script) in [
            ("failure", "printf 'status failed' >&2; exit 1"),
            ("timeout", "exec /bin/sleep 10"),
            ("invalid", "printf 'not json'"),
        ] {
            let root = root(name);
            let binary = root.join("herdr-app");
            crate::executable::write_executable(&binary, format!("#!/bin/sh\n{script}\n"));
            let env = Environment {
                running: true,
                ..Environment::default()
            };
            let start = Instant::now();
            let issue = app_issue(&root, Some(&binary), &env);
            assert_eq!(issue.severity, HealthSeverity::Notice);
            assert!(issue.diagnostic["status"].get("error").is_some());
            assert!(start.elapsed() < Duration::from_secs(5));
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn launcher_errors_are_attributed_by_exact_identity() {
        for (error, broken) in [
            (json!("mod namedrop-name: main.js failed"), true),
            (json!("mod namedrop-popup: main.js failed"), true),
            (json!({"mod":"namedrop-popup","error":"failed"}), true),
            (json!("mod namedrop-popup-extra: failed"), false),
            (json!("mod namedrop-activate: main.js failed"), true),
            (json!({"folder":"namedrop-doctor","error":"failed"}), true),
            (json!({"id":"namedrop-manage","error":"failed"}), true),
            (json!({"mod":"namedrop-status","error":"failed"}), true),
            (json!("mod other: namedrop-name was mentioned"), false),
            (json!("mod namedrop-name-extra: failed"), false),
            (json!("layout namedrop-name: failed"), false),
            (json!({"mod":"other","error":"namedrop-name failed"}), false),
        ] {
            let issue = loaded_state(Ok(json!({"errors":[error]})));
            assert_eq!(
                issue.severity == HealthSeverity::Notice,
                broken,
                "{error}: {}",
                issue.summary
            );
        }
    }
}
