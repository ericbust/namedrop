#[path = "support/binary.rs"]
mod binary;
#[path = "support/executable.rs"]
mod executable;

#[test]
fn hc_action_refusal_on_other_homes_is_host_neutral() {
    for endpoint in ["rex:/tmp/unused-rex.sock", "/tmp/unused-herdr.sock"] {
        for terminal in [false, true] {
            let mut command = binary::namedrop();
            command
                .env_clear()
                .args(["--endpoint", endpoint, "hc", "action", "name"]);
            if terminal {
                command.args(["--terminal", "t7"]);
            }
            let output = command.output().unwrap();
            assert!(!output.status.success());
            assert!(output.stdout.is_empty());
            let error = String::from_utf8(output.stderr).unwrap();
            assert!(
                error.contains("This action requires an hc: endpoint"),
                "{error}"
            );
            assert!(!error.contains("Herdr"), "{error}");
        }
    }
}

#[test]
fn hc_identity_reads_bound_a_silent_core_and_honor_the_timeout_override() {
    use std::io::{BufRead, BufReader, Read};
    use std::time::{Duration, Instant};
    for timeout in [None, Some("40")] {
        let root =
            std::env::temp_dir().join(format!("nd-hc-timeout-{}-{timeout:?}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("core.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut request)
                .unwrap();
            assert!(request.contains("server.status"));
            let start = Instant::now();
            let closed = stream.read(&mut [0]);
            (closed, start.elapsed())
        });
        let mut command = binary::namedrop();
        command
            .env_clear()
            .env("HOME", &root)
            .env("HC_SOCKET", &socket)
            .args([
                "--endpoint",
                "hc:fixture",
                "hc",
                "action",
                "name",
                "--terminal",
                "t7",
            ]);
        if let Some(timeout) = timeout {
            command.env("NAMEDROP_HC_TIMEOUT_MS", timeout);
        }
        let output = command.output().unwrap();
        let (closed, elapsed) = server.join().unwrap();
        assert!(matches!(closed, Ok(0)), "{closed:?}, {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("timed out"),
            "{output:?}"
        );
        let bound = if timeout.is_some() {
            Duration::from_millis(200)
        } else {
            Duration::from_secs(1)
        };
        assert!(elapsed < bound, "{elapsed:?} exceeded {bound:?}");
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn hc_identity_shares_one_deadline_between_both_reads() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::time::{Duration, Instant};
    let root = std::env::temp_dir().join(format!("nd-hc-deadline-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("core.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (finished, completion) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let mut started = None;
        'reads: for method in ["server.status", "terminal.get"] {
            let until = std::time::Instant::now() + Duration::from_secs(3);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if completion.try_recv().is_ok() {
                            break 'reads;
                        }
                        assert!(
                            std::time::Instant::now() < until,
                            "{method} never connected"
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            let mut line = String::new();
            let read = stream
                .set_nonblocking(false)
                .and_then(|()| stream.set_read_timeout(Some(Duration::from_secs(2))))
                .and_then(|()| stream.try_clone())
                .and_then(|stream| BufReader::new(stream).read_line(&mut line));
            match read {
                Ok(_) => {}
                Err(_) if method == "terminal.get" => break 'reads,
                Err(error) => panic!("{error}"),
            }
            if !line.ends_with('\n') {
                assert_eq!(method, "terminal.get", "{line:?}");
                break;
            }
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], method);
            if method == "server.status" {
                started = Some(Instant::now());
                std::thread::sleep(Duration::from_millis(250));
                let response = serde_json::json!({"jsonrpc":"2.0","id":request["id"],
                    "result":{"core":{"id":"fixture"},"pid":std::process::id()}});
                let _ = writeln!(stream, "{response}");
            }
            // A silent terminal.get would consume another full budget if reset.
            // Keep the status peer alive until the client checks locality.
            let _ = stream.read(&mut [0]);
        }
        started.expect("server.status never arrived")
    });
    let process_start = Instant::now();
    let output = binary::namedrop()
        .env_clear()
        .env("HOME", &root)
        .env("HC_SOCKET", &socket)
        .env("NAMEDROP_HC_TIMEOUT_MS", "400")
        .args([
            "--endpoint",
            "hc:fixture",
            "hc",
            "action",
            "name",
            "--terminal",
            "t7",
        ])
        .output()
        .unwrap();
    let process_elapsed = process_start.elapsed();
    let ended = Instant::now();
    let _ = finished.send(());
    let started = server.join().unwrap();
    // Exclude process startup, which runs before the identity deadline exists.
    let elapsed = ended.duration_since(started);
    assert!(
        elapsed < Duration::from_millis(600),
        "identity took {elapsed:?} (process took {process_elapsed:?}); the reads must share 400 ms"
    );
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("timed out"),
        "{output:?}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn hc_bridge_commands_require_an_explicit_endpoint_without_touching_hosts() {
    let root = std::env::temp_dir().join(format!("nd-hc-cli-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("core.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    for command in ["bridge", "ensure"] {
        let output = binary::namedrop()
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &root)
            .env("HC_TERMINAL_ID", "t7")
            .env("HC_TERMINAL_SOCKET", &socket)
            .args(["hc", command])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(69), "{output:?}");
        assert_eq!(
            output.stderr,
            b"namedrop hc bridge needs an hc: --endpoint and a state directory\n"
        );
        assert!(output.stdout.is_empty());
    }
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
    std::fs::remove_file(socket).unwrap();
    assert!(std::fs::read_dir(&root).unwrap().next().is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn hc_action_help_accepts_terminal_and_location_flags() {
    let output = binary::namedrop()
        .env_clear()
        .args([
            "--endpoint",
            "hc:core",
            "--space",
            "sp1",
            "hc",
            "action",
            "name",
            "--terminal",
            "t7",
            "--help",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("--terminal <TERMINAL>"), "{help}");
    assert!(help.contains("--endpoint <ENDPOINT>"), "{help}");
}

#[test]
fn hc_popup_action_rejects_a_changed_core_before_effects() {
    use std::io::{BufRead, BufReader, Write};
    let root = std::env::temp_dir().join(format!("nd-hc-popup-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("core.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut methods = Vec::new();
        for _ in 0..3 {
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < until, "action never connected");
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut request)
                .unwrap();
            let request: serde_json::Value = serde_json::from_str(&request).unwrap();
            assert!(request["params"].get("caller").is_none());
            let method = request["method"].as_str().unwrap();
            let result = match method {
                "server.status" => {
                    let core = if methods.len() == 2 {
                        "replacement"
                    } else {
                        "fixture"
                    };
                    serde_json::json!({"core":{"id":core},"pid":std::process::id()})
                }
                "terminal.get" => {
                    assert_eq!(request["params"]["terminal"], "t7");
                    serde_json::json!({"address":"t7","state":"live","labels":{"herdr.space":"sp1"},
                    "cwd":"/work","created_ms":1,"pid":std::process::id(),"rows":24})
                }
                _ => panic!("unexpected effect request {method}"),
            };
            methods.push(method.to_owned());
            let response =
                serde_json::json!({"jsonrpc":"2.0", "id":request["id"], "result":result});
            writeln!(stream, "{response}").unwrap();
            let mut next = String::new();
            assert_eq!(BufReader::new(stream).read_line(&mut next).unwrap(), 0);
        }
        assert_eq!(methods, ["server.status", "terminal.get", "server.status"]);
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
        );
    });
    let mut command = binary::namedrop();
    command.args(["--endpoint", &format!("hc:{}", socket.display())]);
    let output = command
        .env_clear()
        .env("HOME", &root)
        .env("PATH", "/usr/bin:/bin")
        .env("NAMEDROP_STATE_DIR", root.join("state"))
        .env("HC_TERMINAL_SOCKET", &socket)
        .env("HC_SOCKET", "/nonexistent/configured-core.sock")
        .args(["--space", "sp1", "hc", "action", "name", "--terminal", "t7"])
        .output()
        .unwrap();
    server.join().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let expected = "Herdr app core changed while resolving the action target\n";
    assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
    assert!(output.stdout.is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn hc_roster_rejects_remote_terminals_before_connecting() {
    let output = binary::namedrop()
        .env_clear()
        .args(["hc", "roster", "--terminal", "m/t7"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["operation"], "address.list");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("local Herdr app terminal"),
        "{result}"
    );
}

#[test]
fn hc_roster_missing_core_does_not_start_one() {
    let root = std::env::temp_dir().join(format!("nd-hc-roster-missing-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let output = binary::namedrop()
        .env_clear()
        .env("HOME", &root)
        .env("HC_SOCKET", root.join("missing.sock"))
        .env("PATH", "/nonexistent")
        .args(["hc", "roster", "--terminal", "t7"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["operation"], "address.list");
    assert!(
        result["error"]["code"] == "operation_failed"
            && result["error"]["message"]
                .as_str()
                .unwrap()
                .contains("No such file or directory"),
        "{result}"
    );
    assert!(std::fs::read_dir(&root).unwrap().next().is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn hc_roster_matches_explicit_address_list_json() {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;
    let root = std::env::temp_dir().join(format!("nd-hc-roster-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("core.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let server = std::thread::spawn(move || {
        while !stopped.load(Ordering::Relaxed) {
            let (mut stream, _) = match listener.accept() {
                Ok(peer) => peer,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(error) => panic!("{error}"),
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut line = String::new();
            if BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap()
                == 0
            {
                continue;
            }
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert!(request["params"].get("caller").is_none());
            let result = match request["method"].as_str().unwrap() {
                "server.status" => {
                    serde_json::json!({"core":{"id":"fixture"},"pid":std::process::id()})
                }
                "terminal.get" => {
                    assert_eq!(request["params"]["terminal"], "t7");
                    serde_json::json!({"address":"t7","state":"live","labels":{"herdr.space":"sp1"},"cwd":"/work","created_ms":1,"pid":std::process::id(),"rows":24})
                }
                "terminal.list" => {
                    serde_json::json!({"terminals":[{"address":"t7","state":"live","labels":{"herdr.space":"sp1","herdr.tab":"tb1"},"cwd":"/work","created_ms":1,"pid":std::process::id(),"rows":24}]})
                }
                "doc.get" => serde_json::json!({"value":null,"version":0}),
                method => panic!("unexpected method {method}"),
            };
            writeln!(
                stream,
                "{}",
                serde_json::json!({"jsonrpc":"2.0","id":request["id"],"result":result})
            )
            .unwrap();
            let mut next = String::new();
            assert_eq!(BufReader::new(stream).read_line(&mut next).unwrap(), 0);
        }
    });
    let run = |args: &[&str]| {
        binary::namedrop()
            .env_clear()
            .env("HOME", &root)
            .env("PATH", "/usr/bin:/bin")
            .env("HC_SOCKET", &socket)
            .env("NAMEDROP_STATE_DIR", root.join("state"))
            .args(args)
            .output()
            .unwrap()
    };
    namedrop::StateStore::open(root.join("state"))
        .unwrap()
        .transaction(|tx| {
            tx.activate_worktree(
                &namedrop::StateNamespace::for_space("hc:fixture", "sp1"),
                &namedrop::MutationAttribution::new(namedrop::ActorKind::Human, "test", 1),
            )
        })
        .unwrap();
    let expected = run(&[
        "--json",
        "--endpoint",
        "hc:fixture",
        "--space",
        "sp1",
        "--pane",
        "t7",
        "address",
        "list",
    ]);
    let actual = run(&["hc", "roster", "--terminal", "t7"]);
    stop.store(true, Ordering::Relaxed);
    server.join().unwrap();
    assert!(expected.status.success(), "{expected:?}");
    assert_eq!(actual.status.code(), expected.status.code(), "{actual:?}");
    assert_eq!(actual.stdout, expected.stdout);
    assert_eq!(actual.stderr, expected.stderr);
    std::fs::remove_dir_all(root).unwrap();
}

fn doctor_command(root: &std::path::Path) -> std::process::Command {
    let mut command = binary::namedrop();
    command
        .env_clear()
        .env("HOME", root)
        .env("HC_SOCKET", root.join("core.sock"))
        .env("NAMEDROP_STATE_DIR", root.join("state"))
        .args(["--json", "--endpoint", "hc:expected", "doctor"]);
    command
}

fn doctor_root(name: &str) -> std::path::PathBuf {
    let root = std::path::PathBuf::from(format!("/tmp/nd-doc-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn hc_doctor_reports_core_mismatch_in_an_unavailable_report() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::{Duration, Instant};
    let root = doctor_root("mismatch");
    let listener = std::os::unix::net::UnixListener::bind(root.join("core.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let server_stop = stop.clone();
    let server = std::thread::spawn(move || {
        loop {
            let until = Instant::now() + Duration::from_secs(5);
            let (mut stream, _) = loop {
                if server_stop.load(Ordering::Relaxed) {
                    return;
                }
                match listener.accept() {
                    Ok(stream) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < until, "Doctor did not connect");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "server.status");
            let reply = serde_json::json!({"jsonrpc":"2.0", "id":request["id"], "result":{"core":{"id":"another-core"}, "pid":std::process::id(), "version":"0.1.23"}});
            writeln!(stream, "{reply}").unwrap();
            assert_eq!(stream.read(&mut [0]).unwrap(), 0);
        }
    });
    let output = doctor_command(&root).output().unwrap();
    stop.store(true, Ordering::Relaxed);
    server.join().unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["status"], "ok", "{result}");
    assert_eq!(result["data"]["status"], "unavailable");
    let issues = result["data"]["issues"].as_array().unwrap();
    assert!(issues.iter().any(|issue| issue["code"] == "ND-INSPECT-001"));
    assert!(
        issues
            .iter()
            .any(|issue| issue["code"] == "ND-HC-006" && issue["severity"] == "notice")
    );
    assert!(
        issues
            .iter()
            .any(|issue| issue["code"] == "ND-HC-001" && issue["severity"] == "info")
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn hc_doctor_missing_core_never_executes_cli_and_preserves_rejections() {
    let root = doctor_root("missing");
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let marker = root.join("executed");
    for name in ["hc", "herdr-app"] {
        let path = bin.join(name);
        executable::write_executable(
            &path,
            format!("#!/bin/sh\n/bin/touch '{}'\nexit 1\n", marker.display()),
        );
    }
    let run = |extra: &[&str]| {
        doctor_command(&root)
            .env("PATH", &bin)
            .args(extra)
            .output()
            .unwrap()
    };
    let output = run(&[]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["status"], "ok", "{result}");
    assert_eq!(result["data"]["status"], "unavailable");
    assert!(
        result["data"]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["code"] == "ND-HC-001" && issue["severity"] == "notice")
    );
    assert!(!marker.exists());
    let no_state = binary::namedrop()
        .env_clear()
        .args(["--json", "--endpoint", "hc:expected", "doctor"])
        .output()
        .unwrap();
    assert_eq!(no_state.status.code(), Some(2));
    let result: serde_json::Value = serde_json::from_slice(&no_state.stdout).unwrap();
    assert_eq!(result["status"], "rejected");
    assert!(result.get("data").is_none());
    let invalid = run(&["--input-json", "{\"unexpected\":true}"]);
    assert_eq!(invalid.status.code(), Some(64));
    let result: serde_json::Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert_eq!(result["error"]["code"], "invalid_request");
    std::fs::create_dir_all(root.join("state/runtime")).unwrap();
    std::fs::write(
        root.join("state/runtime/retired.json"),
        r#"{"reason":"removed","successor":null,"at":"now"}"#,
    )
    .unwrap();
    let retired = run(&[]);
    assert!(!retired.status.success());
    assert!(!String::from_utf8_lossy(&retired.stdout).contains("ND-HC-001"));
    assert!(!marker.exists());
    std::fs::remove_dir_all(root).unwrap();
}
