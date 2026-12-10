//! Offline note authentication fixtures and the real delivery path used by
//! hc_delivery.py. Live dispatch preserves PaneInput's delivery ownership and
//! delegates to the actual hc adapter; no successful input outcome is seeded.
#![cfg(feature = "test-support")]
#[path = "support/binary.rs"]
mod binary;

use namedrop::{
    mux::{
        fake::{FakeMux, SentInput},
        *,
    },
    *,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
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

/// Observes the real dispatch without replacing its input or outcome.
struct RecordedMux {
    inner: Arc<dyn Mux>,
    prompt_path: PathBuf,
    dispatch: bool,
}
impl MuxRead for RecordedMux {
    fn endpoint(&self) -> &Endpoint {
        self.inner.endpoint()
    }
    fn survey(&self, scope: Scope<'_>, depth: Depth) -> Result<Survey, MuxError> {
        self.inner.survey(scope, depth)
    }
    fn screen(&self, pane: &PaneId, request: ScreenRequest) -> Result<Screen, MuxError> {
        let screen = self.inner.screen(pane, request)?;
        println!("ND_HC_SCREEN {:?}", screen.text);
        Ok(screen)
    }
    fn process(&self, pane: &PaneId) -> Result<PaneProcess, MuxError> {
        self.inner.process(pane)
    }
    fn tab_label(&self, tab: &TabId) -> Result<Option<String>, MuxError> {
        self.inner.tab_label(tab)
    }
    fn integration_root(&self) -> Result<Option<PathBuf>, MuxError> {
        self.inner.integration_root()
    }
    fn within<'a>(&'a self, allowance: Allowance<'a>) -> Box<dyn MuxRead + 'a> {
        self.inner.within(allowance)
    }
}
impl MuxAct for RecordedMux {
    fn apply(&self, effect: &Effect) -> Result<Applied, MuxError> {
        match effect {
            Effect::Identify { .. }
            | Effect::Badges { .. }
            | Effect::RenameTab { .. }
            | Effect::Notify { .. } => {
                // Lane E owns these cosmetic effects; record their omission.
                println!("ND_HC_UNSUPPORTED_EFFECT {effect:?}");
                Ok(Applied::Unsupported)
            }
            _ => self.inner.apply(effect),
        }
    }
    fn open_space(&self, cwd: &str, label: &str) -> Result<NewSpace, MuxError> {
        self.inner.open_space(cwd, label)
    }
    fn open_tab(&self, space: &SpaceId, cwd: &str, label: &str) -> Result<NewTab, MuxError> {
        self.inner.open_tab(space, cwd, label)
    }
    fn close(&self, closing: &Closing) -> Result<(), MuxError> {
        self.inner.close(closing)
    }
}
impl MuxInput for RecordedMux {
    fn deliver(&self, input: PaneInput<'_>) -> InputOutcome {
        if self.dispatch
            && let InputKind::Prompt(request) = input.kind()
        {
            assert!(!self.prompt_path.exists(), "a delivery was typed twice");
            fs::write(&self.prompt_path, request.text).unwrap();
        }
        let result = self.inner.deliver(input);
        println!("ND_HC_INPUT_OUTCOME {result:?}");
        if self.dispatch {
            assert_eq!(result, InputOutcome::Delivered);
        }
        result
    }
}

#[test]
#[ignore = "requires hc_delivery.py scratch environment"]
fn live_note() {
    let root = PathBuf::from(std::env::var("ND_HC_LIVE_ROOT").unwrap());
    let mode = std::env::var("ND_HC_LIVE_MODE").unwrap();
    let state = PathBuf::from(std::env::var("ND_HC_LIVE_STATE").unwrap());
    let cwd = root.join("work/claude");
    let endpoint = std::env::var("ND_HC_LIVE_ENDPOINT").unwrap();
    let session = std::env::var("ND_HC_LIVE_SESSION").unwrap();
    let pane = std::env::var("ND_HC_TEST_TERMINAL").unwrap();
    let space = std::env::var("ND_HC_LIVE_SPACE").unwrap_or_else(|_| "live-space".into());
    let prompts = Arc::new(Mutex::new(Vec::<String>::new()));
    let discovery_endpoint =
        std::env::var("ND_HC_LIVE_DISCOVERY_ENDPOINT").unwrap_or_else(|_| endpoint.clone());
    let fake = FakeMux::world()
        .endpoint(&discovery_endpoint)
        .space(&space)
        .checkout(&cwd)
        .pane(&pane)
        .tab("live-tab")
        .claude()
        .session(&session)
        .idle()
        .build();
    let captured = Arc::clone(&prompts);
    fake.on_input(move |_, attempt| {
        if let SentInput::Prompt(prompt) = &attempt.input {
            captured.lock().unwrap().push(prompt.clone());
        }
    });
    let live = std::env::var_os("ND_HC_LIVE_REAL").is_some();
    let actual = live.then(|| RecordedMux {
        inner: mux::connect(
            &state,
            &Endpoint::parse(&endpoint),
            Budget::ADAPTER_DEFAULT,
            Arc::default(),
        )
        .unwrap(),
        prompt_path: PathBuf::from(std::env::var("ND_HC_LIVE_PROMPT").unwrap()),
        dispatch: matches!(mode.as_str(), "dispatch" | "doctor"),
    });
    if let Some(actual) = &actual {
        run_fixture(
            &root, &state, &cwd, actual, &session, &pane, &space, &mode, &prompts,
        );
    } else {
        // Only the deterministic offline authentication fixture seeds acceptance.
        fake.answer(&pane, InputOutcome::Delivered);
        run_fixture(
            &root, &state, &cwd, &fake, &session, &pane, &space, &mode, &prompts,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn run_fixture(
    root: &Path,
    state: &Path,
    cwd: &Path,
    mux: &impl Mux,
    session: &str,
    pane: &str,
    space: &str,
    mode: &str,
    prompts: &Mutex<Vec<String>>,
) {
    let endpoint = mux.endpoint().key.clone();
    let clock = SystemClock;
    let ids = Ids(AtomicU64::new(1));
    let home = root.join("home");
    let runtime = LifecycleRuntime {
        state_directory: state,
        home_directory: Some(&home),
        agent_config: AgentConfigDirectories::default(),
        cwd,
        workspace_id: Some(space),
        current_pane_id: Some(pane),
        session_socket_id: &endpoint,
        mux,
        clock: &clock,
        ids: &ids,
    };
    if matches!(mode, "seed" | "dispatch" | "registration") {
        let ns = StateNamespace::for_space(&endpoint, space);
        let by = MutationAttribution::new(ActorKind::Human, "live-test", 1);
        StateStore::open(state)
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
                    pane,
                    &by,
                )?;
                tx.observe_agent_session(
                    &ns,
                    "live-observation",
                    &draft.id,
                    &AgentSessionId::new(session),
                    "idle",
                    &by,
                )?;
                tx.complete_reconciliation(&ns)
            })
            .unwrap();
        if mode == "registration" {
            let result = execute_lifecycle_operation("event.agent-status-changed", json!({
                "type":"pane_agent_status_changed", "pane_id":pane, "workspace_id":space,
                "agent_status":"done", "agent":"claude-code", "display_agent":"claude-code", "state_labels":{}
            }), &runtime).unwrap();
            let db = rusqlite::Connection::open(state.join("namedrop.sqlite3")).unwrap();
            let transitions: Vec<String> = db.prepare("SELECT transition_kind FROM transition_facts WHERE entity_kind = 'integration_registration' ORDER BY worktree_order").unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
            assert!(
                !transitions.is_empty(),
                "registration never reached onboarding"
            );
            assert_eq!(transitions.last().unwrap(), "registered", "{transitions:?}");
            let counts = || {
                (
                    db.query_row("SELECT count(*) FROM integration_registrations", [], |row| row.get::<_, i64>(0)).unwrap(),
                    db.query_row("SELECT count(*) FROM transition_facts WHERE entity_kind='integration_registration'", [], |row| row.get::<_, i64>(0)).unwrap(),
                )
            };
            let before = counts();
            assert_eq!(before.0, 1);
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM integration_registrations WHERE active=1",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
                1
            );
            for _ in 0..3 {
                execute_lifecycle_operation("event.agent-status-changed", json!({
                    "type":"pane_agent_status_changed", "pane_id":pane, "workspace_id":space,
                    "agent_status":"done", "agent":"claude-code", "display_agent":"claude-code", "state_labels":{}
                }), &runtime).unwrap();
                assert_eq!(counts(), before);
            }
            assert!(
                !transitions
                    .iter()
                    .any(|state| matches!(state.as_str(), "dispatching" | "submitted" | "invoked"))
            );
            assert!(!transitions.iter().any(|state| state == "failed"));
            println!(
                "ND_HC_REGISTRATION {}",
                json!({"transitions":transitions,"event":result,"registration_rows":before.0,"registration_facts":before.1,"repeated_passes":3})
            );
            return;
        }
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
        let receipt =
            send_operator_message(&request, &format!("@reviewer {source}"), None, &operator)
                .unwrap();
        let drained = drain_mailboxes(&operator).unwrap();
        println!(
            "ND_HC_DISPATCH {}",
            json!({"receipt":receipt,"drain":drained})
        );
        if mode == "seed" {
            let prompts = prompts.lock().unwrap();
            assert_eq!(prompts.len(), 1, "expected one durable pointer");
            fs::write(std::env::var("ND_HC_LIVE_PROMPT").unwrap(), &prompts[0]).unwrap();
        }
    } else if mode == "doctor" {
        let accepted = request_doctor_assistance(&runtime, session).unwrap();
        println!("ND_HC_DOCTOR {accepted}");
    } else if matches!(mode, "doctor-hook" | "doctor-replay") {
        let mut input = String::new();
        io::stdin().read_to_string(&mut input).unwrap();
        let output = execute_user_prompt_submit_hook(&input, &runtime).unwrap_or_else(|| json!({}));
        println!("ND_HC_HOOK_RESULT {output}");
    } else if mode == "stop" {
        use namedrop::final_reply::{
            FinalText, HostTurn, StopFacts, mark_stopped, settle_at_stop, turn_tasks,
        };
        let mut raw = String::new();
        io::stdin().read_to_string(&mut raw).unwrap();
        let input: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(input["hook_event_name"], "Stop");
        assert_eq!(input["session_id"], session);
        let turn = HostTurn::from_ids(input["prompt_id"].as_str(), input["turn_id"].as_str())
            .expect("real Stop lacked turn identity");
        let running_tasks: Vec<String> = input["background_tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|task| matches!(task["status"].as_str(), Some("running" | "pending")))
            .map(|task| task["id"].as_str().unwrap_or_default().to_owned())
            .collect();
        let tasks = turn_tasks(
            &fs::read(input["transcript_path"].as_str().unwrap()).unwrap(),
            true,
            input["prompt_id"].as_str().unwrap(),
        );
        let stop = StopFacts {
            session: session.into(),
            turn: Some(turn.clone()),
            read_turn: tasks.started.is_some(),
            started_tasks: tasks.started.unwrap_or_else(|| running_tasks.clone()),
            notified_tasks: tasks.notified,
            paused_tasks: tasks.paused,
            ended_tasks: tasks.ended,
            running_tasks,
            text: FinalText::bounded(input["last_assistant_message"].as_str().unwrap()),
        };
        let now = clock.now_unix_ms();
        mark_stopped(state, &endpoint, session, &turn, now);
        settle_at_stop(state, &endpoint, &stop, now, &mut |bound| {
            assert_eq!(bound.state, state);
            assert_eq!(bound.socket, endpoint);
            assert_eq!(bound.workspace, space);
            assert_eq!(bound.pane, pane);
            match bound.operation {
                "reply" => execute_message_operation(
                    "reply",
                    expand_attempt_reply(bound.input, Some(state))?,
                    &runtime,
                )
                .map_err(|error| error.to_string()),
                operation => execute_integration_operation(operation, bound.input, &runtime),
            }
        });
        println!("ND_HC_HOOK_RESULT {{}}");
    } else {
        let mut input = String::new();
        io::stdin().read_to_string(&mut input).unwrap();
        let output = execute_user_prompt_submit_hook(&input, &runtime).unwrap_or_else(|| json!({}));
        if std::env::var_os("ND_HC_LIVE_REAL").is_some() {
            let inbox =
                execute_integration_operation("delivery.inbox", json!({}), &runtime).unwrap();
            println!("ND_HC_INBOX {inbox}");
        }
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
