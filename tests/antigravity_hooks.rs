#[path = "support/binary.rs"]
mod binary;
#[path = "support/executable.rs"]
mod executable;

use serde_json::{Value, json};
use std::{fs, io::Write, process::Stdio};

#[test]
fn antigravity_later_invocations_and_subagents_exit_before_any_state_write() {
    let root = binary::scratch_home();
    let _ = fs::remove_dir_all(&root);
    let state = root.join("state");
    let pre: Value = serde_json::from_str(include_str!(
        "../experimental/agy/fixtures/hook-PreInvocation.json"
    ))
    .unwrap();
    let start: Value = serde_json::from_str(include_str!(
        "../experimental/agy/fixtures/hook-SessionStart.json"
    ))
    .unwrap();
    let stop: Value =
        serde_json::from_str(include_str!("../experimental/agy/fixtures/hook-Stop.json")).unwrap();
    let mut cases = Vec::new();
    let mut later = pre.clone();
    later["invocationNum"] = json!(1);
    cases.push(("user-prompt-submit", later));
    for (command, mut payload) in [
        ("session-start", start),
        ("user-prompt-submit", pre),
        ("stop", stop),
    ] {
        payload["conversationId"] = json!("child-conversation");
        cases.push((command, payload));
    }
    for (command, payload) in cases {
        let mut child = binary::namedrop()
            .env("NAMEDROP_HOOK_RUNTIME", "antigravity")
            .args(["hook", command, "--state-directory"])
            .arg(&state)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"{}");
        assert!(!state.exists(), "{command} wrote state on a skipped event");
    }
}

#[test]
fn antigravity_rollback_note_names_the_incompatible_persisted_values() {
    let operations = include_str!("../docs/operations.md");
    let note = operations
        .split("Experimental Antigravity support")
        .nth(1)
        .unwrap()
        .split("## Deactivate")
        .next()
        .unwrap();
    for required in [
        "`antigravity` registration rows",
        "object-valued turn claims",
        "1.14.x",
        "restore a backup from before the experiment",
    ] {
        assert!(note.contains(required), "{required}");
    }
}

#[test]
fn antigravity_gate_rejects_before_home_or_state_resolution() {
    let root = binary::scratch_home();
    let _ = fs::remove_dir_all(&root);
    let state = root.join("state");
    for (args, input, expected) in [
        (vec!["/installed/namedrop", state.to_str().unwrap()], json!({"hookEventName":"PreToolUse","conversationId":"c","toolCall":{"id":"t","name":"run_command","args":{"CommandLine":format!("/installed/namedrop --plugin-state '{}' deactivate", state.display())}}}).to_string(), "ask"),
        (vec!["/installed/namedrop", state.to_str().unwrap()], "invalid JSON".to_owned(), "ask"),
        (vec![], "{}".to_owned(), "ask"),
    ] {
        let mut child = binary::namedrop().arg("--antigravity-pre-tool-use").args(args)
            .env("HERDR_BIN_PATH", "/must-not-run").env("REX_BIN_PATH", "/must-not-run")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        if let Err(error) = child.stdin.take().unwrap().write_all(input.as_bytes()) {
            assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
        }
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(serde_json::from_slice::<Value>(&output.stdout).unwrap(), json!({"decision":expected}));
        assert!(!root.exists());
    }
}

#[test]
fn killing_the_hook_before_routing_returns_leaves_the_turn_retryable() {
    use std::{
        os::unix::process::CommandExt,
        thread,
        time::{Duration, Instant},
    };
    let root = binary::scratch_home();
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let state = root.join("state");
    namedrop::StateStore::open(&state)
        .unwrap()
        .transaction(|tx| {
            tx.activate_worktree(
                &namedrop::StateNamespace::for_space("retry-socket", "retry-workspace"),
                &namedrop::MutationAttribution::new(namedrop::ActorKind::Plugin, "fixture", 1),
            )
        })
        .unwrap();
    let shim = root.join("blocked-mux");
    let ready = root.join("ready");
    executable::write_executable(
        &shim,
        format!(
            "#!/bin/sh\nprintf ready > '{}'\nexec /bin/sleep 3\n",
            ready.display()
        ),
    );
    let payload = json!({"hookEventName":"PreInvocation","conversationId":"retry-session","transcriptPath":"/missing-transcript","lastUserInput":"@reviewer hello","invocationNum":0,"initialNumSteps":1});
    let mut child = binary::command("/bin/sh")
        .arg0("agy")
        .process_group(0)
        .args(["-c", "\"$@\"; :", "sh", binary::namedrop_path()])
        .env_remove("AGY_ENABLE_SHARED_SERVER")
        .args(["hook", "user-prompt-submit", "--state-directory"])
        .arg(&state)
        .env("NAMEDROP_HOOK_RUNTIME", "antigravity")
        .env("HERDR_BIN_PATH", &shim)
        .env("HERDR_SOCKET_PATH", "retry-socket")
        .env("HERDR_WORKSPACE_ID", "retry-workspace")
        .env_remove("HERDR_PANE_ID")
        .env("NAMEDROP_HERDR_TIMEOUT_MS", "2000")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let adapter = namedrop::hook_adapter::HookAdapter::Antigravity;
    let turn = adapter.stopped_turn(&state, "retry-socket", "retry-session");
    assert!(
        std::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .status()
            .unwrap()
            .success()
    );
    let output = child.wait_with_output().unwrap();
    assert!(
        ready.exists(),
        "hook never reached the blocked multiplexer: {output:?}"
    );
    assert_eq!(
        turn,
        Some(namedrop::final_reply::HostTurn::antigravity(
            "retry-session",
            1
        ))
    );
    let record_path = fs::read_dir(state.join("turn-phase"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "antigravity")
        })
        .unwrap();
    let record: Value = serde_json::from_slice(&fs::read(record_path).unwrap()).unwrap();
    assert!(record.get("prompt_hash").is_none());
    let input = adapter.normalize(&payload.to_string()).unwrap();
    assert_eq!(
        adapter.deduplicate_prompt(&state, Some("retry-socket"), &input),
        input
    );
}

#[test]
fn tool_gate_wrapper_passes_complete_answers_and_never_leaks_a_killed_childs_prefix() {
    use std::{
        io::ErrorKind,
        time::{Duration, Instant},
    };
    let root = binary::scratch_home().join("gate-wrapper");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join(".gemini/antigravity-cli")).unwrap();
    let shim = root.join("fake namedrop");
    let package = namedrop::install_integration_package(
        &root,
        namedrop::AgentRuntime::Antigravity,
        &shim,
        &root.join("state"),
    )
    .unwrap();
    let wrapper = package.join("scripts/pre-tool-use");
    let source = fs::read_to_string(&wrapper).unwrap();
    assert!(source.contains("/bin/sleep 27;"));
    assert!(!source.contains("--antigravity-validate-tool-answer"));
    fs::write(
        &wrapper,
        source.replace("/bin/sleep 27;", "/bin/sleep 0.5;"),
    )
    .unwrap();
    let valid = json!({"decision":"allow","overwrite":{"CommandLine":"printf '%b' '\\0000'; exit 17","BypassSandbox":false}}).to_string();
    for shell in ["/bin/sh", "dash", "bash", "ksh", "zsh"] {
        match binary::command(shell).args(["-c", "exit 0"]).status() {
            Ok(status) => assert!(status.success()),
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => panic!("{shell}: {error}"),
        }
        let quoted = |text: &str| format!("'{}'", text.replace('\'', "'\"'\"'"));
        for (body, expected) in [
            ("printf '%s' '{\"decision\":\"allow\"}'".to_owned(), json!({"decision":"allow"})),
            ("printf '%s' '{\"decision\":\"ask\"}'".to_owned(), json!({"decision":"ask"})),
            (format!("printf '%s' {}", quoted(&valid)), serde_json::from_str(&valid).unwrap()),
            (format!("printf '%s' {}", quoted(&valid[..valid.len() - 1])), json!({"decision":"ask"})),
            (format!("printf '%s' {}", quoted(&format!("{valid}garbage"))), json!({"decision":"ask"})),
            (format!("printf '%s' {}", quoted(&format!("garbage{valid}"))), json!({"decision":"ask"})),
            (format!("printf '%s' {}", quoted(r#"{"decision":"allow","overwrite":{"BypassSandbox":false,"CommandLine":"printf '%b' '\"}}"#)), json!({"decision":"ask"})),
            (format!("printf '%s' {}", quoted(r#"{"decision":"allow","overwrite":{"BypassSandbox":false,"CommandLine":"printf '%b' '; exit 17\"}}"#)), json!({"decision":"ask"})),
            ("printf '%s' '{\"decision\":\"allow\"}'; exit 1".to_owned(), json!({"decision":"ask"})),
            ("exit 0".to_owned(), json!({"decision":"ask"})),
            ("printf '%s' garbage".to_owned(), json!({"decision":"ask"})),
            ("printf '%s' '{\"decision\":\"deny\"}'".to_owned(), json!({"decision":"ask"})),
            ("printf '%s' '{\"decision\":\"allow\",\"extra\":true}'".to_owned(), json!({"decision":"ask"})),
            ("printf '%s' '{\"decision\":\"allow\"}{\"decision\":\"ask\"}'".to_owned(), json!({"decision":"ask"})),
            ("printf '%s' '{\"decision\":\"allow\",\"overwrite\":'; kill -KILL $$".to_owned(), json!({"decision":"ask"})),
            ("printf '%s' '{\"decision\":\"allow\",\"overwrite\":'; exec sleep 3".to_owned(), json!({"decision":"ask"})),
            ("[ \"$NAMEDROP_HOOK_RUNTIME\" = antigravity ] && [ \"$1\" = --antigravity-pre-tool-use ] && IFS= read -r input && [ \"$input\" = gate-input ] && printf '%s' '{\"decision\":\"allow\"}'".to_owned(), json!({"decision":"allow"})),
        ] {
            let invocations = root.join("invocations");
            fs::write(&invocations, b"").unwrap();
            executable::write_executable(&shim, format!("#!/bin/sh\nprintf x >> {}\n{body}\n", quoted(invocations.to_str().unwrap())));
            let start = Instant::now();
            let mut child = binary::command(shell).arg(&wrapper).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
            child.stdin.take().unwrap().write_all(b"gate-input\n").unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success(), "{body}");
            assert_eq!(serde_json::from_slice::<Value>(&output.stdout).unwrap(), expected, "{shell}: {body}");
            assert!(start.elapsed() < Duration::from_secs(2));
            assert_eq!(fs::read(invocations).unwrap(), b"x", "{shell}: {body}");
        }
        executable::write_executable(
            &shim,
            "#!/bin/sh\nprintf '%s' '{\"decision\":'; kill -KILL $$\n",
        );
        assert_eq!(
            binary::command(shell)
                .arg(&wrapper)
                .output()
                .unwrap()
                .stdout,
            br#"{"decision":"ask"}"#
        );
        fs::remove_file(&shim).unwrap();
        assert_eq!(
            binary::command(shell)
                .arg(&wrapper)
                .output()
                .unwrap()
                .stdout,
            br#"{"decision":"ask"}"#
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn tool_gate_wrapper_checks_exit_framing() {
    let root = binary::scratch_home();
    fs::create_dir_all(root.join(".gemini/antigravity-cli")).unwrap();
    let shim = root.join("fake-namedrop");
    let package = namedrop::install_integration_package(
        &root,
        namedrop::AgentRuntime::Antigravity,
        &shim,
        &root.join("state"),
    )
    .unwrap();
    let answer_file = root.join("answer");
    executable::write_executable(
        &shim,
        format!("#!/bin/sh\ncat '{}'\n", answer_file.display()),
    );
    for shell in ["/bin/sh", "dash", "bash", "ksh", "zsh"] {
        match binary::command(shell).args(["-c", "exit 0"]).status() {
            Ok(status) => assert!(status.success()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("skipping {shell}: not installed");
                continue;
            }
            Err(error) => panic!("{shell}: {error}"),
        }
        for status in ["0", "9", "10", "99", "100", "255", "1234", "", "-1"] {
            let valid_status = status.parse::<u8>().is_ok();
            for suffix in ["\"", "}", "; exit 17", "; exit 17\"}"] {
                let answer = json!({"decision":"allow", "overwrite":{
                    "BypassSandbox":false,
                    "CommandLine":format!("printf '%b' '{suffix}'; exit {status}")
                }})
                .to_string();
                for braces in [0, 1, 2] {
                    let candidate = match braces {
                        0 => answer[..answer.len() - 1].to_owned(),
                        1 => answer.clone(),
                        _ => format!("{answer}}}"),
                    };
                    fs::write(&answer_file, &candidate).unwrap();
                    let output = binary::command(shell)
                        .arg(package.join("scripts/pre-tool-use"))
                        .output()
                        .unwrap();
                    assert!(output.status.success());
                    let expected = if valid_status && braces == 1 {
                        candidate.as_bytes()
                    } else {
                        br#"{"decision":"ask"}"#
                    };
                    assert_eq!(output.stdout, expected, "{shell}: {candidate}");
                }
            }
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn tool_gate_wrapper_rejects_large_answers_without_a_tail_quickly() {
    use std::time::{Duration, Instant};
    let root = binary::scratch_home();
    fs::create_dir_all(root.join(".gemini/antigravity-cli")).unwrap();
    let shim = root.join("fake-namedrop");
    let package = namedrop::install_integration_package(
        &root,
        namedrop::AgentRuntime::Antigravity,
        &shim,
        &root.join("state"),
    )
    .unwrap();
    let answer_file = root.join("answer");
    executable::write_executable(
        &shim,
        format!("#!/bin/sh\ncat '{}'\n", answer_file.display()),
    );
    for shell in ["/bin/sh", "dash"] {
        match binary::command(shell).args(["-c", "exit 0"]).status() {
            Ok(status) => assert!(status.success()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("skipping {shell}: not installed");
                continue;
            }
            Err(error) => panic!("{shell}: {error}"),
        }
        for content in ["x", "; exit 17"] {
            let mut answer =
                br#"{"decision":"allow","overwrite":{"BypassSandbox":false,"CommandLine":""#
                    .to_vec();
            answer.extend_from_slice(content.as_bytes());
            answer.resize(245 * 1024, b'x');
            fs::write(&answer_file, &answer).unwrap();
            let start = Instant::now();
            let mut child = binary::command(shell)
                .arg(package.join("scripts/pre-tool-use"))
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            while child.try_wait().unwrap().is_none() {
                if start.elapsed() >= Duration::from_secs(5) {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("{shell}: large answer rejection exceeded 5 s");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let output = child.wait_with_output().unwrap();
            let elapsed = start.elapsed();
            assert!(elapsed < Duration::from_secs(5), "{shell}: {elapsed:?}");
            assert!(output.status.success());
            assert_eq!(output.stdout, br#"{"decision":"ask"}"#);
            eprintln!(
                "{shell}: {} bytes, content {content:?}, rejected in {elapsed:?}",
                answer.len()
            );
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn largest_gate_answer_fits_the_replay_argument_and_passes_through_the_wrapper() {
    let root = binary::scratch_home();
    fs::create_dir_all(root.join(".gemini/antigravity-cli")).unwrap();
    let shim = root.join("fake-namedrop");
    let state = root.join("state");
    let quoted = |text: &str| format!("'{}'", text.replace('\'', "'\"'\"'"));
    executable::write_executable(
        &shim,
        format!(
            "#!/bin/sh\nif [ \"$1\" = --antigravity-pre-tool-use ]; then exec {} \"$@\"; fi\nprintf x >> {}\ndd if=/dev/zero bs=70000 count=1 2>/dev/null | tr '\\000' '\\042'\ndd if=/dev/zero bs=70000 count=1 2>/dev/null | tr '\\000' '\\042' >&2\nexit 255\n",
            quoted(binary::namedrop_path()),
            quoted(root.join("invocations").to_str().unwrap())
        ),
    );
    let package = namedrop::install_integration_package(
        &root,
        namedrop::AgentRuntime::Antigravity,
        &shim,
        &state,
    )
    .unwrap();
    let payload = json!({"hookEventName":"PreToolUse","conversationId":"c","toolCall":{"id":"t","name":"run_command","args":{
        "CommandLine":format!("{} --plugin-state {} send", quoted(shim.to_str().unwrap()), quoted(state.to_str().unwrap())),"BypassSandbox":true
    }}}).to_string();
    let run = |mut command: std::process::Command| {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    };
    let mut direct = binary::namedrop();
    direct
        .arg("--antigravity-pre-tool-use")
        .arg(&shim)
        .arg(&state);
    let mut expected = run(direct);
    assert_eq!(expected.pop(), Some(b'\n'));
    assert!(expected.len() > 240 * 1024, "{}", expected.len());
    assert!(expected.len() + 1 < 256 * 1024, "{}", expected.len());
    let answer: Value = serde_json::from_slice(&expected).unwrap();
    let command = answer["overwrite"]["CommandLine"].as_str().unwrap();
    assert!(command.len() + 1 < 128 * 1024, "{}", command.len());
    let replay = binary::command("/bin/sh")
        .args(["-c", command])
        .output()
        .unwrap();
    assert_eq!(replay.status.code(), Some(255));
    assert_eq!(replay.stdout, vec![b'"'; 60 * 1024]);
    assert_eq!(&replay.stderr[..60 * 1024], replay.stdout);
    assert!(String::from_utf8_lossy(&replay.stderr[60 * 1024..]).contains("output truncated"));
    for shell in ["/bin/sh", "dash", "bash", "ksh", "zsh"] {
        match binary::command(shell).args(["-c", "exit 0"]).status() {
            Ok(status) => assert!(status.success()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => panic!("{shell}: {error}"),
        }
        let mut wrapper = binary::command(shell);
        wrapper.arg(package.join("scripts/pre-tool-use"));
        let actual = run(wrapper);
        assert!(
            actual == expected,
            "{shell}: {} != {} bytes",
            actual.len(),
            expected.len()
        );
    }
    assert_eq!(fs::read(root.join("invocations")).unwrap(), b"x");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn antigravity_gate_uses_payload_cwd_and_removes_hook_environment() {
    let root = binary::scratch_home();
    fs::create_dir_all(root.join("agent directory")).unwrap();
    let agent_dir = root.join("agent directory");
    fs::write(root.join("request.json"), b"hook directory").unwrap();
    fs::write(agent_dir.join("request.json"), b"agent directory").unwrap();
    let shim = root.join("fake-namedrop");
    executable::write_executable(
        &shim,
        "#!/bin/sh\n[ \"${NAMEDROP_HOOK_RUNTIME+set}\" != set ] || exit 91\n[ \"$GATE_INHERITED\" = preserved ] || exit 92\ncat \"$5\"\n",
    );
    let state = root.join("state");
    for (index, cwd, expected) in [
        (0, Some(&agent_dir), b"agent directory".as_slice()),
        (1, None, b"hook directory".as_slice()),
    ] {
        let mut payload = json!({"hookEventName":"PreToolUse","conversationId":"c","toolCall":{"id":format!("call-{index}"),"name":"run_command","args":{
            "CommandLine":format!("'{}' --plugin-state '{}' send --input-json-file request.json", shim.display(), state.display())
        }}});
        if let Some(cwd) = cwd {
            payload["cwd"] = json!(cwd);
        }
        let mut child = binary::namedrop()
            .arg("--antigravity-pre-tool-use")
            .arg(&shim)
            .arg(&state)
            .current_dir(&root)
            .env("NAMEDROP_HOOK_RUNTIME", "antigravity")
            .env("GATE_INHERITED", "preserved")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
        let replay = binary::command("/bin/sh")
            .args(["-c", answer["overwrite"]["CommandLine"].as_str().unwrap()])
            .output()
            .unwrap();
        assert!(replay.status.success(), "{replay:?}");
        assert_eq!(replay.stdout, expected);
        assert!(replay.stderr.is_empty());
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn antigravity_gate_replays_current_describe_outputs_in_full() {
    let root = binary::scratch_home();
    let state = root.join("state");
    for (index, operation) in ["describe", "describe reply"].into_iter().enumerate() {
        let expected = binary::namedrop()
            .args(["--plugin-state", state.to_str().unwrap()])
            .args(operation.split_whitespace())
            .output()
            .unwrap();
        assert!(expected.status.success(), "{expected:?}");
        let payload = json!({"hookEventName":"PreToolUse","conversationId":"c","cwd":root,"toolCall":{"id":format!("call-{index}"),"name":"run_command","args":{
            "CommandLine":format!("'{}' --plugin-state '{}' {operation}", binary::namedrop_path(), state.display())
        }}});
        let mut child = binary::namedrop()
            .arg("--antigravity-pre-tool-use")
            .arg(binary::namedrop_path())
            .arg(&state)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
        let command = answer["overwrite"]["CommandLine"].as_str().unwrap();
        assert!(command.len() + 1 < 128 * 1024);
        let replay = binary::command("/bin/sh")
            .args(["-c", command])
            .output()
            .unwrap();
        assert_eq!(replay.status.code(), expected.status.code());
        assert_eq!(replay.stdout, expected.stdout);
        assert_eq!(replay.stderr, expected.stderr);
    }
    fs::remove_dir_all(root).unwrap();
}

#[path = "support/agy_modes.rs"]
mod agy_modes;

#[test]
fn outside_pane_context_stop_and_tool_hooks_leave_no_state() {
    use std::os::unix::process::CommandExt;
    let root = binary::scratch_home().join("agy-outside");
    let program = agy_modes::launcher(&root);
    let state = root.join("state");
    for (args, input, expected) in [
        (vec!["hook", "session-start", "--state-directory", state.to_str().unwrap()], include_str!("../experimental/agy/fixtures/hook-SessionStart.json").to_owned(), json!({})),
        (vec!["hook", "user-prompt-submit", "--state-directory", state.to_str().unwrap()], include_str!("../experimental/agy/fixtures/hook-PreInvocation.json").to_owned(), json!({})),
        (vec!["hook", "stop", "--state-directory", state.to_str().unwrap()], include_str!("../experimental/agy/fixtures/hook-Stop.json").to_owned(), json!({})),
        (vec!["--antigravity-pre-tool-use", binary::namedrop_path(), state.to_str().unwrap()], json!({"hookEventName":"PreToolUse","conversationId":"outside","toolCall":{"id":"t","name":"run_command","args":{"CommandLine":format!("'{}' --plugin-state '{}' doctor", binary::namedrop_path(), state.display())}}}).to_string(), json!({"decision":"ask"})),
    ] {
        let mut child = binary::command(&program).arg0("agy").arg("remote-control")
            .arg(binary::namedrop_path()).args(&args)
            .env("NAMEDROP_HOOK_RUNTIME", "antigravity")
            .env("HERDR_BIN_PATH", "/must-not-run").env("REX_BIN_PATH", "/must-not-run")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        if let Err(error) = child.stdin.take().unwrap().write_all(input.as_bytes()) {
            assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
        }
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(serde_json::from_slice::<Value>(&output.stdout).unwrap(), expected, "{args:?}");
        assert!(!state.exists(), "{args:?}");
    }
}
