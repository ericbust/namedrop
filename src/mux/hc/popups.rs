#[cfg(windows)]
#[path = "app_windows.rs"]
pub(super) mod app_windows;

use super::rpc;
use crate::mux::{Budget, MuxError};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::mpsc::{self, SyncSender},
    time::{Duration, Instant},
};
#[cfg(unix)]
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
};

pub(crate) const INTERVAL: Duration = Duration::from_millis(250);
const VIEW_GRACE: Duration = Duration::from_secs(8);

pub(crate) const SOCKET_LABEL: &str = "namedrop.popup_socket";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Popup {
    terminal: String,
    socket: PathBuf,
}

impl Popup {
    pub(crate) fn from_terminal(terminal: &super::wire::Terminal) -> Option<Self> {
        if terminal.state != "live" || terminal.labels.get("namedrop.popup")? != "true" {
            return None;
        }
        let socket = PathBuf::from(terminal.labels.get(SOCKET_LABEL)?);
        if !socket.is_absolute() || socket.file_name()? != "herdr-app.sock" {
            return None;
        }
        #[cfg(windows)]
        if !app_windows::is_local_socket_path(&socket) {
            return None;
        }
        Some(Self {
            terminal: terminal.address.clone(),
            socket,
        })
    }
}

pub(crate) struct Worker(SyncSender<Vec<Popup>>);

impl Worker {
    pub(crate) fn start(socket: rpc::Socket) -> std::io::Result<Self> {
        let mut janitor = Janitor::default();
        Self::start_with(move |terminals| janitor.sweep(&socket, terminals))
    }

    fn start_with(mut sweep: impl FnMut(Vec<Popup>) + Send + 'static) -> std::io::Result<Self> {
        // One worker and one queued snapshot bound work even while the app is unresponsive.
        let (sender, receiver) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("hc-popup-janitor".into())
            .spawn(move || {
                while let Ok(mut terminals) = receiver.recv() {
                    while let Ok(latest) = receiver.try_recv() {
                        terminals = latest;
                    }
                    sweep(terminals);
                }
            })?;
        Ok(Self(sender))
    }

    pub(crate) fn submit(&self, terminals: Vec<Popup>) {
        let _ = self.0.try_send(terminals);
    }
}

struct Lifetime {
    socket: PathBuf,
    seen: bool,
    deadline: Instant,
    failures: u32,
    next_check: Instant,
}

#[derive(Default)]
struct Janitor(BTreeMap<String, Lifetime>);

impl Janitor {
    fn sweep(&mut self, socket: &rpc::Socket, terminals: Vec<Popup>) {
        self.check(
            Instant::now(),
            terminals,
            |popup| has_view(&popup.socket, &popup.terminal),
            |terminal| {
                socket
                    .call(
                        "terminal.kill",
                        json!({"terminal":terminal}),
                        Budget::ADAPTER_DEFAULT,
                        None,
                    )
                    .map(|_| ())
            },
        );
    }

    fn check(
        &mut self,
        now: Instant,
        terminals: Vec<Popup>,
        mut view: impl FnMut(&Popup) -> Result<bool, MuxError>,
        mut kill: impl FnMut(&str) -> Result<(), MuxError>,
    ) {
        self.0.retain(|address, lifetime| {
            terminals
                .iter()
                .any(|p| &p.terminal == address && p.socket == lifetime.socket)
        });
        for popup in terminals {
            let lifetime = self.0.entry(popup.terminal.clone()).or_insert(Lifetime {
                socket: popup.socket.clone(),
                seen: false,
                deadline: now + VIEW_GRACE,
                failures: 0,
                next_check: now,
            });
            if now < lifetime.next_check {
                continue;
            }
            lifetime.next_check = now + INTERVAL;
            match view(&popup) {
                Ok(visible) => {
                    lifetime.failures = 0;
                    if visible {
                        lifetime.seen = true;
                    } else if lifetime.seen || now >= lifetime.deadline {
                        let _ = kill(&popup.terminal);
                    }
                }
                Err(error) => {
                    if lifetime.failures == 0 {
                        eprintln!(
                            "Herdr app popup {} view check failed: {error}",
                            popup.terminal
                        );
                    }
                    lifetime.failures += 1;
                    lifetime.next_check =
                        now + Duration::from_secs((1u64 << (lifetime.failures - 1).min(5)).min(30));
                }
            }
        }
    }
}

#[cfg(unix)]
pub(super) fn has_view(socket: &Path, terminal: &str) -> Result<bool, MuxError> {
    let mut peer =
        UnixStream::connect(socket).map_err(|error| MuxError::Unavailable(error.to_string()))?;
    peer.set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| MuxError::Unavailable(e.to_string()))?;
    peer.set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| MuxError::Unavailable(e.to_string()))?;
    // The app resolves a view before scrolling. Zero lines leaves its viewport untouched.
    // Control callers receive a refusal without displaying an error toast.
    writeln!(
        peer,
        "{}",
        json!({"do":"terminal.scroll","args":{"terminal":terminal,"lines":0}})
    )
    .map_err(|e| MuxError::Unavailable(e.to_string()))?;
    let mut line = String::new();
    BufReader::new(peer)
        .take(64 * 1024)
        .read_line(&mut line)
        .map_err(|e| MuxError::Unavailable(e.to_string()))?;
    view_reply(&line, terminal)
}

#[cfg(windows)]
pub(super) fn has_view(socket: &Path, terminal: &str) -> Result<bool, MuxError> {
    has_view_with_timeout(socket, terminal, Duration::from_secs(2))
}

#[cfg(unix)]
pub(super) fn has_view_with_timeout(
    socket: &Path,
    terminal: &str,
    timeout: Duration,
) -> Result<bool, MuxError> {
    let deadline = Instant::now() + timeout;
    let remaining = || {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Err(MuxError::Timeout("Herdr app view check timed out".into()))
        } else {
            Ok(remaining)
        }
    };
    let io_error = |error: std::io::Error| MuxError::Unavailable(error.to_string());
    let mut peer = rpc::connect_stream(socket, remaining()?)?;
    let request = format!(
        "{}\n",
        json!({"do":"terminal.scroll","args":{"terminal":terminal,"lines":0}})
    );
    let mut bytes = request.as_bytes();
    while !bytes.is_empty() {
        peer.set_write_timeout(Some(remaining()?))
            .map_err(io_error)?;
        let count = peer.write(bytes).map_err(io_error)?;
        if count == 0 {
            return Err(io_error(std::io::ErrorKind::WriteZero.into()));
        }
        bytes = &bytes[count..];
    }
    let mut reader = BufReader::new(peer).take(64 * 1024);
    let mut line = Vec::new();
    loop {
        reader
            .get_mut()
            .get_mut()
            .set_read_timeout(Some(remaining()?))
            .map_err(io_error)?;
        let bytes = reader.fill_buf().map_err(io_error)?;
        if bytes.is_empty() {
            break;
        }
        let end = bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|index| index + 1);
        let count = end.unwrap_or(bytes.len());
        line.extend_from_slice(&bytes[..count]);
        reader.consume(count);
        if end.is_some() {
            break;
        }
    }
    remaining()?;
    let line = std::str::from_utf8(&line).map_err(|error| MuxError::Protocol(error.to_string()))?;
    view_reply(line, terminal)
}

#[cfg(windows)]
pub(super) fn has_view_with_timeout(
    socket: &Path,
    terminal: &str,
    timeout: Duration,
) -> Result<bool, MuxError> {
    // The app resolves a view before scrolling. Zero lines leaves its viewport untouched.
    // Control callers receive a refusal without displaying an error toast.
    let request = format!(
        "{}\n",
        json!({"do":"terminal.scroll","args":{"terminal":terminal,"lines":0}})
    );
    let line = app_windows::request_line(socket, &request, timeout, 64 * 1024)?;
    view_reply(&line, terminal)
}

fn view_reply(line: &str, terminal: &str) -> Result<bool, MuxError> {
    let reply: Value = serde_json::from_str(line).map_err(|e| MuxError::Protocol(e.to_string()))?;
    if reply["ok"] == true {
        Ok(true)
    } else if let Some(error) = reply["error"].as_str() {
        // App 0.1.20's shown_terminal_view refusal is a string on the app control socket.
        if error
            == format!(
                "terminal {terminal:?} is running but not shown in this window, so it has no view"
            )
        {
            Ok(false)
        } else {
            Err(MuxError::Unavailable(error.to_owned()))
        }
    } else {
        Err(MuxError::Protocol(
            "Herdr app returned no view result".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        io::{BufRead, BufReader, Write},
    };

    #[cfg(unix)]
    type TestListener = std::os::unix::net::UnixListener;
    #[cfg(windows)]
    type TestListener = app_windows::TestUnixListener;

    fn bind_test_listener(path: &Path) -> TestListener {
        let _ = std::fs::remove_file(path);
        TestListener::bind(path).unwrap()
    }

    fn popup() -> Popup {
        #[cfg(unix)]
        let socket = "/tmp/nd-fake-app/herdr-app.sock".into();
        #[cfg(windows)]
        let socket = r"C:\nd-fake-app\herdr-app.sock".into();
        Popup {
            terminal: "t1".into(),
            socket,
        }
    }

    #[test]
    fn only_popups_with_a_creation_socket_label_are_owned() {
        let mut terminal: super::super::wire::Terminal = serde_json::from_value(json!({
            "address":"t1", "state":"live", "cwd":"/tmp", "created_ms":0, "rows":24, "labels":{"namedrop.popup":"true"}
        }))
        .unwrap();
        assert!(
            Popup::from_terminal(&terminal).is_none(),
            "legacy popup must be left alone"
        );
        for path in ["relative/herdr-app.sock", "", "/tmp/some-other.sock"] {
            terminal.labels.insert(SOCKET_LABEL.into(), path.into());
            assert!(Popup::from_terminal(&terminal).is_none());
        }
        #[cfg(windows)]
        for path in [
            r"\\server\share\herdr-app.sock",
            r"\\.\pipe\herdr-app.sock",
            "/tmp/nd-fake-app/herdr-app.sock",
        ] {
            terminal.labels.insert(SOCKET_LABEL.into(), path.into());
            assert!(Popup::from_terminal(&terminal).is_none(), "{path}");
        }
        terminal.labels.insert(
            SOCKET_LABEL.into(),
            popup().socket.to_string_lossy().into_owned(),
        );
        assert_eq!(Popup::from_terminal(&terminal), Some(popup()));
        terminal.state = "finished".into();
        assert!(Popup::from_terminal(&terminal).is_none());
    }

    #[test]
    fn unseen_helpers_get_eight_seconds_and_closed_views_are_retired() {
        let mut janitor = Janitor::default();
        let now = Instant::now();
        let killed = RefCell::new(Vec::new());
        for (elapsed, visible, expected) in [
            (0, false, 0),
            (7, false, 0),
            (8, false, 1),
            (9, true, 1),
            (10, false, 2),
        ] {
            janitor.check(
                now + Duration::from_secs(elapsed),
                vec![popup()],
                |_| Ok(visible),
                |t| {
                    killed.borrow_mut().push(t.to_owned());
                    Ok(())
                },
            );
            assert_eq!(killed.borrow().len(), expected);
        }
        janitor.check(
            now,
            vec![],
            |_| panic!("removed popup"),
            |_| panic!("removed popup"),
        );
        assert!(janitor.0.is_empty());
    }

    #[test]
    fn failures_back_off_to_thirty_seconds_and_never_abandon_the_popup() {
        // An app restart must not strand a popup: checks slow down, then resume.
        let mut janitor = Janitor::default();
        let now = Instant::now();
        let mut checks = Vec::new();
        for tick in 0..2400 {
            let at = Duration::from_millis(tick * 250);
            janitor.check(
                now + at,
                vec![popup()],
                |_| {
                    checks.push(at);
                    Err(MuxError::Unavailable("app restarting".into()))
                },
                |_| panic!("an unknown view is never killed"),
            );
        }
        let gaps: Vec<_> = checks
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).as_secs())
            .collect();
        assert_eq!(&gaps[..6], &[1, 2, 4, 8, 16, 30]);
        assert!(gaps[6..].iter().all(|gap| *gap == 30), "{gaps:?}");
        assert!(
            checks.last().unwrap().as_secs() >= 570,
            "still checking after ten minutes"
        );
        let mut killed = Vec::new();
        janitor.check(
            now + Duration::from_secs(700),
            vec![popup()],
            |_| Ok(false),
            |terminal| {
                killed.push(terminal.to_owned());
                Ok(())
            },
        );
        assert_eq!(
            killed,
            ["t1"],
            "the app came back and the closed popup is reaped"
        );
    }

    #[test]
    fn a_successful_check_resets_the_backoff() {
        let mut janitor = Janitor::default();
        let now = Instant::now();
        let mut checks = 0;
        for tick in 0..400 {
            janitor.check(
                now + Duration::from_millis(tick * 250),
                vec![popup()],
                |_| {
                    checks += 1;
                    if checks % 2 == 0 {
                        Ok(true)
                    } else {
                        Err(MuxError::Protocol("unrecognized view reply".into()))
                    }
                },
                |_| panic!("view is either shown or unknown"),
            );
        }
        // Each failure waits 1 s, each success one 250 ms interval: about 160 checks in 100 s.
        assert!(checks > 120, "{checks}");
    }

    #[test]
    fn view_checks_stay_on_the_creation_socket_with_two_app_windows() {
        let root = std::env::temp_dir().join(format!("nd-hc-window-{}", std::process::id()));
        std::fs::create_dir_all(root.join("peek")).unwrap();
        std::fs::create_dir_all(root.join("other")).unwrap();
        let peek_path = root.join("peek/herdr-app.sock");
        let other_path = root.join("other/herdr-app.sock");
        let peek = bind_test_listener(&peek_path);
        let other = bind_test_listener(&other_path);
        other.set_nonblocking(true).unwrap();
        let thread = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut peer, _) = peek.accept().unwrap();
                let mut line = String::new();
                BufReader::new(peer.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&line).unwrap()["args"]["terminal"],
                    "t1"
                );
                writeln!(peer, "{}", json!({"ok":true})).unwrap();
            }
        });
        let terminal = serde_json::from_value(json!({
            "address":"t1", "state":"live", "cwd":"/tmp", "created_ms":0, "rows":24, "labels":{
                "namedrop.popup":"true", "namedrop.popup_socket":peek_path
            }
        }))
        .unwrap();
        let popup = Popup::from_terminal(&terminal).unwrap();
        let mut janitor = Janitor::default();
        let now = Instant::now();
        for elapsed in [0, 6] {
            janitor.check(
                now + Duration::from_secs(elapsed),
                vec![popup.clone()],
                |p| has_view(&p.socket, &p.terminal),
                |_| panic!("viewed popup must survive the five-second deadline"),
            );
        }
        assert_eq!(
            other.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        drop(other);
        thread.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stalled_view_checks_cannot_block_snapshot_submission() {
        let (entered, received) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        let worker = Worker::start_with(move |_| {
            let _ = entered.send(());
            let _ = held.recv();
        })
        .unwrap();
        worker.submit(vec![popup()]);
        received.recv_timeout(Duration::from_secs(1)).unwrap();
        let (submitted, done) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            for _ in 0..1000 {
                worker.submit(vec![popup()]);
            }
            submitted.send(()).unwrap();
        });
        let result = done.recv_timeout(Duration::from_secs(1));
        drop(release);
        thread.join().unwrap();
        result.expect("delivery loop must not wait for a stalled app");
    }

    #[test]
    fn view_errors_do_not_kill_a_live_popup() {
        let mut janitor = Janitor::default();
        let now = Instant::now();
        for elapsed in [0, 6] {
            janitor.check(
                now + Duration::from_secs(elapsed),
                vec![popup()],
                |_| Err(MuxError::Timeout("busy window".into())),
                |_| panic!("unknown view state"),
            );
        }
    }

    #[test]
    fn confirmation_probe_deadline_bounds_a_slow_partial_reply() {
        let path =
            std::env::temp_dir().join(format!("nd-hc-view-deadline-{}.sock", std::process::id()));
        let listener = bind_test_listener(&path);
        let thread = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(peer.try_clone().unwrap())
                .read_line(&mut request)
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&request).unwrap(),
                json!({"do":"terminal.scroll","args":{"terminal":"t7","lines":0}})
            );
            for _ in 0..100 {
                if peer.write_all(b" ").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let start = Instant::now();
        assert!(has_view_with_timeout(&path, "t7", Duration::from_millis(80)).is_err());
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "slow replies must not renew the timeout"
        );
        thread.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn view_probe_uses_the_existing_app_socket_without_input_or_notifications() {
        let path = std::env::temp_dir().join(format!("nd-hc-view-{}.sock", std::process::id()));
        let listener = bind_test_listener(&path);
        let thread = std::thread::spawn(move || {
            for reply in [
                json!({"ok":true}),
                json!({"error":"terminal \"t7\" is running but not shown in this window, so it has no view"}),
                json!({"error":"the window did not answer"}),
                json!({"error":"terminal.scroll lines is not a whole number: null"}),
                json!({"error":"terminal \"t8\" is running but not shown in this window, so it has no view"}),
                json!({"error":"no view"}),
            ] {
                let (mut peer, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(peer.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&line).unwrap(),
                    json!({"do":"terminal.scroll","args":{"terminal":"t7","lines":0}})
                );
                writeln!(peer, "{reply}").unwrap();
            }
        });
        assert!(has_view(&path, "t7").unwrap());
        assert!(!has_view(&path, "t7").unwrap());
        for _ in 0..4 {
            assert!(
                has_view(&path, "t7").is_err(),
                "unrecognized app error must preserve popup"
            );
        }
        thread.join().unwrap();
        assert!(
            has_view(&path, "t7").is_err(),
            "refused app socket is unknown view state"
        );
        std::fs::remove_file(&path).unwrap();
        assert!(
            has_view(&path, "t7").is_err(),
            "absent app socket is unknown view state"
        );
    }
}
