#[path = "support/binary.rs"]
mod binary;

#[path = "support/cleanup.rs"]
mod cleanup;
#[path = "support/executable.rs"]
mod executable;

use namedrop::{AgentRuntime, install_integration_package};
#[path = "support/update_profile.rs"]
mod update_profile;
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

const DAY_MS: u64 = 86_400_000;
static NEXT: AtomicU64 = AtomicU64::new(1);

struct Fixture {
    root: PathBuf,
    state: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = update_profile::root(std::env::temp_dir().join(format!(
            "namedrop-notice-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )));
        let state = root.join("state");
        let home = root.join("home");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&home).unwrap();
        Self { root, state, home }
    }

    fn seed(&self, version: &str) -> Value {
        let cache = json!({"schema_version":1,"checked_at":100,"last_success_at":100,"last_error":null,
            "source":{"owner":"owner","repo":"repo","requested_ref":"main","resolved_commit":"a".repeat(40),"subdir":""},
            "remote_commit":"b".repeat(40),"remote_version":version});
        self.write(&cache);
        cache
    }

    fn write(&self, cache: &Value) {
        fs::write(self.state.join("update-check.json"), cache.to_string()).unwrap();
    }

    fn notice(&self, now: u64) -> Option<Value> {
        namedrop::update_check::session_notice(
            r#"{"hook_event_name":"SessionStart","source":"startup"}"#,
            &self.state,
            now,
            None,
        )
    }

    fn settings(&self, value: &str) {
        let path = self
            .home
            .join(".config/herdr/plugins/config/namedrop/settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = crate::binary::namedrop();
        command
            .args(["--plugin-state"])
            .arg(&self.state)
            .args(args)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("CODEX_HOME", self.home.join(".codex"))
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env("HERDR_BIN_PATH", self.root.join("missing-herdr"))
            .env_remove("HERDR_PLUGIN_STATE_DIR")
            .env_remove("HERDR_PANE_ID")
            .env_remove("HERDR_WORKSPACE_ID")
            .env_remove("HERDR_SOCKET_PATH")
            .env_remove("CODEX_SESSION_ID")
            .env_remove("CLAUDE_CODE_SESSION_ID");
        command
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        update_profile::cleanup(&self.root);
    }
}

#[test]
#[cfg_attr(windows, ignore = "its Python fixture uses Unix-only modules or paths")]
fn detached_worker_behavior() {
    let output = crate::binary::command("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/check_update.py"
        ))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cache_only_notice_is_global_daily_and_new_versions_rearm_it() {
    let f = Fixture::new();
    if update_profile::isolate(&f.root, &f.home) {
        return;
    }
    f.seed("9.10.0");
    let first = f.notice(1000).unwrap();
    assert_eq!(
        first.as_object().unwrap().keys().collect::<Vec<_>>(),
        vec!["systemMessage"]
    );
    assert_eq!(
        first["systemMessage"],
        format!(
            "Namedrop 9.10.0 is available (you have {}). Update: {}",
            env!("CARGO_PKG_VERSION"),
            if cfg!(windows) {
                "herdr plugin action invoke update-windows --plugin namedrop"
            } else {
                "herdr plugin action invoke update --plugin namedrop"
            },
        )
    );
    assert_eq!(f.notice(1001), None);
    assert_eq!(f.notice(1000 + DAY_MS - 1), None);
    assert_eq!(f.notice(1000 + DAY_MS), Some(first));
    f.seed("9.11.0");
    assert!(
        f.notice(1001 + DAY_MS).unwrap()["systemMessage"]
            .as_str()
            .unwrap()
            .contains("9.11.0")
    );
}

#[test]
fn versions_compare_numerically_and_invalid_cache_never_produces_a_notice() {
    let f = Fixture::new();
    if update_profile::isolate(&f.root, &f.home) {
        return;
    }
    for version in [
        "0.99.99",
        env!("CARGO_PKG_VERSION"),
        "1.2.3\nmalice",
        "1.2.3\"",
        "\u{1b}[31m1.2.3",
        &"9".repeat(10_000),
        "01.2.3",
        "9.2.3-beta",
        "9.2.3+build",
        "18446744073709551616.0.0",
    ] {
        f.seed(version);
        assert_eq!(f.notice(1000), None, "{version}");
    }
    assert_eq!(f.notice(1001), None);
    fs::write(f.state.join("update-check.json"), "{").unwrap();
    assert_eq!(f.notice(1001), None);
    fs::remove_file(f.state.join("update-check.json")).unwrap();
    assert_eq!(f.notice(1001), None);
    // The next minor release is newer than this build, whatever its version.
    f.seed(&format!(
        "{}.{}.0",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR").parse::<u64>().unwrap() + 1
    ));
    assert!(f.notice(1001).is_some());
    f.seed("9.10.0-exp.2");
    assert!(
        f.notice(1002).unwrap()["systemMessage"]
            .as_str()
            .unwrap()
            .contains("9.10.0-exp.2")
    );
}

#[test]
fn missing_versions_and_opted_out_caches_are_silent() {
    let f = Fixture::new();
    if update_profile::isolate(&f.root, &f.home) {
        return;
    }
    let original = f.seed("9.0.0");
    for remote_version in [Value::Null, json!(12), json!("")] {
        let mut cache = original.clone();
        cache["remote_version"] = remote_version;
        f.write(&cache);
        assert_eq!(f.notice(1000), None);
    }
    f.write(&original);
    for setting in [
        "{\"check_for_updates\":false}",
        "{",
        "{\"check_for_update\":false}",
        "{\"check_for_updates\":\"false\"}",
    ] {
        f.settings(setting);
        assert_eq!(f.notice(1000), None);
    }
    f.settings("{\"check_for_updates\":true}");
    assert!(f.notice(1000).is_some());
}

#[test]
fn rebuilt_sessions_do_not_claim_the_notice_and_existing_banner_is_combined() {
    let f = Fixture::new();
    if update_profile::isolate(&f.root, &f.home) {
        return;
    }
    f.seed("9.0.0");
    let banner = json!({"systemMessage":"existing banner", "hookSpecificOutput":{"additionalContext":"unchanged"}});
    for source in ["clear", "compact"] {
        let input = json!({"hook_event_name":"SessionStart","source":source});
        assert_eq!(
            namedrop::update_check::session_notice(
                &input.to_string(),
                &f.state,
                1000,
                Some(banner.clone())
            ),
            Some(banner.clone())
        );
        assert!(!f.state.join("update-notice.json").exists());
    }
    let output = namedrop::update_check::session_notice(
        r#"{"hook_event_name":"SessionStart","source":"resume"}"#,
        &f.state,
        1000,
        Some(banner.clone()),
    )
    .unwrap();
    assert!(
        output["systemMessage"]
            .as_str()
            .unwrap()
            .starts_with("existing banner\nNamedrop 9.0.0")
    );
    assert_eq!(output["hookSpecificOutput"], banner["hookSpecificOutput"]);
}

fn assert_no_update(stdout: &[u8]) {
    match namedrop::test_expected_server_notice() {
        Some(notice) => assert_eq!(serde_json::from_slice::<Value>(stdout).unwrap(), notice),
        None => assert!(stdout.is_empty()),
    }
}

#[test]
fn real_session_start_cli_reads_cache_without_herdr_or_network() {
    let f = Fixture::new();
    f.seed("9.0.0");
    let run = |event: &str| {
        let mut child = f
            .command(&[
                "hook",
                "session-start",
                "--state-directory",
                f.state.to_str().unwrap(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(event.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let first = run(r#"{"hook_event_name":"SessionStart","source":"startup"}"#);
    assert!(first.status.success(), "{first:?}");
    let value: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert!(value["systemMessage"].as_str().unwrap().contains("9.0.0"));
    assert_eq!(
        value.get("hookSpecificOutput"),
        namedrop::test_expected_server_notice()
            .as_ref()
            .and_then(|v| v.get("hookSpecificOutput"))
    );
    let second = run(r#"{"hook_event_name":"SessionStart","source":"startup"}"#);
    assert!(second.status.success(), "{second:?}");
    assert_no_update(&second.stdout);
}

#[test]
fn update_settings_follow_the_subprocess_xdg_and_home_environment() {
    let f = Fixture::new();
    f.seed("9.0.0");
    let config = f.root.join("custom-config");
    let settings = config.join("herdr/plugins/config/namedrop/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let run = |xdg: &std::path::Path| {
        let mut child = f
            .command(&[
                "hook",
                "session-start",
                "--state-directory",
                f.state.to_str().unwrap(),
            ])
            .env("XDG_CONFIG_HOME", xdg)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(br#"{"hook_event_name":"SessionStart","source":"startup"}"#)
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        output.stdout
    };
    f.settings("{\"check_for_updates\":true}");
    fs::write(&settings, "{\"check_for_updates\":false}").unwrap();
    assert_no_update(&run(&config));
    f.settings("{\"check_for_updates\":false}");
    fs::write(&settings, "{\"check_for_updates\":true}").unwrap();
    let enabled: Value = serde_json::from_slice(&run(&config)).unwrap();
    assert!(enabled["systemMessage"].as_str().unwrap().contains("9.0.0"));
    fs::remove_file(f.state.join("update-notice.json")).unwrap();
    assert_no_update(&run(std::path::Path::new("relative-config")));
}

#[test]
fn standalone_owner_selects_its_home_settings_and_download_notice() {
    let f = Fixture::new();
    if update_profile::isolate(&f.root, &f.home) {
        return;
    }
    f.seed("9.10.0");
    fs::create_dir_all(f.state.join("runtime")).unwrap();
    fs::write(f.state.join("runtime/owner"), "standalone\n").unwrap();
    f.settings("{\"check_for_updates\":false}");
    let settings = f.home.join(".config/namedrop/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(&settings, "{\"check_for_updates\":true}").unwrap();
    assert_eq!(
        f.notice(1000).unwrap()["systemMessage"],
        format!(
            "Namedrop 9.10.0 is available (you have {}). Update: download Namedrop 9.10.0 and run {}",
            env!("CARGO_PKG_VERSION"),
            if cfg!(windows) {
                "python scripts/update_windows.py --dest $PWD"
            } else {
                "sh scripts/install.sh"
            },
        )
    );
    fs::remove_file(f.state.join("update-notice.json")).unwrap();
    f.settings("{\"check_for_updates\":true}");
    fs::write(&settings, "{\"check_for_updates\":false}").unwrap();
    assert_eq!(f.notice(1001), None);
    fs::write(f.state.join("runtime/owner"), "herdr\n").unwrap();
    assert!(
        f.notice(1002).unwrap()["systemMessage"]
            .as_str()
            .unwrap()
            .ends_with(if cfg!(windows) {
                "Update: herdr plugin action invoke update-windows --plugin namedrop"
            } else {
                "Update: herdr plugin action invoke update --plugin namedrop"
            })
    );
}

/// The U10 review's F5: only `standalone` picks the standalone settings and
/// text. Any other owner, an invalid or unreadable one included, keeps
/// Herdr's settings file and notice, as every state did before owners.
#[test]
fn an_owner_other_than_standalone_keeps_herdrs_settings_and_notice() {
    let f = Fixture::new();
    if update_profile::isolate(&f.root, &f.home) {
        return;
    }
    f.seed("9.10.0");
    let owner = f.state.join("runtime/owner");
    fs::create_dir_all(owner.parent().unwrap()).unwrap();
    let standalone = f.home.join(".config/namedrop/settings.json");
    fs::create_dir_all(standalone.parent().unwrap()).unwrap();
    fs::write(&standalone, "{\"check_for_updates\":false}").unwrap();
    let herdr = format!(
        "Namedrop 9.10.0 is available (you have {}). Update: {}",
        env!("CARGO_PKG_VERSION"),
        if cfg!(windows) {
            "herdr plugin action invoke update-windows --plugin namedrop"
        } else {
            "herdr plugin action invoke update --plugin namedrop"
        },
    );
    let mut now = 1000;
    for (label, contents) in [
        ("Herdr", Some(&b"Herdr\n"[..])),
        ("empty", Some(&b""[..])),
        ("standalone-ish", Some(&b"standalone-ish\n"[..])),
        ("not UTF-8", Some(&b"\xffstandalone"[..])),
        ("a directory", None),
        ("herdr", Some(&b"herdr\n"[..])),
    ] {
        let _ = fs::remove_file(&owner);
        let _ = fs::remove_dir(&owner);
        match contents {
            Some(contents) => fs::write(&owner, contents).unwrap(),
            None => fs::create_dir(&owner).unwrap(),
        }
        let _ = fs::remove_file(f.state.join("update-notice.json"));
        f.settings("{\"check_for_updates\":true}");
        now += DAY_MS;
        assert_eq!(
            f.notice(now).map(|notice| notice["systemMessage"].clone()),
            Some(Value::from(herdr.clone())),
            "{label}"
        );
        let _ = fs::remove_file(f.state.join("update-notice.json"));
        f.settings("{\"check_for_updates\":false}");
        now += DAY_MS;
        assert_eq!(f.notice(now), None, "{label}: Herdr's opt-out was not read");
    }
}

#[test]
#[cfg_attr(windows, ignore = "its Python fixture uses Unix-only modules or paths")]
fn standalone_tag_check_reaches_the_real_session_hook() {
    let f = Fixture::new();
    let runtime = f.state.join("runtime");
    fs::create_dir_all(&runtime).unwrap();
    fs::write(runtime.join("owner"), "standalone\n").unwrap();
    fs::write(
        runtime.join("source.json"),
        r#"{"version":"1.7.9","kind":"archive","origin":"/tmp/archive"}"#,
    )
    .unwrap();
    let tools = f.root.join("tools");
    fs::create_dir(&tools).unwrap();
    executable::write_executable(
        tools.join("git"),
        format!(
            "#!/bin/sh\nprintf '%s\\n' '{}\trefs/tags/v9.10.0'\n",
            "b".repeat(40)
        ),
    );
    let checked = crate::binary::command("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/scripts/check-update.py"
        ))
        .arg(&f.state)
        .arg(f.home.join(".config/namedrop/settings.json"))
        .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
        .env("HERDR_BIN_PATH", f.root.join("missing-herdr"))
        .output()
        .unwrap();
    assert!(checked.status.success(), "{checked:?}");
    let cache: Value =
        serde_json::from_slice(&fs::read(f.state.join("update-check.json")).unwrap()).unwrap();
    assert_eq!(cache["remote_version"], "9.10.0", "{cache}");
    let mut child = f
        .command(&[
            "hook",
            "session-start",
            "--state-directory",
            f.state.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"hook_event_name":"SessionStart","source":"startup"}"#)
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let notice: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        notice["systemMessage"],
        format!(
            "Namedrop 9.10.0 is available (you have {}). Update: download Namedrop 9.10.0 and run {}",
            env!("CARGO_PKG_VERSION"),
            if cfg!(windows) {
                "python scripts/update_windows.py --dest $PWD"
            } else {
                "sh scripts/install.sh"
            },
        )
    );
}

#[test]
#[cfg_attr(windows, ignore = "not yet ported to Windows")]
fn only_background_triggers_launch_the_worker_and_events_do_not_wait_for_it() {
    use std::time::{Duration, Instant};
    let f = Fixture::new();
    let bin = f.root.join("bin");
    fs::create_dir(&bin).unwrap();
    let marker = f.root.join("started");
    let release = f.root.join("release");
    let done = f.root.join("done");
    let python = bin.join("python3");
    executable::write_executable(
        &python,
        format!(
            "#!/bin/sh\n: > '{}'\nwhile [ ! -f '{}' ]; do sleep 0.01; done\n: > '{}'\n",
            marker.display(),
            release.display(),
            done.display()
        ),
    );
    let path = std::env::join_paths(
        std::iter::once(bin.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    for args in [
        vec!["doctor"],
        vec!["address", "list"],
        vec![
            "hook",
            "session-start",
            "--state-directory",
            f.state.to_str().unwrap(),
        ],
        vec![
            "hook",
            "user-prompt-submit",
            "--state-directory",
            f.state.to_str().unwrap(),
        ],
    ] {
        f.command(&args).env("PATH", &path).output().unwrap();
        assert!(
            !marker.exists(),
            "interactive command launched update worker: {args:?}"
        );
    }
    for args in [
        ["reconcile"].as_slice(),
        ["event", "pane-lifecycle"].as_slice(),
    ] {
        fs::remove_file(&marker).ok();
        fs::remove_file(&release).ok();
        fs::remove_file(&done).ok();
        let mut cli = f
            .command(args)
            .env("PATH", &path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let exited = loop {
            if cli.try_wait().unwrap().is_some() {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        fs::write(&release, "").unwrap();
        if !exited {
            cli.kill().unwrap();
            cli.wait().unwrap();
        }
        assert!(exited, "pane handling waited for the worker");
        while !done.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            marker.exists() && done.exists(),
            "background trigger did not launch worker: {args:?}"
        );
    }
    fs::remove_file(marker.clone()).unwrap();
    f.settings("{\"check_for_updates\":false}");
    f.command(&["reconcile"])
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(!marker.exists(), "opt-out launched a worker");
}

/// The U10 review's F1: nothing on Rex runs `reconcile` or a lifecycle
/// event, so a standalone install's bridge starts the check when it connects
/// to its server. A bridge on a Herdr-owned, unowned, or invalidly owned
/// state never does, nor one whose settings opt out or whose check ran today.
#[test]
#[cfg_attr(windows, ignore = "its Python fixture uses Unix-only modules or paths")]
fn only_a_standalone_states_rex_bridge_starts_the_update_check() {
    let output = crate::binary::command("python3")
        .args([
            "-I",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/update_bridge.py"),
            crate::binary::namedrop_path(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn both_wrappers_forward_only_composed_notices_and_reject_hostile_versions() {
    let f = Fixture::new();
    let executable = f.root.join("hook-result");
    let update_for = |available: &str, installed: &str| {
        format!(
            "Namedrop {available} is available (you have {installed}). Update: {command}",
            command = if cfg!(windows) {
                "herdr plugin action invoke update-windows --plugin namedrop"
            } else {
                "herdr plugin action invoke update --plugin namedrop"
            }
        )
    };
    let update = |version: &str| update_for(version, env!("CARGO_PKG_VERSION"));
    for runtime in [AgentRuntime::ClaudeCode, AgentRuntime::Codex] {
        let package = install_integration_package(&f.home, runtime, &executable, &f.state).unwrap();
        for (value, forward) in [
            (json!({"systemMessage":update("9.10.0")}), true),
            (json!({"systemMessage":update_for("9.10.0", "1.3.1")}), true),
            (
                json!({"systemMessage":update_for("1.5.0-exp.2", "1.5.0-exp.1")}),
                true,
            ),
            (
                json!({"systemMessage":update_for("1.5.0", "1.5.0-exp.1")}),
                true,
            ),
            (
                json!({"systemMessage":update_for("9.0.0-exp.0", "1.3.1")}),
                true,
            ),
            (
                json!({"systemMessage":update_for("9.10.0", "1.3.0\nmalice")}),
                false,
            ),
            (
                json!({"systemMessage":update_for("9.10.0", "1.3.0\"")}),
                false,
            ),
            (
                json!({"systemMessage":update_for("9.10.0", "\u{1b}[31m1.3.0")}),
                false,
            ),
            (
                json!({"systemMessage":update_for("9.10.0", &"9".repeat(10_000))}),
                false,
            ),
            (
                json!({"systemMessage":update_for("9.10.0", "01.3.0")}),
                false,
            ),
            (
                json!({"systemMessage":update_for("9.10.0", "1.3.0.")}),
                false,
            ),
            (
                json!({"hookSpecificOutput":{"additionalContext":"Namedrop selection policy. Existing policy.","hookEventName":"SessionStart"},"systemMessage":update("9.10.0")}),
                true,
            ),
            (
                json!({"hookSpecificOutput":{"additionalContext":"unrelated context","hookEventName":"SessionStart"},"systemMessage":update("9.10.0")}),
                false,
            ),
            (json!({"systemMessage":"unrelated message"}), false),
            (json!({"systemMessage":update("9.0.0\nmalice")}), false),
            (json!({"systemMessage":update("9.0.0\"")}), false),
            (json!({"systemMessage":update("\u{1b}[31m9.0.0")}), false),
            (json!({"systemMessage":update(&"9".repeat(10_000))}), false),
            (json!({"systemMessage":update("01.2.3")}), false),
            (
                json!({"systemMessage":update("18446744073709551615.0.0")}),
                true,
            ),
            (
                json!({"systemMessage":update("9.0.0-exp.18446744073709551615")}),
                true,
            ),
            (json!({"systemMessage":update("9.0.0.")}), false),
            (json!({"systemMessage":update("9.0.0-exp.01")}), false),
            (json!({"systemMessage":update("9.0.0-exp.")}), false),
            (json!({"systemMessage":update("9.0.0-exp.1.extra")}), false),
            (json!({"systemMessage":update("9.0.0-exp.$(id)")}), false),
            (
                json!({"systemMessage":update("9.0.0-exp.18446744073709551616")}),
                false,
            ),
            (
                json!({"systemMessage":update("18446744073709551616.0.0")}),
                false,
            ),
            (
                json!({"systemMessage":update("9.0.0"),"unexpected":"payload"}),
                false,
            ),
        ] {
            let text = value.to_string();
            executable::write_stdout_executable(&executable, &text);
            let output =
                crate::binary::hook_command(crate::binary::hook_script(&package, "session-start"))
                    .output()
                    .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                if forward { text.clone() } else { String::new() },
                "{runtime:?}: {text}"
            );
        }
    }
}

#[test]
fn both_wrappers_forward_only_the_exact_standalone_notice() {
    let f = Fixture::new();
    let executable = f.root.join("hook-result");
    let installer = if cfg!(windows) {
        "python scripts/update_windows.py --dest $PWD"
    } else {
        "sh scripts/install.sh"
    };
    let message = &*format!(
        "Namedrop 9.10.0-exp.2 is available (you have 1.7.9). Update: download Namedrop 9.10.0-exp.2 and run {installer}"
    );
    for runtime in [AgentRuntime::ClaudeCode, AgentRuntime::Codex] {
        let package = install_integration_package(&f.home, runtime, &executable, &f.state).unwrap();
        let mut cases = vec![
            (json!({"systemMessage":message}), true),
            (
                json!({"hookSpecificOutput":{"additionalContext":"Namedrop selection policy. Existing policy.","hookEventName":"SessionStart"},"systemMessage":message}),
                true,
            ),
            (
                json!({"hookSpecificOutput":{"additionalContext":"unrelated context","hookEventName":"SessionStart"},"systemMessage":message}),
                false,
            ),
            (
                json!({"systemMessage":message,"unexpected":"payload"}),
                false,
            ),
            // The U10 review's F3: text ahead of the version in the download
            // segment, and a key after it that ends in the expected tail.
            (
                json!({"systemMessage":message.strip_suffix(&format!(" and run {installer}")).unwrap(),
                       "x":format!("INJECT Namedrop 9.10.0-exp.2 and run {installer}")}),
                false,
            ),
        ];
        for changed in [
            message.replace(
                "download Namedrop 9.10.0-exp.2",
                "download Namedrop rm -rf ~ ; Namedrop 9.10.0-exp.2",
            ),
            message.replace(
                "download Namedrop 9.10.0-exp.2",
                "download Namedrop 9.10.0-exp.2 is available (you have 1.7.9). Update: download Namedrop 9.10.0-exp.2",
            ),
            message.replace(
                "download Namedrop 9.10.0-exp.2",
                "download Namedrop 9.10.0-exp.3",
            ),
            message.replace(installer, "sh scripts/other.sh"),
            message.replace("download Namedrop 9.10.0-exp.2", "download Namedrop "),
            message.replace("9.10.0-exp.2", "09.10.0-exp.2"),
            message.replace("9.10.0-exp.2", "9.10.0-exp.01"),
            message.replace("9.10.0-exp.2", "9.10.0-exp.18446744073709551616"),
            message.replace("1.7.9", "1.7.9\nmalice"),
            format!("{message} "),
            format!("{message}; echo malice"),
        ] {
            cases.push((json!({"systemMessage":changed}), false));
        }
        for (value, forward) in cases {
            let text = value.to_string();
            executable::write_stdout_executable(&executable, &text);
            let output =
                crate::binary::hook_command(crate::binary::hook_script(&package, "session-start"))
                    .output()
                    .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                if forward { text.clone() } else { String::new() },
                "{runtime:?}: {text}"
            );
        }
    }
}

#[test]
fn installed_session_start_wrappers_are_release_independent() {
    let f = Fixture::new();
    for runtime in [AgentRuntime::ClaudeCode, AgentRuntime::Codex] {
        let package =
            install_integration_package(&f.home, runtime, &f.root.join("namedrop"), &f.state)
                .unwrap();
        let wrapper =
            fs::read_to_string(crate::binary::hook_script(&package, "session-start")).unwrap();
        assert!(
            !wrapper.contains(env!("CARGO_PKG_VERSION")),
            "{runtime:?} embeds the package version"
        );
    }
}
