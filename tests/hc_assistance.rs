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
fn idle_doctor_sends_full_guidance_without_saving_a_note_request() {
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
    assert!(prompt.starts_with("Namedrop Doctor assistance request for this exact pane"));
    assert!(prompt.contains("Never cancel a held delivery"));
    assert!(!fs::read_dir(&state).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("hc-doctor-")
    }));
}
