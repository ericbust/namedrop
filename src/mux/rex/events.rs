//! The Rex bridge's stream: one control connection attached to every session
//! of a server, whose events decode into the lifecycle events the status
//! worker handles, and the coalescing that bounds what the bridge queues.
use super::{
    binding::Bindings,
    control::Control,
    control::{Connection, Fault, Limits},
    local,
};
use crate::platform::net::LocalStream;
use crate::{
    SpaceId,
    mux::{Budget, MuxEvent, PaneId, PaneSlot},
};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::{
    io,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

/// A stop request that a signal handler can make: a flag, and a pipe whose
/// byte wakes a stream waiting in `poll(2)`.
#[cfg(unix)]
pub(crate) struct Wake {
    set: AtomicBool,
    read: OwnedFd,
    write: OwnedFd,
}

#[cfg(unix)]
impl Wake {
    pub(crate) fn new() -> io::Result<Self> {
        let mut fds = [0; 2];
        // SAFETY: `pipe` writes two descriptors into the array it is given.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `pipe` just opened both, and nothing else owns them.
        let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [&read, &write] {
            // SAFETY: `fcntl` changes only the flags of a descriptor this owns.
            unsafe {
                libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
                let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
                libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
        Ok(Self {
            set: AtomicBool::new(false),
            read,
            write,
        })
    }

    /// Async-signal-safe: one store and one `write(2)`.
    pub(crate) fn wake(&self) {
        self.set.store(true, Ordering::SeqCst);
        // SAFETY: writes one byte from a live buffer to a descriptor this
        // owns. A full pipe already wakes its reader.
        unsafe { libc::write(self.write.as_raw_fd(), [1_u8].as_ptr().cast(), 1) };
    }

    pub(crate) fn is_set(&self) -> bool {
        self.set.load(Ordering::SeqCst)
    }

    /// Waits `within`, or less once a stop is requested, and says whether
    /// one was.
    pub(crate) fn sleep(&self, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while !self.is_set() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let mut fd = libc::pollfd {
                fd: self.read.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let timeout =
                libc::c_int::try_from(left.as_millis().max(1)).unwrap_or(libc::c_int::MAX);
            // SAFETY: one live pollfd for a descriptor this owns.
            unsafe { libc::poll(&mut fd, 1, timeout) };
        }
        self.is_set()
    }

    pub(super) fn fd(&self) -> BorrowedFd<'_> {
        self.read.as_fd()
    }
}

/// A stop request: a flag, and a manual-reset event that wakes a sleeper or
/// cancels pending pipe I/O. Safe to call from a console control handler
/// without locking.
#[cfg(windows)]
pub(crate) struct Wake {
    set: AtomicBool,
    event: crate::platform::net::WakeEvent,
}

#[cfg(windows)]
impl Wake {
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self {
            set: AtomicBool::new(false),
            event: crate::platform::net::WakeEvent::new()?,
        })
    }

    pub(crate) fn wake(&self) {
        self.set.store(true, Ordering::SeqCst);
        self.event.signal();
    }

    pub(crate) fn is_set(&self) -> bool {
        self.set.load(Ordering::SeqCst)
    }

    /// Waits `within`, or less once a stop is requested, and says whether
    /// one was.
    pub(crate) fn sleep(&self, within: Duration) -> bool {
        if !self.is_set() {
            let _ = self.event.wait(within);
        }
        self.is_set()
    }

    pub(super) fn event(&self) -> &crate::platform::net::WakeEvent {
        &self.event
    }
}

impl Wake {
    fn interruptible<T>(&self, operation: impl FnOnce() -> T) -> T {
        #[cfg(unix)]
        {
            operation()
        }
        #[cfg(windows)]
        {
            crate::platform::net::with_cancel_event(&self.set, Some(self.event()), operation)
        }
    }
}

/// How long a stream may stay silent before the bridge pings, and how long
/// it then waits for anything at all from the server.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Liveness {
    pub quiet: Duration,
    pub answer: Duration,
}

impl Liveness {
    /// The server pings every 120 s and waits 60 s for each answer, so the
    /// bridge does the same.
    pub(crate) const REX: Self = Self {
        quiet: Duration::from_secs(120),
        answer: Duration::from_secs(60),
    };
}

#[derive(Debug, PartialEq)]
pub(crate) enum Next {
    Event(MuxEvent),
    /// A client called the relay action this connection declared.
    Perform(Perform),
    /// The wait passed with no event the bridge handles.
    Quiet,
    /// The connection is over, and why. In-flight mail is untouched.
    Ended(String),
}

/// One `client_perform_requested`: the call to answer, its arguments, and
/// the principal the server admitted it as.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Perform {
    pub call_id: String,
    pub args: Value,
    pub principal: Value,
}

/// The action B's bridge declares, which A calls through `client.perform`.
pub(crate) const RELAY_ACTION: &str = "namedrop.relay";

pub(crate) struct RexEvents<'a> {
    connection: Connection<'a, local::Responder>,
    wake: &'a Wake,
    bindings: Bindings,
    host_id: Option<String>,
    liveness: Liveness,
    /// How many frames the server had sent when the stream last heard it,
    /// and when.
    heard: (u64, Instant),
    pinged: Option<Instant>,
}

impl<'a> RexEvents<'a> {
    /// Dials `socket`, proves the server local, and attaches to every
    /// session's events. A block's binding lives in `state`, and `wake`
    /// cancels every request and wait.
    pub(crate) fn open(
        socket: &Path,
        state: &Path,
        wake: &'a Wake,
        liveness: Liveness,
    ) -> Result<Self, String> {
        let stream = LocalStream::connect(socket)
            .map_err(|error| format!("could not reach Rex at {}: {error}", socket.display()))?;
        Self::over(stream, socket, state, wake, liveness)
    }

    /// `open` over a stream already connected to `socket`.
    fn over(
        stream: LocalStream,
        socket: &Path,
        state: &Path,
        wake: &'a Wake,
        liveness: Liveness,
    ) -> Result<Self, String> {
        wake.interruptible(|| {
            let (mut connection, peer) = local::open(
                stream,
                Limits {
                    budget: Box::new(|| Ok(Budget::ADAPTER_DEFAULT)),
                    cancelled: &wake.set,
                },
            )
            .map_err(said)?;
            let server = local::prove_local(socket, &mut connection, peer).map_err(said)?;
            connection
                .request("session.attach_all", Some(json!({"event_scope": "all"})))
                .map_err(said)?;
            // A server that will not take the relay still has its lifecycle
            // events bridged, and the relay's callers find no client to call.
            let _ = connection
                .request("client.set_label", Some(json!({"label": "namedrop"})))
                .and_then(|_| {
                    connection.request(
                        "client.keymap",
                        Some(json!({
                            "actions": [{"name": RELAY_ACTION, "kind": "client",
                                "title": "Namedrop relay", "args": relay_schema()}],
                            "server_actions": "none",
                        })),
                    )
                });
            Ok(Self {
                heard: (connection.frames(), Instant::now()),
                connection,
                wake,
                bindings: Bindings::new(state),
                host_id: server.host_id,
                liveness,
                pinged: None,
            })
        })
    }

    /// Answers the relay call `call_id` with `result`.
    pub(crate) fn reply(&mut self, call_id: &str, result: Value) -> Result<(), String> {
        self.wake.interruptible(|| {
            self.connection
                .request(
                    "client.reply",
                    Some(json!({"call_id": call_id, "result": result})),
                )
                .map(drop)
                .map_err(said)
        })
    }

    /// The server's `host_id`, as its status reported it.
    pub(crate) fn host_id(&self) -> Option<&str> {
        self.host_id.as_deref()
    }

    /// The next event that decodes into a lifecycle event, waiting at most
    /// `within`. A server silent for `liveness.quiet` gets a ping, and one
    /// that then sends nothing for `liveness.answer` ends the stream.
    pub(crate) fn next(&mut self, within: Duration) -> Next {
        let until = Instant::now().checked_add(within);
        loop {
            let now = Instant::now();
            let frames = self.connection.frames();
            if frames != self.heard.0 {
                self.heard = (frames, now);
                self.pinged = None;
            }
            let alive_until = match self.pinged {
                None => {
                    let quiet_until = self.heard.1 + self.liveness.quiet;
                    if now >= quiet_until {
                        let pinged = self.wake.interruptible(|| self.connection.ping());
                        if let Err(fault) = pinged {
                            return Next::Ended(said(fault));
                        }
                        self.pinged = Some(now);
                        continue;
                    }
                    quiet_until
                }
                Some(at) if now >= at + self.liveness.answer => {
                    return Next::Ended(format!(
                        "the server sent nothing for {} s after a ping",
                        self.liveness.answer.as_secs_f64()
                    ));
                }
                Some(at) => at + self.liveness.answer,
            };
            let deadline = until.map_or(alive_until, |until| until.min(alive_until));
            #[cfg(unix)]
            let result = self.connection.wait_event(Some(deadline), self.wake.fd());
            #[cfg(windows)]
            let result = self
                .connection
                .wait_event(Some(deadline), self.wake.event());
            match result {
                Ok(Some(event)) => {
                    if let Some(perform) = perform(&event.payload) {
                        return Next::Perform(perform);
                    }
                    if let Some(event) = self.decode(&event.payload) {
                        return Next::Event(event);
                    }
                }
                Ok(None) => {}
                Err(fault) => return Next::Ended(said(fault)),
            }
            if until.is_some_and(|until| Instant::now() >= until) {
                return Next::Quiet;
            }
        }
    }

    /// The decode table. A closed block's binding is deleted before its
    /// `PaneClosed` is handed on, so no later bind can be read for it.
    fn decode(&self, payload: &Value) -> Option<MuxEvent> {
        let fields = &payload["payload"];
        match payload["type"].as_str()? {
            "session_destroyed" => Some(MuxEvent::SpaceClosed(SpaceId::new(
                fields["session_id"].as_str()?,
            ))),
            "session_event" => {
                let space = SpaceId::new(fields["session_id"].as_str()?);
                let event = &fields["event"];
                let block = || event["payload"]["block_id"].as_str();
                let slot = |block: &str| PaneSlot {
                    space: space.clone(),
                    pane: PaneId::new(block),
                    tab: None,
                };
                match event["type"].as_str()? {
                    "block_created" => Some(MuxEvent::PaneAppeared(slot(block()?))),
                    "block_closed" => {
                        let block = block()?;
                        let _ = self.bindings.forget(block);
                        Some(MuxEvent::PaneClosed(slot(block)))
                    }
                    // Rex also closes a window when `rex move` takes its
                    // last block to another window, with no `block_closed`,
                    // so only a survey can tell which blocks are gone.
                    "window_closed" => Some(MuxEvent::Resync(space)),
                    "block_event" if status_change(&event["payload"]) => {
                        Some(MuxEvent::AgentStatusChanged(slot(block()?)))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

#[cfg(test)]
#[cfg(windows)]
#[test]
#[ignore = "requires a disposable Rex server on NAMEDROP_REX_LIVE"]
fn windows_live_rex_events() {
    let path = std::path::PathBuf::from(std::env::var_os("NAMEDROP_REX_LIVE").unwrap());
    assert!(crate::platform::net::local_pipe(&path));
    let state = std::env::temp_dir().join(format!("nd-rex-events-{}", std::process::id()));
    std::fs::create_dir(&state).unwrap();
    let wake = Wake::new().unwrap();
    let mut events = RexEvents::open(&path, &state, &wake, Liveness::REX).unwrap();
    assert!(events.host_id().is_some());
    assert_eq!(events.next(Duration::from_millis(40)), Next::Quiet);
    let rex = |args: &[&str]| {
        let output = std::process::Command::new("rex")
            .args(["--autostart=false", "-S"])
            .arg(&path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let id = rex(&[
        "session",
        "new",
        "--shell=none",
        "--",
        "cmd.exe",
        "/d",
        "/q",
    ]);
    assert!(id.starts_with("session:"), "{id}");
    let api = |method: &str, args: Value| -> Value {
        serde_json::from_str(&rex(&["api", "call", method, &args.to_string()])).unwrap()
    };
    let view = api("session.view", json!({"session_id": id}));
    let block = view["windows"][0]["focused_block_id"].as_str().unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    let (pid, incarnation) = loop {
        let process = api(
            "com.superlogical.terminal.process",
            json!({"session_id": id, "block_id": block, "args": {}}),
        );
        if let Some(pid) = process["foreground"]["pid"].as_u64() {
            let pid = u32::try_from(pid).unwrap();
            let image = crate::platform::process_executable(pid).unwrap();
            assert!(image.ends_with("cmd.exe"), "{image:?}");
            let token = crate::test_process_incarnation(pid).expect("live Rex foreground");
            assert_eq!(crate::test_process_incarnation(pid).as_ref(), Some(&token));
            break (pid, token);
        }
        assert!(Instant::now() < until, "no foreground in {process}");
        std::thread::sleep(Duration::from_millis(20));
    };
    rex(&["session", "kill", &id]);
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        match events.next(end.saturating_duration_since(Instant::now())) {
            Next::Event(MuxEvent::SpaceClosed(space)) if space == SpaceId::new(&id) => break,
            Next::Event(_) if Instant::now() < end => continue,
            other => panic!("expected session close for {id}, got {other:?}"),
        }
    }
    while crate::test_process_incarnation(pid).as_ref() == Some(&incarnation) {
        assert!(
            Instant::now() < end,
            "closed pane still reports its process"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    wake.wake();
    assert!(matches!(
        events.next(Duration::from_secs(1)),
        Next::Ended(_)
    ));
    std::fs::remove_dir_all(state).unwrap();
}

/// The relay action's arguments, which Rex checks before it hands a call on.
fn relay_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "op": {"type": "string", "enum": ["deliver", "collect"]},
            "expect_host_id": {"type": "string"},
            "from": {"type": "object"},
            "item": {"type": "object"},
            "ack_through": {"type": "integer"},
            "epoch": {"type": "string"},
            "after": {"type": "integer"},
        },
        "required": ["op", "expect_host_id", "from"],
    })
}

/// A call of the relay action, from the event that carries it.
fn perform(payload: &Value) -> Option<Perform> {
    if payload["type"] != "client_perform_requested" {
        return None;
    }
    let call = &payload["payload"];
    Some(Perform {
        call_id: call["call_id"].as_str()?.to_owned(),
        args: call["args"].clone(),
        principal: call["requester"]["principal"].clone(),
    })
}

/// A `block_event` that can change what the block's agent is or reports:
/// its root status record set or cleared, its foreground process changed,
/// or its program exited.
fn status_change(block_event: &Value) -> bool {
    let fields = &block_event["payload"];
    match block_event["name"].as_str() {
        Some("program_status_changed") => fields["id"] == "",
        Some("program_status_removed") => fields["ids"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == "")),
        Some("process_changed" | "child_exited") => true,
        _ => false,
    }
}

fn said(fault: Fault) -> String {
    match fault {
        Fault::Rex { code, message, .. } => format!("{message} ({code})"),
        Fault::Timeout(limit) => format!("Rex request timed out after {}ms", limit.as_millis()),
        Fault::TooLarge => "Rex sent a message over its limit".to_owned(),
        Fault::Cancelled => "stopped".to_owned(),
        Fault::Closed(text) | Fault::Allowance(text) | Fault::NotLocal(text) => text,
    }
}

/// The events the bridge has not queued yet, per space in arrival order.
/// Each space holds at most one status change per pane, a `Resync` absorbs
/// its space's status changes, and a `SpaceClosed` absorbs everything else
/// for its space, so what waits is bounded by the server's blocks.
#[derive(Debug, Default)]
pub(crate) struct Pending {
    every_space: bool,
    spaces: Vec<(SpaceId, Vec<MuxEvent>)>,
    first: Option<Instant>,
    last: Option<Instant>,
    /// No flush comes before this, after one that could not queue.
    not_before: Option<Instant>,
}

/// What a flush takes from `Pending`.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct Batch {
    /// A `Resync` of every activated space is owed before the events,
    /// which only a flush that can read the store can name.
    pub every_space: bool,
    pub spaces: Vec<(SpaceId, Vec<MuxEvent>)>,
}

impl Batch {
    pub(crate) fn is_empty(&self) -> bool {
        !self.every_space && self.spaces.is_empty()
    }
}

/// A flush follows the last event by this much, as long as no event comes.
const SETTLE: Duration = Duration::from_millis(50);
/// No pending change waits longer than this for its flush.
const LONGEST: Duration = Duration::from_millis(250);

impl Pending {
    /// Notes a `Resync` of every activated space, owed before any event
    /// noted since.
    pub(crate) fn resync_every_space(&mut self, now: Instant) {
        self.stamp(now);
        self.every_space = true;
    }

    fn stamp(&mut self, now: Instant) {
        self.first.get_or_insert(now);
        self.last = Some(now);
    }

    pub(crate) fn note(&mut self, event: MuxEvent, now: Instant) {
        self.stamp(now);
        let space = event.space().clone();
        let queue = match self.spaces.iter_mut().find(|(known, _)| *known == space) {
            Some((_, queue)) => queue,
            None => {
                self.spaces.push((space, Vec::new()));
                &mut self.spaces.last_mut().expect("just pushed").1
            }
        };
        if queue
            .iter()
            .any(|queued| matches!(queued, MuxEvent::SpaceClosed(_)))
        {
            return;
        }
        match &event {
            MuxEvent::SpaceClosed(_) => queue.clear(),
            MuxEvent::Resync(_) => {
                queue.retain(|queued| !matches!(queued, MuxEvent::AgentStatusChanged(_)));
                if queue.contains(&event) {
                    return;
                }
            }
            MuxEvent::AgentStatusChanged(slot) => {
                let absorbed = queue.iter().any(|queued| match queued {
                    MuxEvent::Resync(_) => true,
                    MuxEvent::AgentStatusChanged(queued) => queued.pane == slot.pane,
                    _ => false,
                });
                if absorbed {
                    return;
                }
            }
            _ => {}
        }
        queue.push(event);
    }

    /// Holds every flush until `at`, however many events come before it.
    pub(crate) fn wait_until(&mut self, at: Instant) {
        self.not_before = self.not_before.max(Some(at));
    }

    /// When the pending events should be queued, or `None` with none.
    pub(crate) fn due(&self) -> Option<Instant> {
        let due = (self.last? + SETTLE).min(self.first? + LONGEST);
        Some(
            self.not_before
                .map_or(due, |not_before| due.max(not_before)),
        )
    }

    pub(crate) fn take(&mut self) -> Batch {
        self.first = None;
        self.last = None;
        self.not_before = None;
        Batch {
            every_space: std::mem::take(&mut self.every_space),
            spaces: std::mem::take(&mut self.spaces),
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests;

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use crate::mux::rex::control::windows_tests::{Server, scripted_pipe};
    use std::{
        fs,
        io::Read,
        path::PathBuf,
        sync::atomic::AtomicU64,
        thread::{self, JoinHandle},
    };

    static NEXT_STATE: AtomicU64 = AtomicU64::new(0);

    struct TempState(PathBuf);

    impl TempState {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "namedrop-win-rex-events-{}-{}",
                std::process::id(),
                NEXT_STATE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempState {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn serve_local<T: Send + 'static>(
        host_id: &'static str,
        script: impl FnOnce(&mut Server) -> T + Send + 'static,
    ) -> (PathBuf, LocalStream, JoinHandle<T>) {
        scripted_pipe(4096, move |server, pipe_path| {
            server.welcome();
            let status = server.message();
            assert_eq!(status["method"], "server.status");
            server.send(json!({
                "type": "response",
                "id": status["id"],
                "seq": 0,
                "payload": {
                    "pid": std::process::id(),
                    "host_id": host_id,
                    "listeners": [{
                        "primary": true,
                        "transport": "named_pipe",
                        "addresses": [pipe_path.to_str().unwrap()],
                    }],
                },
            }));
            for method in ["session.attach_all", "client.set_label", "client.keymap"] {
                let req = server.message();
                assert_eq!(req["method"], method);
                let payload = if method == "session.attach_all" {
                    json!({"sessions": []})
                } else {
                    json!({})
                };
                server.send(json!({
                    "type": "response",
                    "id": req["id"],
                    "seq": 0,
                    "payload": payload,
                }));
            }
            script(server)
        })
    }

    #[test]
    fn windows_rex_events_streams_lifecycle_and_wakes_immediately_on_cancel() {
        let state = TempState::new();
        let wake = Wake::new().unwrap();
        let (pipe_path, client, server) = serve_local("win-host", |server| {
            server.send(json!({
                "type": "event",
                "seq": 1,
                "payload": {
                    "type": "session_destroyed",
                    "payload": {"session_id": "session:win-1"},
                },
            }));
            server.close_code()
        });
        let mut events = RexEvents::over(client, &pipe_path, &state.0, &wake, Liveness::REX)
            .expect("verified local pipe should attach");
        assert_eq!(events.host_id(), Some("win-host"));
        assert_eq!(
            events.next(Duration::from_secs(2)),
            Next::Event(MuxEvent::SpaceClosed(SpaceId::new("session:win-1")))
        );

        let woken = thread::scope(|scope| {
            let waker = scope.spawn(|| {
                thread::sleep(Duration::from_millis(80));
                let at = Instant::now();
                wake.wake();
                at
            });
            assert_eq!(
                events.next(Duration::from_secs(10)),
                Next::Ended("stopped".to_owned())
            );
            Instant::now().saturating_duration_since(waker.join().unwrap())
        });
        assert!(woken < Duration::from_millis(250), "{woken:?}");
        assert!(wake.is_set());
        drop(events);
        assert_eq!(server.join().unwrap(), Some(1000));

        // Verify Wake::sleep timeout and immediate wake.
        let sleeper = Wake::new().unwrap();
        let started = Instant::now();
        assert!(!sleeper.sleep(Duration::from_millis(60)));
        assert!(started.elapsed() >= Duration::from_millis(45));
        let slept = thread::scope(|scope| {
            let waker = scope.spawn(|| {
                thread::sleep(Duration::from_millis(60));
                let at = Instant::now();
                sleeper.wake();
                at
            });
            assert!(sleeper.sleep(Duration::from_secs(5)));
            Instant::now().saturating_duration_since(waker.join().unwrap())
        });
        assert!(slept < Duration::from_millis(200), "{slept:?}");
    }

    #[test]
    fn windows_rex_events_reply_cancels_when_server_stalls_reading() {
        let state = TempState::new();
        let wake = Wake::new().unwrap();
        let (pipe_path, client, server) = serve_local("win-host", |server| {
            // Stall reading until the client cancels and drops the pipe.
            thread::sleep(Duration::from_millis(500));
            let mut rest = Vec::new();
            let _ = server.stream.read_to_end(&mut rest);
            rest.len()
        });
        let mut events = RexEvents::over(client, &pipe_path, &state.0, &wake, Liveness::REX)
            .expect("verified local pipe should attach");
        let payload = json!({"blob": "x".repeat(512 * 1024)});
        let late = thread::scope(|scope| {
            let waker = scope.spawn(|| {
                thread::sleep(Duration::from_millis(100));
                let at = Instant::now();
                wake.wake();
                at
            });
            assert_eq!(events.reply("call-1", payload), Err("stopped".to_owned()));
            Instant::now().saturating_duration_since(waker.join().unwrap())
        });
        assert!(late < Duration::from_millis(250), "{late:?}");
        drop(events);
        let received = server.join().unwrap();
        assert!(
            received < 512 * 1024,
            "cancelled reply must not finish: {received}"
        );
    }

    #[test]
    fn windows_rex_events_liveness_ping_keeps_alive_on_pong_and_ends_on_silence() {
        let liveness = Liveness {
            quiet: Duration::from_millis(80),
            answer: Duration::from_millis(120),
        };
        for answers in [false, true] {
            let state = TempState::new();
            let wake = Wake::new().unwrap();
            let (pipe_path, client, server) = serve_local("win-host", move |server| {
                let (opcode, payload) = server.next_client_frame().unwrap();
                assert_eq!(opcode, 0x9, "expected ping");
                if answers {
                    server.send_frame(0xA, &payload);
                }
                let after = server.next_client_frame().map(|(opcode, _)| opcode);
                if answers {
                    // Keep the pipe open until the client's quiet wait finishes.
                    let _ = server.next_client_frame();
                }
                after
            });
            let mut events = RexEvents::over(client, &pipe_path, &state.0, &wake, liveness)
                .expect("verified local pipe should attach");
            let next = events.next(Duration::from_millis(360));
            drop(events);
            let after = server.join().unwrap();
            if answers {
                assert_eq!(next, Next::Quiet);
                assert_eq!(after, Some(0x9), "silent again, so it pings again");
            } else {
                assert_eq!(
                    next,
                    Next::Ended("the server sent nothing for 0.12 s after a ping".to_owned())
                );
            }
        }
    }
}

/// A scripted server for tests outside this module.
#[cfg(test)]
#[cfg(unix)]
pub(crate) mod tests_support {
    use super::{Liveness, RexEvents, Wake};
    use crate::mux::rex::control::tests::Server;
    use serde_json::{Value, json};
    use std::{os::unix::net::UnixStream, path::Path};

    /// A local server with `host_id` that sends `events` as soon as the
    /// stream attaches, then hangs up.
    pub(crate) struct Scripted(UnixStream);

    impl Scripted {
        pub(crate) fn new(host_id: &'static str, events: Vec<Value>) -> Self {
            let (client, server) = UnixStream::pair().unwrap();
            std::thread::spawn(move || {
                let mut server = Server::upgrade(server);
                server.welcome();
                for payload in [
                    json!({"pid": std::process::id(), "host_id": host_id, "listeners": [
                        {"primary": true, "transport": "unix", "addresses": ["/tmp/r.sock"]}]}),
                    json!({"sessions": []}),
                    json!({}),
                    json!({}),
                ] {
                    let request = server.message();
                    server.send(json!({"type": "response", "id": request["id"], "seq": 0, "payload": payload}));
                }
                for (seq, payload) in events.into_iter().enumerate() {
                    server.send(json!({"type": "event", "seq": seq + 1, "payload": payload}));
                }
            });
            Self(client)
        }

        pub(crate) fn events<'w>(self, state: &Path, wake: &'w Wake) -> RexEvents<'w> {
            RexEvents::over(self.0, Path::new("/tmp/r.sock"), state, wake, Liveness::REX).unwrap()
        }
    }
}
