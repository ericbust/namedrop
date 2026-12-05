#[path = "support/binary.rs"]
mod binary;

#[test]
fn unbuilt_hc_commands_exit_unavailable_without_touching_hosts() {
    let root = std::env::temp_dir().join(format!("nd-hc-cli-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("core.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    for command in ["bridge", "ensure", "install"] {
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
        assert_eq!(output.stderr, b"not built yet\n");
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
fn hc_popup_action_targets_a_terminal_but_refuses_before_effects() {
    use std::io::{BufRead, BufReader, Write};
    for changed_core in [false, true] {
        let root =
            std::env::temp_dir().join(format!("nd-hc-popup-{}-{changed_core}", std::process::id()));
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
                        let core = if changed_core && methods.len() == 2 {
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
        if changed_core {
            command.args(["--endpoint", &format!("hc:{}", socket.display())]);
        }
        let output = command
            .env_clear()
            .env("HOME", &root)
            .env("PATH", "/usr/bin:/bin")
            .env("NAMEDROP_STATE_DIR", root.join("state"))
            .env("HC_SOCKET", &socket)
            .args(["--space", "sp1", "hc", "action", "name", "--terminal", "t7"])
            .output()
            .unwrap();
        server.join().unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let expected = if changed_core {
            "Herdr app core changed while resolving the action target\n"
        } else {
            "Herdr app popups are not built yet\n"
        };
        assert_eq!(String::from_utf8(output.stderr).unwrap(), expected);
        assert!(output.stdout.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
}
