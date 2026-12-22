use super::*;
use crate::mux::{Budget, MuxKind, rex::control::tests::Server};
use serde_json::json;
use std::os::unix::net::UnixStream;
use std::{
    io::{self as stdio},
    os::unix::net::UnixListener,
    path::PathBuf,
    process::{Child, Command},
    sync::atomic::AtomicBool,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const SERVE: &str = "NAMEDROP_REX_TEST_SERVE";

fn status(pid: u32, listener: Value) -> Value {
    json!({"pid": pid, "host_id": "host:1", "api_revision": 12, "listeners": [
        {"endpoint": "tcp://127.0.0.1:7000", "transport": "tcp", "primary": false},
        listener,
    ]})
}

fn unix_listener(path: &str) -> Value {
    json!({"endpoint": format!("unix://{path}"), "addresses": [path], "transport": "unix",
           "primary": true})
}

/// Answers one connection's hello and its `server.status` with `status`.
fn serve(stream: UnixStream, status: Value) {
    let mut server = Server::upgrade(stream);
    server.welcome();
    let request = server.message();
    server.send(json!({"type": "response", "id": request["id"], "seq": 0, "payload": status}));
    server.close_code();
}

/// The scripted server as its own process, so its pid is not the test's.
/// The parent runs it as a child with `NAMEDROP_REX_TEST_SERVE` naming the
/// socket to listen on.
#[test]
#[ignore = "a child process of the prove_local tests"]
fn serve_status_as_a_child_process() {
    let Some(path) = std::env::var_os(SERVE) else {
        return;
    };
    // Bound elsewhere and then moved, so the socket is listening by the
    // time its path exists.
    let binding = Path::new(&path).with_extension("binding");
    let listener = UnixListener::bind(&binding).unwrap();
    std::fs::rename(&binding, &path).unwrap();
    let (stream, _) = listener.accept().unwrap();
    let path = path.to_str().unwrap().to_owned();
    serve(stream, status(std::process::id(), unix_listener(&path)));
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let directory =
            std::env::temp_dir().join(format!("nd-local-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        Self(directory)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The child server, killed and reaped if a test fails before it ends.
struct ChildServer(Child);

impl ChildServer {
    fn id(&self) -> u32 {
        self.0.id()
    }

    fn succeeded(&mut self) -> bool {
        self.0.wait().unwrap().success()
    }
}

impl Drop for ChildServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn child_server(socket: &Path) -> ChildServer {
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "mux::rex::local::tests::serve_status_as_a_child_process",
            "--exact",
            "--ignored",
            "--test-threads=1",
        ])
        .env(SERVE, socket)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let child = ChildServer(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(Instant::now() < deadline, "the child server never listened");
        thread::sleep(Duration::from_millis(10));
    }
    child
}

/// Accepts one connection on `listen` and copies its bytes to and from `target`.
pub(in crate::mux::rex) fn forward(listen: &Path, target: PathBuf) -> JoinHandle<()> {
    let listener = UnixListener::bind(listen).unwrap();
    thread::spawn(move || {
        let (mut client, _) = listener.accept().unwrap();
        let mut server = UnixStream::connect(target).unwrap();
        let (mut client_back, mut server_back) =
            (client.try_clone().unwrap(), server.try_clone().unwrap());
        let up = thread::spawn(move || {
            let _ = stdio::copy(&mut client, &mut server);
            let _ = server.shutdown(std::net::Shutdown::Write);
        });
        let _ = stdio::copy(&mut server_back, &mut client_back);
        let _ = client_back.shutdown(std::net::Shutdown::Write);
        up.join().unwrap();
    })
}

fn prove(dial: &Path, stream: UnixStream) -> Result<LocalServer, Fault> {
    let budget = || Ok(Budget::ADAPTER_DEFAULT);
    let cancelled = AtomicBool::new(false);
    let (mut control, peer) = open(
        stream,
        super::super::control::Limits {
            budget: Box::new(budget),
            cancelled: &cancelled,
        },
    )
    .unwrap();
    prove_local(dial, &mut control, peer)
}

#[test]
fn the_peer_pid_of_a_socket_pair_is_this_process() {
    let (one, _other) = UnixStream::pair().unwrap();
    assert_eq!(peer_pid(&one).unwrap(), std::process::id());
}

#[test]
fn a_server_whose_pid_is_the_peer_is_local_and_named_by_its_primary_unix_listener() {
    let scratch = Scratch::new("direct");
    let socket = scratch.0.join("s.sock");
    let mut child = child_server(&socket);
    let stream = UnixStream::connect(&socket).unwrap();
    assert_eq!(peer_pid(&stream).unwrap(), child.id());
    let server = prove(&socket, stream).unwrap();
    assert_eq!(
        server.endpoint,
        crate::mux::Endpoint {
            kind: MuxKind::Rex,
            key: server.endpoint.key.clone()
        }
    );
    assert_eq!(server.endpoint.key, format!("rex:{}", socket.display()));
    assert_eq!(server.endpoint.unix_socket(), Some(socket.as_path()));
    assert_eq!(server.pid, child.id());
    assert_eq!(server.host_id.as_deref(), Some("host:1"));
    assert!(child.succeeded());
}

#[test]
fn a_forwarded_socket_to_a_local_server_is_refused() {
    let scratch = Scratch::new("forwarded");
    let (socket, forwarded) = (scratch.0.join("s.sock"), scratch.0.join("f.sock"));
    let mut child = child_server(&socket);
    let forwarder = forward(&forwarded, socket.clone());
    let refused = prove(&forwarded, UnixStream::connect(&forwarded).unwrap()).map(|_| ());
    assert_eq!(
        refused,
        Err(Fault::NotLocal(format!(
            "{} is not a Rex server on this machine: the server is process {}, and the \
             connection's peer is process {}",
            forwarded.display(),
            child.id(),
            std::process::id()
        )))
    );
    forwarder.join().unwrap();
    assert!(child.succeeded());
}

#[test]
fn a_server_whose_primary_listener_is_not_a_unix_socket_is_refused() {
    let own = std::process::id();
    for (listener, shown) in [
        (
            json!({"endpoint": "tcp://127.0.0.1:7000", "transport": "tcp", "primary": true}),
            r#"{"endpoint":"tcp://127.0.0.1:7000","primary":true,"transport":"tcp"}"#,
        ),
        (
            json!({"transport": "pipe", "addresses": ["/tmp/s.sock"], "primary": true}),
            r#"{"addresses":["/tmp/s.sock"],"primary":true,"transport":"pipe"}"#,
        ),
        (
            json!({"transport": "unix", "addresses": ["s.sock"], "primary": true}),
            r#"{"addresses":["s.sock"],"primary":true,"transport":"unix"}"#,
        ),
        (
            json!({"transport": "unix", "addresses": ["/tmp/s.sock"], "primary": false}),
            "null",
        ),
    ] {
        let (client, server) = UnixStream::pair().unwrap();
        let script = thread::spawn(move || serve(server, status(own, listener)));
        assert_eq!(
            prove(Path::new("/tmp/d.sock"), client).map(|_| ()),
            Err(Fault::NotLocal(format!(
                "/tmp/d.sock is not a Rex server on this machine: its primary listener is not a \
                 Unix socket: {shown}"
            )))
        );
        script.join().unwrap();
    }
}

#[test]
fn a_peer_probe_names_the_listener_and_sends_nothing() {
    use std::io::Read;
    let scratch = Scratch::new("probe");
    let socket = scratch.0.join("s.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    assert_eq!(
        peer_within(&socket, Duration::from_millis(20)).unwrap(),
        std::process::id()
    );
    let (mut accepted, _) = listener.accept().unwrap();
    let mut sent = Vec::new();
    accepted.read_to_end(&mut sent).unwrap();
    assert_eq!(sent, b"", "the probe closes without a byte");
}

#[test]
fn a_peer_probe_reports_why_it_found_no_listener() {
    let scratch = Scratch::new("absent");
    let errno = |socket: &Path| {
        peer_within(socket, Duration::from_millis(20))
            .unwrap_err()
            .raw_os_error()
    };
    assert_eq!(errno(&scratch.0.join("missing.sock")), Some(libc::ENOENT));
    let stale = scratch.0.join("stale.sock");
    bound_without_listening(&stale);
    assert_eq!(errno(&stale), Some(libc::ECONNREFUSED));
    let long = scratch.0.join("x".repeat(120));
    assert_eq!(
        peer_within(&long, Duration::from_millis(20))
            .unwrap_err()
            .kind(),
        stdio::ErrorKind::InvalidInput
    );
}

/// A stale socket file: a stream socket bound at `path` that never listened,
/// so a child another test forks while holding it cannot make it answer, as
/// it could a dropped listener.
fn bound_without_listening(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: a plain socket call; the descriptor is closed below.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    assert!(fd >= 0, "{}", stdio::Error::last_os_error());
    // SAFETY: sockaddr_un is plain data, valid when zeroed.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX).unwrap();
    let bytes = path.as_os_str().as_bytes();
    assert!(bytes.len() < address.sun_path.len());
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as libc::c_char;
    }
    let length = libc::socklen_t::try_from(std::mem::size_of::<libc::sockaddr_un>()).unwrap();
    // SAFETY: `address` is a valid sockaddr_un of `length` bytes.
    let bound = unsafe { libc::bind(fd, (&raw const address).cast(), length) };
    let error = stdio::Error::last_os_error();
    // SAFETY: `fd` is this function's own descriptor.
    unsafe { libc::close(fd) };
    assert_eq!(bound, 0, "{error}");
}

/// A listener whose queue is full answers at once, so a busy server never
/// holds a probe for its 20 ms.
#[test]
fn a_peer_probe_of_a_full_listener_fails_at_once() {
    use std::os::fd::AsRawFd;
    let scratch = Scratch::new("full");
    let socket = scratch.0.join("s.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    // SAFETY: listen on a socket this test bound only shrinks its queue.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 1) }, 0);
    let full = (0..64).find_map(|_| {
        let started = Instant::now();
        let answer = peer_within(&socket, Duration::from_millis(20));
        assert!(started.elapsed() < Duration::from_millis(100));
        answer.err()
    });
    let errno = full.expect("the queue never filled").raw_os_error();
    assert!(
        matches!(errno, Some(libc::ECONNREFUSED | libc::EAGAIN)),
        "{errno:?}"
    );
}

#[test]
fn a_status_claiming_a_different_pid_is_refused_even_on_the_primary_socket() {
    let (client, stream) = UnixStream::pair().unwrap();
    let server = thread::spawn(move || {
        serve(
            stream,
            status(std::process::id() + 1, unix_listener("/tmp/rex.sock")),
        );
    });
    assert!(matches!(
        prove(Path::new("/tmp/rex.sock"), client),
        Err(Fault::NotLocal(_))
    ));
    server.join().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "child with an inherited listening socket on stdin"]
fn activated_child() {
    use std::os::fd::AsFd;
    let Some(path) = std::env::var_os(SERVE) else {
        return;
    };
    let listener = UnixListener::from(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
    let (stream, _) = listener.accept().unwrap();
    let mut server = Server::upgrade(stream);
    server.welcome();
    if std::env::var_os("NAMEDROP_TEST_PROBE").is_none() {
        let request = server.message();
        assert_eq!(request["method"], "server.status");
        let reply = status(std::process::id(), unix_listener(path.to_str().unwrap()));
        server.send(json!({"type":"response","id":request["id"],"seq":0,"payload":reply}));
    }
    server.close_code();
}

#[cfg(target_os = "linux")]
#[test]
fn inherited_listener_identifies_each_responder_across_restarts() {
    use crate::mux::{
        processes::ThisMachine,
        rex::{RexMux, Socket, responder_within},
    };
    use std::{os::fd::AsFd, sync::Arc};
    let scratch = Scratch::new("activated");
    let path = scratch.0.join("primary.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let spawn = |probe: bool| {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "mux::rex::local::tests::activated_child",
            "--exact",
            "--ignored",
            "--test-threads=1",
        ])
        .stdin(listener.as_fd().try_clone_to_owned().unwrap())
        .env(SERVE, &path)
        .env_remove("NAMEDROP_TEST_PROBE");
        if probe {
            cmd.env("NAMEDROP_TEST_PROBE", "1");
        }
        ChildServer(cmd.spawn().unwrap())
    };
    let mut child = spawn(true);
    assert_eq!(
        responder_within(&path, Duration::from_secs(5)).unwrap(),
        child.id()
    );
    assert!(child.succeeded());
    let mux = RexMux::new(
        Socket::new(path.clone(), Budget::ADAPTER_DEFAULT, Arc::default()),
        Endpoint::parse(&format!("rex:{}", path.display())),
        &scratch.0,
        Arc::new(ThisMachine),
    );
    for _ in 0..2 {
        let mut child = spawn(false);
        drop(mux.call().unwrap());
        assert_eq!(mux.proven.lock().unwrap().as_ref().unwrap().pid, child.id());
        assert!(child.succeeded());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_silent_listener_cannot_stall_the_rex_probe() {
    let scratch = Scratch::new("silent");
    let path = scratch.0.join("silent.sock");
    let _listener = UnixListener::bind(&path).unwrap();
    let start = Instant::now();
    assert!(crate::mux::rex::responder_within(&path, Duration::from_millis(20)).is_err());
    assert!(start.elapsed() < Duration::from_secs(1));
}
