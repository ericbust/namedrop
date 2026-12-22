//! The Rex module's stable action names and its per-user registration.

use crate::{installed_runtime::PackageLease, mux::Endpoint};
use serde_json::{Value, json};
use std::{fs, path::Path};

mod handoff;
mod install;
mod sessions;
#[cfg(windows)]
mod windows;
pub(crate) use handoff::{handoff, predecessor_warnings};
pub use install::{confirm_remove, install, install_preview, remove};
pub use sessions::sessions;

pub const CONFIG_LINE: &str = "pcall(require, \"namedrop\");";
pub const MANAGED_LINE: &str =
    "-- Managed by Namedrop. `namedrop install` rewrites this file, so edits here are lost.";

pub use crate::ui_action::{ACTIONS, Action, ActionDefinition, action};

/// A Lua 5.1 quoted byte string. JSON's Unicode escapes are not Lua escapes.
fn lua_string(text: &str) -> String {
    let mut out = String::from("\"");
    for byte in text.bytes() {
        match byte {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            32..=126 => out.push(char::from(byte)),
            _ => out.push_str(&format!("\\{byte:03}")),
        }
    }
    out.push('"');
    out
}

#[cfg(windows)]
const START_REX_INSTALL: &str =
    "Start Rex, or set REX_SERVER to its named pipe, then run namedrop install again.";
#[cfg(not(windows))]
const START_REX_INSTALL: &str =
    "Start Rex, or set REX_SERVER to its Unix socket, then run namedrop install again.";

#[cfg(windows)]
const START_REX_PREVIEW: &str = START_REX_INSTALL;
#[cfg(not(windows))]
const START_REX_PREVIEW: &str =
    "Start Rex, or set REX_SERVER to its Unix socket, then run sh scripts/install.sh again.";

#[cfg(windows)]
const START_REX_SESSIONS: &str = "Start Rex, or set REX_SERVER to its named pipe.";
#[cfg(not(windows))]
const START_REX_SESSIONS: &str = "Start Rex, or set REX_SERVER to its Unix socket.";

fn render_module(
    template: &str,
    launcher: &Path,
    state: &Path,
    pipe: Option<&str>,
) -> Result<String, String> {
    fn path(p: &Path) -> Result<&str, String> {
        p.to_str()
            .filter(|_| p.is_absolute())
            .ok_or_else(|| format!("Namedrop needs an absolute UTF-8 path: {}", p.display()))
    }
    let mut actions = String::from("local actions = {\n");
    for a in ACTIONS {
        actions.push_str(&format!(
            "\t{{ {}, {}{} }},\n",
            lua_string(a.name),
            lua_string(a.title),
            a.key
                .map(|k| format!(", {}", lua_string(k)))
                .unwrap_or_default()
        ));
    }
    actions.push('}');
    #[cfg(windows)]
    let action = launcher.with_file_name("namedrop-rex.exe");
    let launcher = lua_string(path(launcher)?);
    let state = lua_string(path(state)?);
    let mut module = String::new();
    for line in template.lines() {
        match line {
            "local NAMEDROP = __LAUNCHER__" => {
                module.push_str(&format!("local NAMEDROP = {launcher}"))
            }
            #[cfg(windows)]
            "local ACTION = __ACTION__" => {
                // An unpackaged developer build has only the main executable.
                let value = if action.is_file() {
                    lua_string(path(&action)?)
                } else {
                    "NAMEDROP".to_owned()
                };
                module.push_str(&format!("local ACTION = {value}"));
            }
            "local STATE = __STATE__" => module.push_str(&format!("local STATE = {state}")),
            "local registered = __REGISTERED_PIPE__" => {
                module.push_str("local registered = ");
                module.push_str(&pipe.map(lua_string).unwrap_or_else(|| "nil".to_owned()));
            }
            "__ACTIONS__" => module.push_str(&actions),
            _ => module.push_str(line),
        }
        module.push('\n');
    }
    Ok(module)
}

pub fn module_text(launcher: &Path, state: &Path) -> Result<String, String> {
    registered_module(launcher, state, None)
}

fn registered_module(
    launcher: &Path,
    state: &Path,
    server: Option<&str>,
) -> Result<String, String> {
    #[cfg(windows)]
    {
        let pipe = server
            .and_then(|s| s.strip_prefix("rex:"))
            .filter(|name| crate::platform::net::local_pipe(Path::new(name)));
        render_module(
            include_str!("rex_ui/module_windows.lua"),
            launcher,
            state,
            pipe,
        )
    }
    #[cfg(unix)]
    {
        let _ = server;
        render_module(include_str!("rex_ui/module.lua"), launcher, state, None)
    }
}

fn same_path(left: Option<&str>, right: Option<&str>) -> bool {
    let (Some(left), Some(right)) = (left, right) else {
        return false;
    };
    #[cfg(windows)]
    {
        // Lua may report forward slashes. Never follow links to equate two registrations.
        Path::new(left) == Path::new(right)
    }
    #[cfg(unix)]
    {
        left == right
    }
}

pub(crate) fn registration(home: &Path) -> Result<Option<Value>, String> {
    let path = crate::locator::rex_registration(home);
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))
            .and_then(|v| {
                if v.is_object() {
                    Ok(Some(v))
                } else {
                    Err(format!("{} is not an object", path.display()))
                }
            }),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(format!("Could not read {}: {e}", path.display())),
    }
}

pub(crate) fn refresh(
    lease: &PackageLease,
    home: &Path,
    launcher: &Path,
    state: &Path,
) -> Result<(), String> {
    let Some(mut record) = registration(home)? else {
        return Ok(());
    };
    let Some(module) = record["module"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
    else {
        return Ok(());
    };
    lease.require_write()?;
    if !module.is_absolute() {
        return Err("The registered namedrop.lua path is not absolute".into());
    }
    match fs::read_to_string(&module) {
        Ok(old) if old.lines().next() != Some(MANAGED_LINE) => {
            return Err(format!("{} is not managed by Namedrop", module.display()));
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
        _ => {}
    }
    let text = registered_module(launcher, state, record["server"].as_str())?;
    crate::install::replace_if_changed(lease, &module, &text, Some(0o600))?;
    reinspect_line(&mut record);
    record["launcher"] = json!(launcher);
    record["state"] = json!(state);
    crate::install::replace_if_changed(
        lease,
        &crate::locator::rex_registration(home),
        &(serde_json::to_string_pretty(&record).map_err(|e| e.to_string())? + "\n"),
        Some(0o600),
    )
}

/// The state of a line this install inserted, read from the file each time:
/// `inserted` while the file holds the line, and `removed` once a read finds
/// it gone or finds no file. A read that fails leaves the recorded state, so
/// an unreadable file is never taken for a removal, and a line the person
/// adds back makes the state `inserted` again.
fn reinspect_line(record: &mut Value) {
    if !matches!(record["line"].as_str(), Some("inserted" | "removed")) {
        return;
    }
    let Some(config) = record["config"].as_str() else {
        return;
    };
    let present = match fs::read(config) {
        Ok(bytes) => install::has_line(&bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => return,
    };
    record["line"] = json!(if present { "inserted" } else { "removed" });
}

pub(crate) fn inspect(home: Option<&Path>, endpoint: &Endpoint) -> Option<Result<Value, String>> {
    inspect_with(home, |record| crate::mux::rex::ui_report(endpoint, record))
}

/// `inspect`, with the server's report of `record` from `report`.
fn inspect_with(
    home: Option<&Path>,
    report: impl FnOnce(&Value) -> Result<Value, String>,
) -> Option<Result<Value, String>> {
    let mut record = match registration(home?) {
        Ok(Some(r)) if r["module"].as_str().is_some_and(|s| !s.is_empty()) => r,
        Ok(_) => return None,
        Err(e) => return Some(Err(e)),
    };
    reinspect_line(&mut record);
    Some(report(&record).map(|mut report| {
        if record["line"] == "removed" {
            report["confirmed"] = json!(false);
        } else if report["confirmed"] != true && stale(&record, &report) {
            report["stale"] = json!(true);
        }
        report
    }))
}

/// Whether the server runs an older text of the registered module, so a
/// reload is all it needs: About names the registered file, the eleven
/// actions loaded, and the file now holds the text for the recorded
/// launcher and state, as after a refresh rewrote it (the U6 review's F7).
fn stale(record: &Value, report: &Value) -> bool {
    let (Some(module), Some(launcher), Some(state)) = (
        record["module"].as_str(),
        record["launcher"].as_str(),
        record["state"].as_str(),
    ) else {
        return false;
    };
    report["actions_complete"] == true
        && same_path(
            report["about"]["module"]
                .as_str()
                .map(|loaded| loaded.strip_prefix('@').unwrap_or(loaded)),
            Some(module),
        )
        && registered_module(
            Path::new(launcher),
            Path::new(state),
            record["server"].as_str(),
        )
        .is_ok_and(|text| fs::read_to_string(module).is_ok_and(|written| written == text))
}

/// The repair for a module the server loaded before a refresh rewrote it.
pub const RELOAD_REPAIR: &str = "Reload Rex's configuration with rex config reload.";

pub(crate) fn shortcuts(home: Option<&Path>, endpoint: &Endpoint) -> Value {
    shortcut_report(inspect(home, endpoint))
}

/// Activation's shortcut report: the keys only for a confirmed module.
fn shortcut_report(inspected: Option<Result<Value, String>>) -> Value {
    match inspected {
        Some(Ok(report)) if report["confirmed"] == true => {
            json!({"status":"rex_module", "path":report["module"], "keys":report["keys"]})
        }
        Some(Ok(report)) if report["stale"] == true => {
            json!({"status":"stale_module", "path":report["module"], "repair":RELOAD_REPAIR})
        }
        _ => json!({"status":"no_module", "repair":"Run sh scripts/install.sh."}),
    }
}

/// Palette errors are plain text, including a failure returned as an envelope.
pub fn error_line(error: &str) -> String {
    let decoded = serde_json::from_str::<Value>(error).ok();
    let message = decoded
        .as_ref()
        .and_then(|v| v["error"]["message"].as_str())
        .unwrap_or(error);
    message.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests;

/// A config start is accepted only when its parent answers Rex. Linux
/// identifies the responder during the handshake. A mismatch makes no
/// status request and performs no state lookup. An accepted start
/// is keyed by the endpoint the server names itself by, which `prove` reads,
/// as each action's `endpoint()` is, however `REX_SERVER` spells the socket.
pub fn server_start_endpoint(
    inherited: &dyn crate::mux::home::Inherited,
    parent: u32,
    prove: impl FnOnce(&Path, u32) -> Option<Endpoint>,
) -> Option<Endpoint> {
    let socket = crate::mux::home::rex_socket(inherited)?;
    if parent <= 1 || inherited.rex_peer(&socket).ok()? != parent {
        return None;
    }
    prove(&socket, parent)
}

/// The endpoint the local Rex server at `socket` names itself by.
pub fn local_endpoint(socket: &Path, parent: u32) -> Option<Endpoint> {
    crate::mux::rex::local_endpoint(socket, parent).ok()
}
