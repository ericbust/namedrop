//! Dispatch through the real HC adapter against an isolated RPC peer.
#![cfg(all(feature = "test-support", target_os = "macos"))]
use namedrop::{mux::*, *};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const BODY: &str = "HC_DISPATCH_PRIVATE_BODY";
const PLACEHOLDER: &str = "Ask Codex to do anything";
struct Ids(AtomicU64);
impl IdGenerator for Ids {
    fn next_id(&self, kind: &str) -> String {
        format!("dispatch-{kind}-{}", self.0.fetch_add(1, Ordering::Relaxed))
    }
}
struct TestClock;
impl Clock for TestClock {
    fn now_unix_ms(&self) -> u64 {
        1000
    }
    fn wait_ms(&self, _: u64) {}
}

fn incarnation() -> String {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>();
    // The kernel fills this exactly sized process-info buffer for this process.
    let written = unsafe {
        libc::proc_pidinfo(
            std::process::id() as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size as i32,
        )
    };
    assert_eq!(written as usize, size);
    let info = unsafe { info.assume_init() };
    format!(
        "{}@{}",
        std::process::id(),
        info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec
    )
}

fn frame(stream: &mut UnixStream, channel: u32, payload: &[u8]) {
    stream.write_all(&channel.to_le_bytes()).unwrap();
    stream.write_all(&[0]).unwrap();
    stream
        .write_all(&(payload.len() as u32).to_le_bytes())
        .unwrap();
    stream.write_all(payload).unwrap();
}

#[derive(Clone, Copy, Debug)]
enum Observer {
    Complete,
    RefuseFramed,
    Incomplete,
}

struct Peer {
    root: PathBuf,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    sends: Arc<Mutex<Vec<Value>>>,
}
impl Peer {
    fn start(
        status: &'static str,
        draft: Option<&'static str>,
        unread: bool,
        agent: AgentRuntime,
        paint: Option<String>,
        observer: Observer,
    ) -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let root = PathBuf::from(format!(
            "/tmp/nd-hcd-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("work")).unwrap();
        let listener = UnixListener::bind(root.join("rpc.sock")).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let sends = Arc::new(Mutex::new(Vec::new()));
        let recorded = sends.clone();
        let program = incarnation();
        let agent = agent.as_str();
        let binding = json!({"endpoint":"hc:test","terminal":"t7","created_ms":42,"program":10,"foreground":program,"agent":program,"runtime":agent,"session":"fixture-session"});
        let terminal = json!({"address":"t7","state":"live","labels":{"herdr.space":"sp1","herdr.tab":"tb1","namedrop.session":binding.to_string()},"cwd":root.join("work"),"created_ms":42,"pid":10,"foreground":{"pid":std::process::id()},"reported":true,"rows":24,"cols":120,"status":{"app":agent,"state":status}});
        let folder = root.join("work");
        let worker = thread::spawn(move || {
            for connection in listener.incoming() {
                let mut stream = connection.unwrap();
                if stopped.load(Ordering::Relaxed) {
                    break;
                }
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut line = String::new();
                if BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap()
                    == 0
                {
                    continue;
                }
                let request: Value = serde_json::from_str(&line).unwrap();
                assert!(request["params"].get("caller").is_none());
                let method = request["method"].as_str().unwrap();
                if method == "hello" {
                    assert_eq!(request["params"]["framed"], true);
                    writeln!(
                        stream,
                        "{}",
                        json!({"jsonrpc":"2.0","id":request["id"],"result":{"framed":!matches!(observer, Observer::RefuseFramed)}})
                    )
                    .unwrap();
                    if matches!(observer, Observer::RefuseFramed) {
                        let mut extra = [0];
                        assert_eq!(stream.read(&mut extra).unwrap(), 0);
                        continue;
                    }
                    let mut header = [0u8; 9];
                    stream.read_exact(&mut header).unwrap();
                    assert_eq!(&header[..5], &[0, 0, 0, 0, 0]);
                    let mut payload =
                        vec![0; u32::from_le_bytes(header[5..9].try_into().unwrap()) as usize];
                    stream.read_exact(&mut payload).unwrap();
                    let attach: Value = serde_json::from_slice(&payload).unwrap();
                    assert_eq!(attach["method"], "terminal.attach");
                    assert_eq!(attach["params"]["observe"], true);
                    assert_eq!(attach["params"]["history"], 0);
                    assert!(attach["params"].get("caller").is_none());
                    if unread {
                        frame(&mut stream,0,json!({"jsonrpc":"2.0","id":attach["id"],"error":{"code":-32000,"message":"fixture unavailable","data":{"kind":"unavailable"}}}).to_string().as_bytes());
                    } else {
                        frame(&mut stream,0,json!({"jsonrpc":"2.0","id":attach["id"],"result":{"channel":1,"terminal":terminal,"resize_notifications":true,"automatic_input":true}}).to_string().as_bytes());
                        let held = draft
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("\x1b[2m{PLACEHOLDER}\x1b[0m"));
                        let paint = paint.clone().unwrap_or_else(|| format!(
                            "\x18\x1b[!p\x1b[H\x1b[2J› {held}\r\n\r\n  GPT-6.2-Sol\r\n ⚠ 2 warnings\x1b[?9001l"
                        ));
                        let paint = if matches!(observer, Observer::Incomplete) {
                            paint.strip_suffix("\x1b[?9001l").unwrap().to_owned()
                        } else {
                            paint
                        };
                        frame(&mut stream, 1, paint.as_bytes());
                        let mut credit = [0u8; 13];
                        stream.read_exact(&mut credit).unwrap();
                        assert_eq!(credit[4], 1);
                        if matches!(observer, Observer::Incomplete) {
                            let mut extra = [0];
                            assert_eq!(stream.read(&mut extra).unwrap(), 0);
                        }
                    }
                    continue;
                }
                let result = match method {
                    "server.status" => json!({"core":{"id":"test"},"pid":std::process::id()}),
                    "terminal.list" => json!({"terminals":[terminal]}),
                    "terminal.get" => terminal.clone(),
                    "doc.get" => {
                        json!({"value":{"spaces":[{"id":"sp1","folder":folder,"tabs":[{"id":"tb1","name":"test"}]}]},"version":1})
                    }
                    "terminal.label" => json!({}),
                    "terminal.read" => {
                        json!({"text":format!("› {}\n\n  GPT-6.2-Sol\n ⚠ 2 warnings",draft.unwrap_or(PLACEHOLDER)),"complete":true,"how":"screen"})
                    }
                    "terminal.send" => {
                        recorded.lock().unwrap().push(request["params"].clone());
                        json!({"status":"working","started":true,"turn":1})
                    }
                    other => panic!("unexpected RPC {other}; unread={unread}"),
                };
                writeln!(
                    stream,
                    "{}",
                    json!({"jsonrpc":"2.0","id":request["id"],"result":result})
                )
                .unwrap();
                let mut end = [0u8; 1];
                assert_eq!(stream.read(&mut end).unwrap(), 0);
            }
        });
        Self {
            root,
            stop,
            worker: Some(worker),
            sends,
        }
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = UnixStream::connect(self.root.join("rpc.sock"));
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn dispatch(status: &'static str, draft: Option<&'static str>, unread: bool, expected: bool) {
    dispatch_composer(status, draft, unread, expected, AgentRuntime::Codex, None);
}

fn dispatch_composer(
    status: &'static str,
    draft: Option<&'static str>,
    unread: bool,
    expected: bool,
    agent: AgentRuntime,
    paint: Option<String>,
) {
    dispatch_observer(
        status,
        draft,
        unread,
        expected,
        agent,
        paint,
        Observer::Complete,
    );
}

fn dispatch_observer(
    status: &'static str,
    draft: Option<&'static str>,
    unread: bool,
    expected: bool,
    agent: AgentRuntime,
    paint: Option<String>,
    observer: Observer,
) {
    let peer = Peer::start(status, draft, unread, agent, paint, observer);
    let state = peer.root.join("state");
    let home = peer.root.join("home");
    let cwd = peer.root.join("work");
    let mux = mux::connect(
        &state,
        &Endpoint::parse(&format!("hc:{}", peer.root.join("rpc.sock").display())),
        if matches!(observer, Observer::Complete) {
            Budget::ADAPTER_DEFAULT
        } else {
            Budget {
                timeout: Duration::from_millis(200),
                ..Budget::ADAPTER_DEFAULT
            }
        },
        Arc::default(),
    )
    .unwrap();
    let ids = Ids(AtomicU64::new(1));
    let runtime = LifecycleRuntime {
        state_directory: &state,
        home_directory: Some(&home),
        agent_config: AgentConfigDirectories::default(),
        cwd: &cwd,
        workspace_id: Some("sp1"),
        current_pane_id: Some("t7"),
        session_socket_id: "hc:test",
        mux: &mux,
        clock: &TestClock,
        ids: &ids,
    };
    let ns = StateNamespace::for_space("hc:test", "sp1");
    let by = MutationAttribution::new(ActorKind::Human, "fixture", 1);
    let address = PaneAddressId::new("recipient");
    StateStore::open(&state)
        .unwrap()
        .transaction(|tx| {
            tx.activate_worktree(&ns, &by)?;
            tx.create_pane_address(
                &ns,
                &PaneAddressDraft {
                    id: address.clone(),
                    role_id: PaneRoleId::new("role"),
                    role_name: "reviewer".into(),
                    role_description: "Fixture recipient".into(),
                    alias: "reviewer".into(),
                },
                &by,
            )?;
            tx.bind_pane(&ns, &PaneBindingId::new("binding"), &address, "t7", &by)?;
            tx.observe_agent_session(
                &ns,
                "observation",
                &address,
                &AgentSessionId::new("fixture-session"),
                status,
                &by,
            )?;
            tx.complete_reconciliation(&ns)
        })
        .unwrap();
    let challenge = issue_registration_challenge(&address, agent, &runtime).unwrap();
    execute_integration_operation("register",json!({"runtime":agent.as_str(),"protocol_version":"collab/v1","nonce":challenge.nonce,"capabilities":complete_capability_profile()}),&runtime).unwrap();
    let operator = LifecycleRuntime {
        current_pane_id: None,
        ..runtime
    };
    let started = Instant::now();
    let receipt =
        send_operator_message("request", &format!("@reviewer {BODY}"), None, &operator).unwrap();
    drain_mailboxes(&operator).unwrap();
    if matches!(observer, Observer::Incomplete) {
        assert!(started.elapsed() >= Duration::from_millis(200));
    }
    if !matches!(observer, Observer::Complete) {
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{observer:?} did not hold within the bounded observation calls"
        );
    }
    let db = rusqlite::Connection::open(state.join("namedrop.sqlite3")).unwrap();
    let attempts: i64 = db
        .query_row("SELECT count(*) FROM delivery_attempts", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(
        attempts,
        i64::from(expected),
        "{status}: incorrect attempt count"
    );
    let sends = peer.sends.lock().unwrap();
    assert_eq!(sends.len(), usize::from(expected));
    if expected {
        assert_eq!(receipt["drain"]["submitted"].as_array().unwrap().len(), 1);
        let acknowledged: i64 = db
            .query_row(
                "SELECT count(*) FROM delivery_attempt_state WHERE state='acknowledged'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(acknowledged, 1);
        let sent = &sends[0];
        let text = sent["text"].as_str().unwrap();
        assert!(sent.get("caller").is_none());
        if status == "done" {
            assert!(sent.get("if").is_none());
            assert!(text.starts_with(": Namedrop message "));
            assert!(!text.contains(BODY));
            assert!(!text.contains(['\n', '\r']));
        } else {
            assert_eq!(sent["if"], "idle");
            assert!(text.contains(BODY), "{text}");
        }
    }
}
#[test]
fn done_placeholder_dispatches_note() {
    dispatch("done", None, false, true);
}
#[test]
fn idle_placeholder_dispatches_body() {
    dispatch("idle", None, false, true);
}
#[test]
fn plain_draft_holds() {
    dispatch("idle", Some("my unsent draft"), false, false);
}
#[test]
fn placeholder_text_typed_by_person_holds() {
    dispatch("idle", Some(PLACEHOLDER), false, false);
}
#[test]
fn working_holds() {
    dispatch("working", None, false, false);
}
#[test]
fn blocked_holds() {
    dispatch("blocked", None, false, false);
}
#[test]
fn unread_styled_screen_holds() {
    dispatch("idle", None, true, false);
}

#[test]
fn claude_idle_done_and_real_draft_dispatch() {
    for status in ["idle", "done"] {
        for draft in [None, Some("my unsent draft")] {
            let held = draft.unwrap_or("\x1b[2mTry asking a question\x1b[0m");
            let paint = format!(
                "\x18\x1b[!p\x1b[H\x1b[2J────────────────────\r\n❯ {held}\r\n────────────────────\x1b[?9001l"
            );
            dispatch_composer(
                status,
                draft,
                false,
                draft.is_none(),
                AgentRuntime::ClaudeCode,
                Some(paint),
            );
        }
    }
}

#[test]
fn refused_framing_and_incomplete_paint_hold_both_agents_within_budget() {
    for agent in [AgentRuntime::ClaudeCode, AgentRuntime::Codex] {
        for observer in [Observer::RefuseFramed, Observer::Incomplete] {
            dispatch_observer("idle", None, false, false, agent, None, observer);
        }
    }
}

#[test]
fn osc_embedded_escape_keeps_both_agent_drafts_held() {
    for status in ["idle", "done"] {
        for agent in [AgentRuntime::ClaudeCode, AgentRuntime::Codex] {
            let composer = match agent {
                AgentRuntime::ClaudeCode => {
                    "────────────────────\r\n❯ unsent draft\r\n────────────────────"
                }
                AgentRuntime::Codex => "› unsent draft\r\n\r\n  GPT-6.2-Sol",
                AgentRuntime::Antigravity => unreachable!("Antigravity has no prompt reader"),
            };
            let paint = format!(
                "\x18\x1b[!p\x1b[H\x1b[2J\x1b]2;t\x1b\x07{composer}\x1b]2;u\x07\x1b[?9001l"
            );
            dispatch_composer(status, None, false, false, agent, Some(paint));
        }
    }
}

#[test]
fn composer_fixtures_dispatch_empty_and_hold_typed_text() {
    let fixtures: Value =
        serde_json::from_str(include_str!("../src/mux/hc/fixtures/composers.json")).unwrap();
    for fixture in fixtures["cases"].as_array().unwrap() {
        let agent: AgentRuntime = serde_json::from_value(fixture["agent"].clone()).unwrap();
        for status in ["idle", "done"] {
            eprintln!("{} {status}", fixture["name"]);
            dispatch_composer(
                status,
                None,
                false,
                !fixture["draft"].as_bool().unwrap(),
                agent,
                Some(fixture["paint"].as_str().unwrap().to_owned()),
            );
        }
    }
}

#[test]
fn malformed_composer_paints_hold_both_agents() {
    for agent in [AgentRuntime::ClaudeCode, AgentRuntime::Codex] {
        dispatch_composer(
            "idle",
            None,
            false,
            false,
            agent,
            Some("\x18\x1b[!p\x1b[H\x1b[2J\x1b[8P\x1b[?9001l".into()),
        );
    }
}

#[test]
#[ignore = "requires the scratch-shell observer probe"]
fn observed_scratch_screen() {
    let socket = PathBuf::from(std::env::var("ND_HC_OBSERVE_SOCKET").unwrap());
    assert!(socket.starts_with("/private/tmp") || socket.starts_with("/tmp"));
    let terminal = std::env::var("ND_HC_OBSERVE_TERMINAL").unwrap();
    let mux = connect(
        socket.parent().unwrap(),
        &Endpoint::parse(&format!("hc:{}", socket.display())),
        Budget::ADAPTER_DEFAULT,
        Arc::default(),
    )
    .unwrap();
    let screen = mux
        .screen(
            &PaneId::new(&terminal),
            ScreenRequest {
                lines: 40,
                wrap: Wrap::AsDrawn,
                style: Style::Ansi,
            },
        )
        .unwrap();
    assert!(
        screen
            .text
            .contains("\x1b[2mAsk Codex to do anything\x1b[0m")
    );
    assert!(screen.text.contains("GPT test · warnings"));
    let plain = mux
        .screen(
            &PaneId::new(&terminal),
            ScreenRequest {
                lines: 40,
                wrap: Wrap::AsDrawn,
                style: Style::Plain,
            },
        )
        .unwrap();
    assert!(!plain.text.contains('\x1b'));
    assert!(plain.text.contains(PLACEHOLDER));
}

#[test]
fn antigravity_captures_dispatch_through_the_app_adapter() {
    for (vt, status, deliver) in [
        (
            include_str!("fixtures/between-turns/antigravity-1.5.28-idle-empty.vt"),
            "idle",
            true,
        ),
        (
            include_str!("fixtures/between-turns/antigravity-1.5.28-idle-cleared.vt"),
            "idle",
            true,
        ),
        (
            include_str!("fixtures/between-turns/antigravity-1.5.28-idle-draft.vt"),
            "idle",
            false,
        ),
        (
            include_str!("fixtures/between-turns/antigravity-1.5.28-working.vt"),
            "working",
            false,
        ),
        (
            include_str!("fixtures/between-turns/antigravity-1.5.28-working-queued.vt"),
            "idle",
            false,
        ),
        (
            include_str!("fixtures/between-turns/antigravity-1.5.28-done-idle.vt"),
            "done",
            true,
        ),
    ] {
        let mut drawn = vt.replace('\n', "\r\n");
        // Rex dumps use blank runs; the app formatter paints literal spaces.
        for columns in 1..=80 {
            drawn = drawn.replace(&format!("\x1b[{columns}C"), &" ".repeat(columns));
        }
        let paint = format!("\x18\x1b[!p\x1b[H\x1b[2J{drawn}\x1b[?9001l");
        dispatch_composer(
            status,
            None,
            false,
            deliver,
            AgentRuntime::Antigravity,
            Some(paint),
        );
    }
}
