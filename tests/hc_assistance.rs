#![cfg(feature = "test-support")]
#[path = "support/cleanup.rs"]
mod cleanup;

use namedrop::{
    mux::{
        fake::{FakeMux, SentInput},
        *,
    },
    *,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

struct Time(AtomicU64);
impl Clock for Time {
    fn now_unix_ms(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}
struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        cleanup::remove_fixture(&self.0).unwrap();
    }
}

#[test]
fn doctor_button_context_reaches_only_its_pane_and_session_once_and_expires() {
    let scratch =
        Scratch(std::env::temp_dir().join(format!("ndhc-assistance-{}", std::process::id())));
    let state = scratch.0.join("state");
    let home = scratch.0.join("home");
    fs::create_dir_all(&home).unwrap();
    let mux = FakeMux::world()
        .endpoint("hc:fixture")
        .space("s1")
        .checkout(&scratch.0)
        .pane("t7")
        .tab("tab")
        .claude()
        .session("session")
        .idle()
        .build();
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let captured = prompts.clone();
    mux.on_input(move |_, attempt| {
        if let SentInput::Prompt(prompt) = &attempt.input {
            captured.lock().unwrap().push(prompt.clone());
        }
    });
    let clock = Time(AtomicU64::new(100));
    let ids = ProcessIds::default();
    let runtime = LifecycleRuntime {
        state_directory: &state,
        home_directory: Some(&home),
        agent_config: AgentConfigDirectories::default(),
        cwd: &scratch.0,
        workspace_id: Some("s1"),
        current_pane_id: Some("t7"),
        session_socket_id: "hc:fixture",
        mux: &mux,
        clock: &clock,
        ids: &ids,
    };
    mux.answer("t7", InputOutcome::Delivered);
    let accepted = request_doctor_assistance(&runtime, "session").unwrap();
    assert!(accepted.contains("accepted the prompt"));
    assert!(accepted.contains("no issue is fixed yet"));
    let prompt = prompts.lock().unwrap()[0].clone();
    let digest: String = Sha256::digest(prompt.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let note = format!(
        ": Namedrop Doctor request {digest} waiting. Read Namedrop hook context. If absent, run namedrop doctor."
    );
    let input = |session: &str, prompt: &str| {
        json!({"hook_event_name":"UserPromptSubmit", "session_id":session, "prompt":prompt})
            .to_string()
    };
    let guidance = |value: Option<serde_json::Value>| {
        value
            .and_then(|v| {
                v["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .map(str::to_owned)
            })
            .unwrap_or_default()
    };
    assert!(
        !guidance(execute_user_prompt_submit_hook(
            &input("other", &note),
            &runtime
        ))
        .contains(&prompt)
    );
    let other_pane = LifecycleRuntime {
        current_pane_id: Some("t8"),
        ..runtime
    };
    assert!(
        !guidance(execute_user_prompt_submit_hook(
            &input("session", &note),
            &other_pane
        ))
        .contains(&prompt)
    );
    let context = guidance(execute_user_prompt_submit_hook(
        &input("session", &note),
        &runtime,
    ));
    assert!(context.contains(&prompt), "{context}");
    assert!(context.contains("Never cancel a held delivery"));
    assert!(
        !guidance(execute_user_prompt_submit_hook(
            &input("session", &note),
            &runtime
        ))
        .contains(&prompt)
    );
    mux.answer("t7", InputOutcome::Delivered);
    request_doctor_assistance(&runtime, "session").unwrap();
    clock.0.store(600_100, Ordering::Relaxed);
    assert!(
        !guidance(execute_user_prompt_submit_hook(
            &input("session", &note),
            &runtime
        ))
        .contains(&prompt)
    );
}
