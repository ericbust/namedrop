use super::{HealthIssue, HealthRepairKind, HealthSeverity, issue};
use crate::{
    hc_ui::install::{DEFAULT_KEYS, read_json},
    mux::{Budget, Endpoint, home::Inherited},
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

const REINSTALL: &str =
    "Run sh scripts/install.sh --host hc, then open Namedrop from the command palette.";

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

const SHIPPED_MOD: &[(&str, &[u8])] = &[
    (
        "main.js",
        include_bytes!("../../integrations/herdr-app/mods/namedrop/main.js"),
    ),
    (
        "model.js",
        include_bytes!("../../integrations/herdr-app/mods/namedrop/model.js"),
    ),
    (
        "mod.json",
        include_bytes!("../../integrations/herdr-app/mods/namedrop/mod.json"),
    ),
    (
        "keys.json",
        include_bytes!("../../integrations/herdr-app/mods/namedrop/keys.json"),
    ),
];

fn mod_current(target: &Path) -> bool {
    fs::symlink_metadata(target).is_ok_and(|m| m.is_dir())
        && SHIPPED_MOD.iter().all(|(name, shipped)| {
            let path = target.join(name);
            fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
                && fs::read(path).is_ok_and(|bytes| bytes == *shipped)
        })
}

fn app_candidates(inherited: &dyn Inherited) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    candidates.extend(
        inherited
            .var("HERDR_APP_BIN_PATH")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
    );
    if let Some(path) = inherited.var("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|path| path.join("herdr-app")));
    }
    let home = inherited.var("HOME").map(PathBuf::from);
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

fn app_binary(inherited: &dyn Inherited) -> Option<PathBuf> {
    app_candidates(inherited).into_iter().find(|path| {
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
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

fn loaded_state(
    status: Result<Value, String>,
    layout: Result<Value, String>,
    shown: Result<bool, String>,
    ping: Result<Value, String>,
) -> HealthIssue {
    let errors = status
        .as_ref()
        .ok()
        .and_then(|status| status["errors"].as_array());
    let mod_errors = errors.is_some_and(|errors| {
        errors.iter().any(|error| {
            error
                .as_str()
                .is_some_and(|message| message.starts_with("mod namedrop:"))
                || ["mod", "id", "folder"]
                    .iter()
                    .any(|key| error[*key] == "namedrop")
        })
    });
    let visible = shown.as_ref().is_ok_and(|shown| *shown);
    let dispatched = ping
        .as_ref()
        .is_ok_and(|reply| reply["ok"] == true && reply.get("error").is_none());
    let good = errors.is_some() && !mod_errors && visible && dispatched;
    let mut result = check(
        "ND-HC-004",
        good,
        if good {
            "Namedrop's Herdr app panel is shown without errors."
        } else if mod_errors {
            "Namedrop's Herdr app mod has errors."
        } else if errors.is_none() || layout.is_err() || shown.is_err() {
            "Herdr app's current layout could not be checked."
        } else if !visible {
            "Namedrop's Herdr app panel isn't shown."
        } else {
            "Namedrop's Herdr app ping dispatch failed."
        },
        "Doctor checks the current layout and saved visibility state, mod errors, and namedrop.ping dispatch. A successful ping alone does not prove a panel is shown; an overlay does not count.",
        "Open Namedrop: Open panel from the command palette and click Dock on the right, or run namedrop hc dock.",
    );
    result.diagnostic = json!({"status":status.unwrap_or_else(|e| json!({"error":e})),"layout":layout.unwrap_or_else(|e| json!({"error":e})),"shown":shown.map(|shown| json!(shown)).unwrap_or_else(|e| json!({"error":e})),"ping":ping.unwrap_or_else(|e| json!({"error":e}))});
    result
}

pub(super) fn diagnose(
    home: Option<&Path>,
    state: &Path,
    endpoint: &Endpoint,
    inherited: &dyn Inherited,
) -> Vec<HealthIssue> {
    let mut issues = core_checks(endpoint, inherited);
    let Some(home) = home else {
        return issues;
    };
    let app = match crate::hc_ui::install::app_home(home, inherited) {
        Ok(app) => app,
        Err(error) => {
            issues.push(check(
                "ND-HC-003",
                false,
                "Herdr app's mod location is invalid.",
                &error,
                REINSTALL,
            ));
            return issues;
        }
    };
    issues.push(installed_mod_issue(state, &app));
    issues.push(app_issue(&app, app_binary(inherited).as_deref(), inherited));
    issues.push(keys_issue(&app));
    issues
}

fn app_issue(app: &Path, binary: Option<&Path>, inherited: &dyn Inherited) -> HealthIssue {
    let Some(binary) = binary else {
        return check(
            "ND-HC-004",
            false,
            "Herdr app's CLI could not be found.",
            "Doctor needs the Herdr app executable to read its mod state.",
            "Set HERDR_APP_BIN_PATH to the Herdr app executable, then run namedrop doctor again.",
        );
    };
    if inherited.peer(&app.join("herdr-app.sock")).is_err() {
        return check(
            "ND-HC-004",
            false,
            "Herdr app's window isn't running.",
            "The mod's loaded state cannot be checked while its window is closed.",
            "Open this Herdr app window and Namedrop from the command palette, then run namedrop doctor again.",
        );
    }
    let status = app_call(binary, app, &["status"], inherited);
    let layout = status
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|status| crate::hc_ui::dock::current_layout(app, status));
    let shown = layout
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|(name, tree)| crate::hc_ui::dock::shown_namedrop(app, name, tree));
    let ping = if status.is_ok() {
        app_call(binary, app, &["do", "namedrop.ping"], inherited)
    } else {
        Err("Skipped because app status failed".into())
    };
    loaded_state(status, layout.map(|(_, tree)| tree), shown, ping)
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
    let module = app.join("mods/namedrop");
    let config = read_json(&module.join("config.json")).unwrap_or(Value::Null);
    let launcher = state.join("runtime/namedrop");
    let good = mod_current(&module) && config["namedrop"] == json!(launcher) && launcher.is_file();
    check(
        "ND-HC-003",
        good,
        if good {
            "Herdr app's Namedrop mod and launcher are current."
        } else {
            "Herdr app's Namedrop mod or launcher needs repair."
        },
        &format!(
            "Compare {} with the installed runtime and check config.json's namedrop path.",
            module.display()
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
                .filter(|(_, value)| *value == action)
                .map(|(key, _)| key.clone())
                .collect();
            let effective_action = keys.as_ref().ok()
                .and_then(|value| value["global"][*default_key].as_str())
                .filter(|action| !action.is_empty());
            json!({"key":default_key,"action":action,"effective_action":effective_action,"effective_keys":effective_keys})
        })
        .collect();
    let all_mapped = bindings.iter().all(|binding| {
        binding["effective_action"].is_string()
            || !binding["effective_keys"].as_array().unwrap().is_empty()
    });
    let detail = bindings
        .iter()
        .map(|binding| {
            if let Some(action) = binding["effective_action"].as_str() {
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
    let mut check = check(
        "ND-HC-005",
        all_mapped,
        if all_mapped {
            "Herdr app keys retain their effective bindings."
        } else {
            "Some Herdr app keys are unmapped."
        },
        &detail,
        "Edit Herdr app keys.json to choose keys for the listed Namedrop actions. Keep any existing binding you want.",
    );
    check.diagnostic = json!({"keys":bindings,"path":app.join("keys.json")});
    check
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::BTreeMap,
        ffi::OsString,
        io::{self, BufRead, BufReader, Read, Write},
        os::unix::net::UnixListener,
        time::Instant,
    };

    fn loaded(status: Result<Value, String>, layout: Result<Value, String>) -> HealthIssue {
        let shown = layout.as_ref().map_err(Clone::clone).and_then(|tree| {
            crate::hc_ui::dock::shown_namedrop(
                Path::new("/nonexistent-namedrop-health-test"),
                "personal",
                tree,
            )
        });
        loaded_state(status, layout, shown, Ok(json!({"ok":true})))
    }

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
        assert_eq!(app_binary(&env), Some(local.clone()));
        let path = root.join("bin/herdr-app");
        executable(&path);
        env.set("PATH", path.parent().unwrap().as_os_str().to_owned());
        assert_eq!(app_binary(&env), Some(path.clone()));
        let override_path = root.join("override");
        executable(&override_path);
        env.set("HERDR_APP_BIN_PATH", override_path.clone().into_os_string());
        assert_eq!(app_binary(&env), Some(override_path.clone()));
        let second = root.join("second/herdr-app");
        executable(&second);
        env.set(
            "PATH",
            std::env::join_paths([path.parent().unwrap(), second.parent().unwrap()]).unwrap(),
        );
        assert_eq!(
            app_candidates(&env),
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
        assert_eq!(app_binary(&env), Some(path.clone()));
        fs::remove_file(path).unwrap();
        assert_eq!(app_binary(&env), Some(second.clone()));
        fs::remove_file(second).unwrap();
        assert_eq!(app_binary(&env), Some(local));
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
        fs::create_dir(root.join("layouts")).unwrap();
        fs::write(
            root.join("layouts/personal.json"),
            json!({"type":"block","content":{"mod":"namedrop"}}).to_string(),
        )
        .unwrap();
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
        let issue = app_issue(&root, app_binary(&env).as_deref(), &env);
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
        let source = state.join("runtime/herdr-app/namedrop");
        let module = app.join("mods/namedrop");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&module).unwrap();
        let mut issue = installed_mod_issue(&state, &app);
        assert_eq!(issue.code, "ND-HC-003");
        assert_eq!(issue.severity, HealthSeverity::Notice);
        for (name, bytes) in SHIPPED_MOD {
            fs::write(source.join(name), bytes).unwrap();
            fs::write(module.join(name), bytes).unwrap();
        }
        fs::write(state.join("runtime/namedrop"), "launcher").unwrap();
        fs::write(
            module.join("config.json"),
            json!({"namedrop":state.join("runtime/namedrop")}).to_string(),
        )
        .unwrap();
        assert_eq!(
            installed_mod_issue(&state, &app).severity,
            HealthSeverity::Info
        );
        fs::write(module.join("main.js"), "old").unwrap();
        fs::write(source.join("main.js"), "old").unwrap();
        assert_eq!(
            installed_mod_issue(&state, &app).severity,
            HealthSeverity::Notice
        );
        fs::write(module.join("main.js"), SHIPPED_MOD[0].1).unwrap();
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
        keys["global"]["ctrl-custom"] = json!("namedrop.name");
        fs::write(app.join("keys.json"), keys.to_string()).unwrap();
        let replacement = keys_issue(&app);
        assert_eq!(replacement.severity, HealthSeverity::Info);
        assert!(
            replacement
                .explanation
                .contains("namedrop.name: ctrl-custom")
        );
        keys["global"]
            .as_object_mut()
            .unwrap()
            .remove("ctrl-custom");
        fs::write(app.join("keys.json"), keys.to_string()).unwrap();
        assert!(
            keys_issue(&app)
                .explanation
                .contains("namedrop.name: unmapped")
        );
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
    fn current_layout_status_failures_and_mod_errors_remain_diagnostic() {
        let panel = json!({"type":"block","content":{"mod":"namedrop"}});
        for (status, layout, expected) in [
            (
                Err("status failed".into()),
                Ok(panel.clone()),
                "current layout could not be checked",
            ),
            (
                Ok(json!({})),
                Ok(panel.clone()),
                "current layout could not be checked",
            ),
            (
                Ok(json!({"errors":null})),
                Ok(panel.clone()),
                "current layout could not be checked",
            ),
            (
                Ok(json!({"errors":[]})),
                Err("layout missing".into()),
                "current layout could not be checked",
            ),
            (
                Ok(json!({"errors":[{"mod":"namedrop","error":"broken"}]})),
                Ok(panel.clone()),
                "mod has errors",
            ),
            (
                Ok(json!({"errors":["other mod failed"]})),
                Ok(panel),
                "panel is shown without errors",
            ),
        ] {
            let issue = loaded(status.clone(), layout.clone());
            assert!(issue.summary.contains(expected));
            assert_eq!(
                issue.diagnostic["status"],
                status.unwrap_or_else(|error| json!({"error":error}))
            );
            assert_eq!(
                issue.diagnostic["layout"],
                layout.unwrap_or_else(|error| json!({"error":error}))
            );
            assert!(issue.repair.prompt.contains("namedrop hc dock"));
        }
    }
    #[test]
    fn running_app_checks_status_layout_and_ping_dispatch() {
        let root = root("layout-status");
        let binary = root.join("herdr-app");
        fs::create_dir(root.join("layouts")).unwrap();
        fs::write(
            root.join("layouts/personal.json"),
            json!({"type":"row","children":[{"type":"block","content":{"mod":"namedrop"}}]})
                .to_string(),
        )
        .unwrap();
        crate::executable::write_executable(
            &binary,
            r#"#!/bin/sh
[ "$HERDR_APP_HOME" = "$HOME" ] || exit 8
printf '%s\n' "$#" "$@" >> "$HERDR_APP_HOME/argv"
case "$*" in
status) printf '%s\n' '{"layout":"personal","errors":[],"overlays":["namedrop"]}' ;;
"do namedrop.ping") printf '%s\n' '{"ok":true}' ;;
*) exit 9 ;;
esac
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
            "1\nstatus\n2\ndo\nnamedrop.ping\n"
        );
        fs::write(root.join("layouts/personal.json"), "{}").unwrap();
        assert_eq!(
            app_issue(&root, Some(&binary), &env).severity,
            HealthSeverity::Notice
        );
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
    fn mod_errors_are_attributed_by_exact_identity() {
        for (error, broken) in [
            (json!("mod namedrop: main.js failed"), true),
            (json!("mod namedrop: link.js: failed"), true),
            (json!({"folder":"namedrop","error":"failed"}), true),
            (json!({"id":"namedrop","error":"failed"}), true),
            (json!("mod other: namedrop was mentioned"), false),
            (json!("mod namedrop-extra: failed"), false),
            (json!("layout namedrop: failed"), false),
            (json!({"mod":"other","error":"namedrop failed"}), false),
        ] {
            let issue = loaded(
                Ok(json!({"errors":[error]})),
                Ok(json!({"type":"block","content":{"mod":"namedrop"}})),
            );
            assert_eq!(
                issue.severity == HealthSeverity::Notice,
                broken,
                "{error}: {}",
                issue.summary
            );
        }
    }

    #[test]
    fn ping_failure_does_not_pass_for_a_visible_panel() {
        let root = root("ping-failure");
        fs::create_dir(root.join("layouts")).unwrap();
        fs::write(
            root.join("layouts/personal.json"),
            r#"{"type":"block","content":{"mod":"namedrop"}}"#,
        )
        .unwrap();
        let binary = root.join("herdr-app");
        for reply in [
            r#"{"error":"unknown command namedrop.ping"}"#,
            r#"{"ok":false}"#,
            r#"{}"#,
        ] {
            crate::executable::write_executable(
                &binary,
                format!(
                    r#"#!/bin/sh
case "$*" in
status) printf '%s\n' '{{"layout":"personal","errors":[]}}' ;;
"do namedrop.ping") printf '%s\n' '{reply}' ;;
*) exit 9 ;;
esac
"#
                ),
            );
            let env = Environment {
                running: true,
                ..Environment::default()
            };
            let issue = app_issue(&root, Some(&binary), &env);
            assert_eq!(issue.severity, HealthSeverity::Notice);
            assert!(issue.summary.contains("ping dispatch failed"));
            assert_eq!(
                issue.diagnostic["ping"],
                serde_json::from_str::<Value>(reply).unwrap()
            );
        }
        for command in [
            "printf 'dispatch failed' >&2; exit 1",
            "printf 'invalid json'",
        ] {
            crate::executable::write_executable(
                &binary,
                format!(
                    r#"#!/bin/sh
case "$*" in
status) printf '%s\n' '{{"layout":"personal","errors":[]}}' ;;
"do namedrop.ping") {command} ;;
*) exit 9 ;;
esac
"#
                ),
            );
            let env = Environment {
                running: true,
                ..Environment::default()
            };
            let issue = app_issue(&root, Some(&binary), &env);
            assert_eq!(issue.severity, HealthSeverity::Notice);
            assert!(issue.summary.contains("ping dispatch failed"));
            assert!(issue.diagnostic["ping"].get("error").is_some());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn app_visibility_uses_hidden_stack_and_float_state_even_when_ping_succeeds() {
        let root = root("visibility");
        fs::create_dir_all(root.join("layouts/.state")).unwrap();
        let binary = root.join("herdr-app");
        crate::executable::write_executable(
            &binary,
            r#"#!/bin/sh
case "$*" in
status) printf '%s\n' '{"layout":"personal","errors":[],"overlays":["namedrop"]}' ;;
"do namedrop.ping") printf '%s\n' '{"ok":true}' ;;
*) exit 9 ;;
esac
"#,
        );
        let panel = json!({"id":"nd","type":"block","content":{"mod":"namedrop"}});
        let stack = json!({"id":"stack","type":"stack","active":"nd","children":[panel,{"id":"other","type":"block","content":"terminal"}]});
        for (tree, state, visible) in [
            (
                panel.clone(),
                json!({"nodes":{"nd":{"hidden":true}}}),
                false,
            ),
            (
                json!({"type":"block","hidden":true,"content":{"mod":"namedrop"}}),
                json!({}),
                false,
            ),
            (
                stack.clone(),
                json!({"nodes":{"stack":{"active":"other"}}}),
                false,
            ),
            (stack, json!({}), true),
            (
                json!({"id":"root","type":"row","children":[],"floating":[{"id":"float","content":{"mod":"namedrop"}}]}),
                json!({}),
                true,
            ),
            (
                json!({"id":"root","type":"row","children":[],"floating":[{"id":"float","content":{"mod":"namedrop"}}]}),
                json!({"floats":{"float":{"hidden":true}}}),
                false,
            ),
        ] {
            fs::write(root.join("layouts/personal.json"), tree.to_string()).unwrap();
            fs::write(root.join("layouts/.state/personal.json"), state.to_string()).unwrap();
            let env = Environment {
                running: true,
                ..Environment::default()
            };
            let issue = app_issue(&root, Some(&binary), &env);
            assert_eq!(
                issue.severity == HealthSeverity::Info,
                visible,
                "{tree} / {state}: {} {:?}",
                issue.summary,
                issue.diagnostic
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn overlay_is_not_a_docked_panel() {
        let status = || Ok(json!({"errors":[],"overlays":["namedrop"]}));
        let missing = loaded(status(), Ok(json!({"type":"row","children":[]})));
        assert_eq!(missing.severity, HealthSeverity::Notice);
        assert!(missing.summary.contains("isn't shown"));
        assert!(missing.repair.prompt.contains("namedrop hc dock"));
        let present = loaded(
            status(),
            Ok(json!({"type":"row","children":[{"type":"block","content":{"mod":"namedrop"}}]})),
        );
        assert_eq!(present.severity, HealthSeverity::Info);
        let broken = loaded(
            Ok(json!({"errors":["mod namedrop: failed"]})),
            Ok(json!({"type":"block","content":{"mod":"namedrop"}})),
        );
        assert_eq!(broken.severity, HealthSeverity::Notice);
    }
}
