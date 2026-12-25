use super::wire;
mod input;
mod observe;
mod transport;
use crate::{
    mux::{Budget, MuxError},
    platform::net::LocalStream,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
const FRAME_LIMIT: usize = 8 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(20);
#[cfg(test)]
std::thread_local! {
    static SCANNED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
struct Limits<'a> {
    deadline: Instant,
    poll_interval: Duration,
    stop: &'a AtomicBool,
    cancelled: &'a AtomicBool,
}
impl Limits<'_> {
    fn is_cancelled(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.cancelled.load(Ordering::Relaxed)
    }
    fn check(&self) -> Result<(), MuxError> {
        if self.is_cancelled() {
            return Err(MuxError::Unavailable("Herdr app RPC cancelled".into()));
        }
        if Instant::now() >= self.deadline {
            return Err(MuxError::Timeout("Herdr app RPC timed out".into()));
        }
        Ok(())
    }
}
pub(crate) struct Connection {
    socket: LocalStream,
    buffer: Vec<u8>,
    scanned: usize,
    next_id: u64,
    received_bytes: usize,
    notifications: std::collections::VecDeque<Value>,
}

#[cfg(unix)]
pub(super) fn connect_stream(endpoint: &Path, timeout: Duration) -> Result<LocalStream, MuxError> {
    let limits = Limits {
        deadline: Instant::now() + timeout_duration(timeout),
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
        let socket = transport::connect(endpoint, budget)?;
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
        transport::write_all(
            &mut self.socket,
            &frame,
            budget,
            "Herdr app RPC connection closed while writing",
        )
    }

    fn line(&mut self, budget: &Limits<'_>, limit: usize) -> Result<Option<String>, MuxError> {
        loop {
            if budget.is_cancelled() {
                return Err(MuxError::Unavailable("Herdr app RPC cancelled".into()));
            }
            let end = self.buffer[self.scanned..]
                .iter()
                .position(|b| {
                    #[cfg(test)]
                    {
                        SCANNED_BYTES.with(|count| count.set(count.get() + 1));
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
            match transport::read_step(
                &mut self.socket,
                &mut bytes,
                budget,
                "Herdr app RPC connection closed",
            )? {
                transport::ReadStep::Bytes(n) => {
                    self.received_bytes = self.received_bytes.saturating_add(n);
                    self.buffer.extend_from_slice(&bytes[..n]);
                }
                transport::ReadStep::Retry => (),
                transport::ReadStep::TimedOut => return Ok(None),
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
        limits.check()?;
        #[cfg(windows)]
        let server_peer = if method == "server.status" {
            Some(
                super::local::peer_pid(&self.socket)
                    .map_err(|e| MuxError::Unavailable(e.to_string()))?,
            )
        } else {
            None
        };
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
                #[cfg(unix)]
                let peer = super::local::peer_pid(&self.socket)
                    .map_err(|e| MuxError::Unavailable(e.to_string()))?;
                #[cfg(windows)]
                let peer = server_peer.expect("server.status peer pid captured before request");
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
}

#[cfg(test)]
#[cfg(unix)]
mod unix_tests {
    use super::*;
    std::thread_local! {
        pub(super) static POLL_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::{UnixListener, UnixStream},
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

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::{
        fs::File,
        io::{BufRead, BufReader, Write},
    };

    fn serve(
        reply: impl FnOnce(Value, &mut File) + Send + 'static,
    ) -> (Socket, std::thread::JoinHandle<Value>) {
        let (path, mut server) = transport::create_test_pipe("nd-hc-rpc", 4096);
        let handle = std::thread::spawn(move || {
            transport::accept_test_pipe(&server);
            let mut line = String::new();
            BufReader::new(server.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            reply(request.clone(), &mut server);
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

    fn send(stream: &mut File, value: Value) {
        // The client may close as soon as it reads an oversized frame.
        // Submit the payload and newline together, before that close.
        stream.write_all(format!("{value}\n").as_bytes()).unwrap();
    }

    #[test]
    fn pipe_rpc_round_trip_ids_and_error_kinds() {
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
    fn pipe_server_status_proves_peer_pid_and_rejects_mismatch() {
        let (socket, server) = serve(|r, s| {
            send(
                s,
                json!({"jsonrpc":"2.0","id":r["id"],"result":{"core":{"id":"core-1"},"pid":std::process::id()}}),
            )
        });
        let status = socket.server_status().unwrap();
        assert_eq!(status.core.id, "core-1");
        assert_eq!(status.pid, std::process::id());
        server.join().unwrap();

        let wrong_pid = std::process::id().wrapping_add(1);
        let (socket, server) = serve(move |r, s| {
            send(
                s,
                json!({"jsonrpc":"2.0","id":r["id"],"result":{"core":{"id":"core-1"},"pid":wrong_pid}}),
            )
        });
        assert_eq!(
            socket.server_status().unwrap_err(),
            MuxError::Unavailable("Herdr app core is not the local socket peer".into())
        );
        server.join().unwrap();
    }

    #[test]
    fn pipe_rejects_non_local_and_nested_endpoints() {
        for bad in [
            r"\\.\pipe\",
            r"\\.\pipe\nested\name",
            r"\\.\pipe\nested/name",
            r"\\server\pipe\herdr-core",
            r"C:\temp\herdr-core.sock",
        ] {
            let socket = Socket::new(PathBuf::from(bad), Budget::ADAPTER_DEFAULT, Arc::default());
            assert_eq!(
                socket.terminal_get("t7").unwrap_err(),
                MuxError::Unavailable("Invalid Herdr app RPC socket path".into()),
                "{bad}"
            );
        }
    }

    #[test]
    fn pipe_subscriber_keeps_notifications_and_respects_idle_deadline_and_cancellation() {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let (socket, server) = serve(move |r, s| {
            send(s, json!({"method":"heartbeat","params":{"seq":1}}));
            send(
                s,
                json!({"jsonrpc":"2.0","id":r["id"],"result":{"seq":2,"terminals":[],"new":true}}),
            );
            send(
                s,
                json!({"method":"event","params":{"seq":3,"type":"future"}}),
            );
            let _ = held.recv();
        });
        let stop = Arc::new(AtomicBool::new(false));
        let socket = Socket::new(socket.path, socket.budget, Arc::clone(&stop));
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

        let started = Instant::now();
        assert_eq!(
            subscriber.next(Duration::from_millis(100), &flag).unwrap(),
            None
        );
        assert!(started.elapsed() >= Duration::from_millis(80));

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let flipper = {
            let cancel_flag = Arc::clone(&cancel_flag);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(40));
                cancel_flag.store(true, Ordering::SeqCst);
                Instant::now()
            })
        };
        let err = subscriber
            .next(Duration::from_secs(5), &cancel_flag)
            .unwrap_err();
        let cancelled_at = flipper.join().unwrap();
        assert_eq!(err, MuxError::Unavailable("Herdr app RPC cancelled".into()));
        assert!(cancelled_at.elapsed() < Duration::from_millis(500));

        let other_flag = AtomicBool::new(false);
        let stopper = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(40));
                stop.store(true, Ordering::SeqCst);
                Instant::now()
            })
        };
        let err = subscriber
            .next(Duration::from_secs(5), &other_flag)
            .unwrap_err();
        let stopped_at = stopper.join().unwrap();
        assert_eq!(err, MuxError::Unavailable("Herdr app RPC cancelled".into()));
        assert!(stopped_at.elapsed() < Duration::from_millis(500));

        drop(release);
        server.join().unwrap();
    }

    #[test]
    fn pipe_cancellation_timeout_and_output_limits_bound_requests() {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let (socket, server) = serve(move |_, _| {
            let _ = held.recv();
        });
        assert!(matches!(
            socket.call(
                "hello",
                json!({}),
                Budget {
                    timeout: Duration::from_millis(30),
                    max_output_bytes: 4096
                },
                None
            ),
            Err(MuxError::Timeout(_))
        ));
        drop(release);
        server.join().unwrap();

        let (release, held) = std::sync::mpsc::channel::<()>();
        let (socket, server) = serve(move |_, _| {
            let _ = held.recv();
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let flipper = {
            let cancel = Arc::clone(&cancel);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(40));
                cancel.store(true, Ordering::SeqCst);
                Instant::now()
            })
        };
        let err = socket
            .call(
                "hello",
                json!({}),
                Budget {
                    timeout: Duration::from_secs(5),
                    max_output_bytes: 4096,
                },
                Some(&cancel),
            )
            .unwrap_err();
        let cancelled_at = flipper.join().unwrap();
        assert_eq!(err, MuxError::Unavailable("Herdr app RPC cancelled".into()));
        assert!(cancelled_at.elapsed() < Duration::from_millis(500));
        drop(release);
        server.join().unwrap();

        let (release, held) = std::sync::mpsc::channel::<()>();
        let (socket, server) = serve(move |_, _| {
            let _ = held.recv();
        });
        let stop = Arc::new(AtomicBool::new(false));
        let socket = Socket::new(
            socket.path,
            Budget {
                timeout: Duration::from_secs(5),
                max_output_bytes: 4096,
            },
            Arc::clone(&stop),
        );
        let untouched = AtomicBool::new(false);
        let flipper = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(40));
                stop.store(true, Ordering::SeqCst);
                Instant::now()
            })
        };
        let err = socket
            .call(
                "hello",
                json!({}),
                Budget::ADAPTER_DEFAULT,
                Some(&untouched),
            )
            .unwrap_err();
        let stopped_at = flipper.join().unwrap();
        assert_eq!(err, MuxError::Unavailable("Herdr app RPC cancelled".into()));
        assert!(stopped_at.elapsed() < Duration::from_millis(500));
        drop(release);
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
            let _ = s.write_all(response.as_bytes());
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

        let flag = AtomicBool::new(true);
        let socket = Socket::new(
            PathBuf::from(r"\\.\pipe\nd-hc-never-connected"),
            Budget::ADAPTER_DEFAULT,
            Arc::default(),
        );
        assert!(matches!(
            socket.call("hello", json!({}), Budget::ADAPTER_DEFAULT, Some(&flag)),
            Err(MuxError::Unavailable(_))
        ));
        assert!(socket.terminal_get("m/t7").is_err());
    }

    #[test]
    fn pipe_stalled_write_and_busy_connect_respect_deadlines_and_cancellation() {
        let (_path, mut socket, _server) = crate::platform::net::test_pipe_pair(4096);
        let payload = vec![b'w'; 256 * 1024];
        let stop = AtomicBool::new(false);
        let limits = Limits {
            deadline: Instant::now() + Duration::from_millis(80),
            poll_interval: POLL_INTERVAL,
            stop: &stop,
            cancelled: &stop,
        };
        let started = Instant::now();
        let err = transport::write_all(&mut socket, &payload, &limits, "closed").unwrap_err();
        assert!(matches!(err, MuxError::Timeout(_)), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(1));

        let (_path, mut socket, _server) = crate::platform::net::test_pipe_pair(4096);
        let stop = Arc::new(AtomicBool::new(false));
        let flipper = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                stop.store(true, Ordering::SeqCst);
                Instant::now()
            })
        };
        let limits = Limits {
            deadline: Instant::now() + Duration::from_secs(5),
            poll_interval: POLL_INTERVAL,
            stop: &stop,
            cancelled: &stop,
        };
        let err = transport::write_all(&mut socket, &payload, &limits, "closed").unwrap_err();
        let cancelled_at = flipper.join().unwrap();
        assert_eq!(err, MuxError::Unavailable("Herdr app RPC cancelled".into()));
        assert!(cancelled_at.elapsed() < Duration::from_millis(500));

        let (busy_path, _client, _server) = crate::platform::net::test_pipe_pair(4096);
        let idle = AtomicBool::new(false);
        let short_limits = Limits {
            deadline: Instant::now() + Duration::from_millis(60),
            poll_interval: POLL_INTERVAL,
            stop: &idle,
            cancelled: &idle,
        };
        let started = Instant::now();
        let err = Connection::connect(&busy_path, &short_limits)
            .err()
            .expect("busy pipe connect should time out");
        assert!(matches!(err, MuxError::Timeout(_)), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(1));

        let stop = Arc::new(AtomicBool::new(false));
        let flipper = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                stop.store(true, Ordering::SeqCst);
                Instant::now()
            })
        };
        let cancel_limits = Limits {
            deadline: Instant::now() + Duration::from_secs(5),
            poll_interval: POLL_INTERVAL,
            stop: &stop,
            cancelled: &stop,
        };
        let err = Connection::connect(&busy_path, &cancel_limits)
            .err()
            .expect("busy pipe connect should cancel");
        let cancelled_at = flipper.join().unwrap();
        assert_eq!(err, MuxError::Unavailable("Herdr app RPC cancelled".into()));
        assert!(cancelled_at.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn pipe_fragmented_frame_scans_each_byte_once() {
        SCANNED_BYTES.set(0);
        let (_path, socket, mut writer) = crate::platform::net::test_pipe_pair(16 * 1024);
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
        let chunk = [b'x'; 1024];
        for _ in 0..16 {
            writer.write_all(&chunk).unwrap();
            assert_eq!(connection.line(&limits, FRAME_LIMIT).unwrap(), None);
        }
        writer.write_all(b"\nsecond\n").unwrap();
        assert_eq!(connection.line(&limits, FRAME_LIMIT).unwrap(), None);
        let first = connection.line(&limits, FRAME_LIMIT).unwrap().unwrap();
        assert_eq!(first, format!("{}\n", "x".repeat(16 * 1024)));
        assert_eq!(
            connection.line(&limits, FRAME_LIMIT).unwrap().as_deref(),
            Some("second\n")
        );
        assert_eq!(SCANNED_BYTES.get(), first.len() + "second\n".len());
    }
}
