use super::rpc;
use crate::mux::{Budget, MuxError};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::{Duration, Instant},
};

pub(crate) const INTERVAL: Duration = Duration::from_millis(250);
const VIEW_GRACE: Duration = Duration::from_secs(5);

struct Lifetime {
    seen: bool,
    deadline: Instant,
}

#[derive(Default)]
pub(crate) struct Janitor(BTreeMap<String, Lifetime>);

impl Janitor {
    pub(crate) fn sweep(&mut self, socket: &rpc::Socket, terminals: Vec<String>) {
        let app = std::env::var_os("HOME").and_then(|home| {
            crate::hc_ui::install::app_home_from(Path::new(&home), |name| std::env::var_os(name))
                .ok()
        });
        let Some(app) = app else { return };
        self.check(
            Instant::now(),
            terminals,
            |terminal| has_view(&app.join("herdr-app.sock"), terminal),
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
        terminals: Vec<String>,
        mut view: impl FnMut(&str) -> Result<bool, MuxError>,
        mut kill: impl FnMut(&str) -> Result<(), MuxError>,
    ) {
        self.0.retain(|address, _| terminals.contains(address));
        for address in terminals {
            let lifetime = self.0.entry(address.clone()).or_insert(Lifetime {
                seen: false,
                deadline: now + VIEW_GRACE,
            });
            match view(&address) {
                Ok(true) => lifetime.seen = true,
                Ok(false) if lifetime.seen || now >= lifetime.deadline => {
                    let _ = kill(&address);
                }
                Ok(false) | Err(_) => (),
            }
        }
    }
}

fn has_view(socket: &Path, terminal: &str) -> Result<bool, MuxError> {
    let mut peer = match UnixStream::connect(socket) {
        Ok(peer) => peer,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(MuxError::Unavailable(error.to_string())),
    };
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
    let reply: Value =
        serde_json::from_str(&line).map_err(|e| MuxError::Protocol(e.to_string()))?;
    if reply["ok"] == true {
        Ok(true)
    } else if reply["error"].is_string() {
        Ok(false)
    } else {
        Err(MuxError::Protocol(
            "Herdr app returned no view result".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn unseen_helpers_get_five_seconds_and_closed_views_are_retired() {
        let mut janitor = Janitor::default();
        let now = Instant::now();
        let killed = RefCell::new(Vec::new());
        for (elapsed, visible, expected) in [
            (0, false, 0),
            (4, false, 0),
            (5, false, 1),
            (6, true, 1),
            (7, false, 2),
        ] {
            janitor.check(
                now + Duration::from_secs(elapsed),
                vec!["t1".into()],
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
    fn view_errors_do_not_kill_a_live_popup() {
        let mut janitor = Janitor::default();
        let now = Instant::now();
        for elapsed in [0, 6] {
            janitor.check(
                now + Duration::from_secs(elapsed),
                vec!["t1".into()],
                |_| Err(MuxError::Timeout("busy window".into())),
                |_| panic!("unknown view state"),
            );
        }
    }

    #[test]
    fn view_probe_uses_the_existing_app_socket_without_input_or_notifications() {
        let path = std::env::temp_dir().join(format!("nd-hc-view-{}.sock", std::process::id()));
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let thread = std::thread::spawn(move || {
            for reply in [json!({"ok":true}), json!({"error":"no view"})] {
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
        thread.join().unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(!has_view(&path, "t7").unwrap());
    }
}
