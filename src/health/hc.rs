use super::{HealthIssue, HealthRepairKind, HealthSeverity, issue};
use crate::{
    hc_ui::install::{DEFAULT_KEYS, read_json},
    mux::Endpoint,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    process::Command,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

const REINSTALL: &str =
    "Run sh scripts/install.sh --host hc again, then dock the Namedrop mod in the Herdr app.";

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

/// Plain JSON-RPC over an existing socket. No CLI and no core autostart.
fn core_version(mut socket: UnixStream) -> Result<String, String> {
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    socket
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    socket
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\",\"params\":{}}\n")
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut reader = BufReader::new(socket).take(65536);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).map_err(|e| e.to_string())? == 0 {
            return Err("Core closed the connection or exceeded the reply limit".into());
        }
        let reply: Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
        if reply["id"] == 1 {
            return reply["result"]["version"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| "Core hello did not report a version".into());
        }
        if Instant::now() >= deadline {
            return Err("Core hello timed out".into());
        }
    }
}

fn at_floor(version: &str) -> bool {
    semver::Version::parse(version).is_ok_and(|v| v >= semver::Version::new(0, 1, 23))
}

fn mod_current(source: &Path, target: &Path) -> bool {
    if !fs::symlink_metadata(source).is_ok_and(|m| m.is_dir())
        || !fs::symlink_metadata(target).is_ok_and(|m| m.is_dir())
    {
        return false;
    }
    let Ok(entries) = fs::read_dir(source) else {
        return false;
    };
    let mut main = false;
    let mut manifest = false;
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let name = entry.file_name();
        if name == "config.json" {
            continue;
        }
        main |= name == "main.js";
        manifest |= name == "mod.json";
        let target = target.join(&name);
        if !entry.file_type().is_ok_and(|m| m.is_file())
            || !fs::symlink_metadata(&target).is_ok_and(|m| m.is_file())
            || fs::read(entry.path())
                .ok()
                .zip(fs::read(target).ok())
                .is_none_or(|(a, b)| a != b)
        {
            return false;
        }
    }
    main && manifest
}

fn shown(value: &Value) -> bool {
    match value {
        Value::Object(object) => {
            object.get("mod").is_some_and(|v| v == "namedrop")
                || object
                    .get("overlays")
                    .and_then(Value::as_array)
                    .is_some_and(|a| a.iter().any(|v| v == "namedrop"))
                || object.values().any(shown)
        }
        Value::Array(array) => array.iter().any(shown),
        _ => false,
    }
}

fn app_call(app: &Path, method: &str) -> Result<Value, String> {
    let mut command =
        Command::new(std::env::var_os("HERDR_APP_BIN_PATH").unwrap_or_else(|| "herdr-app".into()));
    command.arg(method).env("HERDR_APP_HOME", app);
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

fn loaded(status: Result<Value, String>, layout: Result<Value, String>) -> HealthIssue {
    let good = match (&status, &layout) {
        (Ok(status), Ok(layout)) => {
            status["errors"].as_array().is_some_and(Vec::is_empty)
                && (shown(status) || shown(layout))
        }
        _ => false,
    };
    let mut result = check(
        "ND-HC-004",
        good,
        if good {
            "Namedrop's Herdr app mod is loaded without errors."
        } else {
            "Namedrop's Herdr app mod is not confirmed loaded without errors."
        },
        "The mod must be shown to receive its commands. Doctor reads only a running window.",
        "Dock Namedrop with herdr-app do pane.split --direction right --mod namedrop. Read herdr-app status and repair any file or mod errors.",
    );
    result.diagnostic = json!({"status":status.unwrap_or_else(|e| json!({"error":e})),"layout":layout.unwrap_or_else(|e| json!({"error":e}))});
    result
}

pub(super) fn diagnose(home: Option<&Path>, state: &Path, endpoint: &Endpoint) -> Vec<HealthIssue> {
    let mut issues = core_checks(endpoint);
    let Some(home) = home else {
        return issues;
    };
    let app = match crate::hc_ui::install::app_home_from(home, |name| std::env::var_os(name)) {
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
    // Socket connection proves a window is running before any app CLI call.
    if UnixStream::connect(app.join("herdr-app.sock")).is_ok() {
        issues.push(loaded(app_call(&app, "status"), app_call(&app, "ls")));
    } else {
        issues.push(check(
            "ND-HC-004",
            false,
            "Herdr app's window isn't running.",
            "The mod's loaded state cannot be checked while its window is closed.",
            "Open this Herdr app window, dock Namedrop, then run namedrop doctor again.",
        ));
    }
    issues.push(keys_issue(&app));
    issues
}

fn core_checks(endpoint: &Endpoint) -> Vec<HealthIssue> {
    let path = endpoint
        .key
        .strip_prefix("hc:")
        .map(Path::new)
        .filter(|p| p.is_absolute());
    let connection = path
        .ok_or_else(|| "No absolute core socket was selected".to_owned())
        .and_then(|path| UnixStream::connect(path).map_err(|e| e.to_string()));
    let reachable = connection.is_ok();
    let version = connection.and_then(core_version);
    let mut issues = Vec::new();
    issues.push(check("ND-HC-001", reachable, if reachable { "Herdr app's core is reachable." } else { "Herdr app's core isn't running." }, &version.clone().unwrap_or_else(|e| e), "Open the Herdr app for this session, then run namedrop doctor again. Doctor never starts a core."));
    if reachable {
        let good = version.as_ref().is_ok_and(|v| at_floor(v));
        let detail = version.unwrap_or_else(|error| format!("Version could not be read: {error}"));
        issues.push(check("ND-HC-002", good, if good { "Herdr app's core meets the version floor." } else { "Herdr app's core needs an update." }, &format!("Core {detail}; Namedrop requires 0.1.23 or newer. Older cores copy the starter's environment into terminals, which can bind agents to the wrong pane."), "Run hc update for this session, then check that the running core is at least 0.1.23."));
    }
    issues
}

fn installed_mod_issue(state: &Path, app: &Path) -> HealthIssue {
    let module = app.join("mods/namedrop");
    let config = read_json(&module.join("config.json")).unwrap_or(Value::Null);
    let launcher = state.join("runtime/namedrop");
    let good = mod_current(&state.join("runtime/herdr-app/namedrop"), &module)
        && config["namedrop"] == json!(launcher)
        && launcher.is_file();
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
    let conflicts: Vec<_> = DEFAULT_KEYS
        .iter()
        .filter(|(key, action)| keys.as_ref().map_or(true, |v| v["global"][*key] != *action))
        .map(|(key, action)| json!({"key":key,"action":action}))
        .collect();
    let mut check = check(
        "ND-HC-005",
        conflicts.is_empty(),
        if conflicts.is_empty() {
            "Namedrop's Herdr app keys are in effect."
        } else {
            "Namedrop's Herdr app keys have collisions or missing bindings."
        },
        "Namedrop preserves keys you already bound.",
        "Edit Herdr app keys.json to choose keys for the listed Namedrop actions. Keep any existing binding you want.",
    );
    check.diagnostic = json!({"keys":conflicts,"path":app.join("keys.json")});
    check
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    #[test]
    fn core_socket_only_and_version_floor() {
        let root = std::env::temp_dir().join(format!("nd-hc-doctor-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("core.sock");
        assert!(UnixStream::connect(&path).is_err());
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "hello");
            assert!(request["params"].get("caller").is_none());
            stream
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"version\":\"0.1.23\"}}\n")
                .unwrap();
        });
        let checks = core_checks(&Endpoint::parse(&format!("hc:{}", path.display())));
        assert_eq!(checks[0].code, "ND-HC-001");
        assert_eq!(checks[0].severity, HealthSeverity::Info);
        assert_eq!(checks[1].code, "ND-HC-002");
        assert_eq!(checks[1].severity, HealthSeverity::Info);
        server.join().unwrap();
        for (version, good) in [
            ("0.1.22", false),
            ("0.1.23", true),
            ("0.1.24", true),
            ("0.1.23-beta.1", false),
            ("bad", false),
        ] {
            assert_eq!(at_floor(version), good);
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn old_core_has_specific_environment_repair() {
        let root = std::env::temp_dir().join(format!("nd-hc-old-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("core.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            stream
                .write_all(b"{\"id\":1,\"result\":{\"version\":\"0.1.22\"}}\n")
                .unwrap();
        });
        let checks = core_checks(&Endpoint::parse(&format!("hc:{}", path.display())));
        assert_eq!(checks[1].code, "ND-HC-002");
        assert_eq!(checks[1].severity, HealthSeverity::Notice);
        assert!(checks[1].explanation.contains("environment"));
        assert!(checks[1].repair.prompt.contains("hc update"));
        server.join().unwrap();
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
        for name in ["main.js", "mod.json"] {
            fs::write(source.join(name), "same").unwrap();
            fs::write(module.join(name), "same").unwrap();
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
        assert_eq!(
            installed_mod_issue(&state, &app).severity,
            HealthSeverity::Notice
        );
        fs::write(module.join("main.js"), "same").unwrap();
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
        assert_eq!(keys_issue(&app).severity, HealthSeverity::Notice);
        for endpoint in ["/unused/herdr.sock", "rex:/unused/rex.sock"] {
            assert!(
                crate::diagnose_hc_installation(Some(&root), &state, &Endpoint::parse(endpoint))
                    .is_empty()
            );
        }
        let checks = core_checks(&Endpoint::parse(&format!(
            "hc:{}",
            root.join("missing.sock").display()
        )));
        assert_eq!(checks[0].code, "ND-HC-001");
        assert_eq!(checks[0].severity, HealthSeverity::Notice);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn loaded_requires_positive_mod_evidence_and_no_errors() {
        for (status, layout, good) in [
            (
                json!({"errors":[],"overlays":["namedrop"]}),
                json!({}),
                true,
            ),
            (
                json!({"errors":[]}),
                json!({"panes":[{"mod":"namedrop"}]}),
                true,
            ),
            (
                json!({"errors":["broken"]}),
                json!({"mod":"namedrop"}),
                false,
            ),
            (json!({"errors":[]}), json!({}), false),
        ] {
            let issue = loaded(Ok(status), Ok(layout));
            assert_eq!(issue.code, "ND-HC-004");
            assert_eq!(issue.severity == HealthSeverity::Info, good);
        }
    }
}
