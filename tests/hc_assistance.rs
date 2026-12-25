#![cfg(feature = "test-support")]
#[path = "support/cleanup.rs"]
mod cleanup;

use namedrop::platform::fs::OpenOptionsExt;
use namedrop::{
    mux::{
        fake::{FakeMux, SentInput},
        *,
    },
    *,
};
use std::{
    fs,
    io::Write,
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
impl Scratch {
    fn hook() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(std::env::temp_dir().join(format!(
            "ndhc-assistance-hook-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
    }
}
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

struct HookFixture {
    scratch: Scratch,
    mux: FakeMux,
    clock: Time,
    ids: ProcessIds,
}

impl HookFixture {
    fn new() -> Self {
        let scratch = Scratch::hook();
        fs::create_dir_all(scratch.0.join("state")).unwrap();
        let mux = FakeMux::world()
            .endpoint("hc:fixture")
            .space("s1")
            .checkout(&scratch.0)
            .pane("t7")
            .tab("tab")
            .claude()
            .session("session")
            .idle()
            .pane("t8")
            .tab("tab")
            .claude()
            .session("session")
            .idle()
            .build();
        Self {
            scratch,
            mux,
            clock: Time(AtomicU64::new(101)),
            ids: ProcessIds::default(),
        }
    }

    fn seed(&self) -> String {
        use sha2::{Digest, Sha256};
        let digest = |bytes: &[u8]| {
            Sha256::digest(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let prompt = "Inspect this pane's Doctor finding HC_DOCTOR_BOUND_GUIDANCE.";
        let key = serde_json::to_vec(&("hc:fixture", "t7")).unwrap();
        let record = self
            .scratch
            .0
            .join("state")
            .join(format!("hc-doctor-{}.json", digest(&key)));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(record)
            .unwrap()
            .write_all(
                &serde_json::to_vec(&serde_json::json!({
                    "session":"session", "prompt":prompt,
                    "created_ms":100, "expires_ms":600100
                }))
                .unwrap(),
            )
            .unwrap();
        format!(
            ": Namedrop Doctor request {} waiting. Read Namedrop hook context. If absent, run namedrop doctor.",
            digest(prompt.as_bytes())
        )
    }

    fn submit(&self, pane: &str, session: &str, note: &str) -> String {
        let state = self.scratch.0.join("state");
        let runtime = LifecycleRuntime {
            state_directory: &state,
            home_directory: None,
            agent_config: AgentConfigDirectories::default(),
            cwd: &self.scratch.0,
            workspace_id: Some("s1"),
            current_pane_id: Some(pane),
            session_socket_id: "hc:fixture",
            mux: &self.mux,
            clock: &self.clock,
            ids: &self.ids,
        };
        let input = serde_json::json!({
            "hook_event_name":"UserPromptSubmit", "session_id":session, "prompt":note
        });
        execute_user_prompt_submit_hook(&input.to_string(), &runtime)
            .and_then(|output| {
                output["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .map(str::to_owned)
            })
            .unwrap_or_default()
    }
}

#[test]
fn doctor_hook_rejects_another_session_without_consuming_the_request() {
    let fixture = HookFixture::new();
    let note = fixture.seed();
    assert!(
        !fixture
            .submit("t7", "another-session", &note)
            .contains("HC_DOCTOR_BOUND_GUIDANCE")
    );
    assert!(
        fixture
            .submit("t7", "session", &note)
            .contains("HC_DOCTOR_BOUND_GUIDANCE")
    );
}

#[test]
fn doctor_hook_rejects_another_pane_without_consuming_the_request() {
    let fixture = HookFixture::new();
    let note = fixture.seed();
    assert!(
        !fixture
            .submit("t8", "session", &note)
            .contains("HC_DOCTOR_BOUND_GUIDANCE")
    );
    assert!(
        fixture
            .submit("t7", "session", &note)
            .contains("HC_DOCTOR_BOUND_GUIDANCE")
    );
}

#[test]
fn doctor_hook_rejects_expired_requests_and_clears_them() {
    let fixture = HookFixture::new();
    let note = fixture.seed();
    fixture.clock.0.store(600100, Ordering::Relaxed);
    assert!(
        !fixture
            .submit("t7", "session", &note)
            .contains("HC_DOCTOR_BOUND_GUIDANCE")
    );
    fixture.clock.0.store(101, Ordering::Relaxed);
    assert!(
        !fixture
            .submit("t7", "session", &note)
            .contains("HC_DOCTOR_BOUND_GUIDANCE")
    );
}

#[test]
fn doctor_hook_consumes_a_matching_request_and_rejects_its_replay() {
    let fixture = HookFixture::new();
    let note = fixture.seed();
    assert!(
        fixture
            .submit("t7", "session", &note)
            .contains("HC_DOCTOR_BOUND_GUIDANCE")
    );
    assert!(
        !fixture
            .submit("t7", "session", &note)
            .contains("HC_DOCTOR_BOUND_GUIDANCE")
    );
}
