//! One unfiltered core subscription feeds the ordinary lifecycle status queues.
use crate::{
    SpaceId, StateStore,
    daemon::{self, Scope, Starter},
    locator::{Locator, Name},
    mux::{
        Budget, Endpoint, MuxEvent,
        hc::{events::HcEvents, rpc},
        rex::events::Pending,
    },
    status_queue::{self, Marker},
};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

static STOP: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static STOP_WAKE: std::sync::OnceLock<Option<crate::platform::net::WakeEvent>> =
    std::sync::OnceLock::new();

struct StopSignal {
    #[cfg(windows)]
    wake: Option<&'static crate::platform::net::WakeEvent>,
}

impl StopSignal {
    fn install() -> Self {
        #[cfg(windows)]
        let wake = STOP_WAKE
            .get_or_init(|| crate::platform::net::WakeEvent::new().ok())
            .as_ref();
        extern "C" fn stop(_: libc::c_int) {
            STOP.store(true, Ordering::Relaxed);
            #[cfg(windows)]
            if let Some(Some(wake)) = STOP_WAKE.get() {
                wake.signal();
            }
        }
        for signal in [libc::SIGINT, libc::SIGTERM] {
            // SAFETY: the handler only stores an atomic flag (and signals a
            // manual-reset event on Windows).
            unsafe {
                libc::signal(
                    signal,
                    stop as extern "C" fn(libc::c_int) as libc::sighandler_t,
                );
            }
        }
        Self {
            #[cfg(windows)]
            wake,
        }
    }

    fn interruptible<R>(&self, operation: impl FnOnce() -> R) -> R {
        #[cfg(windows)]
        {
            crate::platform::net::with_cancel_event(&STOP, self.wake, operation)
        }
        #[cfg(unix)]
        {
            operation()
        }
    }

    fn sleep(&self, duration: Duration) {
        #[cfg(windows)]
        if let Some(wake) = self.wake {
            if !STOP.load(Ordering::Relaxed) {
                let _ = wake.wait(duration);
            }
            return;
        }
        std::thread::sleep(duration);
    }
}
fn scope(endpoint: &Endpoint) -> String {
    crate::lower_hex(&Sha256::digest(endpoint.key.as_bytes()))
}
fn lock_path(state: &Path, endpoint: &Endpoint) -> PathBuf {
    state
        .join("hc-bridge")
        .join(format!("{}.lock", scope(endpoint)))
}
fn heartbeat_path(state: &Path, endpoint: &Endpoint) -> PathBuf {
    state
        .join("hc-bridge")
        .join(format!("{}.json", scope(endpoint)))
}
struct Lock {
    file: fs::File,
    path: PathBuf,
}
impl Lock {
    fn take(state: &Path, endpoint: &Endpoint) -> io::Result<Option<Self>> {
        use crate::platform::fs::OpenOptionsExt;
        let path = lock_path(state, endpoint);
        fs::create_dir_all(path.parent().expect("bridge directory"))?;
        let file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)?;
        Ok(file.try_lock().is_ok().then_some(Self { file, path }))
    }
    fn held(&self) -> bool {
        #[cfg(windows)]
        return fs::File::open(&self.path)
            .and_then(|current| crate::platform::fs::same_file(&current, &self.file))
            .unwrap_or(false);

        #[cfg(unix)]
        use crate::platform::fs::MetadataExt;
        #[cfg(unix)]
        match (fs::metadata(&self.path), self.file.metadata()) {
            (Ok(path), Ok(file)) => (path.dev(), path.ino()) == (file.dev(), file.ino()),
            _ => false,
        }
    }
}

const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(35);
const STARTUP_GRACE: Duration = Duration::from_secs(5);
#[cfg(unix)]
const STARTUP_WAIT: Duration = Duration::from_secs(1);
#[cfg(windows)]
const STARTUP_WAIT: Duration = Duration::from_secs(5);

#[derive(serde::Serialize, serde::Deserialize)]
struct Heartbeat {
    pid: u32,
    connected: bool,
}
fn heartbeat(state: &Path, endpoint: &Endpoint, connected: bool) -> io::Result<()> {
    let value = Heartbeat {
        pid: std::process::id(),
        connected,
    };
    let path = heartbeat_path(state, endpoint);
    let staged = path.with_extension(format!("{}.tmp", value.pid));
    fs::write(&staged, serde_json::to_vec(&value)?)?;
    replace_file(&staged, &path)
}

#[cfg(unix)]
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

#[cfg(windows)]
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let mut last = None;
    for attempt in 0..5 {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error)
                if error.kind() == io::ErrorKind::PermissionDenied
                    || error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) =>
            {
                last = Some(error);
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            Err(error) => {
                let _ = fs::remove_file(from);
                return Err(error);
            }
        }
    }
    let _ = fs::remove_file(from);
    Err(last.expect("rename retry recorded an error"))
}

pub fn alive(state: &Path, endpoint: &Endpoint) -> bool {
    let path = heartbeat_path(state, endpoint);
    let Ok(contents) = fs::read(&path) else {
        return false;
    };
    let Ok(heartbeat) = serde_json::from_slice::<Heartbeat>(&contents) else {
        return false;
    };
    if heartbeat.pid == 0
        || crate::platform::liveness(heartbeat.pid) != crate::platform::Liveness::Alive
    {
        return false;
    }
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|at| at.elapsed().ok())
        .is_some_and(|age| {
            age < if heartbeat.connected {
                HEARTBEAT_TIMEOUT
            } else {
                STARTUP_GRACE
            }
        })
}

fn selected_socket(endpoint: &Endpoint) -> Result<PathBuf, String> {
    endpoint
        .unix_socket()
        .map(Path::to_owned)
        .map(Ok)
        .unwrap_or_else(|| crate::mux::hc::local::resolve_socket(|name| std::env::var_os(name)))
}

fn canonical(socket: &rpc::Socket, endpoint: &Endpoint) -> Result<Endpoint, String> {
    let status = socket.server_status().map_err(|e| e.to_string())?;
    let actual = Endpoint::parse(&format!("hc:{}", status.core.id));
    if status.core.id.is_empty() || (endpoint.unix_socket().is_none() && endpoint != &actual) {
        return Err("Herdr app core identity changed".into());
    }
    Ok(actual)
}

pub fn ensure(state: &Path, mux: &dyn crate::mux::Mux) -> Result<bool, String> {
    let endpoint = mux.endpoint();
    if crate::installed_runtime::retirement::check(state, false).is_err() {
        return Ok(false);
    }
    let path = mux
        .resolved_socket()
        .ok_or("Herdr app connection has no socket")?
        .to_owned();
    #[cfg(unix)]
    if !path.exists() {
        return Err("Herdr app core socket is missing".into());
    }
    let socket = rpc::Socket::new(path.clone(), Budget::ADAPTER_DEFAULT, Arc::default());
    let endpoint = &canonical(&socket, endpoint)?;
    if Lock::take(state, endpoint)
        .map_err(|e| e.to_string())?
        .is_none()
    {
        return Ok(false);
    }
    let mut command = daemon::command(
        &crate::runtime_executable()?,
        Scope::Endpoint(endpoint),
        Starter::Caller,
    );
    Locator::StateDir.pass(&mut command, Name::of(endpoint.kind), state);
    command
        .env("HC_SOCKET", path)
        .args(["hc", "bridge", "--endpoint", &endpoint.key]);
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    std::thread::spawn(move || child.wait());
    wait_for_startup(state, endpoint)?;
    Ok(true)
}

fn wait_for_startup(state: &Path, endpoint: &Endpoint) -> Result<(), String> {
    wait_for_startup_within(state, endpoint, STARTUP_WAIT)
}

fn wait_for_startup_within(
    state: &Path,
    endpoint: &Endpoint,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        if alive(state, endpoint) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("Herdr app bridge did not become ready".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn activated(state: &Path, endpoint: &Endpoint) -> Option<Vec<SpaceId>> {
    match StateStore::open_read_only(state) {
        Ok(None) => Some(Vec::new()),
        Ok(Some(mut store)) => store
            .transaction(|t| t.activated_spaces(&endpoint.key))
            .ok(),
        Err(_) => None,
    }
}
fn flush(
    state: &Path,
    endpoint: &Endpoint,
    pending: &mut Pending,
    lock: &Lock,
    workers: &crate::rex_bridge::Workers,
) {
    let batch = pending.take();
    if batch.is_empty() {
        return;
    }
    let gate = crate::runtime_command_guard(state, None);
    if !lock.held() {
        return;
    }
    let spaces = if gate.is_ok() {
        if let Ok(Some(mut command)) = crate::installed_runtime::replacement(state) {
            use crate::platform::process::CommandExt;
            eprintln!(
                "{}",
                command
                    .env(crate::rex_bridge::INHERITED_WORKERS, workers.live())
                    .exec()
            );
            STOP.store(true, Ordering::Relaxed);
            return;
        }
        activated(state, endpoint)
    } else {
        None
    };
    let Some(spaces) = spaces else {
        pending.resync_every_space(Instant::now());
        pending.wait_until(Instant::now() + Duration::from_secs(1));
        return;
    };
    let mut events = batch.spaces;
    if batch.every_space {
        for space in &spaces {
            events.push((space.clone(), vec![MuxEvent::Resync(space.clone())]));
        }
    }
    for (space, events) in events {
        if !spaces.contains(&space) {
            continue;
        }
        let mut queued = false;
        for event in events {
            if status_queue::enqueue(state, endpoint, &space, &Marker::Event(event)).is_err() {
                pending.note(MuxEvent::Resync(space.clone()), Instant::now());
                pending.wait_until(Instant::now() + Duration::from_secs(1));
                break;
            }
            queued = true;
        }
        if queued && let Ok(child) = status_queue::spawn_worker(state, endpoint, &space) {
            workers.reap(child);
        }
    }
}

fn wait_deadline(
    pending: Option<Instant>,
    last_received: Instant,
    popup_due: Instant,
    popups: &[crate::mux::hc::popups::Popup],
) -> Instant {
    wait_deadline_for(pending, last_received, popup_due, !popups.is_empty())
}

fn wait_deadline_for(
    pending: Option<Instant>,
    last_received: Instant,
    popup_due: Instant,
    has_popups: bool,
) -> Instant {
    let deadline = pending
        .unwrap_or(last_received + HEARTBEAT_TIMEOUT)
        .min(last_received + HEARTBEAT_TIMEOUT);
    if has_popups {
        deadline.min(popup_due)
    } else {
        deadline
    }
}

pub fn run(state: &Path, endpoint: &Endpoint) -> ExitCode {
    match serve(state, endpoint) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(69)
        }
    }
}
fn serve(state: &Path, endpoint: &Endpoint) -> Result<(), String> {
    if crate::installed_runtime::retirement::check(state, false).is_err() {
        return Ok(());
    }
    let path = selected_socket(endpoint)?;
    let socket = rpc::Socket::new(path, Budget::ADAPTER_DEFAULT, Arc::default());
    let endpoint = &canonical(&socket, endpoint)?;
    // Prove the peer and identity before creating any state or lock.
    let Some(lock) = Lock::take(state, endpoint).map_err(|e| e.to_string())? else {
        return Ok(());
    };
    heartbeat(state, endpoint, false).map_err(|e| e.to_string())?;
    let mut stream = HcEvents::open(socket.clone(), endpoint).map_err(|e| e.to_string())?;
    let stop_signal = StopSignal::install();
    let workers = crate::rex_bridge::Workers::inherited();
    let mut pending = Pending::default();
    pending.resync_every_space(Instant::now());
    let mut failing = None;
    let mut connected = true;
    let mut opened = Instant::now();
    let mut update_due = Instant::now();
    let mut popup_due = Instant::now();
    let popups =
        crate::mux::hc::popups::Worker::start(socket.clone()).map_err(|e| e.to_string())?;
    let mut last_received = Instant::now();
    while !STOP.load(Ordering::Relaxed)
        && lock.held()
        && crate::installed_runtime::retirement::check(state, false).is_ok()
    {
        if !connected {
            match stop_signal.interruptible(|| HcEvents::open(socket.clone(), endpoint)) {
                Ok(next) => {
                    stream = next;
                    connected = true;
                    opened = Instant::now();
                    last_received = Instant::now();
                    pending.resync_every_space(Instant::now());
                }
                Err(_) => {
                    if failing
                        .is_some_and(|since: Instant| since.elapsed() >= Duration::from_secs(120))
                    {
                        break;
                    }
                    stop_signal.sleep(Duration::from_millis(250));
                    continue;
                }
            }
        }
        let deadline = wait_deadline(pending.due(), last_received, popup_due, &stream.popups());
        let wait = deadline.saturating_duration_since(Instant::now());
        // Windows lock files can be replaced while the original handle stays
        // open. Recheck ownership even when the core is otherwise idle.
        #[cfg(windows)]
        let wait = wait.min(Duration::from_secs(1));
        let next = stop_signal.interruptible(|| stream.next(wait, &STOP));
        if !lock.held() {
            break;
        }
        match next {
            Ok(events) => {
                if let Some(events) = events {
                    if opened.elapsed() >= Duration::from_secs(5) {
                        failing = None;
                    }
                    last_received = Instant::now();
                    let _ = heartbeat(state, endpoint, true);
                    for event in events {
                        // Foreground bridge runs expose the same events queued below.
                        println!(
                            "{}",
                            serde_json::to_string(&event).map_err(|e| e.to_string())?
                        );
                        pending.note(event, Instant::now());
                    }
                }
            }
            Err(_) => {
                connected = false;
                failing.get_or_insert_with(Instant::now);
                let _ = fs::remove_file(heartbeat_path(state, endpoint));
                if failing.is_some_and(|since| since.elapsed() >= Duration::from_secs(120)) {
                    break;
                }
                stop_signal.sleep(Duration::from_millis(250));
            }
        }
        if connected && last_received.elapsed() >= HEARTBEAT_TIMEOUT {
            connected = false;
            failing.get_or_insert_with(Instant::now);
            let _ = fs::remove_file(heartbeat_path(state, endpoint));
        }
        if pending.due().is_some_and(|due| due <= Instant::now()) || !connected {
            flush(state, endpoint, &mut pending, &lock, &workers);
        }
        let popup_terminals = stream.popups();
        if connected && popup_due <= Instant::now() {
            popups.submit(popup_terminals);
            popup_due = Instant::now() + crate::mux::hc::popups::INTERVAL;
        }
        if update_due <= Instant::now() {
            use crate::Clock;
            if let Some(child) =
                crate::update_check::start_standalone(state, crate::SystemClock.now_unix_ms())
            {
                workers.reap(child);
            }
            update_due = Instant::now() + Duration::from_secs(3600);
        }
    }
    if lock.held() {
        flush(state, endpoint, &mut pending, &lock, &workers);
        let _ = fs::remove_file(heartbeat_path(state, endpoint));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_deadline_respects_popup_pending_and_heartbeat_bounds() {
        let base = Instant::now();
        let now = base + Duration::from_secs(1);
        let popup_due = now + crate::mux::hc::popups::INTERVAL;
        assert_eq!(wait_deadline_for(None, now, popup_due, true), popup_due);
        assert_eq!(
            wait_deadline_for(None, now, popup_due, false),
            now + HEARTBEAT_TIMEOUT,
            "an empty popup set must wait for the core heartbeat"
        );
        let queued = now + Duration::from_secs(1);
        assert_eq!(
            wait_deadline_for(Some(queued), now, popup_due, false),
            queued
        );
        assert_eq!(
            wait_deadline_for(None, now, base, false),
            now + HEARTBEAT_TIMEOUT,
            "a stale popup deadline must not spin the idle bridge"
        );
        assert_eq!(wait_deadline_for(None, now, popup_due, true), popup_due);
    }

    #[cfg(unix)] // fixture uses a Unix popup socket path
    #[test]
    fn popup_polling_stops_when_no_popups_are_tracked() {
        let now = Instant::now();
        let popup_due = now + crate::mux::hc::popups::INTERVAL;
        let terminal = serde_json::from_value(serde_json::json!({
            "address":"t7", "state":"live", "cwd":"/tmp", "created_ms":0, "rows":24, "labels":{"namedrop.popup":"true",
                "namedrop.popup_socket":"/tmp/nd-fake-app/herdr-app.sock"}
        }))
        .unwrap();
        let popup = vec![crate::mux::hc::popups::Popup::from_terminal(&terminal).unwrap()];
        assert_eq!(wait_deadline(None, now, popup_due, &popup), popup_due);
        assert_eq!(
            wait_deadline(None, now, popup_due, &[]),
            now + HEARTBEAT_TIMEOUT,
            "an empty popup set must wait for the core heartbeat"
        );
        let queued = now + Duration::from_secs(1);
        assert_eq!(wait_deadline(Some(queued), now, popup_due, &[]), queued);
        assert_eq!(
            wait_deadline(None, now, now - Duration::from_secs(1), &[]),
            now + HEARTBEAT_TIMEOUT,
            "a stale popup deadline must not spin the idle bridge"
        );
        assert_eq!(wait_deadline(None, now, popup_due, &popup), popup_due);
    }

    #[cfg(unix)] // binds a Unix socket; Windows Herdr app uses named pipes
    #[test]
    fn ensure_uses_the_connected_socket_after_endpoint_canonicalization() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;
        let state = PathBuf::from(format!("/tmp/nd-e-ensure-{}", std::process::id()));
        fs::create_dir_all(&state).unwrap();
        let path = state.join("core.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (done, receive) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut peers = Vec::new();
            for _ in 0..2 {
                let (mut peer, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(peer.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], "server.status");
                writeln!(
                    peer,
                    "{}",
                    serde_json::json!({
                        "jsonrpc":"2.0", "id":request["id"],
                        "result":{"core":{"id":"resolved-core"},"pid":std::process::id()}
                    })
                )
                .unwrap();
                peers.push(peer);
            }
            receive.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        let endpoint = Endpoint::parse("hc:resolved-core");
        let mux = crate::mux::connect(
            &state,
            &Endpoint::parse(&format!("hc:{}", path.display())),
            Budget::ADAPTER_DEFAULT,
            Arc::default(),
        )
        .unwrap();
        assert!(mux.endpoint().unix_socket().is_none());
        assert_eq!(mux.resolved_socket(), Some(path.as_path()));
        let _lock = Lock::take(&state, &endpoint).unwrap().unwrap();
        assert!(!ensure(&state, mux.as_ref()).unwrap());
        done.send(()).unwrap();
        server.join().unwrap();
        fs::remove_dir_all(state).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn ensure_uses_the_connected_named_pipe_after_endpoint_canonicalization() {
        use std::{
            ffi::OsStr,
            io::{BufRead, BufReader, Write},
            os::windows::{
                ffi::OsStrExt,
                io::{AsRawHandle, FromRawHandle},
            },
        };
        use windows_sys::Win32::{
            Foundation::{ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE},
            Storage::FileSystem::PIPE_ACCESS_DUPLEX,
            System::Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_TYPE_BYTE, PIPE_WAIT,
            },
        };

        fn create_pipe(name: &str) -> fs::File {
            let wide: Vec<u16> = OsStr::new(name).encode_wide().chain([0]).collect();
            // SAFETY: `wide` is NUL-terminated and requests a local byte-mode pipe
            // that rejects remote clients and supports two sequential instances.
            let raw = unsafe {
                CreateNamedPipeW(
                    wide.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    2,
                    4096,
                    4096,
                    0,
                    std::ptr::null(),
                )
            };
            assert_ne!(
                raw,
                INVALID_HANDLE_VALUE,
                "CreateNamedPipeW failed: {}",
                io::Error::last_os_error()
            );
            // SAFETY: `CreateNamedPipeW` returned a fresh handle owned only here.
            unsafe { fs::File::from_raw_handle(raw) }
        }

        fn accept_pipe(pipe: &fs::File) {
            // SAFETY: `pipe` is a live server named-pipe handle waiting for one client.
            let connected = unsafe { ConnectNamedPipe(pipe.as_raw_handle(), std::ptr::null_mut()) };
            if connected == 0 {
                let err = io::Error::last_os_error();
                assert_eq!(
                    err.raw_os_error(),
                    Some(ERROR_PIPE_CONNECTED as i32),
                    "ConnectNamedPipe failed: {err}"
                );
            }
        }

        let state = std::env::temp_dir().join(format!("nd-e-ensure-win-{}", std::process::id()));
        let _ = fs::remove_dir_all(&state);
        fs::create_dir_all(&state).unwrap();
        let pipe = format!(r"\\.\pipe\namedrop-hc-ensure-{}", std::process::id());
        let first = create_pipe(&pipe);
        let pipe_name = pipe.clone();
        let (done, receive) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut peers = Vec::new();
            let mut next = Some(first);
            for index in 0..2 {
                let mut peer = next.take().unwrap();
                accept_pipe(&peer);
                let mut line = String::new();
                BufReader::new(&peer).read_line(&mut line).unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["method"], "server.status");
                if index == 0 {
                    // Create the second instance after client 1 connects and before
                    // replying so client 2 never races pipe creation.
                    next = Some(create_pipe(&pipe_name));
                }
                writeln!(
                    peer,
                    "{}",
                    serde_json::json!({
                        "jsonrpc":"2.0", "id":request["id"],
                        "result":{"core":{"id":"resolved-core"},"pid":std::process::id()}
                    })
                )
                .unwrap();
                peers.push(peer);
            }
            receive.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        let endpoint = Endpoint::parse("hc:resolved-core");
        let mux = crate::mux::connect(
            &state,
            &Endpoint::parse(&format!("hc:{pipe}")),
            Budget::ADAPTER_DEFAULT,
            Arc::default(),
        )
        .unwrap();
        assert!(mux.endpoint().unix_socket().is_none());
        assert_eq!(mux.resolved_socket(), Some(Path::new(&pipe)));
        let lock = Lock::take(&state, &endpoint).unwrap().unwrap();
        assert!(!ensure(&state, mux.as_ref()).unwrap());
        done.send(()).unwrap();
        server.join().unwrap();
        drop(lock);
        fs::remove_dir_all(state).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn named_pipe_endpoint_skips_filesystem_existence_check() {
        let state = std::env::temp_dir().join(format!("nd-e-pipe-win-{}", std::process::id()));
        let _ = fs::remove_dir_all(&state);
        fs::create_dir_all(&state).unwrap();
        let pipe = format!(r"\\.\pipe\namedrop-hc-missing-{}", std::process::id());
        let endpoint = Endpoint::parse(&format!("hc:{pipe}"));
        assert_eq!(endpoint.unix_socket(), Some(Path::new(&pipe)));
        assert_eq!(selected_socket(&endpoint).unwrap(), PathBuf::from(&pipe));
        let mux = crate::mux::fake::FakeMux::world()
            .endpoint(&endpoint.key)
            .build();
        let error = ensure(&state, &mux).unwrap_err();
        assert_ne!(
            error, "Herdr app core socket is missing",
            "Windows must dial the named pipe instead of checking Path::exists"
        );
        fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn replacing_the_lock_file_ends_ownership() {
        let state = std::env::temp_dir().join(format!("nd-e-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&state);
        let endpoint = Endpoint::parse("hc:lock-replace");
        let lock = Lock::take(&state, &endpoint).unwrap().unwrap();
        assert!(lock.held());
        assert!(Lock::take(&state, &endpoint).unwrap().is_none());
        fs::rename(&lock.path, lock.path.with_extension("old")).unwrap();
        let replacement = Lock::take(&state, &endpoint).unwrap().unwrap();
        assert!(!lock.held());
        assert!(replacement.held());
        drop(lock);
        drop(replacement);
        fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn alive_rejects_missing_pid_and_startup_wait_times_out() {
        let state = std::env::temp_dir().join(format!("nd-e-missing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&state);
        let endpoint = Endpoint::parse("hc:missing");
        fs::create_dir_all(state.join("hc-bridge")).unwrap();
        let path = heartbeat_path(&state, &endpoint);
        fs::write(&path, format!(r#"{{"pid":{},"connected":true}}"#, u32::MAX)).unwrap();
        assert!(!alive(&state, &endpoint));
        fs::write(&path, b"not-json").unwrap();
        assert!(!alive(&state, &endpoint));
        assert_eq!(
            wait_for_startup_within(&state, &endpoint, Duration::from_millis(30)).unwrap_err(),
            "Herdr app bridge did not become ready"
        );
        fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn startup_wait_allows_doctor_to_observe_the_childs_first_heartbeat() {
        let state = std::env::temp_dir().join(format!("nd-e-ready-{}", std::process::id()));
        let _ = fs::remove_dir_all(&state);
        let endpoint = Endpoint::parse("hc:ready");
        fs::create_dir_all(state.join("hc-bridge")).unwrap();
        let child_state = state.clone();
        let child_endpoint = endpoint.clone();
        let child = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            heartbeat(&child_state, &child_endpoint, false).unwrap();
        });
        wait_for_startup(&state, &endpoint).unwrap();
        assert!(alive(&state, &endpoint));
        assert!(!lock_path(&state, &endpoint).exists());
        child.join().unwrap();
        fs::remove_dir_all(state).unwrap();
    }
    #[test]
    fn doctor_reads_fresh_live_pid_without_contending_for_startup_lock() {
        let state = std::env::temp_dir().join(format!("nd-e-alive-{}", std::process::id()));
        let _ = fs::remove_dir_all(&state);
        let endpoint = Endpoint::parse("hc:one");
        let other = Endpoint::parse("hc:two");
        fs::create_dir_all(state.join("hc-bridge")).unwrap();
        assert!(!alive(&state, &endpoint));
        heartbeat(&state, &endpoint, false).unwrap();
        assert!(alive(&state, &endpoint));
        assert!(!lock_path(&state, &endpoint).exists());
        let lock = Lock::take(&state, &endpoint).unwrap().unwrap();
        heartbeat(&state, &endpoint, true).unwrap();
        assert!(alive(&state, &endpoint));
        assert!(!alive(&state, &other));
        let path = heartbeat_path(&state, &endpoint);
        let age = |seconds| {
            fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_times(
                    fs::FileTimes::new()
                        .set_modified(std::time::SystemTime::now() - Duration::from_secs(seconds)),
                )
                .unwrap();
        };
        age(20);
        assert!(alive(&state, &endpoint));
        age(36);
        assert!(!alive(&state, &endpoint));
        heartbeat(&state, &endpoint, false).unwrap();
        age(6);
        assert!(!alive(&state, &endpoint));
        fs::write(&path, br#"{"pid":0,"connected":true}"#).unwrap();
        assert!(!alive(&state, &endpoint));
        drop(lock);
        fs::remove_dir_all(state).unwrap();
    }
}
