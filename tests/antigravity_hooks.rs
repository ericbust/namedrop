#[path = "support/binary.rs"]
mod binary;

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
