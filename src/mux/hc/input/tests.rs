use super::*;
use crate::pane_effects::{InputOwner, PaneEffects};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    sync::{Arc, Mutex, atomic::AtomicBool},
    thread,
};

struct Scratch(std::path::PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::path::PathBuf::from(format!(
            "/tmp/ndhi-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        Self(path)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn terminal() -> Value {
    json!({"address":"t7","state":"live","created_ms":42,"cwd":"/tmp",
        "labels":{"herdr.space":"sp1","herdr.tab":"tb1"},"pid":10,
        "foreground":{"pid":11},"status":{"app":"claude-code","state":"idle"},
        "reported":true,"rows":30})
}
fn doctor_terminal() -> Value {
    use crate::mux::processes::{LocalProcesses, LocalRead, ThisMachine};
    let pid = std::process::id();
    let LocalRead::Alive(process) = ThisMachine.read(pid) else {
        panic!("test process is live")
    };
    let mut t = terminal();
    t["foreground"]["pid"] = pid.into();
    t["labels"]["namedrop.session"] = serde_json::to_string(&super::super::binding::Binding {
        endpoint: "hc:test".into(),
        terminal: "t7".into(),
        created_ms: 42,
        program: 10,
        foreground: process.incarnation.0.clone(),
        agent: process.incarnation.0,
        runtime: "claude-code".into(),
        session: "doctor-session".into(),
    })
    .unwrap()
    .into();
    t
}
fn expected(terminal: &Value) -> AgentIdentity {
    super::super::read::pane_facts_bound(
        wire::decode(terminal.clone()).unwrap(),
        &Endpoint::parse("hc:test"),
    )
    .unwrap()
    .agent
    .unwrap()
}
struct TestMux {
    mux: HcMux,
    state: Scratch,
    requests: Arc<Mutex<Vec<Value>>>,
    server: Option<thread::JoinHandle<()>>,
}
impl TestMux {
    fn new(replies: Vec<(&'static str, Value)>, budget: Budget, delay_input: bool) -> Self {
        Self::with_before_reply(replies, budget, delay_input, |_| {})
    }
    fn with_before_reply(
        replies: Vec<(&'static str, Value)>,
        budget: Budget,
        delay_input: bool,
        mut before_reply: impl FnMut(&Value) + Send + 'static,
    ) -> Self {
        let state = Scratch::new();
        let path = state.path().join("s");
        let listener = UnixListener::bind(&path).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let observed = requests.clone();
        let server = thread::spawn(move || {
            for (method, reply) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], method);
                assert!(request["params"].get("caller").is_none());
                assert!(request["params"].get("force").is_none());
                observed.lock().unwrap().push(request.clone());
                before_reply(&request);
                if delay_input && method == "terminal.send" {
                    thread::sleep(Duration::from_millis(80));
                }
                let mut envelope = json!({"jsonrpc":"2.0","id":request["id"]});
                let field = if reply.get("error").is_some() {
                    "error"
                } else {
                    "result"
                };
                envelope[field] = reply.get("error").cloned().unwrap_or(reply);
                let _ = writeln!(stream, "{envelope}");
            }
        });
        Self {
            mux: HcMux {
                socket: super::super::rpc::Socket::new(
                    path,
                    budget,
                    Arc::new(AtomicBool::new(false)),
                ),
                endpoint: Endpoint::parse("hc:test"),
            },
            state,
            requests,
            server: Some(server),
        }
    }
    fn doctor_destination(&self) -> crate::hc_assistance::Destination {
        crate::hc_assistance::Destination {
            state_directory: self.state.path().to_owned(),
            endpoint: "hc:runtime-key".into(),
            now_ms: 100,
        }
    }
    fn prompt(&self, expect: &AgentIdentity) -> InputOutcome {
        self.prompt_with_owner(
            expect,
            &InputOwner::delivery(
                &crate::StateNamespace::for_space("hc:test", "sp1"),
                &crate::DeliveryAttemptId::new("attempt"),
                &crate::PaneBindingId::new("binding"),
                &crate::AgentSessionId::new("session"),
            ),
        )
    }
    fn prompt_with_owner(&self, expect: &AgentIdentity, owner: &InputOwner) -> InputOutcome {
        let effects = PaneEffects::acquire(self.state.path(), "hc:test", "t7").unwrap();
        effects.prompt(
            &self.mux,
            owner,
            PromptRequest {
                expect,
                text: "hello",
                between_turns: None,
            },
        )
    }
    fn doctor_prompt(&self, expect: &AgentIdentity) -> InputOutcome {
        let effects = PaneEffects::acquire(self.state.path(), "hc:test", "t7").unwrap();
        effects.doctor_prompt(
            &self.mux,
            &self.doctor_destination(),
            PromptRequest {
                expect,
                text: "hello",
                between_turns: None,
            },
        )
    }
    fn finish(mut self) -> Vec<Value> {
        self.server.take().unwrap().join().unwrap();
        self.requests.lock().unwrap().clone()
    }
}
#[test]
fn idle_prompt_uses_native_gate_through_mux_input() {
    let t = terminal();
    let expect = expected(&t);
    let test = TestMux::new(
        vec![
            ("terminal.get", t),
            (
                "terminal.send",
                json!({"status":"idle","started":true,"turn":0}),
            ),
        ],
        Budget::ADAPTER_DEFAULT,
        false,
    );
    assert_eq!(test.prompt(&expect), InputOutcome::Delivered);
    let requests = test.finish();
    assert_eq!(
        requests[1]["params"],
        json!({"terminal":"t7","text":"hello","if":"idle"})
    );
    assert!(INPUT_BUDGET.timeout >= Duration::from_secs(60));
}
#[test]
fn boot_busy_auth_error_null_and_stale_identity_never_type() {
    let base = terminal();
    let expect = expected(&base);
    let mut cases = Vec::new();
    for state in ["working", "blocked", "error", "future"] {
        let mut t = base.clone();
        t["status"]["state"] = state.into();
        cases.push(t);
    }
    for kind in ["permission", "question", "auth"] {
        let mut t = base.clone();
        t["status"]["state"] = "blocked".into();
        t["status"]["kind"] = kind.into();
        cases.push(t);
    }
    let mut boot = base.clone();
    boot["reported"] = false.into();
    cases.push(boot);
    let mut null = base.clone();
    null["status"] = Value::Null;
    cases.push(null);
    let mut changed = base.clone();
    changed["foreground"]["pid"] = 12.into();
    cases.push(changed);
    let mut gone = base.clone();
    gone["state"] = "finished".into();
    cases.push(gone);
    let mut no_program = base;
    no_program["foreground"] = Value::Null;
    cases.push(no_program);
    for t in cases {
        let test = TestMux::new(
            vec![("terminal.get", t.clone())],
            Budget::ADAPTER_DEFAULT,
            false,
        );
        assert!(
            matches!(
                test.prompt(&expect),
                InputOutcome::Declined(..) | InputOutcome::Refused(_)
            ),
            "{t}"
        );
        assert_eq!(test.finish().len(), 1);
    }
}
#[test]
fn line_sanitizes_control_characters_and_agent_keys_require_an_agent() {
    let mut shell = terminal();
    shell["status"] = Value::Null;
    shell["reported"] = false.into();
    let test = TestMux::new(
        vec![
            ("terminal.get", shell.clone()),
            (
                "terminal.send",
                json!({"status":null,"started":null,"turn":0}),
            ),
            ("terminal.get", shell),
        ],
        Budget::ADAPTER_DEFAULT,
        false,
    );
    let effects = PaneEffects::acquire(test.state.path(), "hc:test", "t7").unwrap();
    assert_eq!(
        effects.run_terminal(&test.mux, &InputOwner::Other, "echo\tgood\u{1b}"),
        InputOutcome::Delivered
    );
    assert!(matches!(
        effects.delete_claude_code_input(&test.mux, 1),
        InputOutcome::Declined(..)
    ));
    drop(effects);
    let requests = test.finish();
    assert_eq!(requests[1]["params"]["text"], "echo good ");
}
#[test]
fn keys_reach_blocked_agents_and_preserve_order() {
    let mut t = terminal();
    t["status"]["state"] = "blocked".into();
    let test = TestMux::new(
        vec![
            ("terminal.get", t),
            ("terminal.keys", json!({"status":"blocked","turn":1})),
        ],
        Budget::ADAPTER_DEFAULT,
        false,
    );
    let effects = PaneEffects::acquire(test.state.path(), "hc:test", "t7").unwrap();
    assert_eq!(
        effects.delete_claude_code_input(&test.mux, 2),
        InputOutcome::Delivered
    );
    drop(effects);
    assert_eq!(
        test.finish()[1]["params"]["keys"],
        json!(["ctrl+u", "ctrl+u"])
    );
    assert_eq!(
        [
            Key::Enter,
            Key::Escape,
            Key::CtrlC,
            Key::CtrlU,
            Key::Up,
            Key::Down
        ]
        .iter()
        .map(key_name)
        .collect::<Vec<_>>(),
        ["enter", "esc", "ctrl+c", "ctrl+u", "up", "down"]
    );
}
#[test]
fn own_timeout_is_ambiguous_and_is_not_retried() {
    let t = terminal();
    let expect = expected(&t);
    let test = TestMux::new(
        vec![
            ("terminal.get", t),
            (
                "terminal.send",
                json!({"status":"idle","started":true,"turn":1}),
            ),
        ],
        Budget {
            timeout: Duration::from_millis(40),
            max_output_bytes: 4096,
        },
        true,
    );
    assert!(matches!(test.prompt(&expect), InputOutcome::Ambiguous(_)));
    assert_eq!(test.finish().len(), 2);
}

#[test]
fn done_declines_other_prompt_owners_without_building_or_sending_a_note() {
    let mut t = terminal();
    t["status"]["state"] = "done".into();
    let expect = expected(&t);
    for owner in [InputOwner::Other, InputOwner::Dashboard] {
        let test = TestMux::new(
            vec![("terminal.get", t.clone())],
            Budget::ADAPTER_DEFAULT,
            false,
        );
        assert!(matches!(
            test.prompt_with_owner(&expect, &owner),
            InputOutcome::Declined(Retry::OnEvent, why) if why.contains("only take an owned note")
        ));
        assert_eq!(test.finish().len(), 1, "non-delivery prompt typed a note");
    }
}

#[test]
fn done_rereads_same_program_and_sends_only_one_inert_note() {
    let mut t = terminal();
    t["status"]["state"] = "done".into();
    let expect = expected(&t);
    for status in [json!("done"), json!("idle"), json!("working")] {
        let test = TestMux::new(
            vec![
                ("terminal.get", t.clone()),
                ("terminal.get", t.clone()),
                (
                    "terminal.send",
                    json!({"status":status,"started":true,"turn":1}),
                ),
            ],
            Budget::ADAPTER_DEFAULT,
            false,
        );
        assert_eq!(test.prompt(&expect), InputOutcome::Delivered);
        let requests = test.finish();
        assert_eq!(requests.len(), 3);
        assert_eq!(
            requests[2]["params"],
            json!({"terminal":"t7","text":crate::pointer::hc_done_note("hello").unwrap()})
        );
        assert!(crate::pointer::shell_inert(
            requests[2]["params"]["text"].as_str().unwrap()
        ));
    }
}

#[test]
fn doctor_uses_full_idle_prompt_and_only_an_inert_note_after_done_recheck() {
    for state in ["idle", "done"] {
        let mut t = doctor_terminal();
        t["status"]["state"] = state.into();
        let expect = expected(&t);
        let mut replies = vec![("terminal.get", t.clone())];
        if state == "done" {
            replies.push(("terminal.get", t));
        }
        replies.push((
            "terminal.send",
            json!({"status":state,"started":true,"turn":1}),
        ));
        let test = TestMux::new(replies, Budget::ADAPTER_DEFAULT, false);
        assert_eq!(test.doctor_prompt(&expect), InputOutcome::Delivered);
        if state == "idle" {
            assert!(!std::fs::read_dir(test.state.path()).unwrap().any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("hc-doctor-")
            }));
        }
        let saved = crate::hc_assistance::take(
            test.state.path(),
            "hc:runtime-key",
            "t7",
            "doctor-session",
            &crate::hc_assistance::note("hello"),
            101,
        );
        assert_eq!(
            saved.as_deref(),
            if state == "done" { Some("hello") } else { None }
        );
        let requests = test.finish();
        let params = &requests.last().unwrap()["params"];
        if state == "idle" {
            assert_eq!(params, &json!({"terminal":"t7","text":"hello","if":"idle"}));
        } else {
            assert_eq!(
                params,
                &json!({"terminal":"t7","text":crate::hc_assistance::note("hello")})
            );
            assert!(crate::pointer::shell_inert(
                params["text"].as_str().unwrap()
            ));
        }
    }
}

#[test]
fn doctor_done_keeps_guidance_only_when_the_note_may_have_landed() {
    let mut t = doctor_terminal();
    t["status"]["state"] = "done".into();
    let expect = expected(&t);
    for (reply, keep) in [
        (json!({"status":"done","started":true,"turn":1}), true),
        (json!({"status":null,"started":null,"turn":1}), true),
        (
            json!({"error":{"message":"no","data":{"kind":"cancelled"}}}),
            true,
        ),
        (
            json!({"error":{"message":"no","data":{"kind":"status_mismatch"}}}),
            false,
        ),
        (
            json!({"error":{"message":"no","data":{"kind":"blocked"}}}),
            false,
        ),
        (
            json!({"error":{"message":"no","data":{"kind":"invalid_params"}}}),
            false,
        ),
    ] {
        let test = TestMux::new(
            vec![
                ("terminal.get", t.clone()),
                ("terminal.get", t.clone()),
                ("terminal.send", reply),
            ],
            Budget::ADAPTER_DEFAULT,
            false,
        );
        let outcome = test.doctor_prompt(&expect);
        assert_eq!(
            matches!(
                outcome,
                InputOutcome::Delivered | InputOutcome::Ambiguous(_)
            ),
            keep
        );
        let files: Vec<_> = std::fs::read_dir(test.state.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("hc-doctor-")
            })
            .collect();
        assert_eq!(files.len(), 1, "the lock inode must survive clearing");
        assert_eq!(std::fs::metadata(&files[0]).unwrap().len() > 0, keep);
        let saved = crate::hc_assistance::take(
            test.state.path(),
            "hc:runtime-key",
            "t7",
            "doctor-session",
            &crate::hc_assistance::note("hello"),
            101,
        );
        assert_eq!(saved.as_deref(), if keep { Some("hello") } else { None });
        assert_eq!(test.finish().len(), 3);
    }
}

#[test]
fn doctor_done_declines_oversized_guidance_before_saving_or_sending() {
    let mut t = doctor_terminal();
    t["status"]["state"] = "done".into();
    let expect = expected(&t);
    let test = TestMux::new(
        vec![("terminal.get", t.clone()), ("terminal.get", t)],
        Budget::ADAPTER_DEFAULT,
        false,
    );
    let effects = PaneEffects::acquire(test.state.path(), "hc:test", "t7").unwrap();
    let outcome = effects.doctor_prompt(
        &test.mux,
        &test.doctor_destination(),
        PromptRequest {
            expect: &expect,
            text: &"x".repeat(10000),
            between_turns: None,
        },
    );
    assert!(matches!(outcome, InputOutcome::Declined(_, why) if why.contains("too large")));
    assert!(!std::fs::read_dir(test.state.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("hc-doctor-")
    }));
    drop(effects);
    assert_eq!(test.finish().len(), 2);
}

#[test]
fn doctor_idle_accepts_a_non_utf8_destination_and_records_only_the_owner_tag() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let t = doctor_terminal();
    let expect = expected(&t);
    let test = TestMux::new(
        vec![
            ("terminal.get", t),
            (
                "terminal.send",
                json!({"status":"idle","started":true,"turn":1}),
            ),
        ],
        Budget::ADAPTER_DEFAULT,
        false,
    );
    let destination = crate::hc_assistance::Destination {
        state_directory: test.state.path().join(OsStr::from_bytes(b"state-\xff")),
        endpoint: "hc:runtime-key".into(),
        now_ms: 100,
    };
    let effects = PaneEffects::acquire(test.state.path(), "hc:test", "t7").unwrap();
    assert_eq!(
        effects.doctor_prompt(
            &test.mux,
            &destination,
            PromptRequest {
                expect: &expect,
                text: "hello",
                between_turns: None,
            }
        ),
        InputOutcome::Delivered
    );
    let marker = std::fs::read_dir(test.state.path().join("pane-effects"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .unwrap();
    assert_eq!(std::fs::read(marker).unwrap(), br#""DoctorAssistance""#);
    drop(effects);
    let requests = test.finish();
    assert_eq!(
        requests[1]["params"],
        json!({"terminal":"t7","text":"hello","if":"idle"})
    );
}

#[test]
fn doctor_done_reports_a_failure_to_clear_rejected_guidance() {
    use std::os::unix::fs::PermissionsExt;
    let mut t = doctor_terminal();
    t["status"]["state"] = "done".into();
    let expect = expected(&t);
    let destination = Arc::new(Mutex::new(None::<std::path::PathBuf>));
    let captured = destination.clone();
    let test = TestMux::with_before_reply(
        vec![
            ("terminal.get", t.clone()),
            ("terminal.get", t),
            (
                "terminal.send",
                json!({"error":{"message":"agent blocked","data":{"kind":"blocked"}}}),
            ),
        ],
        Budget::ADAPTER_DEFAULT,
        false,
        move |request| {
            if request["method"] == "terminal.send" {
                let directory = captured.lock().unwrap().clone().unwrap();
                let saved = std::fs::read_dir(directory)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .find(|path| {
                        path.file_name()
                            .unwrap()
                            .to_string_lossy()
                            .starts_with("hc-doctor-")
                    })
                    .unwrap();
                std::fs::set_permissions(saved, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
        },
    );
    *destination.lock().unwrap() = Some(test.state.path().to_owned());
    assert!(matches!(
        test.doctor_prompt(&expect),
        InputOutcome::Refused(why) if why.contains("agent blocked; could not clear Doctor request: Doctor request file is not private to you")
    ));
    assert_eq!(test.finish().len(), 3);
}

#[test]
fn doctor_health_reports_nothing_sent_when_done_request_save_is_contended() {
    use std::os::fd::AsRawFd;
    let state = Scratch::new();
    crate::hc_assistance::save(
        state.path(),
        "hc:test",
        "t7",
        "doctor-session",
        "existing",
        100,
    )
    .unwrap();
    let saved = std::fs::read_dir(state.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let held = std::fs::File::open(saved).unwrap();
    assert_eq!(
        unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let socket = state.path().join("s");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let directory = state.path().to_owned();
    let server = thread::spawn(move || {
        let mut t = doctor_terminal();
        t["status"]["state"] = "done".into();
        let mut requests = Vec::new();
        while !stopped.load(std::sync::atomic::Ordering::Relaxed) {
            let (mut stream, _) = match listener.accept() {
                Ok(stream) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(error) => panic!("{error}"),
            };
            stream.set_nonblocking(false).unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            let result = match request["method"].as_str().unwrap() {
                "terminal.list" => json!({"terminals":[t]}),
                "terminal.get" => t.clone(),
                "doc.get" => {
                    json!({"version":1,"value":{"spaces":[{"id":"sp1","folder":directory}]}})
                }
                "terminal.send" => json!({"status":"done","started":true,"turn":1}),
                method => panic!("unexpected RPC {method}"),
            };
            writeln!(
                stream,
                "{}",
                json!({"jsonrpc":"2.0","id":request["id"],"result":result})
            )
            .unwrap();
            requests.push(request);
        }
        requests
    });
    let mux = HcMux {
        socket: super::super::rpc::Socket::new(socket, Budget::ADAPTER_DEFAULT, Arc::default()),
        endpoint: Endpoint::parse("hc:test"),
    };
    let runtime = crate::LifecycleRuntime {
        state_directory: state.path(),
        home_directory: None,
        agent_config: crate::AgentConfigDirectories::default(),
        cwd: state.path(),
        workspace_id: Some("sp1"),
        current_pane_id: Some("t7"),
        session_socket_id: "hc:test",
        mux: &mux,
        clock: &crate::SystemClock,
        ids: &crate::ProcessIds::default(),
    };
    let result = crate::request_doctor_assistance(&runtime, "doctor-session");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let requests = server.join().unwrap();
    assert!(
        requests
            .iter()
            .all(|request| request["method"] != "terminal.send"),
        "{requests:?}"
    );
    assert_eq!(
        result.unwrap_err(),
        "Nothing was sent: Doctor is already asking this agent; try again"
    );
}

#[test]
fn dashboard_composer_line_to_done_agent_is_plain_sent_and_accepted() {
    let mut t = terminal();
    t["status"]["state"] = "done".into();
    let test = TestMux::new(
        vec![
            ("terminal.get", t),
            (
                "terminal.send",
                json!({"status":"done","started":true,"turn":1}),
            ),
        ],
        Budget::ADAPTER_DEFAULT,
        false,
    );
    let pane = crate::pane_effects::DashboardPane::try_acquire(test.state.path(), "hc:test", "t7")
        .unwrap();
    assert_eq!(
        pane.input(
            &test.mux,
            crate::pane_effects::DashboardInput::Line {
                text: "the person's composer post",
                turn: Some(&AgentState::Idle),
            }
        ),
        InputOutcome::Delivered
    );
    drop(pane);
    assert_eq!(
        test.finish()[1]["params"],
        json!({"terminal":"t7","text":"the person's composer post"})
    );
}

#[test]
fn done_recheck_declines_every_changed_or_unready_program_without_typing() {
    let mut t = terminal();
    t["status"]["state"] = "done".into();
    let expect = expected(&t);
    let mut cases = Vec::new();
    for state in ["idle", "blocked", "working", "error", "future"] {
        let mut changed = t.clone();
        changed["status"]["state"] = state.into();
        cases.push(changed);
    }
    for (path, value) in [
        ("/foreground/pid", json!(12)),
        ("/foreground", Value::Null),
        ("/status/app", json!("other-agent")),
        ("/status", Value::Null),
        ("/reported", json!(false)),
        ("/state", json!("finished")),
    ] {
        let mut changed = t.clone();
        *changed.pointer_mut(path).unwrap() = value;
        cases.push(changed);
    }
    let mut auth = t.clone();
    auth["status"]["kind"] = "auth".into();
    cases.push(auth);
    for changed in cases {
        for doctor in [false, true] {
            let test = TestMux::new(
                vec![
                    ("terminal.get", t.clone()),
                    ("terminal.get", changed.clone()),
                ],
                Budget::ADAPTER_DEFAULT,
                false,
            );
            let outcome = if doctor {
                test.doctor_prompt(&expect)
            } else {
                test.prompt(&expect)
            };
            assert!(
                matches!(
                    outcome,
                    InputOutcome::Declined(..) | InputOutcome::Refused(_)
                ),
                "{changed}"
            );
            assert!(!std::fs::read_dir(test.state.path()).unwrap().any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("hc-doctor-")
            }));
            assert_eq!(test.finish().len(), 2);
        }
    }
}

#[test]
fn done_send_timeout_is_ambiguous_and_never_retried() {
    let mut t = terminal();
    t["status"]["state"] = "done".into();
    let expect = expected(&t);
    let test = TestMux::new(
        vec![
            ("terminal.get", t.clone()),
            ("terminal.get", t),
            (
                "terminal.send",
                json!({"status":null,"started":null,"turn":1}),
            ),
        ],
        Budget {
            timeout: Duration::from_millis(40),
            max_output_bytes: 4096,
        },
        true,
    );
    assert!(matches!(test.prompt(&expect), InputOutcome::Ambiguous(_)));
    assert_eq!(test.finish().len(), 3);
}

#[test]
fn done_reply_without_program_evidence_is_ambiguous_and_never_retried() {
    let mut t = terminal();
    t["status"]["state"] = "done".into();
    let expect = expected(&t);
    for reply in [
        json!({"status":null,"started":null,"turn":1}),
        json!({"status":"done","started":null,"turn":1}),
    ] {
        let test = TestMux::new(
            vec![
                ("terminal.get", t.clone()),
                ("terminal.get", t.clone()),
                ("terminal.send", reply),
            ],
            Budget::ADAPTER_DEFAULT,
            false,
        );
        assert!(matches!(test.prompt(&expect), InputOutcome::Ambiguous(_)));
        assert_eq!(test.finish().len(), 3);
    }
}
#[test]
fn outcome_mapping_replays_recorded_agent_and_shell_exchanges() {
    let mut methods = std::collections::BTreeMap::new();
    let mut sends = 0;
    let mut refusals = 0;
    for fixture in [
        include_str!("../fixtures/claude.jsonl"),
        include_str!("../fixtures/codex.jsonl"),
        include_str!("../fixtures/send_shell.jsonl"),
        include_str!("../fixtures/d_ack.jsonl"),
        include_str!("../fixtures/d_schema.jsonl"),
        include_str!("../fixtures/d_delivery.jsonl"),
    ] {
        methods.clear();
        for line in fixture.lines() {
            let record: Value = serde_json::from_str(line).unwrap();
            let msg = &record["msg"];
            let Some(id) = msg["id"].as_u64() else {
                continue;
            };
            let key = (record["conn"].as_str().unwrap().to_owned(), id);
            if record["dir"] == "send" {
                methods.insert(key, msg["method"].as_str().unwrap().to_owned());
                continue;
            }
            if record["dir"] != "recv" {
                continue;
            }
            let Some(method) = methods.remove(&key) else {
                continue;
            };
            if method != "terminal.send" {
                continue;
            }
            if let Some(error) = msg.get("error") {
                if error["data"]["kind"] == "invalid_params" {
                    assert!(
                        matches!(rejected(error), InputOutcome::Refused(_)),
                        "{error}"
                    );
                } else {
                    assert!(
                        matches!(rejected(error), InputOutcome::Declined(..)),
                        "{error}"
                    );
                }
                refusals += 1;
            } else {
                let outcome = accepted(Target::Prompt, msg["result"].clone());
                let result = &msg["result"];
                if result["status"].is_string() && result["started"] == true {
                    assert_eq!(outcome, InputOutcome::Delivered);
                } else {
                    assert!(matches!(outcome, InputOutcome::Ambiguous(_)));
                }
                sends += 1;
            }
        }
    }
    assert!(sends > 5 && refusals > 5);
}
#[test]
fn every_server_outcome_uses_kind_even_when_code_and_prose_disagree() {
    for kind in [
        "status_mismatch",
        "blocked",
        "not_found",
        "finished",
        "unavailable",
        "cancelled",
        "timeout",
        "internal",
        "invalid_params",
        "config",
        "machine_unknown",
        "needs_update",
        "future",
    ] {
        let error =
            json!({"code":-999,"message":"success idle finished timeout","data":{"kind":kind}});
        let result = rejected(&error);
        match kind {
            "status_mismatch" | "blocked" | "not_found" | "finished" => {
                assert!(matches!(result, InputOutcome::Declined(Retry::OnEvent, _)))
            }
            "unavailable" => assert!(matches!(
                result,
                InputOutcome::Declined(Retry::AfterDelay, _)
            )),
            "invalid_params" | "config" | "machine_unknown" | "needs_update" => {
                assert!(matches!(result, InputOutcome::Refused(_)))
            }
            _ => assert!(matches!(result, InputOutcome::Ambiguous(_))),
        }
    }
    assert!(matches!(
        rejected(&json!({"message":"not found"})),
        InputOutcome::Ambiguous(_)
    ));
    assert_eq!(
        accepted(
            Target::Prompt,
            json!({"status":"idle","started":true,"turn":1})
        ),
        InputOutcome::Delivered
    );
    // A swallowed prompt (a dialog or /help on screen) leaves the agent idle or done.
    assert!(matches!(
        accepted(
            Target::Prompt,
            json!({"status":"done","started":false,"turn":1})
        ),
        InputOutcome::Ambiguous(_)
    ));
    for reply in [
        json!({"status":null,"started":null,"turn":1}),
        json!({"status":"done","started":null,"turn":1}),
        json!({"status":null,"started":true,"turn":1}),
    ] {
        assert!(matches!(
            accepted(Target::Prompt, reply),
            InputOutcome::Ambiguous(_)
        ));
    }
    for target in [Target::Prompt, Target::Line, Target::Keys] {
        assert!(matches!(
            accepted(target, json!({})),
            InputOutcome::Ambiguous(_)
        ));
    }
}

#[test]
#[ignore = "requires the scratch core and claude-personal started by tests/hc_delivery.py"]
fn live_input() {
    let socket = std::env::var("ND_HC_TEST_SOCKET").unwrap();
    let pane = PaneId::new(std::env::var("ND_HC_TEST_TERMINAL").unwrap());
    let fixture: Value =
        serde_json::from_str(&std::env::var("ND_HC_TEST_EXPECT").unwrap()).unwrap();
    // Keep the caller's pre-exit identity. Rechecking the recorded binding
    // against current process liveness would erase the stale session we test.
    let expect = match fixture["labels"]["namedrop.session"].as_str() {
        Some(binding) => {
            let binding: Value = serde_json::from_str(binding).unwrap();
            AgentIdentity {
                kind: AgentKind::Known(crate::AgentRuntime::ClaudeCode),
                label: None,
                session: SessionClaim::Reported(crate::AgentSessionId::new(
                    binding["session"].as_str().unwrap(),
                )),
            }
        }
        None => expected(&fixture),
    };
    let state = Scratch::new();
    let mux = super::super::connect(
        state.path(),
        &Endpoint::parse(&format!("hc:{socket}")),
        Budget::ADAPTER_DEFAULT,
        Arc::default(),
        None,
    )
    .unwrap();
    let effects =
        PaneEffects::acquire(state.path(), mux.endpoint().key.as_str(), pane.as_str()).unwrap();
    let text = std::env::var("ND_HC_TEST_TEXT").unwrap();
    let outcome = effects.prompt(
        &mux,
        &InputOwner::Other,
        PromptRequest {
            expect: &expect,
            text: &text,
            between_turns: None,
        },
    );
    let wanted = std::env::var("ND_HC_TEST_OUTCOME").unwrap();
    println!("HC_OUTCOME {outcome:?}");
    match wanted.as_str() {
        "accepted" => assert_eq!(outcome, InputOutcome::Delivered),
        "safe" => assert!(matches!(
            outcome,
            InputOutcome::Declined(..) | InputOutcome::Refused(_) | InputOutcome::Ambiguous(_)
        )),
        _ => panic!("unknown expected live outcome"),
    }
}

#[test]
fn recorded_done_terminals_require_a_note() {
    let mut checked = 0;
    for fixture in [
        include_str!("../fixtures/d_done.jsonl"),
        include_str!("../fixtures/d_ack.jsonl"),
        include_str!("../fixtures/d_viewed.jsonl"),
    ] {
        for line in fixture.lines() {
            let record: Value = serde_json::from_str(line).unwrap();
            let mut t = record["msg"]["result"].clone();
            if record["dir"] != "recv"
                || t["status"]["state"] != "done"
                || !t["address"].is_string()
            {
                continue;
            }
            t["labels"]
                .as_object_mut()
                .unwrap()
                .entry("herdr.space")
                .or_insert(json!("fixture-space"));
            let expect = expected(&t);
            let outcome = prompt_gate(
                &Endpoint::parse("hc:test"),
                &wire::decode(t).unwrap(),
                &expect,
            );
            assert_eq!(outcome, Ok(Ready::Done));
            checked += 1;
        }
    }
    assert!(checked >= 10);
}
#[test]
fn raw_server_rejections_survive_transport_without_becoming_ambiguous() {
    let t = terminal();
    let expect = expected(&t);
    for kind in [
        "status_mismatch",
        "blocked",
        "not_found",
        "finished",
        "unavailable",
        "cancelled",
        "invalid_params",
        "config",
        "machine_unknown",
    ] {
        let error = json!({"code":-123,"message":"not a classifier","data":{"kind":kind}});
        let test = TestMux::new(
            vec![
                ("terminal.get", t.clone()),
                ("terminal.send", json!({"error":error})),
            ],
            Budget::ADAPTER_DEFAULT,
            false,
        );
        assert_eq!(test.prompt(&expect), rejected(&error));
        assert_eq!(test.finish().len(), 2);
    }
}
#[test]
fn pane_keys_reach_shells_and_multiline_lines_are_refused_without_dialing() {
    let mut shell = terminal();
    shell["status"] = Value::Null;
    shell["reported"] = false.into();
    let test = TestMux::new(
        vec![
            ("terminal.get", shell),
            ("terminal.keys", json!({"status":null,"turn":0})),
        ],
        Budget::ADAPTER_DEFAULT,
        false,
    );
    let pane = crate::pane_effects::DashboardPane::try_acquire(test.state.path(), "hc:test", "t7")
        .unwrap();
    assert_eq!(
        pane.input(
            &test.mux,
            crate::pane_effects::DashboardInput::Key(Key::Enter)
        ),
        InputOutcome::Delivered
    );
    drop(pane);
    assert_eq!(test.finish()[1]["params"]["keys"], json!(["enter"]));
    let test = TestMux::new(vec![], Budget::ADAPTER_DEFAULT, false);
    let effects = PaneEffects::acquire(test.state.path(), "hc:test", "t7").unwrap();
    assert!(matches!(
        effects.run_terminal(&test.mux, &InputOwner::Other, "echo one\necho two"),
        InputOutcome::Refused(_)
    ));
    drop(effects);
    assert!(test.finish().is_empty());
}
