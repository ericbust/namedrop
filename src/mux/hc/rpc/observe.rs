use super::*;

const HEADER_LEN: usize = 9;

struct Frame {
    channel: u32,
    kind: u8,
    payload: Vec<u8>,
}

impl Socket {
    pub(crate) fn observe_screen(
        &self,
        terminal: &str,
        budget: Budget,
        cancelled: Option<&AtomicBool>,
    ) -> Result<String, MuxError> {
        wire::local_terminal(terminal)?;
        let budget = self.budget.tighter(budget);
        let limits = Limits {
            deadline: Instant::now() + timeout_duration(budget.timeout),
            poll_interval: POLL_INTERVAL,
            stop: &self.stop,
            cancelled: cancelled.unwrap_or(&self.stop),
        };
        let limit = budget.max_output_bytes.min(FRAME_LIMIT);
        let mut connection = Connection::connect(&self.path, &limits)?;
        let hello = connection.call("hello", json!({"framed":true}), &limits, limit)?;
        if hello["framed"] != true {
            return Err(MuxError::Protocol(
                "Herdr app did not enable framed mode".into(),
            ));
        }
        connection.next_id += 1;
        let request = serde_json::to_vec(&json!({
            "jsonrpc":"2.0", "id":connection.next_id, "method":"terminal.attach",
            "params":{"terminal":terminal,"observe":true,"history":0,"cols":80,"rows":24}
        }))
        .map_err(|e| MuxError::Protocol(e.to_string()))?;
        connection.write_frame(0, 0, &request, &limits)?;
        let channel = loop {
            let frame = connection.read_frame(&limits, limit)?;
            if frame.channel != 0 || frame.kind != 0 {
                return Err(MuxError::Protocol(
                    "Stream frame before attach response".into(),
                ));
            }
            if let Some(result) = connection.observe_reply(&frame.payload)? {
                break result["channel"]
                    .as_u64()
                    .and_then(|channel| u32::try_from(channel).ok())
                    .filter(|channel| *channel != 0)
                    .ok_or_else(|| MuxError::Protocol("Invalid observer channel".into()))?;
            }
        };
        let mut paint = Vec::new();
        loop {
            let frame = connection.read_frame(&limits, limit)?;
            if frame.channel == 0 {
                if frame.kind != 0 || connection.observe_reply(&frame.payload)?.is_some() {
                    return Err(MuxError::Protocol(
                        "Unexpected observer RPC response".into(),
                    ));
                }
                continue;
            }
            if frame.channel != channel {
                return Err(MuxError::Protocol("Unexpected observer channel".into()));
            }
            match frame.kind {
                0 => {
                    paint.extend_from_slice(&frame.payload);
                    connection.write_frame(
                        channel,
                        1,
                        &(frame.payload.len() as u32).to_le_bytes(),
                        &limits,
                    )?;
                    if let Some(screen) = crate::mux::hc::paint::decode(&paint)? {
                        limits.check()?;
                        return Ok(screen);
                    }
                }
                2 => {
                    return Err(MuxError::Unavailable(
                        "Observer closed before first paint".into(),
                    ));
                }
                _ => return Err(MuxError::Protocol("Unexpected observer frame kind".into())),
            }
        }
    }
}

impl Connection {
    fn observe_reply(&mut self, payload: &[u8]) -> Result<Option<Value>, MuxError> {
        let reply: Value =
            serde_json::from_slice(payload).map_err(|e| MuxError::Protocol(e.to_string()))?;
        if reply.get("id").is_none() && reply.get("method").and_then(Value::as_str).is_some() {
            if self.notifications.len() >= 1024 {
                return Err(MuxError::TooLarge(
                    "Herdr app RPC exceeded notification limit".into(),
                ));
            }
            self.notifications.push_back(reply);
            return Ok(None);
        }
        if reply["jsonrpc"] != "2.0"
            || reply["id"] != self.next_id
            || reply.get("result").is_some() == reply.get("error").is_some()
        {
            return Err(MuxError::Protocol("Invalid Herdr app RPC envelope".into()));
        }
        if let Some(error) = reply.get("error") {
            return Err(wire::rpc_error(error));
        }
        Ok(Some(reply["result"].clone()))
    }

    fn write_frame(
        &mut self,
        channel: u32,
        kind: u8,
        payload: &[u8],
        limits: &Limits<'_>,
    ) -> Result<(), MuxError> {
        if payload.len() > FRAME_LIMIT {
            return Err(MuxError::TooLarge(
                "Herdr app observer request exceeded frame limit".into(),
            ));
        }
        let mut bytes = Vec::with_capacity(HEADER_LEN + payload.len());
        bytes.extend_from_slice(&channel.to_le_bytes());
        bytes.push(kind);
        bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        bytes.extend_from_slice(payload);
        transport::write_all(
            &mut self.socket,
            &bytes,
            limits,
            "Observer connection closed while writing",
        )
    }

    fn read_frame(&mut self, limits: &Limits<'_>, limit: usize) -> Result<Frame, MuxError> {
        loop {
            limits.check()?;
            if self.received_bytes > limit {
                return Err(MuxError::TooLarge(
                    "Herdr app observer exceeded total response limit".into(),
                ));
            }
            if self.buffer.len() >= HEADER_LEN {
                let channel = u32::from_le_bytes(self.buffer[..4].try_into().unwrap());
                let kind = self.buffer[4];
                let len = u32::from_le_bytes(self.buffer[5..9].try_into().unwrap()) as usize;
                if len > FRAME_LIMIT.min(limit)
                    || len.saturating_add(HEADER_LEN)
                        > limit.saturating_sub(self.received_bytes - self.buffer.len())
                {
                    return Err(MuxError::TooLarge(
                        "Herdr app observer exceeded frame limit".into(),
                    ));
                }
                if kind > 6
                    || (kind == 1 && len != 4)
                    || (kind == 3 && len != 4)
                    || (kind == 4 && len != 1)
                {
                    return Err(MuxError::Protocol("Invalid observer frame header".into()));
                }
                if self.buffer.len() >= HEADER_LEN + len {
                    let payload = self
                        .buffer
                        .drain(..HEADER_LEN + len)
                        .skip(HEADER_LEN)
                        .collect();
                    return Ok(Frame {
                        channel,
                        kind,
                        payload,
                    });
                }
            }
            let mut bytes = [0u8; 8192];
            let capacity = bytes
                .len()
                .min(limit.saturating_sub(self.received_bytes).saturating_add(1));
            match transport::read_step(
                &mut self.socket,
                &mut bytes[..capacity],
                limits,
                "Observer connection closed",
            )? {
                transport::ReadStep::Bytes(n) => {
                    self.received_bytes = self.received_bytes.saturating_add(n);
                    self.buffer.extend_from_slice(&bytes[..n]);
                }
                transport::ReadStep::Retry => (),
                transport::ReadStep::TimedOut => {
                    limits.check()?;
                    return Err(MuxError::Timeout("Herdr app RPC timed out".into()));
                }
            }
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
    };

    #[test]
    fn observer_attaches_without_caller_and_waits_for_complete_paint() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::UnixListener;
        let path = PathBuf::from(format!("/tmp/nd-observe-{}.sock", std::process::id()));
        let listener = UnixListener::bind(&path).unwrap();
        let cleanup = path.clone();
        let server = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut hello = String::new();
            BufReader::new(peer.try_clone().unwrap())
                .read_line(&mut hello)
                .unwrap();
            let hello: Value = serde_json::from_str(&hello).unwrap();
            assert_eq!(
                hello,
                json!({"jsonrpc":"2.0","id":1,"method":"hello","params":{"framed":true}})
            );
            writeln!(
                peer,
                "{}",
                json!({"jsonrpc":"2.0","id":1,"result":{"framed":true}})
            )
            .unwrap();
            let mut header = [0; HEADER_LEN];
            peer.read_exact(&mut header).unwrap();
            assert_eq!(&header[..5], &[0, 0, 0, 0, 0]);
            let mut request =
                vec![0; u32::from_le_bytes(header[5..9].try_into().unwrap()) as usize];
            peer.read_exact(&mut request).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&request).unwrap(),
                json!({
                    "jsonrpc":"2.0","id":2,"method":"terminal.attach",
                    "params":{"terminal":"t7","observe":true,"history":0,"cols":80,"rows":24}
                })
            );
            let reply = serde_json::to_vec(&json!({"jsonrpc":"2.0","id":2,"result":{"channel":7}}))
                .unwrap();
            peer.write_all(&bytes(0, 0, &reply)).unwrap();
            for fragment in [
                b"\x18\x1b[!p\x1b[H\x1b[2J\x1b[2mplaceholder".as_slice(),
                b"\x1b[0m\x1b[?900",
                b"1l",
            ] {
                for byte in bytes(7, 0, fragment) {
                    peer.write_all(&[byte]).unwrap();
                }
                let mut credit = [0; 13];
                peer.read_exact(&mut credit).unwrap();
                assert_eq!(
                    credit.as_slice(),
                    bytes(7, 1, &(fragment.len() as u32).to_le_bytes())
                );
            }
            let mut extra = [0];
            assert_eq!(peer.read(&mut extra).unwrap(), 0);
            std::fs::remove_file(cleanup).unwrap();
        });
        let socket = Socket::new(path, Budget::ADAPTER_DEFAULT, Arc::default());
        let screen = socket
            .observe_screen("t7", Budget::ADAPTER_DEFAULT, None)
            .unwrap();
        assert!(screen.contains("placeholder"));
        assert!(screen.contains("\x1b[2m"));
        server.join().unwrap();
    }

    fn connection(socket: UnixStream) -> Connection {
        socket.set_nonblocking(true).unwrap();
        Connection {
            socket,
            buffer: Vec::new(),
            scanned: 0,
            next_id: 2,
            received_bytes: 0,
            notifications: Default::default(),
        }
    }

    fn limits(stop: &AtomicBool) -> Limits<'_> {
        Limits {
            deadline: Instant::now() + Duration::from_secs(1),
            poll_interval: POLL_INTERVAL,
            stop,
            cancelled: stop,
        }
    }

    fn bytes(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut result = channel.to_le_bytes().to_vec();
        result.push(kind);
        result.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        result.extend_from_slice(payload);
        result
    }

    #[test]
    fn fragmented_frames_keep_hello_read_ahead_and_return_credit() {
        let (socket, mut peer) = UnixStream::pair().unwrap();
        let mut connection = connection(socket);
        let frame = bytes(7, 0, b"paint");
        connection.buffer.extend_from_slice(&frame[..2]);
        connection.received_bytes = 50 + 2;
        let server = std::thread::spawn(move || {
            for byte in &frame[2..] {
                peer.write_all(&[*byte]).unwrap();
            }
            let mut credit = [0; 13];
            peer.read_exact(&mut credit).unwrap();
            assert_eq!(credit.as_slice(), bytes(7, 1, &5u32.to_le_bytes()));
        });
        let stop = AtomicBool::new(false);
        let limits = limits(&stop);
        let frame = connection.read_frame(&limits, 100).unwrap();
        assert_eq!(frame.channel, 7);
        assert_eq!(frame.kind, 0);
        assert_eq!(frame.payload, b"paint");
        connection
            .write_frame(7, 1, &5u32.to_le_bytes(), &limits)
            .unwrap();
        server.join().unwrap();
    }

    #[test]
    fn frame_reads_enforce_cancellation_deadline_eof_and_declared_size() {
        let (socket, mut peer) = UnixStream::pair().unwrap();
        let mut connection = connection(socket);
        let stop = AtomicBool::new(true);
        assert!(matches!(
            connection.read_frame(&limits(&stop), 100),
            Err(MuxError::Unavailable(_))
        ));
        stop.store(false, Ordering::Relaxed);
        let mut expired = limits(&stop);
        expired.deadline = Instant::now();
        assert!(matches!(
            connection.read_frame(&expired, 100),
            Err(MuxError::Timeout(_))
        ));
        let mut header = bytes(7, 0, b"");
        header[5..9].copy_from_slice(&(FRAME_LIMIT as u32 + 1).to_le_bytes());
        peer.write_all(&header).unwrap();
        assert!(matches!(
            connection.read_frame(&limits(&stop), FRAME_LIMIT),
            Err(MuxError::TooLarge(_))
        ));
        connection.buffer.clear();
        drop(peer);
        assert!(matches!(
            connection.read_frame(&limits(&stop), FRAME_LIMIT),
            Err(MuxError::Unavailable(_))
        ));
    }

    #[test]
    fn kind_seven_is_refused_without_waiting_for_a_payload() {
        let (socket, mut peer) = UnixStream::pair().unwrap();
        let mut connection = connection(socket);
        let stop = AtomicBool::new(false);
        let mut header = bytes(7, 7, b"");
        header[5..9].copy_from_slice(&5u32.to_le_bytes());
        peer.write_all(&header).unwrap();
        assert!(matches!(
            connection.read_frame(&limits(&stop), 100),
            Err(MuxError::Protocol(_))
        ));
    }

    #[test]
    fn aggregate_limit_counts_unrelated_notifications_and_headers() {
        let (socket, mut peer) = UnixStream::pair().unwrap();
        let mut connection = connection(socket);
        let notification = bytes(0, 0, br#"{"method":"event"}"#);
        let limit = notification.len() * 2 - 1;
        peer.write_all(&notification).unwrap();
        let stop = AtomicBool::new(false);
        let frame = connection.read_frame(&limits(&stop), limit).unwrap();
        assert!(connection.observe_reply(&frame.payload).unwrap().is_none());
        peer.write_all(&notification).unwrap();
        assert!(matches!(
            connection.read_frame(&limits(&stop), limit),
            Err(MuxError::TooLarge(_))
        ));
    }

    #[test]
    fn attach_reply_validates_id_and_maps_error_kind() {
        let (socket, _peer) = UnixStream::pair().unwrap();
        let mut connection = connection(socket);
        for invalid in [
            json!({"jsonrpc":"2.0","id":3,"result":{"channel":7}}),
            json!({"jsonrpc":"2.0","id":2,"result":{},"error":{}}),
            json!({"id":2,"result":{"channel":7}}),
        ] {
            assert!(matches!(
                connection.observe_reply(&serde_json::to_vec(&invalid).unwrap()),
                Err(MuxError::Protocol(_))
            ));
        }
        let error = json!({"jsonrpc":"2.0","id":2,"error":{"code":999,"message":"timed out","data":{"kind":"not_found"}}});
        assert!(matches!(
            connection.observe_reply(&serde_json::to_vec(&error).unwrap()),
            Err(MuxError::Gone(crate::mux::Gone::Pane, _))
        ));
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};

    fn connection(socket: LocalStream) -> Connection {
        Connection {
            socket,
            buffer: Vec::new(),
            scanned: 0,
            next_id: 2,
            received_bytes: 0,
            notifications: Default::default(),
        }
    }

    fn limits(stop: &AtomicBool) -> Limits<'_> {
        Limits {
            deadline: Instant::now() + Duration::from_secs(1),
            poll_interval: POLL_INTERVAL,
            stop,
            cancelled: stop,
        }
    }

    fn bytes(channel: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut result = channel.to_le_bytes().to_vec();
        result.push(kind);
        result.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        result.extend_from_slice(payload);
        result
    }

    #[test]
    fn observer_attaches_over_named_pipe_and_waits_for_complete_paint() {
        let (path, mut peer) = transport::create_test_pipe("nd-observe", 4096);
        let server = std::thread::spawn(move || {
            transport::accept_test_pipe(&peer);
            let mut hello = String::new();
            BufReader::new(peer.try_clone().unwrap())
                .read_line(&mut hello)
                .unwrap();
            let hello: Value = serde_json::from_str(&hello).unwrap();
            assert_eq!(
                hello,
                json!({"jsonrpc":"2.0","id":1,"method":"hello","params":{"framed":true}})
            );
            writeln!(
                peer,
                "{}",
                json!({"jsonrpc":"2.0","id":1,"result":{"framed":true}})
            )
            .unwrap();
            let mut header = [0; HEADER_LEN];
            peer.read_exact(&mut header).unwrap();
            assert_eq!(&header[..5], &[0, 0, 0, 0, 0]);
            let mut request =
                vec![0; u32::from_le_bytes(header[5..9].try_into().unwrap()) as usize];
            peer.read_exact(&mut request).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&request).unwrap(),
                json!({
                    "jsonrpc":"2.0","id":2,"method":"terminal.attach",
                    "params":{"terminal":"t7","observe":true,"history":0,"cols":80,"rows":24}
                })
            );
            let reply = serde_json::to_vec(&json!({"jsonrpc":"2.0","id":2,"result":{"channel":7}}))
                .unwrap();
            peer.write_all(&bytes(0, 0, &reply)).unwrap();
            for fragment in [
                b"\x18\x1b[!p\x1b[H\x1b[2J\x1b[2mplaceholder".as_slice(),
                b"\x1b[0m\x1b[?900",
                b"1l",
            ] {
                for byte in bytes(7, 0, fragment) {
                    peer.write_all(&[byte]).unwrap();
                }
                let mut credit = [0; 13];
                peer.read_exact(&mut credit).unwrap();
                assert_eq!(
                    credit.as_slice(),
                    bytes(7, 1, &(fragment.len() as u32).to_le_bytes())
                );
            }
            let mut extra = [0];
            match peer.read(&mut extra) {
                Ok(0) => (),
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => (),
                other => panic!("expected observer EOF, got {other:?}"),
            }
        });
        let socket = Socket::new(path, Budget::ADAPTER_DEFAULT, Arc::default());
        let screen = socket
            .observe_screen("t7", Budget::ADAPTER_DEFAULT, None)
            .unwrap();
        assert!(screen.contains("placeholder"));
        assert!(screen.contains("\x1b[2m"));
        server.join().unwrap();
    }

    #[test]
    fn fragmented_frames_keep_hello_read_ahead_and_return_credit() {
        let (_path, socket, mut peer) = crate::platform::net::test_pipe_pair(4096);
        let mut connection = connection(socket);
        let frame = bytes(7, 0, b"paint");
        connection.buffer.extend_from_slice(&frame[..2]);
        connection.received_bytes = 50 + 2;
        let server = std::thread::spawn(move || {
            for byte in &frame[2..] {
                peer.write_all(&[*byte]).unwrap();
            }
            let mut credit = [0; 13];
            peer.read_exact(&mut credit).unwrap();
            assert_eq!(credit.as_slice(), bytes(7, 1, &5u32.to_le_bytes()));
        });
        let stop = AtomicBool::new(false);
        let limits = limits(&stop);
        let frame = connection.read_frame(&limits, 100).unwrap();
        assert_eq!(frame.channel, 7);
        assert_eq!(frame.kind, 0);
        assert_eq!(frame.payload, b"paint");
        connection
            .write_frame(7, 1, &5u32.to_le_bytes(), &limits)
            .unwrap();
        server.join().unwrap();
    }

    #[test]
    fn frame_reads_enforce_cancellation_deadline_eof_and_declared_size() {
        let (_path, socket, mut peer) = crate::platform::net::test_pipe_pair(4096);
        let mut connection = connection(socket);
        let stop = AtomicBool::new(true);
        assert!(matches!(
            connection.read_frame(&limits(&stop), 100),
            Err(MuxError::Unavailable(_))
        ));
        stop.store(false, Ordering::Relaxed);
        let mut expired = limits(&stop);
        expired.deadline = Instant::now();
        assert!(matches!(
            connection.read_frame(&expired, 100),
            Err(MuxError::Timeout(_))
        ));
        let mut header = bytes(7, 0, b"");
        header[5..9].copy_from_slice(&(FRAME_LIMIT as u32 + 1).to_le_bytes());
        peer.write_all(&header).unwrap();
        assert!(matches!(
            connection.read_frame(&limits(&stop), FRAME_LIMIT),
            Err(MuxError::TooLarge(_))
        ));
        connection.buffer.clear();
        drop(peer);
        assert!(matches!(
            connection.read_frame(&limits(&stop), FRAME_LIMIT),
            Err(MuxError::Unavailable(_))
        ));
    }

    #[test]
    fn kind_seven_is_refused_without_waiting_for_a_payload() {
        let (_path, socket, mut peer) = crate::platform::net::test_pipe_pair(4096);
        let mut connection = connection(socket);
        let stop = AtomicBool::new(false);
        let mut header = bytes(7, 7, b"");
        header[5..9].copy_from_slice(&5u32.to_le_bytes());
        peer.write_all(&header).unwrap();
        assert!(matches!(
            connection.read_frame(&limits(&stop), 100),
            Err(MuxError::Protocol(_))
        ));
    }

    #[test]
    fn aggregate_limit_counts_unrelated_notifications_and_headers() {
        let (_path, socket, mut peer) = crate::platform::net::test_pipe_pair(4096);
        let mut connection = connection(socket);
        let notification = bytes(0, 0, br#"{"method":"event"}"#);
        let limit = notification.len() * 2 - 1;
        peer.write_all(&notification).unwrap();
        let stop = AtomicBool::new(false);
        let frame = connection.read_frame(&limits(&stop), limit).unwrap();
        assert!(connection.observe_reply(&frame.payload).unwrap().is_none());
        peer.write_all(&notification).unwrap();
        assert!(matches!(
            connection.read_frame(&limits(&stop), limit),
            Err(MuxError::TooLarge(_))
        ));
    }

    #[test]
    fn attach_reply_validates_id_and_maps_error_kind() {
        let (_path, socket, _peer) = crate::platform::net::test_pipe_pair(4096);
        let mut connection = connection(socket);
        for invalid in [
            json!({"jsonrpc":"2.0","id":3,"result":{"channel":7}}),
            json!({"jsonrpc":"2.0","id":2,"result":{},"error":{}}),
            json!({"id":2,"result":{"channel":7}}),
        ] {
            assert!(matches!(
                connection.observe_reply(&serde_json::to_vec(&invalid).unwrap()),
                Err(MuxError::Protocol(_))
            ));
        }
        let error = json!({"jsonrpc":"2.0","id":2,"error":{"code":999,"message":"timed out","data":{"kind":"not_found"}}});
        assert!(matches!(
            connection.observe_reply(&serde_json::to_vec(&error).unwrap()),
            Err(MuxError::Gone(crate::mux::Gone::Pane, _))
        ));
    }
}
