#[path = "support/binary.rs"]
mod binary;

#[path = "support/cleanup.rs"]
mod cleanup;

mod support;

use namedrop::dashboard::snapshot::SpaceKey;
use namedrop::{
    ActorKind, AgentSessionId, MutationAttribution, PaneAddressId, PaneBindingId, StateNamespace,
    StateStore, ThreadId,
};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use support::{TestDirectory, address};

const SOCKET: &str = "handoff-socket";

struct HandoffGuard {
    state: PathBuf,
    children: Vec<Child>,
}

impl HandoffGuard {
    fn new(state: PathBuf) -> Self {
        Self {
            state,
            children: Vec::new(),
        }
    }

    fn track(&mut self, child: Child) {
        self.children.push(child);
    }
}

impl Drop for HandoffGuard {
    fn drop(&mut self) {
        if let Some(info) = server_info(&self.state)
            && let Some(pid) = info["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok())
        {
            namedrop::platform::kill(pid);
            let _ = eventually(Duration::from_secs(5), || {
                (namedrop::platform::liveness(pid) == namedrop::platform::Liveness::Gone)
                    .then_some(())
            });
        }
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let lock_path = self.state.join("dashboard/server.lock");
        if lock_path.exists() {
            let _ = eventually(Duration::from_secs(5), || {
                let lock = fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&lock_path)
                    .ok()?;
                lock.try_lock().ok()?;
                let _ = lock.unlock();
                Some(())
            });
        }
    }
}

fn eventually<T>(limit: Duration, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(value) = probe() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn seed(state: &Path, space: &str) -> StateNamespace {
    let namespace = StateNamespace::for_space(SOCKET, space);
    let attribution = MutationAttribution::new(ActorKind::Plugin, "test", 10);
    StateStore::open(state)
        .unwrap()
        .transaction(|tx| {
            tx.activate_worktree(&namespace, &attribution)?;
            tx.create_pane_address(&namespace, &address("address-a", "a"), &attribution)?;
            tx.bind_pane(
                &namespace,
                &PaneBindingId::new("binding-a"),
                &PaneAddressId::new("address-a"),
                "pane-a",
                &attribution,
            )?;
            tx.observe_agent_session(
                &namespace,
                "observation-a",
                &PaneAddressId::new("address-a"),
                &AgentSessionId::new("session-a"),
                "idle",
                &attribution,
            )?;
            tx.create_thread(
                &namespace,
                &ThreadId::new("thread-1"),
                "Handoff",
                &attribution,
            )
        })
        .unwrap();
    namespace
}

fn server_info(state: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(state.join("dashboard/server.json")).ok()?).ok()
}

fn dashboard_server_command(state: &Path, root: &Path) -> Command {
    let packaged = root.join("bin/namedrop.exe");
    let mut command = if packaged.is_file() {
        binary::command(packaged)
    } else {
        binary::namedrop()
    };
    command
        .arg("--plugin-state")
        .arg(state)
        .arg("dashboard-server")
        .env("TMPDIR", root)
        .env_remove("HERDR_PANE_ID")
        .env_remove("HERDR_WORKSPACE_ID")
        .env_remove("HERDR_SOCKET_PATH")
        .env_remove("HERDR_PLUGIN_STATE_DIR")
        .env_remove("NAMEDROP_DASHBOARD_IDLE_MS");
    command
}

fn write_ui_request(state: &Path, payload: &Value) {
    let dir = state.join("dashboard");
    let temporary = dir.join(format!(".ui-request.{}.tmp", std::process::id()));
    let target = dir.join("ui-request.json");
    fs::write(&temporary, serde_json::to_vec(payload).unwrap()).unwrap();
    fs::rename(&temporary, &target).unwrap();
}

fn connect(port: u16, path: &str, cookie: &str) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCookie: {cookie}\r\n\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    stream
}

fn get_body(port: u16, path: &str, cookie: &str) -> (String, Vec<u8>) {
    let mut raw = Vec::new();
    connect(port, path, cookie).read_to_end(&mut raw).unwrap();
    let split = raw
        .windows(4)
        .position(|chunk| chunk == b"\r\n\r\n")
        .expect("HTTP response terminator");
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head.lines().next().unwrap_or_default().to_owned();
    (status, raw[split + 4..].to_vec())
}

fn assert_lock_held(state: &Path) {
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(state.join("dashboard/server.lock"))
        .unwrap();
    assert!(
        matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)),
        "server.lock must remain exclusively locked"
    );
}

#[test]
fn seamless_handoff_preserves_port_session_and_exclusivity_across_chained_switches() {
    let directory = TestDirectory::new();
    let state = directory.path().join("state");
    let namespace = seed(&state, "w1");
    let key = SpaceKey::of(&namespace);
    let pinned_port = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    fs::create_dir_all(state.join("dashboard")).unwrap();
    fs::write(
        state.join("dashboard/tailscale.json"),
        serde_json::json!({
            "version": 1,
            "state": "enabled",
            "handler": {
                "dns_name": "handoff.tail0000.ts.net",
                "https_port": 443,
                "owner_login": "owner@example.com",
                "backend_port": pinned_port,
            },
        })
        .to_string(),
    )
    .unwrap();

    let mut guard = HandoffGuard::new(state.clone());
    let first_child = dashboard_server_command(&state, directory.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let first_pid = first_child.id();
    guard.track(first_child);

    let first = eventually(Duration::from_secs(10), || {
        let info = server_info(&state)?;
        (info["pid"] == first_pid).then_some(info)
    })
    .expect("initial dashboard server publishes server.json");
    assert_eq!(first["port"], pinned_port);
    let session = fs::read_to_string(state.join("dashboard/session")).unwrap();
    let cookie = format!("namedrop_dashboard_{pinned_port}={session}");

    // Subscribe to the event stream before triggering the first handoff.
    let mut events = BufReader::new(connect(
        pinned_port,
        &format!("/w/{}/events", key.as_str()),
        &cookie,
    ));
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(events.read_line(&mut line).unwrap(), 0);
        if line.starts_with("event: snapshot") {
            break;
        }
    }

    // Trigger handoff #1: Embedded -> custom UI directory.
    let ui_a = directory.path().join("ui-a");
    fs::create_dir_all(&ui_a).unwrap();
    fs::write(ui_a.join("index.html"), "<h1>ui-a</h1>").unwrap();
    let canonical_ui_a = namedrop::platform::fs::canonicalize(&ui_a).unwrap();
    write_ui_request(&state, &serde_json::json!({ "Directory": canonical_ui_a }));

    loop {
        line.clear();
        assert_ne!(
            events.read_line(&mut line).unwrap(),
            0,
            "event stream closed before announcing handoff"
        );
        if line.starts_with("event: restarting") {
            break;
        }
    }
    drop(events);

    let first_status = eventually(Duration::from_secs(15), || {
        guard.children[0].try_wait().unwrap()
    })
    .unwrap_or_else(|| {
        let log = fs::read_to_string(state.join("dashboard/server.log")).unwrap_or_default();
        panic!("predecessor did not exit after handoff: {log}");
    });
    assert!(
        first_status.success(),
        "predecessor exited with failure {first_status}: {}",
        fs::read_to_string(state.join("dashboard/server.log")).unwrap_or_default()
    );

    let second = eventually(Duration::from_secs(10), || {
        let info = server_info(&state)?;
        (info["instance"] != first["instance"] && info["pid"] != first["pid"]).then_some(info)
    })
    .unwrap_or_else(|| {
        let log = fs::read_to_string(state.join("dashboard/server.log")).unwrap_or_default();
        panic!("successor did not publish server.json: {log}");
    });
    let second_pid = second["pid"].as_u64().unwrap() as u32;
    assert_eq!(second["port"], pinned_port);
    assert_eq!(second["ui"]["Directory"], canonical_ui_a.to_str().unwrap());
    assert_eq!(
        fs::read_to_string(state.join("dashboard/session")).unwrap(),
        session,
        "session secret must survive handoff"
    );
    let (status, body) = get_body(pinned_port, "/", &cookie);
    assert!(status.contains("200"), "{status}");
    assert_eq!(body, b"<h1>ui-a</h1>");
    assert_lock_held(&state);

    // A competing non-inheriting server must exit without taking over.
    let rival = dashboard_server_command(&state, directory.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(rival.status.success(), "{rival:?}");
    assert_eq!(server_info(&state).unwrap(), second);

    // Trigger chained handoff #2: custom UI directory -> Embedded.
    write_ui_request(&state, &serde_json::json!("Embedded"));
    let third = eventually(Duration::from_secs(15), || {
        let info = server_info(&state)?;
        (info["instance"] != second["instance"] && info["pid"] != second["pid"]).then_some(info)
    })
    .unwrap_or_else(|| {
        let log = fs::read_to_string(state.join("dashboard/server.log")).unwrap_or_default();
        panic!("chained successor did not publish server.json: {log}");
    });
    let third_pid = third["pid"].as_u64().unwrap() as u32;
    assert!(
        eventually(Duration::from_secs(10), || {
            (namedrop::platform::liveness(second_pid) == namedrop::platform::Liveness::Gone)
                .then_some(())
        })
        .is_some(),
        "second server did not exit after chained handoff"
    );
    assert_eq!(third["port"], pinned_port);
    assert_eq!(third["ui"], "Embedded");
    assert_eq!(
        fs::read_to_string(state.join("dashboard/session")).unwrap(),
        session
    );
    let (status, body) = get_body(pinned_port, "/", &cookie);
    assert!(status.contains("200"), "{status}");
    assert_ne!(body, b"<h1>ui-a</h1>");
    assert_lock_held(&state);

    // Crash the inherited successor and verify lock release + clean recovery.
    namedrop::platform::kill(third_pid);
    assert!(
        eventually(Duration::from_secs(10), || {
            (namedrop::platform::liveness(third_pid) == namedrop::platform::Liveness::Gone)
                .then_some(())
        })
        .is_some(),
        "killed successor remained alive"
    );
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(state.join("dashboard/server.lock"))
        .unwrap();
    // The Windows process can report its exit code just before the
    // filesystem finishes releasing its byte-range locks.
    eventually(Duration::from_secs(5), || match lock.try_lock() {
        Ok(()) => Some(()),
        Err(fs::TryLockError::WouldBlock) => None,
        Err(error) => panic!("could not check server.lock: {error:?}"),
    })
    .expect("crash must release inherited server.lock");
    lock.unlock().unwrap();

    // A fresh server can start cleanly on the same state and port.
    let fourth_child = dashboard_server_command(&state, directory.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let fourth_pid = fourth_child.id();
    guard.track(fourth_child);
    let fourth = eventually(Duration::from_secs(10), || {
        let info = server_info(&state)?;
        (info["pid"] == fourth_pid).then_some(info)
    })
    .expect("fresh server recovers after crash");
    assert_eq!(fourth["port"], pinned_port);
    let (status, _) = get_body(pinned_port, "/", &cookie);
    assert!(status.contains("200"), "{status}");
}

#[test]
fn inherited_claim_rejects_invalid_stdin_and_leaves_server_state_intact() {
    let directory = TestDirectory::new();
    let state = directory.path().join("state");

    // 1. Stdio::null() is rejected without creating server.json.
    let output = dashboard_server_command(&state, directory.path())
        .arg("--inherit-claim")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("does not match server.lock"), "{stderr}");
    assert!(!state.join("dashboard/server.json").exists());

    // 2. Separately opened server.lock while locked by another handle is rejected.
    let lock_path = state.join("dashboard/server.lock");
    let owner = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    owner.try_lock().unwrap();
    let other = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    let output = dashboard_server_command(&state, directory.path())
        .arg("--inherit-claim")
        .stdin(other)
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("could not acquire inherited dashboard claim"),
        "{stderr}"
    );
    assert!(!state.join("dashboard/server.json").exists());

    // 3. On Windows, a plain read-only stdin pipe cannot forge a handoff.
    #[cfg(windows)]
    {
        let mut child = dashboard_server_command(&state, directory.path())
            .arg("--inherit-claim")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdin.take());
        let output = child.wait_with_output().unwrap();
        assert!(!output.status.success(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("could not acquire inherited dashboard claim"),
            "{stderr}"
        );
        assert!(!state.join("dashboard/server.json").exists());
    }

    drop(owner);

    // 4. An unrelated disk file is rejected as non-matching.
    let foreign_path = directory.path().join("other-file");
    fs::write(&foreign_path, "not a lock").unwrap();
    let foreign = fs::File::open(&foreign_path).unwrap();
    let output = dashboard_server_command(&state, directory.path())
        .arg("--inherit-claim")
        .stdin(foreign)
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("does not match server.lock"), "{stderr}");
    assert!(!state.join("dashboard/server.json").exists());
}

#[cfg(windows)]
#[test]
fn windows_zip_replacement_switches_only_after_transaction_finishes() {
    let directory = TestDirectory::new();
    let root = directory.path();
    let state = root.join("state");
    let namespace = seed(&state, "w1");
    fs::create_dir_all(root.join("bin")).unwrap();
    let installed = root.join("bin/namedrop.exe");
    fs::copy(binary::namedrop_path(), &installed).unwrap();
    fs::write(root.join(".namedrop-install.json"), "{}").unwrap();
    let mut guard = HandoffGuard::new(state.clone());
    let first = dashboard_server_command(&state, root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = first.id();
    guard.track(first);
    let initial = eventually(Duration::from_secs(10), || server_info(&state)).unwrap();
    assert_eq!(initial["pid"], pid);
    let session = fs::read(state.join("dashboard/session")).unwrap();
    // Idle servers exit on upgrade. A live viewer requests a handoff.
    let port = initial["port"].as_u64().unwrap() as u16;
    let cookie = format!(
        "namedrop_dashboard_{port}={}",
        String::from_utf8(session.clone()).unwrap()
    );
    let mut events = BufReader::new(connect(
        port,
        &format!("/w/{}/events", SpaceKey::of(&namespace).as_str()),
        &cookie,
    ));
    loop {
        let mut line = String::new();
        assert_ne!(events.read_line(&mut line).unwrap(), 0);
        if line.starts_with("event: snapshot") {
            break;
        }
    }
    let marker = root.join(".namedrop-tx.json");
    fs::write(&marker, "{}").unwrap();
    fs::rename(&installed, root.join("bin/.namedrop.retired.test.exe")).unwrap();
    fs::copy(binary::namedrop_path(), &installed).unwrap();
    thread::sleep(Duration::from_secs(2));
    assert_eq!(server_info(&state).unwrap()["pid"], pid);
    fs::remove_file(marker).unwrap();
    let next = eventually(Duration::from_secs(15), || {
        let info = server_info(&state)?;
        (info["pid"] != pid).then_some(info)
    })
    .unwrap_or_else(|| {
        panic!(
            "no successor: {}",
            fs::read_to_string(state.join("dashboard/server.log")).unwrap_or_default()
        )
    });
    assert_eq!(initial["port"], next["port"]);
    assert_eq!(fs::read(state.join("dashboard/session")).unwrap(), session);
    assert_lock_held(&state);
}
