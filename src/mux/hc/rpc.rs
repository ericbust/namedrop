use super::wire;
mod input;
mod observe;
use crate::mux::{Budget, MuxError};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
const FRAME_LIMIT: usize = 8 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(20);
struct Limits<'a> {
    deadline: Instant,
    poll_interval: Duration,
    stop: &'a AtomicBool,
    cancelled: &'a AtomicBool,
}
impl Limits<'_> {
    fn check(&self) -> Result<(), MuxError> {
        if self.stop.load(Ordering::Relaxed) || self.cancelled.load(Ordering::Relaxed) {
            return Err(MuxError::Unavailable("Herdr app RPC cancelled".into()));
        }
        if Instant::now() >= self.deadline {
            return Err(MuxError::Timeout("Herdr app RPC timed out".into()));
        }
        Ok(())
    }
    fn wait(&self, stream: &UnixStream, events: i16) -> Result<(), MuxError> {
        self.check()?;
        let duration = self
            .deadline
            .saturating_duration_since(Instant::now())
            .min(self.poll_interval);
        let mut fd = libc::pollfd {
            fd: stream.as_raw_fd(),
            events,
            revents: 0,
        };
        #[cfg(test)]
        tests::POLL_CALLS.with(|count| count.set(count.get() + 1));
        let result = unsafe {
            libc::poll(
                &mut fd,
                1,
                duration.as_millis().clamp(1, i32::MAX as u128) as i32,
            )
        };
        if result < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return Err(transport_error(std::io::Error::last_os_error()));
        }
        self.check()
    }
}
pub(crate) struct Connection {
    socket: UnixStream,
    buffer: Vec<u8>,
    scanned: usize,
    next_id: u64,
    received_bytes: usize,
    notifications: std::collections::VecDeque<Value>,
}

pub(super) fn connect_stream(endpoint: &Path, timeout: Duration) -> Result<UnixStream, MuxError> {
    let limits = Limits {
        deadline: Instant::now() + timeout,
        poll_interval: POLL_INTERVAL,
        stop: &AtomicBool::new(false),
        cancelled: &AtomicBool::new(false),
    };
    let connection = Connection::connect(endpoint, &limits)?;
    connection
        .socket
        .set_nonblocking(false)
        .map_err(transport_error)?;
    Ok(connection.socket)
}

impl Connection {
    fn connect(endpoint: &Path, budget: &Limits<'_>) -> Result<Self, MuxError> {
        budget.check()?;
        let bytes = endpoint.as_os_str().as_bytes();
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        if bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
            return Err(MuxError::Unavailable(
                "Invalid Herdr app RPC socket path".into(),
            ));
        }
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (target, byte) in address.sun_path.iter_mut().zip(bytes) {
            *target = *byte as libc::c_char;
        }
        let address_len = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        {
            address.sun_len = address_len as u8;
        }
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        if fd < 0 {
            return Err(transport_error(std::io::Error::last_os_error()));
        }
        let socket = unsafe { UnixStream::from_raw_fd(fd) };
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(transport_error(std::io::Error::last_os_error()));
        }
        socket.set_nonblocking(true).map_err(transport_error)?;
        let result = unsafe {
            libc::connect(
                fd,
                &address as *const _ as *const libc::sockaddr,
                address_len as libc::socklen_t,
            )
        };
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EINPROGRESS) {
                return Err(transport_error(error));
            }
            loop {
                budget.wait(&socket, libc::POLLOUT)?;
                if let Some(error) = socket.take_error().map_err(transport_error)? {
                    return Err(transport_error(error));
                }
                if socket.peer_addr().is_ok() {
                    break;
                }
            }
        }
        Ok(Self {
            socket,
            buffer: Vec::new(),
            scanned: 0,
            next_id: 0,
            received_bytes: 0,
            notifications: Default::default(),
        })
    }

    fn request(
        &mut self,
        method: &str,
        params: Value,
        budget: &Limits<'_>,
    ) -> Result<(), MuxError> {
        let mut frame = serde_json::to_vec(
            &json!({"jsonrpc":"2.0", "id":self.next_id, "method":method, "params":params}),
        )
        .map_err(|e| MuxError::Unavailable(e.to_string()))?;
        frame.push(b'\n');
        if frame.len() > FRAME_LIMIT {
            return Err(MuxError::TooLarge(
                "Herdr app RPC request exceeded frame limit".into(),
            ));
        }
        let mut remaining = frame.as_slice();
        while !remaining.is_empty() {
            budget.check()?;
            match self.socket.write(remaining) {
                Ok(0) => {
                    return Err(MuxError::Unavailable(
                        "Herdr app RPC connection closed while writing".into(),
                    ));
                }
                Ok(n) => remaining = &remaining[n..],
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    budget.wait(&self.socket, libc::POLLOUT)?
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => (),
                Err(e) => return Err(transport_error(e)),
            }
        }
        Ok(())
    }

    fn line(&mut self, budget: &Limits<'_>, limit: usize) -> Result<Option<String>, MuxError> {
        loop {
            if budget.stop.load(Ordering::Relaxed) || budget.cancelled.load(Ordering::Relaxed) {
                return Err(MuxError::Unavailable("Herdr app RPC cancelled".into()));
            }
            let end = self.buffer[self.scanned..]
                .iter()
                .position(|b| {
                    #[cfg(test)]
                    {
                        tests::SCANNED_BYTES.with(|count| count.set(count.get() + 1));
                    }
                    *b == b'\n'
                })
                .map(|offset| self.scanned + offset);
            if let Some(end) = end {
                if end + 1 > limit {
                    return Err(MuxError::TooLarge(
                        "Herdr app RPC exceeded frame limit".into(),
                    ));
                }
                let line = self.buffer.drain(..=end).collect::<Vec<_>>();
                self.scanned = 0;
                return String::from_utf8(line)
                    .map(Some)
                    .map_err(|e| MuxError::Unavailable(e.to_string()));
            }
            self.scanned = self.buffer.len();
            if self.buffer.len() > limit {
                return Err(MuxError::TooLarge(
                    "Herdr app RPC exceeded frame limit".into(),
                ));
            }
            let mut bytes = [0u8; 8192];
            match self.socket.read(&mut bytes) {
                Ok(0) => {
                    return Err(MuxError::Unavailable(
                        "Herdr app RPC connection closed".into(),
                    ));
                }
                Ok(n) => {
                    self.received_bytes = self.received_bytes.saturating_add(n);
                    self.buffer.extend_from_slice(&bytes[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= budget.deadline {
                        return Ok(None);
                    }
                    match budget.wait(&self.socket, libc::POLLIN) {
                        Err(_) if Instant::now() >= budget.deadline => return Ok(None),
                        result => result?,
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => (),
                Err(e) => return Err(transport_error(e)),
            }
            if Instant::now() >= budget.deadline {
                return Ok(None);
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct Socket {
    pub path: PathBuf,
    budget: Budget,
    stop: Arc<AtomicBool>,
}
fn transport_error(error: std::io::Error) -> MuxError {
    match error.kind() {
        std::io::ErrorKind::TimedOut => MuxError::Timeout(error.to_string()),
        _ => MuxError::Unavailable(error.to_string()),
    }
}
fn timeout_duration(timeout: Duration) -> Duration {
    if timeout == Duration::MAX {
        Duration::from_secs(30)
    } else {
        timeout
    }
}

impl Socket {
    pub(crate) fn new(path: PathBuf, budget: Budget, stop: Arc<AtomicBool>) -> Self {
        Self { path, budget, stop }
    }
    pub(crate) fn call(
        &self,
        method: &str,
        params: Value,
        budget: Budget,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Value, MuxError> {
        self.call_raw(method, params, budget, cancelled)?
            .map_err(|error| wire::rpc_error(&error))
    }
    pub(crate) fn server_status(&self) -> Result<wire::ServerStatus, MuxError> {
        wire::decode(self.call("server.status", json!({}), Budget::ADAPTER_DEFAULT, None)?)
    }
    pub(crate) fn terminal_get(&self, terminal: &str) -> Result<wire::Terminal, MuxError> {
        wire::local_terminal(terminal)?;
        wire::decode(self.call(
            "terminal.get",
            json!({"terminal":terminal}),
            Budget::ADAPTER_DEFAULT,
            None,
        )?)
    }
}
impl Connection {
    fn call(
        &mut self,
        method: &str,
        params: Value,
        limits: &Limits<'_>,
        limit: usize,
    ) -> Result<Value, MuxError> {
        self.call_raw(method, params, limits, limit)?
            .map_err(|error| wire::rpc_error(&error))
    }
    fn call_raw(
        &mut self,
        method: &str,
        params: Value,
        limits: &Limits<'_>,
        limit: usize,
    ) -> Result<Result<Value, Value>, MuxError> {
        self.next_id += 1;
        self.request(method, params, limits)?;
        let received_before = self.received_bytes;
        let buffered_before = self.buffer.len();
        let mut response_bytes = 0usize;
        loop {
            limits.check()?;
            let line = self
                .line(limits, limit)?
                .ok_or_else(|| MuxError::Timeout("Herdr app RPC timed out".into()))?;
            response_bytes = response_bytes.saturating_add(line.len());
            let read_bytes = self
                .received_bytes
                .saturating_sub(received_before)
                .saturating_add(buffered_before);
            if response_bytes > limit || read_bytes > limit {
                return Err(MuxError::TooLarge(
                    "Herdr app RPC exceeded total response limit".into(),
                ));
            }
            limits.check()?;
            let reply: Value =
                serde_json::from_str(&line).map_err(|e| MuxError::Protocol(e.to_string()))?;
            if reply.get("id").is_none() && reply.get("method").and_then(Value::as_str).is_some() {
                if self.notifications.len() >= 1024 {
                    return Err(MuxError::TooLarge(
                        "Herdr app RPC exceeded notification limit".into(),
                    ));
                }
                self.notifications.push_back(reply);
                continue;
            }
            if reply["jsonrpc"] != "2.0"
                || reply["id"] != self.next_id
                || reply.get("result").is_some() == reply.get("error").is_some()
            {
                return Err(MuxError::Protocol("Invalid Herdr app RPC envelope".into()));
            }
            if let Some(error) = reply.get("error") {
                return Ok(Err(error.clone()));
            }
            if method == "server.status" {
                let peer = super::local::peer_pid(&self.socket)
                    .map_err(|e| MuxError::Unavailable(e.to_string()))?;
                if reply["result"]["pid"].as_u64() != Some(u64::from(peer)) {
                    return Err(MuxError::Unavailable(
                        "Herdr app core is not the local socket peer".into(),
                    ));
                }
            }
            return Ok(Ok(reply["result"].clone()));
        }
    }
}

#[allow(dead_code)]
pub(crate) struct Subscriber {
    connection: Connection,
    stop: Arc<AtomicBool>,
    max_output_bytes: usize,
}
impl Socket {
    #[allow(dead_code)]
    pub(crate) fn subscribe(
        &self,
        budget: Budget,
        cancelled: Option<&AtomicBool>,
    ) -> Result<(Subscriber, wire::SubscribeResult), MuxError> {
        let budget = self.budget.tighter(budget);
        let limits = Limits {
            poll_interval: POLL_INTERVAL,
            deadline: Instant::now() + timeout_duration(budget.timeout),
            stop: &self.stop,
            cancelled: cancelled.unwrap_or(&self.stop),
        };
        let mut connection = Connection::connect(&self.path, &limits)?;
        let snapshot = wire::decode(connection.call(
            "events.subscribe",
            json!({}),
            &limits,
            budget.max_output_bytes.min(FRAME_LIMIT),
        )?)?;
        Ok((
            Subscriber {
                connection,
                stop: self.stop.clone(),
                max_output_bytes: budget.max_output_bytes.min(FRAME_LIMIT),
            },
            snapshot,
        ))
    }
}
impl Subscriber {
    #[allow(dead_code)]
    pub(crate) fn next(
        &mut self,
        within: Duration,
        cancelled: &AtomicBool,
    ) -> Result<Option<Value>, MuxError> {
        if self.stop.load(Ordering::Relaxed) || cancelled.load(Ordering::Relaxed) {
            return Err(MuxError::Unavailable("Herdr app RPC cancelled".into()));
        }
        if let Some(value) = self.connection.notifications.pop_front() {
            return Ok(Some(value));
        }
        let limits = Limits {
            poll_interval: timeout_duration(within),
            deadline: Instant::now() + timeout_duration(within),
            stop: &self.stop,
            cancelled,
        };
        self.connection
            .line(&limits, self.max_output_bytes)?
            .map(|line| serde_json::from_str(&line).map_err(|e| MuxError::Protocol(e.to_string())))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    std::thread_local! {
        pub(super) static POLL_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        pub(super) static SCANNED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    use std::{
        io::{BufRead, BufReader},
        os::unix::net::UnixListener,
    };
    fn serve(
        reply: impl FnOnce(Value, &mut UnixStream) + Send + 'static,
    ) -> (Socket, std::thread::JoinHandle<Value>) {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let path = PathBuf::from(format!(
            "/tmp/nd-hc-{}-{}.sock",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let listener = UnixListener::bind(&path).unwrap();
        let cleanup = path.clone();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            reply(request.clone(), &mut stream);
            std::fs::remove_file(cleanup).unwrap();
            request
        });
        (
            Socket::new(
                path,
                Budget {
                    timeout: Duration::from_secs(1),
                    max_output_bytes: 4096,
                },
                Arc::default(),
            ),
            handle,
        )
    }
    fn send(stream: &mut UnixStream, value: Value) {
        writeln!(stream, "{value}").unwrap();
    }
    #[test]
    fn transport_errors_use_kind_even_when_messages_disagree() {
        assert_eq!(
            transport_error(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "peer stalled"
            )),
            MuxError::Timeout("peer stalled".into())
        );
        for message in [
            "Herdr app RPC timed out",
            "Herdr app RPC exceeded frame limit",
        ] {
            assert_eq!(
                transport_error(std::io::Error::other(message)),
                MuxError::Unavailable(message.into())
            );
        }
    }
    #[test]
    fn ordinary_rpc_invalid_path_names_rpc_transport() {
        let socket = Socket::new(
            "x".repeat(256).into(),
            Budget::ADAPTER_DEFAULT,
            Arc::default(),
        );
        assert_eq!(
            socket.terminal_get("t7").unwrap_err(),
            MuxError::Unavailable("Invalid Herdr app RPC socket path".into())
        );
    }
    #[test]
    fn idle_subscription_blocks_until_deadline_without_rpc_polling() {
        let (socket, _peer) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        let mut subscriber = Subscriber {
            connection: Connection {
                socket,
                buffer: Vec::new(),
                scanned: 0,
                next_id: 0,
                received_bytes: 0,
                notifications: Default::default(),
            },
            stop: Arc::default(),
            max_output_bytes: FRAME_LIMIT,
        };
        POLL_CALLS.set(0);
        let start = Instant::now();
        assert_eq!(
            subscriber
                .next(Duration::from_millis(200), &AtomicBool::new(false))
                .unwrap(),
            None
        );
        assert!(start.elapsed() >= Duration::from_millis(200));
        assert!(POLL_CALLS.get() <= 2, "{} poll calls", POLL_CALLS.get());
    }
    #[test]
    fn fragmented_frame_scans_each_byte_once_across_poll_timeouts() {
        SCANNED_BYTES.set(0);
        let (socket, mut writer) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        let mut connection = Connection {
            socket,
            buffer: Vec::new(),
            scanned: 0,
            next_id: 0,
            received_bytes: 0,
            notifications: Default::default(),
        };
        let stop = AtomicBool::new(false);
        let limits = Limits {
            poll_interval: POLL_INTERVAL,
            deadline: Instant::now(),
            stop: &stop,
            cancelled: &stop,
        };
        let chunk = [b'x'; 8192];
        for _ in 0..128 {
            writer.write_all(&chunk).unwrap();
            assert_eq!(connection.line(&limits, FRAME_LIMIT).unwrap(), None);
        }
        writer.write_all(b"\nsecond\n").unwrap();
        assert_eq!(connection.line(&limits, FRAME_LIMIT).unwrap(), None);
        let first = connection.line(&limits, FRAME_LIMIT).unwrap().unwrap();
        assert_eq!(first, format!("{}\n", "x".repeat(128 * 8192)));
        assert_eq!(
            connection.line(&limits, FRAME_LIMIT).unwrap().as_deref(),
            Some("second\n")
        );
        assert_eq!(SCANNED_BYTES.get(), first.len() + "second\n".len());
    }
    #[test]
    fn request_is_newline_json_without_caller_and_checks_ids() {
        let (socket, server) = serve(|request, stream| {
            send(
                stream,
                json!({"jsonrpc":"2.0","id":request["id"],"result":{"text":"ok"}}),
            )
        });
        let result = socket
            .call(
                "terminal.read",
                json!({"terminal":"t7","lines":5}),
                Budget::ADAPTER_DEFAULT,
                None,
            )
            .unwrap();
        assert_eq!(result["text"], "ok");
        assert_eq!(
            server.join().unwrap(),
            json!({"jsonrpc":"2.0","id":1,"method":"terminal.read","params":{"terminal":"t7","lines":5}})
        );
        let (socket, server) =
            serve(|_, stream| send(stream, json!({"jsonrpc":"2.0","id":9,"result":{}})));
        assert!(matches!(
            socket.call(
                "hello",
                json!({"generation":1}),
                Budget::ADAPTER_DEFAULT,
                None
            ),
            Err(MuxError::Protocol(_))
        ));
        server.join().unwrap();
    }
    #[test]
    fn errors_use_kind_not_message_or_code() {
        let (socket, server) = serve(|r, s| {
            send(
                s,
                json!({"jsonrpc":"2.0","id":r["id"],"error":{"code":999,"message":"timeout unavailable","data":{"kind":"not_found"}}}),
            )
        });
        assert_eq!(
            socket.terminal_get("t7").unwrap_err(),
            MuxError::Gone(crate::mux::Gone::Pane, "timeout unavailable".into())
        );
        server.join().unwrap();
    }
    #[test]
    fn subscriber_keeps_notifications_and_unknown_fields() {
        let (socket, server) = serve(|r, s| {
            send(s, json!({"method":"heartbeat","params":{"seq":1}}));
            send(
                s,
                json!({"jsonrpc":"2.0","id":r["id"],"result":{"seq":2,"terminals":[],"new":true}}),
            );
            send(
                s,
                json!({"method":"event","params":{"seq":3,"type":"future"}}),
            );
        });
        let (mut subscriber, snapshot) = socket.subscribe(Budget::ADAPTER_DEFAULT, None).unwrap();
        assert_eq!(snapshot.seq, 2);
        assert!(snapshot.terminals.is_empty());
        let flag = AtomicBool::new(false);
        assert_eq!(
            subscriber
                .next(Duration::from_secs(1), &flag)
                .unwrap()
                .unwrap()["method"],
            "heartbeat"
        );
        assert_eq!(
            subscriber
                .next(Duration::from_secs(1), &flag)
                .unwrap()
                .unwrap()["params"]["type"],
            "future"
        );
        server.join().unwrap();
    }
    #[test]
    fn notification_flood_counts_toward_total_output_budget() {
        let (socket, server) = serve(|r, s| {
            let mut response = String::new();
            for seq in 0..20 {
                response.push_str(&format!(
                    "{}\n",
                    json!({"method":"heartbeat","params":{"seq":seq}})
                ));
            }
            response.push_str(&format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":r["id"],"result":{}})
            ));
            s.write_all(response.as_bytes()).unwrap();
        });
        assert!(matches!(
            socket.call(
                "hello",
                json!({}),
                Budget {
                    timeout: Duration::from_secs(1),
                    max_output_bytes: 150
                },
                None
            ),
            Err(MuxError::TooLarge(_))
        ));
        server.join().unwrap();
    }
    #[test]
    fn cancellation_timeout_and_output_limits_bound_requests() {
        let (socket, server) = serve(|_, _| std::thread::sleep(Duration::from_millis(80)));
        assert!(matches!(
            socket.call(
                "hello",
                json!({}),
                Budget {
                    timeout: Duration::from_millis(10),
                    max_output_bytes: 4096
                },
                None
            ),
            Err(MuxError::Timeout(_))
        ));
        server.join().unwrap();
        let (socket, server) = serve(|r, s| {
            send(
                s,
                json!({"jsonrpc":"2.0","id":r["id"],"result":{"large":"x".repeat(512)}}),
            )
        });
        assert!(matches!(
            socket.call(
                "hello",
                json!({}),
                Budget {
                    timeout: Duration::from_secs(1),
                    max_output_bytes: 64
                },
                None
            ),
            Err(MuxError::TooLarge(_))
        ));
        server.join().unwrap();
        let flag = AtomicBool::new(true);
        let socket = Socket::new(
            "/nonexistent".into(),
            Budget::ADAPTER_DEFAULT,
            Arc::default(),
        );
        assert!(matches!(
            socket.call("hello", json!({}), Budget::ADAPTER_DEFAULT, Some(&flag)),
            Err(MuxError::Unavailable(_))
        ));
        assert!(socket.terminal_get("m/t7").is_err());
    }
}
