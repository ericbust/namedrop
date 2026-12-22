#[path = "support/binary.rs"]
mod binary;

#[path = "support/cleanup.rs"]
mod cleanup;
#[path = "support/executable.rs"]
mod executable;

mod support;

use namedrop::dashboard::snapshot::SpaceKey;
use namedrop::{
    ActorKind, AgentSessionId, DeliveryId, MessageDraft, MessageId, MessageRecipientDraft,
    MutationAttribution, PaneAddressId, PaneBindingId, StateNamespace, StateStore, ThreadId,
};
#[cfg(unix)]
use std::process::Command;
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Stdio},
    thread,
    time::{Duration, Instant},
};
use support::{TestDirectory, address};

const SOCKET: &str = "socket-a";

struct Server {
    child: Child,
    port: u16,
    token: String,
    session: String,
}

impl Server {
    fn start(state: &Path, idle_ms: Option<u64>) -> Self {
        Self::start_with(state, idle_ms, |_| {})
    }

    fn start_with(
        state: &Path,
        idle_ms: Option<u64>,
        after_publish: impl FnOnce(&mut Child),
    ) -> Self {
        use namedrop::platform::fs::OpenOptionsExt;
        fs::create_dir_all(state.join("dashboard")).unwrap();
        let credentials = ["token", "session"].map(|name| {
            let path = state.join("dashboard").join(name);
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(mut file) => {
                    let mut bytes = [0; 32];
                    namedrop::platform::fill_random(&mut bytes).unwrap();
                    let secret = namedrop::lower_hex(&bytes);
                    file.write_all(secret.as_bytes()).unwrap();
                    secret
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    fs::read_to_string(path).unwrap()
                }
                Err(error) => panic!("could not prepare dashboard {name}: {error}"),
            }
        });
        let [token, session] = credentials;
        let mut command = crate::binary::namedrop();
        command
            .arg("--plugin-state")
            .arg(state)
            .arg("dashboard-server")
            .env("TMPDIR", state.parent().unwrap())
            .env_remove("HERDR_PANE_ID")
            .env_remove("HERDR_WORKSPACE_ID")
            .env_remove("HERDR_SOCKET_PATH")
            .env_remove("HERDR_PLUGIN_STATE_DIR")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(idle) = idle_ms {
            command.env("NAMEDROP_DASHBOARD_IDLE_MS", idle.to_string());
        }
        let mut child = command.spawn().unwrap();
        let info = eventually(Duration::from_secs(10), || {
            let info: serde_json::Value =
                serde_json::from_slice(&fs::read(state.join("dashboard/server.json")).ok()?)
                    .ok()?;
            (info["pid"] == child.id()).then_some(info)
        })
        .expect("server.json published by the started server");
        after_publish(&mut child);
        Self {
            child,
            port: info["port"].as_u64().unwrap() as u16,
            token,
            session,
        }
    }

    fn get(&self, path: &str, headers: &[(&str, &str)]) -> Response {
        let mut stream = self.connect(path, headers);
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        Response::parse(&raw)
    }

    fn connect(&self, path: &str, headers: &[(&str, &str)]) -> TcpStream {
        connect(self.port, path, headers)
    }

    fn cookie(&self) -> String {
        format!("namedrop_dashboard_{}={}", self.port, self.session)
    }

    fn events(&self, key: &SpaceKey) -> EventStream {
        events(self.port, &self.session, key)
    }

    fn exits_within(&mut self, limit: Duration) -> bool {
        eventually(limit, || self.child.try_wait().unwrap()).is_some()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn connect(port: u16, path: &str, headers: &[(&str, &str)]) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut request = format!("GET {path} HTTP/1.1\r\n");
    if !headers.iter().any(|(name, _)| *name == "Host") {
        request.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    stream
}

fn events(port: u16, session: &str, key: &SpaceKey) -> EventStream {
    let cookie = format!("namedrop_dashboard_{port}={session}");
    EventStream {
        stream: connect(
            port,
            &format!("/w/{}/events", key.as_str()),
            &[("Cookie", &cookie)],
        ),
        buffer: String::new(),
    }
}

struct Response {
    status: String,
    headers: String,
    body: String,
}

impl Response {
    fn parse(raw: &str) -> Self {
        let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw, ""));
        let (status, headers) = head.split_once("\r\n").unwrap_or((head, ""));
        Self {
            status: status.to_owned(),
            headers: headers.to_owned(),
            body: body.to_owned(),
        }
    }
}

struct EventStream {
    stream: TcpStream,
    buffer: String,
}

impl EventStream {
    fn until(&mut self, limit: Duration, wanted: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + limit;
        loop {
            while let Some(end) = self.buffer.find("\n\n") {
                let event: String = self.buffer.drain(..end + 2).collect();
                if wanted(&event) {
                    return event;
                }
            }
            assert!(
                Instant::now() < deadline,
                "no matching event before the deadline"
            );
            let mut chunk = [0u8; 65536];
            self.stream
                .set_read_timeout(Some(
                    deadline
                        .saturating_duration_since(Instant::now())
                        .max(Duration::from_millis(10)),
                ))
                .unwrap();
            match self.stream.read(&mut chunk) {
                Ok(0) => panic!("stream closed before a matching event: {}", self.buffer),
                Ok(n) => self.buffer.push_str(&String::from_utf8_lossy(&chunk[..n])),
                Err(_) => {}
            }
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

fn attribution() -> MutationAttribution {
    MutationAttribution::new(ActorKind::Plugin, "test", 10)
}

fn seed(state: &Path, space: &str, aliases: &[&str]) -> StateNamespace {
    let namespace = StateNamespace::for_space(SOCKET, space);
    StateStore::open(state)
        .unwrap()
        .transaction(|tx| {
            tx.activate_worktree(&namespace, &attribution())?;
            for alias in aliases {
                let id = format!("address-{alias}");
                tx.create_pane_address(&namespace, &address(&id, alias), &attribution())?;
                tx.bind_pane(
                    &namespace,
                    &PaneBindingId::new(format!("binding-{alias}")),
                    &PaneAddressId::new(&id),
                    &format!("pane-{alias}"),
                    &attribution(),
                )?;
                tx.observe_agent_session(
                    &namespace,
                    &format!("observation-{alias}"),
                    &PaneAddressId::new(&id),
                    &AgentSessionId::new(format!("session-{alias}")),
                    "idle",
                    &attribution(),
                )?;
            }
            tx.create_thread(
                &namespace,
                &ThreadId::new("thread-1"),
                "Review",
                &attribution(),
            )
        })
        .unwrap();
    namespace
}

fn send(state: &Path, namespace: &StateNamespace, message: &str) {
    StateStore::open(state)
        .unwrap()
        .transaction(|tx| {
            tx.append_message(
                namespace,
                &MessageDraft {
                    thread_id: ThreadId::new("thread-1"),
                    message_id: MessageId::new(message),
                    in_reply_to: None,
                    author_address_id: PaneAddressId::new("address-a"),
                    author_kind: ActorKind::AgentSession,
                    author_alias_snapshot: "a".to_owned(),
                    author_agent_session_snapshot: Some(AgentSessionId::new("session-a")),
                    request_id: format!("request-{message}"),
                    authored_source: "@b please look".to_owned(),
                    body: "please look".to_owned(),
                    grammar_version: "mention/v1".to_owned(),
                    recipients: vec![MessageRecipientDraft {
                        address_id: PaneAddressId::new("address-b"),
                        alias_snapshot: "b".to_owned(),
                        agent_session_snapshot: Some(AgentSessionId::new("session-b")),
                        delivery_id: DeliveryId::new(format!("delivery-{message}")),
                    }],
                    context_references: Vec::new(),
                },
                &attribution(),
            )
            .map(|_| ())
        })
        .unwrap();
}

fn state(directory: &TestDirectory) -> PathBuf {
    directory.path().join("state")
}

fn mint_entry(state: &Path) -> String {
    let entries = state.join("dashboard/entry");
    fs::create_dir_all(&entries).unwrap();
    namedrop::platform::fs::set_mode(&entries, 0o700).unwrap();
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let nonce = format!(
        "{:016x}{:016x}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    fs::write(entries.join(&nonce), "").unwrap();
    nonce
}

#[test]
fn entry_redemption_keeps_raw_query_parameters_without_nonces() {
    let directory = TestDirectory::new();
    let ns = seed(&state(&directory), "w1", &["a"]);
    let server = Server::start(&state(&directory), None);
    for page in ["/".to_owned(), format!("/w/{}", SpaceKey::of(&ns).as_str())] {
        for (query, remaining) in [
            ("n={nonce}&view=activity", "?view=activity"),
            ("view=activity&n={nonce}", "?view=activity"),
            ("n={nonce}&view=activity&n=other", "?view=activity"),
            ("n={nonce}&n=other", ""),
            ("n={nonce}&", "?"),
            ("n={nonce}&&", "?&"),
            (
                "q=a%20b&q=a+b&n={nonce}&encoded=%2f%2F&n&%6e=keep&nn=keep",
                "?q=a%20b&q=a+b&encoded=%2f%2F&n&%6e=keep&nn=keep",
            ),
            ("n={nonce}&&view=activity&", "?&view=activity&"),
        ] {
            let nonce = mint_entry(&state(&directory));
            let request = format!("{page}?{}", query.replace("{nonce}", &nonce));
            let response = server.get(&request, &[]);
            assert!(response.status.contains("303"), "{}", response.status);
            assert!(
                response
                    .headers
                    .contains(&format!("Location: {page}{remaining}\r\n")),
                "{}",
                response.headers
            );
            assert!(server.get(&request, &[]).status.contains("401"));
        }
    }
}

#[test]
fn pages_require_the_token_and_a_loopback_host() {
    let directory = TestDirectory::new();
    let ns = seed(&state(&directory), "w1", &["a", "b"]);
    let server = Server::start(&state(&directory), None);
    let page = format!("/w/{}", SpaceKey::of(&ns).as_str());

    assert!(server.get(&page, &[]).status.contains("401"));
    assert!(
        server
            .get(&page, &[("Cookie", "namedrop_dashboard_1=wrong")])
            .status
            .contains("401")
    );
    let rebinding = server.get(
        &format!("{page}?n={}", mint_entry(&state(&directory))),
        &[("Host", &format!("evil.example:{}", server.port))],
    );
    assert!(rebinding.status.contains("403"));
    let cross_site = server.get(
        &page,
        &[
            ("Cookie", &server.cookie()),
            ("Sec-Fetch-Site", "cross-site"),
        ],
    );
    assert!(cross_site.status.contains("403"));

    assert!(
        server
            .get(&format!("{page}?t={}", server.token), &[])
            .status
            .contains("401"),
        "the CLI's token never opens a page"
    );
    let enter = server.get(&format!("{page}?n={}", mint_entry(&state(&directory))), &[]);
    assert!(enter.status.contains("303"), "{}", enter.status);
    assert!(enter.headers.contains(&format!("Location: {page}\r\n")));
    let set_cookie = enter
        .headers
        .lines()
        .find(|line| line.starts_with("Set-Cookie:"))
        .unwrap();
    assert!(set_cookie.contains(&server.cookie()));
    assert!(
        !set_cookie.contains(&server.token),
        "the cookie is the session secret, not the CLI token"
    );
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict"));

    let landed = server.get(&page, &[("Cookie", &server.cookie())]);
    assert!(landed.status.contains("200"));
    assert!(
        landed
            .headers
            .contains("Content-Security-Policy: default-src 'none'; script-src 'self'")
    );
    for directive in [
        "base-uri 'none'",
        "form-action 'none'",
        "frame-ancestors 'none'",
    ] {
        assert!(landed.headers.contains(directive), "{}", landed.headers);
    }
    assert!(landed.headers.contains("X-Frame-Options: DENY\r\n"));
    let script = landed
        .body
        .split("src=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert!(script.starts_with("/assets/") && script.ends_with(".js"));
    assert!(server.get(script, &[]).status.contains("200"));
    assert!(server.get("/favicon.ico", &[]).status.contains("204"));
    assert!(
        server
            .get(&format!("/healthz?t={}", server.token), &[])
            .body
            .contains("instance")
    );
    assert!(
        server
            .get("/w/not-a-key", &[("Cookie", &server.cookie())])
            .status
            .contains("404")
    );
}

#[test]
fn connections_past_the_cap_are_turned_away() {
    let directory = TestDirectory::new();
    seed(&state(&directory), "w1", &["a"]);
    let server = Server::start(&state(&directory), None);

    let held: Vec<TcpStream> = (0..64)
        .map(|_| TcpStream::connect(("127.0.0.1", server.port)).unwrap())
        .collect();
    // The server answers before reading, so the probe sends nothing that an
    // unread close would turn into a reset.
    let mut excess = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    let mut raw = String::new();
    excess.read_to_string(&mut raw).unwrap();
    assert!(raw.starts_with("HTTP/1.1 503"), "{raw}");

    drop(held);
    let admitted = eventually(Duration::from_secs(5), || {
        // A probe that lands before a slot frees is turned away like the
        // excess one, and its unread request makes that close a reset.
        let mut stream = server.connect("/healthz", &[]);
        let mut raw = String::new();
        let outcome = stream.read_to_string(&mut raw);
        if raw.starts_with("HTTP/1.1 503") {
            return None;
        }
        outcome.unwrap();
        Response::parse(&raw).status.contains("401").then_some(())
    });
    assert!(admitted.is_some(), "slots free up once connections close");
}

#[test]
fn the_event_stream_sends_the_space_then_each_change() {
    let directory = TestDirectory::new();
    let state = state(&directory);
    let ns = seed(&state, "w1", &["a", "b"]);
    seed(&state, "w2", &["other"]);
    let server = Server::start(&state, None);
    let mut events = server.events(&SpaceKey::of(&ns));

    let first = events.until(Duration::from_secs(5), |e| e.contains("event: snapshot"));
    assert!(first.contains("\"alias\":\"@b\""));
    assert!(!first.contains("@other"), "another space's lanes leaked");

    send(&state, &ns, "message-live-1");
    events.until(Duration::from_secs(2), |e| e.contains("message-live-1"));

    let spaces = server.get("/api/spaces", &[("Cookie", &server.cookie())]);
    let spaces: serde_json::Value = serde_json::from_str(&spaces.body).unwrap();
    assert_eq!(spaces.as_array().unwrap().len(), 2);
    assert_eq!(spaces[0]["key"], SpaceKey::of(&ns).as_str());
    assert_eq!(spaces[0]["workspace_id"], "w1");
    assert_eq!(spaces[0]["state"], "active");
}

#[test]
fn an_unregistered_key_streams_an_unknown_space() {
    let directory = TestDirectory::new();
    seed(&state(&directory), "w1", &["a"]);
    let server = Server::start(&state(&directory), None);
    let key = SpaceKey::of(&StateNamespace::for_space(SOCKET, "never-activated"));

    let first = server
        .events(&key)
        .until(Duration::from_secs(5), |e| e.contains("event: snapshot"));

    assert!(first.contains("\"state\":\"unknown\""));
}

#[test]
fn the_server_releases_the_update_gate_and_restarts_for_an_update() {
    let directory = TestDirectory::new();
    let state = state(&directory);
    let ns = seed(&state, "w1", &["a", "b"]);
    fs::create_dir_all(state.join("runtime")).unwrap();
    let mut server = Server::start(&state, None);

    let gate = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(state.join("runtime/commands.lock"))
        .unwrap();
    assert!(
        eventually(Duration::from_millis(100), || gate.try_lock().ok()).is_some(),
        "an updater can take the command gate while the dashboard runs"
    );
    gate.unlock().unwrap();

    let mut events = server.events(&SpaceKey::of(&ns));
    events.until(Duration::from_secs(5), |e| e.contains("event: snapshot"));
    fs::write(state.join("runtime/migration.json"), "{}").unwrap();

    events.until(Duration::from_secs(2), |e| e.contains("event: restarting"));
    assert!(server.exits_within(Duration::from_secs(2)));
    assert!(
        eventually(Duration::from_secs(5), || {
            fs::read_to_string(state.join("dashboard/server.log"))
                .ok()
                .filter(|log| log.contains("activation was interrupted"))
        })
        .is_some(),
        "the successor waited on the update gate and stopped on the unfinished migration"
    );
}

#[test]
#[cfg_attr(windows, ignore = "counts its servers with pgrep")]
fn the_server_stops_once_its_last_tab_closes() {
    let directory = TestDirectory::new();
    let ns = seed(&state(&directory), "w1", &["a"]);
    let mut server = Server::start(&state(&directory), Some(300));
    let mut events = server.events(&SpaceKey::of(&ns));
    events.until(Duration::from_secs(5), |e| e.contains("event: snapshot"));
    thread::sleep(Duration::from_millis(600));
    assert!(
        server.child.try_wait().unwrap().is_none(),
        "an open tab keeps it running"
    );

    drop(events);

    assert!(server.exits_within(Duration::from_secs(3)));
}

fn fake_herdr(root: &Path) -> PathBuf {
    let herdr = root.join("herdr");
    executable::write_executable(
        &herdr,
        "#!/bin/sh\n[ \"$1 $2\" = \"workspace get\" ] || exit 1\n\
         printf '{\"result\":{\"workspace\":{\"label\":\"label-%s\",\
         \"worktree\":{\"checkout_path\":\"/fake/trees/%s\",\"repo_key\":\"/fake/home/proj/.git\",\
         \"repo_name\":\"proj\",\"repo_root\":\"/fake/home/proj\"}}}}' \"$3\" \"$3\"\n",
    );
    herdr
}

fn open_dashboard(root: &Path, workspace: &str) -> serde_json::Value {
    let output = crate::binary::namedrop()
        .args(["--json", "--plugin-state"])
        .arg(root.join("state"))
        .args(["--herdr-socket", SOCKET, "--herdr-workspace", workspace])
        .args(["channels", "--no-open"])
        .env_remove("HERDR_PANE_ID")
        .env_remove("HERDR_WORKSPACE_ID")
        .env_remove("HERDR_SOCKET_PATH")
        .env_remove("HERDR_PLUGIN_STATE_DIR")
        .env("HERDR_BIN_PATH", root.join("herdr"))
        .env("NAMEDROP_DASHBOARD_IDLE_MS", "3000")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["data"].clone()
}

fn port_of(data: &serde_json::Value) -> u16 {
    let url = data["url"].as_str().unwrap();
    let authority = url.strip_prefix("http://127.0.0.1:").unwrap();
    authority.split('/').next().unwrap().parse().unwrap()
}

/// Windows reads no other process's command line, so there the server is
/// the one `server.json` names.
#[cfg(windows)]
fn recorded_server(state: &Path) -> Option<u32> {
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(state.join("dashboard/server.json")).ok()?).ok()?;
    let pid = u32::try_from(record["pid"].as_u64()?).ok()?;
    (namedrop::platform::liveness(pid) != namedrop::platform::Liveness::Gone).then_some(pid)
}

#[cfg(windows)]
fn live_servers(state: &Path) -> usize {
    usize::from(recorded_server(state).is_some())
}

/// Stops the servers for `state`, as `pkill` with `signal` does.
#[cfg(unix)]
fn signal_servers(state: &Path, signal: Option<&str>) {
    let _ = Command::new("pkill")
        .args(signal)
        .args(["-f", &format!("{} dashboard-server", state.display())])
        .status();
}

/// Windows has no signals, so the recorded server ends at once.
#[cfg(windows)]
fn signal_servers(state: &Path, _signal: Option<&str>) {
    if let Some(pid) = recorded_server(state) {
        namedrop::platform::kill(pid);
    }
}

#[cfg(unix)]
fn live_servers(state: &Path) -> usize {
    let output = Command::new("pgrep")
        .args(["-f", &format!("{} dashboard-server", state.display())])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).lines().count()
}

/// Stops the server `namedrop channels` started, which no test owns as a child.
struct StopOnDrop(PathBuf);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        signal_servers(&self.0, None);
        eventually(Duration::from_secs(5), || {
            (live_servers(&self.0) == 0).then_some(())
        });
    }
}

#[test]
#[cfg_attr(windows, ignore = "counts its servers with pgrep")]
fn every_workspace_shares_one_server_with_its_own_page() {
    let directory = TestDirectory::new();
    let state = state(&directory);
    let _stop = StopOnDrop(state.clone());
    fake_herdr(directory.path());

    let first = open_dashboard(directory.path(), "w1");
    let second = open_dashboard(directory.path(), "w2");

    assert_eq!(first["server"], "started");
    assert_eq!(second["server"], "running");
    assert_eq!(port_of(&first), port_of(&second));
    assert_ne!(first["space_key"], second["space_key"]);
    let key = SpaceKey::of(&StateNamespace::for_space(SOCKET, "w1"));
    assert_eq!(first["space_key"], key.as_str());
    assert_eq!(live_servers(&state), 1);

    let session = fs::read_to_string(state.join("dashboard/session")).unwrap();
    let frame = events(port_of(&first), &session, &key)
        .until(Duration::from_secs(5), |e| e.contains("event: snapshot"));
    assert!(
        frame.contains(r#""label":{"text":"label-w1","truncated":false}"#),
        "the CLI records the Herdr label for the server: {frame}"
    );
    assert!(
        frame.contains(r#""repo":{"id":"#) && frame.contains(r#""name":"proj"}"#),
        "the CLI records the repository for the server: {frame}"
    );
    assert!(!frame.contains("/fake"), "{frame}");
    let saved = fs::read_to_string(state.join("dashboard/repos.json")).unwrap();
    assert!(!saved.contains("/fake"), "{saved}");
}

#[test]
#[cfg_attr(windows, ignore = "counts its servers with pgrep")]
fn an_entry_link_works_once_and_carries_no_lasting_secret() {
    let directory = TestDirectory::new();
    let state = state(&directory);
    let _stop = StopOnDrop(state.clone());
    fake_herdr(directory.path());

    let opened = open_dashboard(directory.path(), "w1");
    let url = opened["url"].as_str().unwrap();
    let token = fs::read_to_string(state.join("dashboard/token")).unwrap();
    let session = fs::read_to_string(state.join("dashboard/session")).unwrap();
    assert!(!url.contains(&token) && !url.contains(&session), "{url}");
    let path = &url[url.find("/w/").unwrap()..];

    let port = port_of(&opened);
    let enter = |path: &str| {
        let mut raw = String::new();
        connect(port, path, &[]).read_to_string(&mut raw).unwrap();
        Response::parse(&raw)
    };
    let first = enter(path);
    assert!(first.status.contains("303"), "{}", first.status);
    assert!(
        first
            .headers
            .contains(&format!("namedrop_dashboard_{port}={session};"))
    );
    assert!(
        enter(path).status.contains("401"),
        "a consumed entry link is rejected"
    );
}

const TAILNET_REQUEST: [(&str, &str); 3] = [
    ("Host", "fixture.tail0000.ts.net"),
    ("Tailscale-User-Login", "owner@example.com"),
    ("X-Forwarded-For", "100.64.0.1"),
];

fn start_on_tailnet(state: &Path) -> Server {
    let backend_port = std::net::TcpListener::bind(("127.0.0.1", 0))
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
                "dns_name": "fixture.tail0000.ts.net",
                "https_port": 443,
                "owner_login": "owner@example.com",
                "backend_port": backend_port,
            },
        })
        .to_string(),
    )
    .unwrap();
    let server = Server::start(state, None);
    assert_eq!(server.port, backend_port);
    server
}

fn with_cookie<'a>(via: &[(&'a str, &'a str)], cookie: &'a str) -> Vec<(&'a str, &'a str)> {
    let mut headers = via.to_vec();
    headers.push(("Cookie", cookie));
    headers
}

fn set_cookie(response: &Response) -> Option<&str> {
    response
        .headers
        .lines()
        .find(|line| line.starts_with("Set-Cookie:"))
}

/// An event stream never ends, so this reads only as far as its headers.
fn response_head(mut stream: TcpStream) -> Response {
    let mut raw = Vec::new();
    let mut byte = [0];
    while !raw.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        raw.push(byte[0]);
    }
    Response::parse(std::str::from_utf8(&raw).unwrap())
}

fn assert_redirects_to(response: &Response, location: &str) {
    assert!(response.status.contains("303"), "{}", response.status);
    assert!(
        response
            .headers
            .contains(&format!("Location: {location}\r\n")),
        "{}",
        response.headers
    );
}

fn assert_signed_in_browser_follows_a_spent_link(
    server: &Server,
    state: &Path,
    page: &str,
    via: &[(&str, &str)],
) {
    let signed_in = server.cookie();
    let signed_in = with_cookie(via, &signed_in);
    let wrong = format!("namedrop_dashboard_{}=wrong", server.port);
    let wrong = with_cookie(via, &wrong);

    let link = format!("{page}?n={}", mint_entry(state));
    assert_redirects_to(&server.get(&link, &signed_in), page);
    assert!(
        server.get(&link, via).status.contains("401"),
        "a signed-in browser still spends a fresh nonce"
    );
    assert_redirects_to(&server.get(&link, &signed_in), page);
    assert!(server.get(&link, &wrong).status.contains("401"));

    let spent_with_query = format!("{link}&view=activity");
    assert_redirects_to(
        &server.get(&spent_with_query, &signed_in),
        &format!("{page}?view=activity"),
    );

    let bogus = format!("{page}?n=not-a-nonce");
    assert_redirects_to(&server.get(&bogus, &signed_in), page);
    assert!(server.get(&bogus, via).status.contains("401"));
    assert!(server.get(&bogus, &wrong).status.contains("401"));
}

#[test]
fn a_signed_in_browser_reopening_a_spent_link_is_redirected_on_loopback() {
    let directory = TestDirectory::new();
    let ns = seed(&state(&directory), "w1", &["a"]);
    let server = Server::start(&state(&directory), None);
    let page = format!("/w/{}", SpaceKey::of(&ns).as_str());
    assert_signed_in_browser_follows_a_spent_link(&server, &state(&directory), &page, &[]);
}

#[test]
fn a_signed_in_browser_reopening_a_spent_link_is_redirected_over_the_tailnet() {
    let directory = TestDirectory::new();
    let ns = seed(&state(&directory), "w1", &["a"]);
    let server = start_on_tailnet(&state(&directory));
    let page = format!("/w/{}", SpaceKey::of(&ns).as_str());
    assert_signed_in_browser_follows_a_spent_link(
        &server,
        &state(&directory),
        &page,
        &TAILNET_REQUEST,
    );
}

#[test]
fn tailnet_page_loads_and_event_streams_renew_the_session_cookie() {
    let directory = TestDirectory::new();
    let ns = seed(&state(&directory), "w1", &["a"]);
    let server = start_on_tailnet(&state(&directory));
    let page = format!("/w/{}", SpaceKey::of(&ns).as_str());
    let cookie = server.cookie();
    let signed_in = with_cookie(&TAILNET_REQUEST, &cookie);

    let responses = [
        ("page", server.get(&page, &signed_in)),
        (
            "space events",
            response_head(server.connect(&format!("{page}/events"), &signed_in)),
        ),
        (
            "all events",
            response_head(server.connect("/api/events", &signed_in)),
        ),
    ];
    for (name, response) in &responses {
        assert!(
            response.status.contains("200"),
            "{name}: {}",
            response.status
        );
        let renewed = set_cookie(response).unwrap_or_else(|| panic!("{name} renews the cookie"));
        for attribute in [
            format!("{cookie};").as_str(),
            "HttpOnly",
            "SameSite=Strict",
            "Path=/",
            "Secure",
            "Max-Age=604800",
        ] {
            assert!(renewed.contains(attribute), "{name}: {renewed}");
        }
    }
}

#[test]
fn only_signed_in_tailnet_pages_and_streams_renew_the_cookie() {
    let local_directory = TestDirectory::new();
    let ns = seed(&state(&local_directory), "w1", &["a"]);
    let local = Server::start(&state(&local_directory), None);
    let page = format!("/w/{}", SpaceKey::of(&ns).as_str());
    let local_cookie = local.cookie();
    let signed_in = [("Cookie", local_cookie.as_str())];
    let local_page = local.get(&page, &signed_in);
    assert!(local_page.status.contains("200"), "{}", local_page.status);
    assert_eq!(set_cookie(&local_page), None);
    let local_events = response_head(local.connect(&format!("{page}/events"), &signed_in));
    assert!(local_events.status.contains("200"));
    assert_eq!(set_cookie(&local_events), None);
    assert_eq!(set_cookie(&local.get(&page, &[])), None);

    let tailnet_directory = TestDirectory::new();
    let ns = seed(&state(&tailnet_directory), "w1", &["a"]);
    let tailnet = start_on_tailnet(&state(&tailnet_directory));
    let page = format!("/w/{}", SpaceKey::of(&ns).as_str());
    let tailnet_cookie = tailnet.cookie();
    let signed_in = with_cookie(&TAILNET_REQUEST, &tailnet_cookie);

    let unauthorized = tailnet.get(&page, &TAILNET_REQUEST);
    assert!(unauthorized.status.contains("401"));
    assert_eq!(set_cookie(&unauthorized), None);
    let unauthorized = response_head(tailnet.connect("/api/events", &TAILNET_REQUEST));
    assert!(unauthorized.status.contains("401"));
    assert_eq!(set_cookie(&unauthorized), None);

    let body = tailnet.get(&page, &signed_in).body;
    let script = body
        .split("src=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let asset = tailnet.get(script, &signed_in);
    assert!(asset.status.contains("200"), "{}", asset.status);
    assert_eq!(set_cookie(&asset), None);
}

#[test]
fn sign_in_messages_work_without_a_terminal_in_reach() {
    let directory = TestDirectory::new();
    let ns = seed(&state(&directory), "w1", &["a"]);
    let server = start_on_tailnet(&state(&directory));
    let page = format!("/w/{}", SpaceKey::of(&ns).as_str());

    let tailnet = server.get(&page, &TAILNET_REQUEST);
    assert!(tailnet.status.contains("401"));
    for expected in [
        "namedrop channels --tailscale --no-open",
        "No terminal nearby?",
    ] {
        assert!(tailnet.body.contains(expected), "{}", tailnet.body);
    }

    let loopback = server.get(&page, &[]);
    assert!(loopback.status.contains("401"));
    assert!(
        loopback.body.contains("namedrop channels"),
        "{}",
        loopback.body
    );
    for body in [&tailnet.body, &loopback.body] {
        assert!(
            body.starts_with("This browser isn't signed in to Channels."),
            "{body}"
        );
        for retired in ["needs its key", "operator"] {
            assert!(!body.contains(retired), "{body}");
        }
    }
}

#[test]
fn an_idle_exit_rotates_the_browser_session() {
    let directory = TestDirectory::new();
    let state = state(&directory);
    let ns = seed(&state, "w1", &["a"]);
    let page = format!("/w/{}", SpaceKey::of(&ns).as_str());
    let mut first = Server::start_with(&state, Some(300), |child| {
        assert!(
            eventually(Duration::from_secs(3), || child.try_wait().unwrap()).is_some(),
            "startup can be descheduled until after the server's idle exit"
        );
    });
    let stale_cookie = first.cookie();
    assert!(first.exits_within(Duration::from_secs(3)));

    let next = Server::start(&state, None);
    assert_eq!(next.port, first.port, "the successor reuses the port");
    assert!(
        next.get(&page, &[("Cookie", &stale_cookie)])
            .status
            .contains("401")
    );
    assert_ne!(next.session, first.session);
    assert!(
        next.get(&page, &[("Cookie", &next.cookie())])
            .status
            .contains("200")
    );
}

fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The record `namedrop channels --tailscale` leaves, without a real tailnet.
fn record_tailscale(state: &Path, phase: &str, backend_port: u16) {
    fs::create_dir_all(state.join("dashboard")).unwrap();
    fs::write(
        state.join("dashboard/tailscale.json"),
        serde_json::json!({
            "version": 1,
            "state": phase,
            "handler": {
                "dns_name": "device.tail123.ts.net",
                "https_port": 443,
                "owner_login": "owner@example.com",
                "backend_port": backend_port,
            },
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
#[cfg_attr(windows, ignore = "counts its servers with pgrep")]
fn a_server_with_tailscale_access_outlives_the_idle_limit_and_a_local_one_stops() {
    let directory = TestDirectory::new();
    let tailnet_state = directory.path().join("tailnet/state");
    let local_state = directory.path().join("local/state");
    seed(&tailnet_state, "w1", &["a"]);
    seed(&local_state, "w1", &["a"]);
    let port = free_port();
    record_tailscale(&tailnet_state, "enabled", port);

    let mut tailnet = Server::start(&tailnet_state, Some(300));
    assert_eq!(
        tailnet.port, port,
        "it serves the port the handler forwards to"
    );
    let mut local = Server::start_with(&local_state, Some(300), |child| {
        assert!(
            eventually(Duration::from_secs(3), || child.try_wait().unwrap()).is_some(),
            "startup can be descheduled until after the server's idle exit"
        );
    });
    assert!(
        local.exits_within(Duration::from_secs(3)),
        "a local server with no tab stops at its idle limit"
    );
    assert!(
        !tailnet.exits_within(Duration::from_secs(2)),
        "a server a Tailscale handler points at must outlive the same idle limit"
    );

    // What `namedrop channels --tailscale off` does last.
    fs::remove_file(tailnet_state.join("dashboard/tailscale.json")).unwrap();
    assert!(
        tailnet.exits_within(Duration::from_secs(3)),
        "with Tailscale access off the idle limit applies again"
    );
}

fn channels(root: &Path, extra: &[&str]) -> std::process::Output {
    crate::binary::namedrop()
        .args(["--json", "--plugin-state"])
        .arg(root.join("state"))
        .args(["--herdr-socket", SOCKET, "--herdr-workspace", "w1"])
        .args(["channels", "--no-open"])
        .args(extra)
        .env_remove("HERDR_PANE_ID")
        .env_remove("HERDR_WORKSPACE_ID")
        .env_remove("HERDR_SOCKET_PATH")
        .env_remove("HERDR_PLUGIN_STATE_DIR")
        .env_remove("NAMEDROP_DASHBOARD_IDLE_MS")
        .env("HERDR_BIN_PATH", root.join("herdr"))
        .output()
        .unwrap()
}

fn stop_servers(state: &Path, signal: &str) {
    signal_servers(state, Some(signal));
    assert!(
        eventually(Duration::from_secs(5), || (live_servers(state) == 0)
            .then_some(()))
        .is_some()
    );
}

#[test]
fn the_idle_setting_is_saved_reported_and_kept_across_a_server_restart() {
    use namedrop::platform::fs::PermissionsExt;
    let directory = TestDirectory::new();
    let state = state(&directory);
    let _stop = StopOnDrop(state.clone());
    fake_herdr(directory.path());
    let idle = |extra: &[&str]| {
        let output = channels(directory.path(), extra);
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()["data"]["idle"].clone()
    };
    let never = serde_json::json!({"stop_after_ms": null, "source": "setting"});

    assert_eq!(
        idle(&[]),
        serde_json::json!({"stop_after_ms": 600_000, "source": "default"})
    );
    assert_eq!(idle(&["--idle", "never"]), never);
    let setting = state.join("dashboard/idle");
    assert_eq!(fs::read_to_string(&setting).unwrap(), "never");
    assert_eq!(
        fs::metadata(&setting).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(idle(&[]), never, "a later plain open keeps the setting");

    stop_servers(&state, "-TERM");
    assert_eq!(idle(&[]), never, "the setting outlives the server");

    assert_eq!(
        idle(&["--idle", "30"]),
        serde_json::json!({"stop_after_ms": 1_800_000, "source": "setting"})
    );
    let refused = channels(directory.path(), &["--idle", "0"]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stdout)
            .contains("`never` or a whole number of minutes, 1 or more"),
        "{refused:?}"
    );
    assert_eq!(fs::read_to_string(&setting).unwrap(), "30");

    record_tailscale(&state, "enabled", port_of_server(&state));
    assert_eq!(
        idle(&[]),
        serde_json::json!({"stop_after_ms": null, "source": "tailscale"}),
        "Tailscale access overrides a saved limit"
    );
}

fn server_record(state: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&fs::read(state.join("dashboard/server.json")).ok()?).ok()
}

fn port_of_server(state: &Path) -> u16 {
    server_record(state).unwrap()["port"].as_u64().unwrap() as u16
}

/// The command Herdr runs each time it starts.
fn herdr_startup(root: &Path) {
    let output = crate::binary::namedrop()
        .arg("--plugin-state")
        .arg(root.join("state"))
        .args(["--herdr-socket", SOCKET, "--herdr-workspace", "w1"])
        .arg("reconcile")
        .env_remove("HERDR_PANE_ID")
        .env_remove("HERDR_WORKSPACE_ID")
        .env_remove("HERDR_SOCKET_PATH")
        .env_remove("HERDR_PLUGIN_STATE_DIR")
        .env_remove("NAMEDROP_DASHBOARD_IDLE_MS")
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("HERDR_BIN_PATH", root.join("herdr"))
        .output()
        .unwrap();
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("Could not start Channels again"),
        "{output:?}"
    );
}

#[test]
#[cfg_attr(windows, ignore = "counts its servers with pgrep")]
fn herdr_startup_starts_the_server_again_only_while_tailscale_access_is_on() {
    let directory = TestDirectory::new();
    let state = state(&directory);
    let _stop = StopOnDrop(state.clone());
    fake_herdr(directory.path());
    seed(&state, "w1", &["a"]);
    let port = free_port();
    let serving = |state: &Path| {
        eventually(Duration::from_secs(10), || {
            let record = server_record(state)?;
            (record["port"] == port && TcpStream::connect(("127.0.0.1", port)).is_ok())
                .then(|| record["pid"].as_u64().unwrap())
        })
    };
    let stays_stopped = |why: &str| {
        herdr_startup(directory.path());
        thread::sleep(Duration::from_millis(500));
        assert_eq!(live_servers(&state), 0, "{why}");
    };

    stays_stopped("local Channels is started by the person, not by Herdr");
    record_tailscale(&state, "installing", port);
    stays_stopped("a setup that never finished grants no access to serve");

    record_tailscale(&state, "enabled", port);
    herdr_startup(directory.path());
    let first = serving(&state).expect("Herdr's startup starts the server on the handler's port");
    let session = fs::read_to_string(state.join("dashboard/session")).unwrap();

    herdr_startup(directory.path());
    thread::sleep(Duration::from_millis(500));
    assert_eq!(live_servers(&state), 1, "a running server is left alone");
    assert_eq!(serving(&state), Some(first));

    stop_servers(&state, "-KILL");
    herdr_startup(directory.path());
    let second = eventually(Duration::from_secs(10), || {
        serving(&state).filter(|pid| *pid != first)
    });
    assert!(
        second.is_some(),
        "a killed server comes back on the same port"
    );
    assert_eq!(
        fs::read_to_string(state.join("dashboard/session")).unwrap(),
        session,
        "a signed-in device stays signed in"
    );
}

#[test]
#[cfg_attr(windows, ignore = "counts its servers with pgrep")]
fn herdr_startup_leaves_the_server_to_a_tailscale_operation_in_progress() {
    let directory = TestDirectory::new();
    let state = state(&directory);
    let _stop = StopOnDrop(state.clone());
    fake_herdr(directory.path());
    seed(&state, "w1", &["a"]);
    let port = free_port();
    record_tailscale(&state, "enabled", port);

    // `namedrop channels --tailscale off` holds this lock from before it
    // reads the record until after it removes it.
    let operation = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state.join("dashboard/tailscale.lock"))
        .unwrap();
    operation.lock().unwrap();
    herdr_startup(directory.path());
    thread::sleep(Duration::from_millis(500));
    assert_eq!(
        live_servers(&state),
        0,
        "startup must not start a server while a removal may be taking the record away"
    );
    fs::remove_file(state.join("dashboard/tailscale.json")).unwrap();
    drop(operation);

    herdr_startup(directory.path());
    thread::sleep(Duration::from_millis(500));
    assert_eq!(
        live_servers(&state),
        0,
        "the record is gone, so nothing starts"
    );

    record_tailscale(&state, "enabled", port);
    herdr_startup(directory.path());
    assert!(
        eventually(Duration::from_secs(10), || (live_servers(&state) == 1
            && TcpStream::connect(("127.0.0.1", port)).is_ok())
        .then_some(()))
        .is_some(),
        "with the lock free and the record enabled, startup starts the server"
    );
}

#[test]
#[cfg_attr(windows, ignore = "counts its servers with pgrep")]
fn herdr_startup_waits_a_minute_before_it_retries_a_port_another_program_holds() {
    let directory = TestDirectory::new();
    let state = state(&directory);
    let _stop = StopOnDrop(state.clone());
    fake_herdr(directory.path());
    seed(&state, "w1", &["a"]);
    let other_program = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = other_program.local_addr().unwrap().port();
    record_tailscale(&state, "enabled", port);
    let marker = state.join("dashboard/bind-failed.json");
    let failure =
        || -> Option<serde_json::Value> { serde_json::from_slice(&fs::read(&marker).ok()?).ok() };
    let refused_starts = || {
        fs::read_to_string(state.join("dashboard/server.log"))
            .unwrap_or_default()
            .matches("could not bind the owned Tailscale backend port")
            .count()
    };

    herdr_startup(directory.path());
    let noted = eventually(Duration::from_secs(10), failure)
        .expect("the server that could not bind leaves a note");
    assert_eq!(noted["port"], port);
    assert_eq!(refused_starts(), 1);

    for _ in 0..3 {
        herdr_startup(directory.path());
    }
    thread::sleep(Duration::from_secs(3));
    assert_eq!(
        refused_starts(),
        1,
        "three more events inside the minute start no server"
    );
    assert_eq!(live_servers(&state), 0);

    // The minute has passed and the port is still taken: one more try.
    let mut old = noted.clone();
    old["at_ms"] = (noted["at_ms"].as_i64().unwrap() - 61_000).into();
    fs::write(&marker, old.to_string()).unwrap();
    herdr_startup(directory.path());
    assert!(
        eventually(Duration::from_secs(10), || (refused_starts() == 2)
            .then_some(()))
        .is_some(),
        "after the minute, startup tries once more"
    );
    assert!(
        eventually(Duration::from_secs(5), || failure()
            .filter(|now| now["at_ms"].as_i64() > old["at_ms"].as_i64()))
        .is_some(),
        "and the failed try starts a new minute"
    );

    // The other program is gone and the minute has passed.
    drop(other_program);
    fs::write(&marker, old.to_string()).unwrap();
    herdr_startup(directory.path());
    assert!(
        eventually(Duration::from_secs(10), || (server_record(&state)?["port"]
            == port
            && TcpStream::connect(("127.0.0.1", port)).is_ok())
        .then_some(()))
        .is_some(),
        "the server binds the freed port"
    );
    assert!(
        eventually(Duration::from_secs(5), || (!marker.exists()).then_some(())).is_some(),
        "a server that binds removes the note"
    );
}

#[test]
#[cfg_attr(windows, ignore = "counts its servers with pgrep")]
fn racing_opens_converge_on_one_server() {
    let directory = TestDirectory::new();
    let state = state(&directory);
    let _stop = StopOnDrop(state.clone());
    fake_herdr(directory.path());

    let opens: Vec<_> = (0..4)
        .map(|i| {
            let root = directory.path().to_owned();
            thread::spawn(move || port_of(&open_dashboard(&root, &format!("w{i}"))))
        })
        .collect();
    let ports: Vec<u16> = opens.into_iter().map(|open| open.join().unwrap()).collect();

    assert!(ports.windows(2).all(|pair| pair[0] == pair[1]), "{ports:?}");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(live_servers(&state), 1);
}
