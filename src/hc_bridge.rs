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
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

static STOP: AtomicBool = AtomicBool::new(false);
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
        match (fs::metadata(&self.path), self.file.metadata()) {
            (Ok(path), Ok(file)) => (path.dev(), path.ino()) == (file.dev(), file.ino()),
            _ => false,
        }
    }
}

const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(35);
const STARTUP_GRACE: Duration = Duration::from_secs(5);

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
    fs::rename(&staged, &path)
}
pub fn alive(state: &Path, endpoint: &Endpoint) -> bool {
    let path = heartbeat_path(state, endpoint);
    let Ok(contents) = fs::read(&path) else {
        return false;
    };
    let Ok(heartbeat) = serde_json::from_slice::<Heartbeat>(&contents) else {
        return false;
    };
    if heartbeat.pid == 0 || heartbeat.pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: signal zero only checks whether the recorded process exists.
    if unsafe { libc::kill(heartbeat.pid as i32, 0) } != 0 {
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
    let deadline = Instant::now() + Duration::from_secs(1);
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
            use std::os::unix::process::CommandExt;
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
    let deadline = pending
        .unwrap_or(last_received + HEARTBEAT_TIMEOUT)
        .min(last_received + HEARTBEAT_TIMEOUT);
    if popups.is_empty() {
        deadline
    } else {
        deadline.min(popup_due)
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
    extern "C" fn stop(_: libc::c_int) {
        STOP.store(true, Ordering::Relaxed);
    }
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: the handler only stores an atomic flag.
        unsafe {
            libc::signal(
                signal,
                stop as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
        }
    }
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
            match HcEvents::open(socket.clone(), endpoint) {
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
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
            }
        }
        let deadline = wait_deadline(pending.due(), last_received, popup_due, &stream.popups());
        let wait = deadline.saturating_duration_since(Instant::now());
        match stream.next(wait, &STOP) {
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
                std::thread::sleep(Duration::from_millis(250));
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
    }
    let _ = fs::remove_file(heartbeat_path(state, endpoint));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
    #[test]
    fn startup_wait_allows_doctor_to_observe_the_childs_first_heartbeat() {
        let state = PathBuf::from(format!("/tmp/nd-e-ready-{}", std::process::id()));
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
        let state = PathBuf::from(format!("/tmp/nd-e-alive-{}", std::process::id()));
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
            fs::File::open(&path)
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
