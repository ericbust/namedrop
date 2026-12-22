use super::*;
use serde_json::json;
use std::{
    cell::Cell,
    fs,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct State(PathBuf);

impl State {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "namedrop-relay-receive-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for State {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A command that runs `script` (under `/bin/sh` on Unix, isolated `python`
/// on Windows).
fn script_command(script: &str) -> Command {
    #[cfg(unix)]
    {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }
    #[cfg(windows)]
    {
        let mut command = Command::new("python");
        command.args(["-I", "-c", script]);
        command
    }
}

/// A receiver whose accept runs `script`, counting each start.
fn receiver(state: &State, script: &'static str, within: Duration) -> (Receiver, Rc<Cell<u32>>) {
    let started = Rc::new(Cell::new(0));
    let counted = Rc::clone(&started);
    let receiver = Receiver::with(
        &state.0,
        Box::new(move |_host_id| {
            counted.set(counted.get() + 1);
            Ok(script_command(script))
        }),
        within,
    );
    (receiver, started)
}

#[cfg(windows)]
fn other_sid(current: &str) -> String {
    let (prefix, rid) = current.rsplit_once('-').expect("SID has subauthority");
    let rid: u32 = rid.parse().expect("SID ends with numeric RID");
    let other = if rid == u32::MAX { rid - 1 } else { rid + 1 };
    format!("{prefix}-{other}")
}

#[cfg(windows)]
fn padded_rid_sid(current: &str) -> String {
    let (prefix, rid) = current.rsplit_once('-').expect("SID has subauthority");
    format!("{prefix}-0{rid}")
}

/// An authentic same-account local principal on this platform.
fn owner_principal() -> Value {
    #[cfg(unix)]
    {
        json!({"kind": "peer", "transport": "unix", "uid": crate::platform::uid()})
    }
    #[cfg(windows)]
    {
        json!({
            "kind": "windows_peer",
            "transport": "named_pipe",
            "sid": crate::platform::current_user_sid().unwrap(),
        })
    }
}

/// Minimal accepted local principal (without `transport` on Unix, to preserve
/// existing Unix coverage; full `windows_peer` on Windows).
fn owner_minimal() -> Value {
    #[cfg(unix)]
    {
        json!({"kind": "peer", "uid": crate::platform::uid()})
    }
    #[cfg(windows)]
    {
        owner_principal()
    }
}

fn perform(principal: Value, expect_host_id: &str) -> Perform {
    Perform {
        call_id: "call-1".to_owned(),
        args: json!({
            "op": "deliver", "expect_host_id": expect_host_id,
            "from": {"host_id": "host-a", "name": "alice", "host": "laptop"},
            "item": {"id": "m1", "to": "bob", "thread": "t1", "in_reply_to": null, "text": "hi"},
            "ack_through": 0,
        }),
        principal,
    }
}

fn status(reply: &Reply) -> (&str, &str) {
    (
        reply.1["result"]["status"].as_str().unwrap(),
        reply.1["result"]["reason"].as_str().unwrap_or_default(),
    )
}

/// Polls until a reply comes or `limit` passes.
fn answered(receiver: &mut Receiver, limit: Duration) -> Vec<Reply> {
    let until = Instant::now() + limit;
    loop {
        let replies = receiver.poll(Instant::now());
        if !replies.is_empty() || Instant::now() >= until {
            return replies;
        }
        thread::sleep(TICK);
    }
}

#[cfg(unix)]
const ECHO: &str = r#"cat >/dev/null; printf '{"host_id":"host-b","can_reply":true,"result":{"id":"m1","to":"bob","status":"accepted"},"outbox":[],"more":false}'"#;
#[cfg(windows)]
const ECHO: &str = r#"import sys; sys.stdin.read(); sys.stdout.write('{"host_id":"host-b","can_reply":true,"result":{"id":"m1","to":"bob","status":"accepted"},"outbox":[],"more":false}')"#;

#[test]
fn a_principal_other_than_the_owner_or_the_tailnet_is_refused_and_nothing_starts() {
    let state = State::new();
    let (mut receiver, started) = receiver(&state, ECHO, ANSWER_WITHIN);
    #[cfg(unix)]
    let refused_cases = [
        (
            json!({"kind": "anonymous", "transport": "tcp"}),
            "anonymous",
        ),
        (
            json!({"kind": "peer", "transport": "unix", "uid": crate::platform::uid() + 1}),
            "peer",
        ),
        (
            json!({"kind": "windows_peer", "transport": "named_pipe", "sid": "S-1-5-18"}),
            "windows_peer",
        ),
        (json!({"kind": "operator"}), "operator"),
    ];
    #[cfg(windows)]
    let refused_cases = [
        (
            json!({"kind": "anonymous", "transport": "tcp"}),
            "anonymous",
        ),
        (
            json!({
                "kind": "windows_peer",
                "transport": "named_pipe",
                "sid": other_sid(&crate::platform::current_user_sid().unwrap()),
            }),
            "windows_peer",
        ),
        (
            json!({"kind": "peer", "transport": "unix", "uid": 0}),
            "peer",
        ),
        (json!({"kind": "operator"}), "operator"),
    ];
    for (principal, refused) in refused_cases {
        let reply = receiver
            .receive(perform(principal, "host-b"), Some("host-b"))
            .expect("refused at once");
        assert_eq!(
            status(&reply),
            (
                "refused",
                format!("the relay does not accept the caller kind `{refused}` here").as_str()
            )
        );
        assert_eq!(reply.0, "call-1");
        assert_eq!(reply.1["result"]["id"], "m1");
    }
    let reply = receiver
        .receive(perform(json!({}), "host-b"), Some("host-b"))
        .unwrap();
    assert_eq!(status(&reply).0, "refused");
    assert_eq!(started.get(), 0);

    fs::create_dir_all(state.0.join("relay")).unwrap();
    fs::write(state.0.join("relay/allow-anonymous"), "").unwrap();
    for principal in [
        json!({"kind": "anonymous", "transport": "tcp"}),
        owner_principal(),
        json!({"kind": "tailscale", "login": "owner"}),
    ] {
        assert_eq!(
            receiver.receive(perform(principal, "host-b"), Some("host-b")),
            None
        );
    }
    assert_eq!(started.get(), 3);
    let mut replies = Vec::new();
    while replies.len() < 3 {
        let batch = answered(&mut receiver, Duration::from_secs(5));
        assert!(!batch.is_empty(), "missing relay reply");
        replies.extend(batch);
    }
    for reply in &replies {
        assert_eq!(status(reply).0, "accepted");
    }
    receiver.finish();
}

#[test]
fn a_call_for_another_server_is_refused_as_wrong_host_and_nothing_starts() {
    let state = State::new();
    let (mut receiver, started) = receiver(&state, ECHO, ANSWER_WITHIN);
    let owner = owner_principal();
    for host_id in [Some("host-c"), None] {
        let reply = receiver
            .receive(perform(owner.clone(), "host-b"), host_id)
            .unwrap();
        assert_eq!(status(&reply), ("refused", "wrong_host"));
    }
    assert_eq!(started.get(), 0);
}

#[test]
fn an_accept_answers_with_its_output_and_a_slow_one_answers_retry() {
    #[cfg(unix)]
    const ECHO_INPUT: &str = r#"read line; printf '{"host_id":"host-b","can_reply":true,"outbox":[],"more":false,"echo":%s}' "$line""#;
    #[cfg(windows)]
    const ECHO_INPUT: &str = r#"import sys; line = sys.stdin.read(); sys.stdout.write('{"host_id":"host-b","can_reply":true,"outbox":[],"more":false,"echo":' + line + '}')"#;

    let state = State::new();
    let owner = owner_principal();
    let (mut receiver, _) = receiver(&state, ECHO_INPUT, ANSWER_WITHIN);
    assert_eq!(
        receiver.receive(perform(owner.clone(), "host-b"), Some("host-b")),
        None
    );
    assert!(receiver.busy());
    let replies = answered(&mut receiver, Duration::from_secs(5));
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].1["host_id"], "host-b");
    assert!(!receiver.busy());

    let (mut receiver, _) = receiver_slow(&state);
    let started = Instant::now();
    assert_eq!(
        receiver.receive(perform(owner, "host-b"), Some("host-b")),
        None
    );
    let replies = answered(&mut receiver, Duration::from_secs(5));
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(status(&replies[0]), ("retry", "still deciding"));
    assert_eq!(replies[0].1["result"]["to"], "bob");
    assert!(!receiver.busy(), "an answered call needs no look");
    assert!(receiver.poll(Instant::now()).is_empty());
}

/// Whether `pid` names no process, not even a zombie.
#[cfg(unix)]
fn reaped(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    let gone = unsafe { libc::kill(pid, 0) } == -1;
    gone && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Whether `pid` names no running process. Windows has no zombies.
#[cfg(windows)]
fn reaped(pid: i32) -> bool {
    crate::platform::liveness(pid as u32) == crate::platform::Liveness::Gone
}

/// An accept is reaped as it exits, whether its call was answered with its
/// output or with `retry`, and with no further look from the bridge.
#[test]
fn each_accept_is_reaped_as_it_exits_with_no_look() {
    #[cfg(unix)]
    const FAST: &str = r#"echo $$ >pid; cat >/dev/null; printf '{"host_id":"host-b","can_reply":true,"result":{"id":"m1","to":"bob","status":"accepted"},"outbox":[],"more":false}'"#;
    #[cfg(windows)]
    const FAST: &str = r#"import os, sys; f = open('pid.tmp', 'w'); f.write(str(os.getpid())); f.close(); os.replace('pid.tmp', 'pid'); sys.stdin.read(); sys.stdout.write('{"host_id":"host-b","can_reply":true,"result":{"id":"m1","to":"bob","status":"accepted"},"outbox":[],"more":false}')"#;
    #[cfg(unix)]
    const SLOW_PID: &str = "echo $$ >pid; cat >/dev/null; sleep 0.5; echo '{}'";
    #[cfg(windows)]
    const SLOW_PID: &str = "import os, sys, time; f = open('pid.tmp', 'w'); f.write(str(os.getpid())); f.close(); os.replace('pid.tmp', 'pid'); sys.stdin.read(); time.sleep(0.5); print('{}')";

    let state = State::new();
    for (within, script, answer) in [
        (ANSWER_WITHIN, FAST, "accepted"),
        (Duration::from_millis(100), SLOW_PID, "retry"),
    ] {
        let directory = state.0.clone();
        let mut receiver = Receiver::with(
            &state.0,
            Box::new(move |_host_id| {
                let mut command = script_command(script);
                command.current_dir(&directory);
                Ok(command)
            }),
            within,
        );
        let _ = fs::remove_file(state.0.join("pid"));
        receiver.receive(perform(owner_minimal(), "host-b"), Some("host-b"));
        let replies = answered(&mut receiver, Duration::from_secs(5));
        assert_eq!(status(&replies[0]).0, answer);
        let until = Instant::now() + Duration::from_secs(5);
        let pid = loop {
            let read = fs::read_to_string(state.0.join("pid")).unwrap_or_default();
            if let Ok(pid) = read.trim().parse::<i32>() {
                break pid;
            }
            assert!(Instant::now() < until, "the accept never wrote its pid");
            thread::sleep(TICK);
        };
        while !reaped(pid) && Instant::now() < until {
            thread::sleep(TICK);
        }
        assert!(reaped(pid), "{script}: the accept {pid} is left unreaped");
    }
}

fn receiver_slow(state: &State) -> (Receiver, Rc<Cell<u32>>) {
    #[cfg(unix)]
    const SLOW: &str = "cat >/dev/null; sleep 1; echo '{}'";
    #[cfg(windows)]
    const SLOW: &str = "import sys, time; sys.stdin.read(); time.sleep(1); print('{}')";
    receiver(state, SLOW, Duration::from_millis(200))
}

#[test]
fn an_accept_whose_output_is_no_answer_answers_retry() {
    #[cfg(unix)]
    const NONSENSE: &str = "cat >/dev/null; echo nonsense";
    #[cfg(windows)]
    const NONSENSE: &str = "import sys; sys.stdin.read(); print('nonsense')";
    let state = State::new();
    let (mut receiver, _) = receiver(&state, NONSENSE, ANSWER_WITHIN);
    receiver.receive(perform(owner_minimal(), "host-b"), Some("host-b"));
    let replies = answered(&mut receiver, Duration::from_secs(5));
    assert_eq!(
        status(&replies[0]),
        ("retry", "the relay's accept gave no answer")
    );
}

#[test]
fn finishing_waits_for_every_accept_still_running() {
    let state = State::new();
    let (mut receiver, _) = receiver_slow(&state);
    receiver.receive(perform(owner_minimal(), "host-b"), Some("host-b"));
    let started = Instant::now();
    receiver.finish();
    assert!(
        started.elapsed() >= Duration::from_millis(700),
        "{:?}",
        started.elapsed()
    );
    assert!(!receiver.busy());
}

/// The accept of a Tailscale caller gets its device as one
/// `--caller-host=<node>` argument, and a peer caller's accept gets none.
#[test]
fn the_accept_of_a_tailscale_caller_names_its_device() {
    #[cfg(unix)]
    const ARGS: &str = r#"cat >/dev/null; printf '{"host_id":"host-b","can_reply":true,"result":{"id":"m1","to":"bob","status":"accepted","reason":"%s"},"outbox":[],"more":false}' "$0 $1""#;
    #[cfg(windows)]
    const ARGS: &str = r#"import json, sys; sys.stdin.read(); print(json.dumps({"host_id": "host-b", "can_reply": True, "result": {"id": "m1", "to": "bob", "status": "accepted", "reason": " ".join(sys.argv[1:])}, "outbox": [], "more": False}))"#;
    #[cfg(unix)]
    let (tailscale_args, local_args) = ("--caller-host=studio ", "/bin/sh ");
    #[cfg(windows)]
    let (tailscale_args, local_args) = ("--caller-host=studio", "");

    let state = State::new();
    let (mut receiver, _) = receiver(&state, ARGS, ANSWER_WITHIN);
    for (principal, args) in [
        (
            json!({"kind": "tailscale", "transport": "tailscale", "node": "studio"}),
            tailscale_args,
        ),
        (owner_principal(), local_args),
    ] {
        assert_eq!(
            receiver.receive(perform(principal, "host-b"), Some("host-b")),
            None
        );
        let replies = answered(&mut receiver, Duration::from_secs(5));
        assert_eq!(status(&replies[0]), ("accepted", args));
    }
    receiver.finish();
}

/// Only a Tailscale principal names the caller's machine, by its device,
/// and only a device name that is a label is passed on.
#[test]
fn only_a_tailscale_principal_names_the_caller_s_host() {
    for (principal, host) in [
        (
            json!({"kind": "tailscale", "transport": "tailscale", "display": "eric@example.com",
                "node": "studio", "login_name": "eric@example.com"}),
            Some("studio"),
        ),
        (
            json!({"kind": "peer", "transport": "unix", "display": "uid 501", "uid": 501,
                "gid": 20, "pid": 66537}),
            None,
        ),
        (
            json!({"kind": "windows_peer", "transport": "named_pipe", "sid": "S-1-5-18",
                "node": "studio"}),
            None,
        ),
        (
            json!({"kind": "tailscale", "node": "studio.tail1234.ts.net"}),
            None,
        ),
        (json!({"kind": "anonymous", "node": "studio"}), None),
    ] {
        assert_eq!(caller_host(&principal), host, "{principal}");
    }
}

/// The accept names its endpoint as a flag, which is where `relay accept`
/// reads it, and gets the bridge's state directory.
#[test]
fn the_accept_command_names_the_endpoint_and_the_state() {
    let endpoint = Endpoint::parse("rex:/tmp/namedrop-relay-receive.sock");
    let command = accept_command(
        Path::new("/x/namedrop"),
        Path::new("/x/state"),
        &endpoint,
        "host-b",
    );
    let args: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args[..6],
        [
            "relay",
            "accept",
            "--host-id",
            "host-b",
            "--endpoint",
            "rex:/tmp/namedrop-relay-receive.sock"
        ]
    );
    let environment: Vec<_> = command
        .get_envs()
        .filter_map(|(key, value)| {
            Some((
                key.to_string_lossy().into_owned(),
                value?.to_string_lossy().into_owned(),
            ))
        })
        .collect();
    assert!(
        environment.contains(&("NAMEDROP_STATE_DIR".to_owned(), "/x/state".to_owned()))
            || args.windows(2).any(|pair| pair[1] == "/x/state"),
        "{args:?} {environment:?}"
    );
}

/// The bridge's reaper gets each accept, so a re-exec, which ends the
/// bridge's threads, hands the accept on to the new image to reap, and the
/// call is still answered from the accept's output.
#[test]
fn each_accept_goes_to_the_reaper_it_was_given() {
    #[cfg(unix)]
    const REAPER_SCRIPT: &str = r#"echo $$ >pid; cat >/dev/null; printf '{"host_id":"host-b","can_reply":true,"result":{"id":"m1","to":"bob","status":"accepted"},"outbox":[],"more":false}'"#;
    #[cfg(windows)]
    const REAPER_SCRIPT: &str = r#"import os, sys; f = open('pid.tmp', 'w'); f.write(f'{os.getpid()},{os.getppid()}'); f.close(); os.replace('pid.tmp', 'pid'); sys.stdin.read(); sys.stdout.write('{"host_id":"host-b","can_reply":true,"result":{"id":"m1","to":"bob","status":"accepted"},"outbox":[],"more":false}')"#;

    let state = State::new();
    let handed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = handed.clone();
    let directory = state.0.clone();
    let mut receiver = Receiver::with(
        &state.0,
        Box::new(move |_host_id| {
            let mut command = script_command(REAPER_SCRIPT);
            command.current_dir(&directory);
            Ok(command)
        }),
        ANSWER_WITHIN,
    )
    .reaping(Box::new(move |mut child| {
        kept.lock().unwrap().push(child.id());
        thread::spawn(move || child.wait());
    }));
    receiver.receive(perform(owner_minimal(), "host-b"), Some("host-b"));
    let replies = answered(&mut receiver, Duration::from_secs(5));
    assert_eq!(status(&replies[0]).0, "accepted");
    #[cfg(unix)]
    {
        let pid: u32 = fs::read_to_string(state.0.join("pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(*handed.lock().unwrap(), [pid]);
    }
    #[cfg(windows)]
    {
        let raw = fs::read_to_string(state.0.join("pid")).unwrap();
        let (pid, ppid) = raw.trim().split_once(',').unwrap();
        let pid: u32 = pid.parse().unwrap();
        let ppid: u32 = ppid.parse().unwrap();
        let handed = handed.lock().unwrap();
        assert_eq!(handed.len(), 1, "{handed:?}");
        assert_ne!(handed[0], std::process::id());
        assert!(
            handed[0] == pid || handed[0] == ppid,
            "handed {handed:?} did not match child {pid} or launcher {ppid}"
        );
    }
}

/// The bridge passes an accept's answer on as the accept wrote it, a field
/// it does not know included, so a newer accept after an update loses
/// nothing on its way to A. Output that is no answer is a `retry`.
#[test]
fn an_accept_s_answer_goes_on_as_it_wrote_it() {
    #[cfg(unix)]
    const NEWER: &str = r#"cat >/dev/null; printf '{"host_id":"host-b","can_reply":true,"outbox":[],"more":false,"relay":9,"future":{"field":1}}'"#;
    #[cfg(windows)]
    const NEWER: &str = r#"import sys; sys.stdin.read(); sys.stdout.write('{"host_id":"host-b","can_reply":true,"outbox":[],"more":false,"relay":9,"future":{"field":1}}')"#;
    #[cfg(unix)]
    const BAD_ANSWER: &str = r#"cat >/dev/null; printf '{"host_id":5}'"#;
    #[cfg(windows)]
    const BAD_ANSWER: &str = r#"import sys; sys.stdin.read(); sys.stdout.write('{"host_id":5}')"#;

    for (script, expected) in [
        (
            NEWER,
            Some(
                json!({"host_id": "host-b", "can_reply": true, "outbox": [], "more": false,
                "relay": 9, "future": {"field": 1}}),
            ),
        ),
        (BAD_ANSWER, None),
    ] {
        let state = State::new();
        let (mut receiver, _) = receiver(&state, script, ANSWER_WITHIN);
        assert_eq!(
            receiver.receive(perform(owner_principal(), "host-b"), Some("host-b")),
            None
        );
        let replies = answered(&mut receiver, Duration::from_secs(5));
        match expected {
            Some(answer) => assert_eq!(replies[0].1, answer),
            None => assert_eq!(status(&replies[0]).0, "retry"),
        }
        receiver.finish();
    }
}

#[cfg(windows)]
#[test]
fn windows_peer_admits_only_authentic_local_named_pipe_with_current_token_sid() {
    let current_sid = crate::platform::current_user_sid().unwrap();
    assert!(current_sid.starts_with("S-1-"), "{current_sid}");
    assert!(crate::platform::same_account_sid(&current_sid));

    let state = State::new();
    let (mut receiver, started) = receiver(&state, ECHO, ANSWER_WITHIN);
    for principal in [
        json!({
            "kind": "windows_peer",
            "transport": "named_pipe",
            "sid": current_sid,
        }),
        json!({
            "kind": "windows_peer",
            "transport": "named_pipe",
            "sid": current_sid,
            "pid": std::process::id(),
            "display": "UNRELATED\\display-name",
            "username": "ignored",
            "uid": 9999,
        }),
        json!({
            "kind": "tailscale",
            "transport": "tailscale",
            "node": "studio",
            "login_name": "owner@example.com",
        }),
    ] {
        assert_eq!(
            receiver.receive(perform(principal, "host-b"), Some("host-b")),
            None
        );
    }
    assert_eq!(started.get(), 3);
    let mut replies = Vec::new();
    while replies.len() < 3 {
        let batch = answered(&mut receiver, Duration::from_secs(5));
        assert!(!batch.is_empty(), "missing relay reply");
        replies.extend(batch);
    }
    for reply in &replies {
        assert_eq!(status(reply).0, "accepted");
    }
    receiver.finish();
}

#[cfg(windows)]
#[test]
fn windows_rejects_synthetic_unix_uid_wrong_transport_and_malformed_identities() {
    let current_sid = crate::platform::current_user_sid().unwrap();
    let different_sid = other_sid(&current_sid);
    let padded_sid = padded_rid_sid(&current_sid);
    let lowercase_sid = current_sid.to_ascii_lowercase();
    let leading_space = format!(" {current_sid}");
    let trailing_space = format!("{current_sid} ");
    let nul_sid = format!("{current_sid}\0extra");
    assert!(!crate::platform::same_account_sid(&different_sid));
    assert!(!crate::platform::same_account_sid(&padded_sid));
    assert!(!crate::platform::same_account_sid(&lowercase_sid));
    assert!(!crate::platform::same_account_sid("SY"));
    assert!(!crate::platform::same_account_sid("BA"));
    assert!(!crate::platform::same_account_sid("S-1-1-0"));
    assert!(!crate::platform::same_account_sid("S-1-5-32-544"));
    assert!(!crate::platform::same_account_sid(&nul_sid));

    let state = State::new();
    let (mut receiver, started) = receiver(&state, ECHO, ANSWER_WITHIN);
    let rejected = [
        // Synthetic Unix uid / peer principals must fail closed on Windows.
        json!({"kind": "peer", "uid": 0}),
        json!({"kind": "peer", "transport": "unix", "uid": 0}),
        json!({"kind": "peer", "transport": "named_pipe", "uid": 0}),
        json!({"kind": "peer", "transport": "named_pipe", "sid": current_sid}),
        // Missing, non-string, or non-local transports with the current SID.
        json!({"kind": "windows_peer", "sid": current_sid}),
        json!({"kind": "windows_peer", "transport": null, "sid": current_sid}),
        json!({"kind": "windows_peer", "transport": "", "sid": current_sid}),
        json!({"kind": "windows_peer", "transport": "unix", "sid": current_sid}),
        json!({"kind": "windows_peer", "transport": "tcp", "sid": current_sid}),
        json!({"kind": "windows_peer", "transport": "tailscale", "sid": current_sid}),
        json!({"kind": "windows_peer", "transport": "NAMED_PIPE", "sid": current_sid}),
        json!({"kind": "windows_peer", "transport": 1, "sid": current_sid}),
        // Different valid SIDs.
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": different_sid}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": "S-1-1-0"}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": "S-1-5-32-544"}),
        // Missing, non-string, malformed, SDDL alias, or non-canonical SIDs.
        json!({"kind": "windows_peer", "transport": "named_pipe"}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": null}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": 0}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": ""}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": "not-a-sid"}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": "SY"}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": "BA"}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": "WD"}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": lowercase_sid}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": leading_space}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": trailing_space}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": nul_sid}),
        json!({"kind": "windows_peer", "transport": "named_pipe", "sid": padded_sid}),
        // Display/account/uid labels alone must never authorize a caller.
        json!({"kind": "windows_peer", "transport": "named_pipe", "display": current_sid}),
        json!({
            "kind": "windows_peer",
            "transport": "named_pipe",
            "display": "DOMAIN\\user",
            "username": "user",
            "uid": 0,
        }),
        // Arbitrary or unknown kinds carrying the current SID.
        json!({"kind": "operator", "transport": "named_pipe", "sid": current_sid}),
        json!({"kind": "local", "transport": "named_pipe", "sid": current_sid}),
        // Anonymous without explicit opt-in file.
        json!({"kind": "anonymous", "transport": "tcp"}),
        // Malformed or missing principal objects.
        json!({}),
        Value::Null,
        json!("windows_peer"),
        json!({"kind": 42, "transport": "named_pipe", "sid": current_sid}),
    ];
    for principal in rejected {
        let reply = receiver
            .receive(perform(principal.clone(), "host-b"), Some("host-b"))
            .unwrap_or_else(|| panic!("expected refusal for {principal}"));
        assert_eq!(status(&reply).0, "refused", "principal {principal}");
    }
    assert_eq!(started.get(), 0);
}
