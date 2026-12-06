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

pub fn alive(state: &Path, endpoint: &Endpoint) -> bool {
    let Ok(file) = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path(state, endpoint))
    else {
        return false;
    };
    if file.try_lock().is_ok() {
        return false;
    }
    fs::metadata(heartbeat_path(state, endpoint))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|at| at.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(5))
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

pub fn ensure(state: &Path, endpoint: &Endpoint) -> Result<bool, String> {
    if crate::installed_runtime::retirement::check(state, false).is_err() {
        return Ok(false);
    }
    let path = selected_socket(endpoint)?;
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
    Ok(true)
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
    let mut heartbeat_due = Instant::now();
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
        match stream.next(Duration::from_millis(100), &STOP) {
            Ok(events) => {
                if opened.elapsed() >= Duration::from_secs(5) {
                    failing = None;
                }
                if heartbeat_due <= Instant::now() {
                    let _ = fs::write(heartbeat_path(state, endpoint), b"connected\n");
                    heartbeat_due = Instant::now() + Duration::from_secs(1);
                }
                if let Some(events) = events {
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
        if pending.due().is_some_and(|due| due <= Instant::now()) || !connected {
            flush(state, endpoint, &mut pending, &lock, &workers);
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
    fn doctor_requires_a_held_lock_and_a_connected_heartbeat_for_the_same_endpoint() {
        let state = PathBuf::from(format!("/tmp/nd-e-alive-{}", std::process::id()));
        fs::create_dir_all(&state).unwrap();
        let endpoint = Endpoint::parse("hc:one");
        let other = Endpoint::parse("hc:two");
        assert!(!alive(&state, &endpoint));
        let lock = Lock::take(&state, &endpoint).unwrap().unwrap();
        assert!(!alive(&state, &endpoint));
        fs::write(heartbeat_path(&state, &endpoint), b"connected\n").unwrap();
        assert!(alive(&state, &endpoint));
        assert!(!alive(&state, &other));
        fs::remove_file(heartbeat_path(&state, &endpoint)).unwrap();
        assert!(!alive(&state, &endpoint));
        fs::write(heartbeat_path(&state, &endpoint), b"connected\n").unwrap();
        drop(lock);
        assert!(!alive(&state, &endpoint));
        fs::remove_dir_all(state).unwrap();
    }
}
