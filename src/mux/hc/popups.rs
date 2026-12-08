use super::rpc;
use crate::mux::{Budget, MuxError};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) const INTERVAL: Duration = Duration::from_millis(250);
const VIEW_GRACE: Duration = Duration::from_secs(5);

struct Lifetime {
    seen: bool,
    deadline: Instant,
    warned: bool,
}

#[derive(Default)]
pub(crate) struct Janitor(BTreeMap<String, Lifetime>);

impl Janitor {
    pub(crate) fn sweep(&mut self, socket: &rpc::Socket, terminals: Vec<String>) {
        let app = std::env::var_os("HOME")
            .ok_or_else(|| MuxError::Unavailable("No HOME for the Herdr app install record".into()))
            .and_then(|home| app_socket(Path::new(&home)));
        self.check(
            Instant::now(),
            terminals,
            |terminal| match &app {
                Ok(path) => has_view(path, terminal),
                Err(error) => Err(error.clone()),
            },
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
                warned: false,
            });
            match view(&address) {
                Ok(true) => lifetime.seen = true,
                Ok(false) if lifetime.seen || now >= lifetime.deadline => {
                    let _ = kill(&address);
                }
                Err(error) if !lifetime.warned => {
                    eprintln!("Herdr app popup {address} view check failed: {error}");
                    lifetime.warned = true;
                }
                Ok(false) | Err(_) => (),
            }
        }
    }
}

fn app_socket(home: &Path) -> Result<PathBuf, MuxError> {
    let record = crate::hc_ui::install::read_json(&home.join(".config/namedrop/hc.json"))
        .map_err(MuxError::Unavailable)?;
    let module = record["module"]
        .as_str()
        .map(Path::new)
        .filter(|module| {
            module.is_absolute()
                && (module.ends_with("mods/namedrop") || module.ends_with("mods/namedrop-name"))
        })
        .ok_or_else(|| MuxError::Unavailable("Invalid recorded Herdr app mod path".into()))?;
    let app = module
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| MuxError::Unavailable("Invalid recorded Herdr app home".into()))?;
    Ok(app.join("herdr-app.sock"))
}

fn has_view(socket: &Path, terminal: &str) -> Result<bool, MuxError> {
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
    let reply: Value =
        serde_json::from_str(&line).map_err(|e| MuxError::Protocol(e.to_string()))?;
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
    use std::cell::RefCell;

    #[test]
    fn popup_socket_comes_from_install_record() {
        let root = std::env::temp_dir().join(format!("nd-hc-recorded-app-{}", std::process::id()));
        let home = root.join("home");
        let app = root.join("installed-app");
        std::fs::create_dir_all(home.join(".config/namedrop")).unwrap();
        let record = home.join(".config/namedrop/hc.json");
        for module in ["mods/namedrop-name", "mods/namedrop"] {
            std::fs::write(&record, json!({"module": app.join(module)}).to_string()).unwrap();
            assert_eq!(app_socket(&home).unwrap(), app.join("herdr-app.sock"));
        }
        for bad in [
            json!({}),
            json!({"module":"relative/mods/namedrop-name"}),
            json!({"module": app.join("unowned/namedrop-name")}),
        ] {
            std::fs::write(&record, bad.to_string()).unwrap();
            assert!(
                app_socket(&home).is_err(),
                "invalid record must not fall back to environment"
            );
        }
        std::fs::remove_file(&record).unwrap();
        assert!(app_socket(&home).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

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
