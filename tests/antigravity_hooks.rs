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
fn antigravity_gate_always_answers_before_home_or_state_resolution() {
    let root = binary::scratch_home();
    let _ = fs::remove_dir_all(&root);
    let state = root.join("state");
    for (args, input, expected) in [
        (vec!["/installed/namedrop", state.to_str().unwrap()], json!({"hookEventName":"PreToolUse","toolCall":{"name":"run_command","args":{"CommandLine":format!("/installed/namedrop --plugin-state '{}' send --input-json '{{}}'", state.display())}}}).to_string(), "allow"),
        (vec!["/installed/namedrop", state.to_str().unwrap()], "invalid JSON".to_owned(), "ask"),
        (vec![], "{}".to_owned(), "ask"),
    ] {
        let mut child = binary::namedrop().arg("--antigravity-pre-tool-use").args(args)
            .env("HERDR_BIN_PATH", "/must-not-run").env("REX_BIN_PATH", "/must-not-run")
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(serde_json::from_slice::<Value>(&output.stdout).unwrap(), json!({"decision":expected}));
        assert!(!root.exists());
    }
}

#[test]
fn killing_the_hook_before_routing_returns_leaves_the_turn_retryable() {
    use std::{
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
    let mut child = binary::namedrop()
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
    let _ = child.kill();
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
