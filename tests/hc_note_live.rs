//! Opt-in durable-state fixture for hc_delivery.py. Only discovery/initial
//! dispatch is fake; the real Claude hook submits its actual input to the
//! product hook, then the real hc adapter types the captured full prompt.
#![cfg(feature = "test-support")]
#[path = "support/binary.rs"]
mod binary;

use namedrop::{
    mux::{
        InputOutcome,
        fake::{FakeMux, SentInput},
    },
    *,
};
use serde_json::json;
use std::{
    fs,
    io::{self, Read},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

struct Ids(AtomicU64);
impl IdGenerator for Ids {
    fn next_id(&self, kind: &str) -> String {
        format!("live-{kind}-{}", self.0.fetch_add(1, Ordering::Relaxed))
    }
}

#[test]
#[ignore = "requires hc_delivery.py scratch environment"]
fn live_note() {
    let root = PathBuf::from(std::env::var("ND_HC_LIVE_ROOT").unwrap());
    let state = PathBuf::from(std::env::var("ND_HC_LIVE_STATE").unwrap());
    let cwd = root.join("work/claude");
    let endpoint = std::env::var("ND_HC_LIVE_ENDPOINT").unwrap();
    let session = std::env::var("ND_HC_LIVE_SESSION").unwrap();
    let pane = std::env::var("ND_HC_TEST_TERMINAL").unwrap();
    let prompts = Arc::new(Mutex::new(Vec::<String>::new()));
    let discovery_endpoint =
        std::env::var("ND_HC_LIVE_DISCOVERY_ENDPOINT").unwrap_or_else(|_| endpoint.clone());
    let mux = FakeMux::world()
        .endpoint(&discovery_endpoint)
        .space("live-space")
        .checkout(&cwd)
        .pane(&pane)
        .tab("live-tab")
        .claude()
        .session(&session)
        .idle()
        .build();
    mux.answer(&pane, InputOutcome::Delivered);
    let captured = Arc::clone(&prompts);
    mux.on_input(move |_, attempt| {
        if let SentInput::Prompt(prompt) = &attempt.input {
            captured.lock().unwrap().push(prompt.clone());
        }
    });
    let clock = SystemClock;
    let ids = Ids(AtomicU64::new(1));
    let runtime = LifecycleRuntime {
        state_directory: &state,
        home_directory: None,
        agent_config: AgentConfigDirectories::default(),
        cwd: &cwd,
        workspace_id: Some("live-space"),
        current_pane_id: Some(&pane),
        session_socket_id: &endpoint,
        mux: &mux,
        clock: &clock,
        ids: &ids,
    };
    if std::env::var("ND_HC_LIVE_MODE").unwrap() == "seed" {
        let ns = StateNamespace::for_space(&endpoint, "live-space");
        let by = MutationAttribution::new(ActorKind::Human, "live-test", 1);
        StateStore::open(&state)
            .unwrap()
            .transaction(|tx| {
                tx.activate_worktree(&ns, &by)?;
                let draft = PaneAddressDraft {
                    id: PaneAddressId::new("live-reviewer"),
                    role_id: PaneRoleId::new("live-role"),
                    role_name: "reviewer".into(),
                    role_description: "Scratch live recipient".into(),
                    alias: "reviewer".into(),
                };
                tx.create_pane_address(&ns, &draft, &by)?;
                tx.bind_pane(
                    &ns,
                    &PaneBindingId::new("live-binding"),
                    &draft.id,
                    &pane,
                    &by,
                )?;
                tx.observe_agent_session(
                    &ns,
                    "live-observation",
                    &draft.id,
                    &AgentSessionId::new(&session),
                    "idle",
                    &by,
                )?;
                tx.complete_reconciliation(&ns)
            })
            .unwrap();
        let challenge = issue_registration_challenge(
            &PaneAddressId::new("live-reviewer"),
            AgentRuntime::ClaudeCode,
            &runtime,
        )
        .unwrap();
        execute_integration_operation("register", json!({"runtime":AgentRuntime::ClaudeCode, "protocol_version":"collab/v1", "nonce":challenge.nonce, "capabilities":complete_capability_profile()}), &runtime).unwrap();
        let source = std::env::var("ND_HC_LIVE_BODY").unwrap();
        let request = std::env::var("ND_HC_LIVE_REQUEST").unwrap();
        let operator = LifecycleRuntime {
            current_pane_id: None,
            ..runtime
        };
        send_operator_message(&request, &format!("@reviewer {source}"), None, &operator).unwrap();
        drain_mailboxes(&operator).unwrap();
        let prompts = prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1, "expected one durable pointer");
        fs::write(std::env::var("ND_HC_LIVE_PROMPT").unwrap(), &prompts[0]).unwrap();
    } else {
        let mut input = String::new();
        io::stdin().read_to_string(&mut input).unwrap();
        let output = execute_user_prompt_submit_hook(&input, &runtime).unwrap_or_else(|| json!({}));
        println!("ND_HC_HOOK_RESULT {output}");
    }
}

#[test]
fn hc_note_authenticates_exact_session_once_and_bounds_long_body() {
    use sha2::{Digest, Sha256};
    use std::{
        io::Write,
        process::Stdio,
        time::{SystemTime, UNIX_EPOCH},
    };

    let root = std::env::temp_dir().join(format!(
        "ndhd-auth-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(root.join("work/claude")).unwrap();
    let executable = std::env::current_exe().unwrap();
    let run = |case: &str,
               mode: &str,
               body: &str,
               input: Option<serde_json::Value>,
               discovery: Option<&str>| {
        let mut command = binary::command(&executable);
        command
            .args(["--ignored", "--exact", "live_note", "--nocapture"])
            .env_clear()
            .env("HOME", root.join("home"))
            .env("PATH", "/usr/bin:/bin")
            .env("ND_HC_LIVE_ROOT", &root)
            .env("ND_HC_LIVE_STATE", root.join(case))
            .env("ND_HC_LIVE_ENDPOINT", "hc:/tmp/namedrop-offline-auth.sock")
            .env("ND_HC_LIVE_SESSION", "offline-session")
            .env("ND_HC_TEST_TERMINAL", "offline-pane")
            .env("ND_HC_LIVE_MODE", mode)
            .env("ND_HC_LIVE_REQUEST", case)
            .env("ND_HC_LIVE_BODY", body)
            .env("ND_HC_LIVE_PROMPT", root.join(format!("{case}.prompt")))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(endpoint) = discovery {
            command.env("ND_HC_LIVE_DISCOVERY_ENDPOINT", endpoint);
        }
        let mut child = command.spawn().unwrap();
        if let Some(input) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.to_string().as_bytes())
                .unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{case}/{mode}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        stdout
            .lines()
            .find_map(|line| line.strip_prefix("ND_HC_HOOK_RESULT "))
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .unwrap_or_else(|| json!({}))
    };
    let note_for = |prompt: &str| {
        format!(
            ": Namedrop message {} waiting from the person. Read Namedrop hook context. If absent, run namedrop delivery inbox.",
            lower_hex(&Sha256::digest(prompt.as_bytes()))
        )
    };
    let context = |value: &serde_json::Value| {
        value["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    };
    let presented = |case: &str| {
        rusqlite::Connection::open(root.join(case).join("namedrop.sqlite3")).unwrap()
            .query_row("SELECT COUNT(*) FROM delivery_attempt_state WHERE pointer_presented_at_ms IS NOT NULL", [], |row| row.get::<_, i64>(0)).unwrap()
    };
    let marker = "HC_OFFLINE_AUTH_BODY";
    run("auth", "seed", marker, None, None);
    let prompt = fs::read_to_string(root.join("auth.prompt")).unwrap();
    let note = note_for(&prompt);
    let mut changed_hash = note.clone();
    let at = ": Namedrop message ".len();
    changed_hash.replace_range(at..at + 1, if &note[at..at + 1] == "0" { "1" } else { "0" });
    for (label, text, session, discovery) in [
        ("hash", changed_hash, Some("offline-session"), None),
        (
            "leading space",
            format!(" {note}"),
            Some("offline-session"),
            None,
        ),
        (
            "trailing space",
            format!("{note} "),
            Some("offline-session"),
            None,
        ),
        (
            "draft",
            format!("draft {note}"),
            Some("offline-session"),
            None,
        ),
        ("wrong session", note.clone(), Some("another-session"), None),
        ("missing session", note.clone(), None, None),
        (
            "Herdr",
            note.clone(),
            Some("offline-session"),
            Some("offline-herdr"),
        ),
        (
            "Rex",
            note.clone(),
            Some("offline-session"),
            Some("rex:offline-rex"),
        ),
    ] {
        let mut input = json!({"hook_event_name":"UserPromptSubmit", "prompt":text});
        if let Some(session) = session {
            input["session_id"] = json!(session);
        }
        let output = run("auth", "hook", "", Some(input), discovery);
        assert!(!context(&output).contains(marker), "{label}: {output}");
        assert!(
            !context(&output).contains("matches an outstanding delivery"),
            "{label}: {output}"
        );
        assert_eq!(presented("auth"), 0, "{label} attested the pointer");
    }
    let input = json!({"hook_event_name":"UserPromptSubmit", "session_id":"offline-session", "prompt":note});
    let output = run("auth", "hook", "", Some(input.clone()), None);
    assert!(context(&output).contains(marker), "{output}");
    assert_eq!(presented("auth"), 1);
    let replay = run("auth", "hook", "", Some(input), None);
    assert!(!context(&replay).contains(marker), "{replay}");
    assert!(
        !context(&replay).contains("matches an outstanding delivery"),
        "{replay}"
    );
    assert_eq!(presented("auth"), 1);

    run("long", "seed", &"LONG_BODY_".repeat(4000), None, None);
    let prompt = fs::read_to_string(root.join("long.prompt")).unwrap();
    let inbox = prompt
        .split_once("If none arrived, run this before you answer: ")
        .unwrap()
        .1
        .lines()
        .next()
        .unwrap();
    let output = run(
        "long",
        "hook",
        "",
        Some(
            json!({"hook_event_name":"UserPromptSubmit", "session_id":"offline-session", "prompt":note_for(&prompt)}),
        ),
        None,
    );
    let text = context(&output);
    assert!(
        text.chars().count() <= 9500,
        "context size {}",
        text.chars().count()
    );
    assert!(text.contains("message shortened"), "{text}");
    assert!(
        text.contains(inbox),
        "missing exact bound inbox: {inbox}\n{text}"
    );
    assert_eq!(presented("long"), 1);
    fs::remove_dir_all(root).unwrap();
}
