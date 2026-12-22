use super::{HcMux, wire};
use crate::{SpaceId, mux::*};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
#[cfg(unix)]
use std::{process::Command, sync::atomic::AtomicBool};

pub(super) trait Actions {
    fn core(&self, method: &str, params: Value) -> Result<Value, MuxError>;
    fn app_home(&self) -> Result<PathBuf, MuxError>;
    fn has_view(&self, socket: &Path, terminal: &str, timeout: Duration) -> Result<bool, MuxError>;
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
    fn app_at(&self, directory: &Path, command: &str, params: Value) -> Result<Value, MuxError>;
    fn app(&self, command: &str, params: Value) -> Result<Value, MuxError> {
        self.app_at(&self.app_home()?, command, params)
    }
}

impl Actions for HcMux {
    fn has_view(&self, socket: &Path, terminal: &str, timeout: Duration) -> Result<bool, MuxError> {
        super::popups::has_view_with_timeout(socket, terminal, timeout)
    }
    fn core(&self, method: &str, params: Value) -> Result<Value, MuxError> {
        self.socket
            .call(method, params, Budget::ADAPTER_DEFAULT, None)
    }
    fn app_home(&self) -> Result<PathBuf, MuxError> {
        app_home_with(|name| std::env::var_os(name))
    }
    fn app_at(&self, directory: &Path, command: &str, params: Value) -> Result<Value, MuxError> {
        app(&self.socket.path, directory, command, params)
    }
}

#[cfg(unix)]
fn app_home_with(
    mut var: impl FnMut(&str) -> Option<std::ffi::OsString>,
) -> Result<PathBuf, MuxError> {
    let home = var("HOME").ok_or_else(|| MuxError::Unavailable("HOME is missing".into()))?;
    crate::hc_ui::install::app_home_from(Path::new(&home), var).map_err(MuxError::Unavailable)
}

#[cfg(windows)]
fn app_home_with(
    mut var: impl FnMut(&str) -> Option<std::ffi::OsString>,
) -> Result<PathBuf, MuxError> {
    let mut get = |name: &str| var(name).filter(|value| !value.is_empty());
    if let Some(explicit) = get("HERDR_APP_HOME") {
        return validate_windows_app_home(PathBuf::from(explicit));
    }
    let home = get("HOME")
        .or_else(|| get("USERPROFILE"))
        .ok_or_else(|| MuxError::Unavailable("HOME and USERPROFILE are missing".into()))?;
    let path = crate::hc_ui::install::app_home_from(Path::new(&home), get)
        .map_err(MuxError::Unavailable)?;
    validate_windows_app_home(path)
}

#[cfg(windows)]
fn validate_windows_app_home(path: PathBuf) -> Result<PathBuf, MuxError> {
    if !path.is_absolute() {
        return Err(MuxError::Unavailable(
            "HERDR_APP_HOME must be absolute".into(),
        ));
    }
    if !super::popups::app_windows::is_local_socket_path(&path.join("herdr-app.sock")) {
        return Err(MuxError::Unavailable(
            "HERDR_APP_HOME must be a local path".into(),
        ));
    }
    Ok(path)
}

#[cfg(unix)]
fn app(socket: &Path, directory: &Path, command: &str, params: Value) -> Result<Value, MuxError> {
    // The CLI must address an existing window, never launch one on an action.
    std::os::unix::net::UnixStream::connect(directory.join("herdr-app.sock"))
        .map_err(|e| MuxError::Unavailable(e.to_string()))?;
    let binary = crate::hc_ui::app_binary(|name| std::env::var_os(name))
        .ok_or_else(|| MuxError::Unavailable("Herdr app executable was not found".into()))?;
    let mut process = Command::new(binary);
    process
        .env_clear()
        .env("HERDR_APP_HOME", directory)
        .env("HC_SOCKET", socket)
        .env("HC_SESSION", "namedrop");
    for name in [
        "HOME",
        "PATH",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "TMPDIR",
        "LANG",
        "USER",
        "HERDR_CORE_DIRS",
    ] {
        if let Some(value) = std::env::var_os(name) {
            process.env(name, value);
        }
    }
    process.args(["do", command, &params.to_string()]);
    let output = crate::runtime::output_bounded(
        process,
        Duration::from_secs(5),
        &AtomicBool::new(false),
        1024 * 1024,
    )
    .map_err(MuxError::Unavailable)?;
    if !output.status.success() {
        let detail = if output.stderr.is_empty() {
            &output.stdout
        } else {
            &output.stderr
        };
        return Err(MuxError::Unavailable(
            String::from_utf8_lossy(detail).trim().to_owned(),
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|e| MuxError::Protocol(e.to_string()))
}

#[cfg(windows)]
fn app(_socket: &Path, directory: &Path, command: &str, params: Value) -> Result<Value, MuxError> {
    // Address an existing Herdr Desktop window directly over its local AF_UNIX
    // control socket (`herdr-app.sock`), never launching a new window.
    let timeout = match command {
        "space.new" | "tab.new" => Duration::from_secs(50),
        _ => Duration::from_secs(5),
    };
    let reply = super::popups::app_windows::request_json(
        &directory.join("herdr-app.sock"),
        &json!({"do": command, "args": params}),
        timeout,
        1024 * 1024,
    )?;
    if let Some(error) = reply.get("error") {
        let detail = error
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| error.to_string());
        return Err(MuxError::Unavailable(detail));
    }
    Ok(reply)
}

fn labels(actions: &dyn Actions, pane: &PaneId, values: Value) -> Result<Applied, MuxError> {
    wire::local_terminal(pane.as_str())?;
    for (key, value) in values.as_object().expect("authored label map") {
        let value = value.as_str().expect("authored label value");
        if !key.starts_with("namedrop.")
            || key.len() == "namedrop.".len()
            || key.len() > 48
            || !key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_')
            || value.len() > 512
            || value.chars().any(char::is_control)
        {
            return Err(MuxError::Protocol("Invalid Namedrop terminal label".into()));
        }
    }
    actions.core(
        "terminal.label",
        json!({"terminal":pane.as_str(),"labels":values}),
    )?;
    Ok(Applied::Done)
}

pub(super) fn apply(mux: &HcMux, effect: &Effect) -> Result<Applied, MuxError> {
    apply_with(mux, effect, &mux.endpoint)
}

fn local_layout_id(id: &str) -> Result<(), MuxError> {
    if id.is_empty() || id.contains('/') {
        Err(MuxError::Unavailable(
            "Namedrop requires a local Herdr app space or tab".into(),
        ))
    } else {
        Ok(())
    }
}

fn apply_with(
    actions: &dyn Actions,
    effect: &Effect,
    endpoint: &Endpoint,
) -> Result<Applied, MuxError> {
    match effect {
        Effect::Identify { pane, alias, texts } => labels(
            actions,
            pane,
            json!({
                "namedrop.name":alias, "namedrop.ready":texts.ready, "namedrop.working":texts.working,
                "namedrop.attention":texts.attention, "namedrop.unknown":texts.unknown
            }),
        ),
        Effect::Badges { pane, badges } => {
            let mut awaiting = 0u64;
            let mut attention = 0u64;
            let mut relay = String::new();
            for badge in badges {
                match badge {
                    Badge::Awaiting(n) => awaiting = awaiting.saturating_add(*n),
                    Badge::Attention(n) => attention = attention.saturating_add(*n),
                    Badge::Relay { alias, summary } => relay = format!("{alias}: {summary}"),
                }
            }
            labels(
                actions,
                pane,
                json!({"namedrop.awaiting":if awaiting == 0 {String::new()} else {awaiting.to_string()},
                "namedrop.attention_count":if attention == 0 {String::new()} else {attention.to_string()}, "namedrop.relay":relay}),
            )
        }
        Effect::RenameTab { tab, label } => {
            local_layout_id(tab.as_str())?;
            actions.app("tab.rename", json!({"id":tab.as_str(),"name":label}))?;
            Ok(Applied::Done)
        }
        // Herdr app owns agent attention and completion notices.
        Effect::Notify { .. } => Ok(Applied::Unsupported),
        Effect::OpenPopup(popup) => {
            let launcher =
                match crate::installed_runtime::directory().map_err(MuxError::Unavailable)? {
                    #[cfg(unix)]
                    Some(runtime) => runtime.join("namedrop"),
                    #[cfg(windows)]
                    Some(runtime) => crate::platform::fs::runnable(&runtime.join("namedrop"))
                        .unwrap_or_else(|| runtime.join("namedrop.exe")),
                    None => crate::collaboration_executable()
                        .map_err(MuxError::Unavailable)?
                        .into(),
                };
            popup_with(actions, popup, endpoint, &launcher)
        }
        Effect::ReloadKeybindings => Ok(Applied::Unsupported),
    }
}

fn validate_launcher(launcher: &Path) -> Result<PathBuf, MuxError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !launcher
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        {
            return Err(MuxError::Unavailable(
                "Namedrop's launcher is missing or not executable".into(),
            ));
        }
        Ok(launcher.to_path_buf())
    }
    #[cfg(windows)]
    {
        crate::platform::fs::runnable(launcher).ok_or_else(|| {
            MuxError::Unavailable("Namedrop's launcher is missing or not executable".into())
        })
    }
}

#[cfg(windows)]
fn windows_command_shell(mut var: impl FnMut(&str) -> Option<std::ffi::OsString>) -> PathBuf {
    if let Some(comspec) = var("COMSPEC").filter(|value| !value.is_empty())
        && let Some(resolved) = crate::platform::fs::runnable(Path::new(&comspec))
    {
        return resolved;
    }
    if let Some(root) = var("SystemRoot")
        .filter(|value| !value.is_empty())
        .or_else(|| var("WINDIR").filter(|value| !value.is_empty()))
    {
        let candidate = PathBuf::from(root).join(r"System32\cmd.exe");
        if let Some(resolved) = crate::platform::fs::runnable(&candidate) {
            return resolved;
        }
    }
    PathBuf::from(r"C:\Windows\System32\cmd.exe")
}

fn popup_argv(launcher: &Path, endpoint: &Endpoint, mode: &str) -> Value {
    #[cfg(windows)]
    if launcher
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
    {
        let shell = windows_command_shell(|name| std::env::var_os(name));
        return json!([
            shell,
            "/d",
            "/c",
            launcher,
            "--endpoint",
            endpoint.key,
            "ui",
            "run",
            mode
        ]);
    }
    json!([launcher, "--endpoint", endpoint.key, "ui", "run", mode])
}

fn popup_with(
    actions: &dyn Actions,
    popup: &PopupSpec,
    endpoint: &Endpoint,
    launcher: &Path,
) -> Result<Applied, MuxError> {
    let launcher = validate_launcher(launcher)?;
    let target = &popup.target;
    wire::local_terminal(target.id.as_str())?;
    local_layout_id(target.tab.as_str())?;
    local_layout_id(target.space.as_str())?;
    if target.tab.as_str().is_empty() || target.space.as_str().is_empty() {
        return Err(MuxError::Unavailable(
            "Open Namedrop from a pane in a Herdr app tab".into(),
        ));
    }
    let mode = match popup.screen {
        PopupScreen::Name => "name",
        PopupScreen::Manage => "manage",
        PopupScreen::Doctor => "doctor",
        PopupScreen::Status => "status",
        PopupScreen::Tour => "tour",
    };
    let session = match target.agent.as_ref().map(|a| &a.session) {
        Some(SessionClaim::Reported(session)) => session.as_str(),
        _ => "",
    };
    let directory = actions.app_home()?;
    // One popup at a time: the mod reads one request file, and a second mod.open toggles it closed.
    let _turn = popup_turn(&popup.state_dir, actions)?;
    let terminal = actions.core("terminal.run", json!({
        "argv":popup_argv(&launcher, endpoint, mode),
        "cwd":target.cwd, "no_parent":true, "rm":true,
        "labels":{"namedrop.popup":"true", (super::popups::SOCKET_LABEL):directory.join("herdr-app.sock")}, "size":{"cols":80,"rows":24},
        "env":{"NAMEDROP_TARGET_WORKSPACE":target.space.as_str(), "NAMEDROP_TARGET_PANE":target.id.as_str(),
            "NAMEDROP_TARGET_TERMINAL":target.terminal.as_str(), "NAMEDROP_TARGET_SESSION":session,
            "NAMEDROP_STATE_DIR":popup.state_dir}
    }))?;
    let address = terminal["address"]
        .as_str()
        .ok_or_else(|| MuxError::Protocol("Herdr app returned no popup terminal".into()))?;
    wire::local_terminal(address)?;
    let socket = directory.join("herdr-app.sock");
    let opened = (|| {
        for _ in 0..2 {
            write_popup_request(&popup.state_dir, address, &socket)
                .map_err(|error| MuxError::Unavailable(error.to_string()))?;
            let reply = actions.app_at(&directory, "mod.open", json!({"name":"namedrop-popup"}))?;
            let deadline = actions.now() + Duration::from_secs(3);
            while actions.now() < deadline {
                let remaining = deadline.saturating_duration_since(actions.now());
                match actions.has_view(&socket, address, remaining) {
                    Ok(true) => return Ok(Applied::Opened(reply)),
                    Ok(false) => {}
                    // A probe error may only mean "not shown yet"; stop at once if the screen ended.
                    Err(_) => {
                        let ended = match actions.core("terminal.get", json!({"terminal":address}))
                        {
                            Ok(terminal) => terminal["state"] != "live",
                            Err(MuxError::Gone(..)) => true,
                            // Any other failure says nothing about the screen; keep waiting.
                            Err(_) => false,
                        };
                        if ended {
                            return Err(MuxError::Unavailable(
                                "The Namedrop screen ended before it opened in the Herdr app."
                                    .into(),
                            ));
                        }
                    }
                }
                let remaining = deadline.saturating_duration_since(actions.now());
                if !remaining.is_zero() {
                    actions.sleep(Duration::from_millis(100).min(remaining));
                }
            }
        }
        Err(MuxError::Unavailable(
            "The Namedrop screen did not open in the Herdr app.".into(),
        ))
    })();
    if opened.is_err() {
        let _ = actions.core("terminal.kill", json!({"terminal":address}));
    }
    opened
}

struct PopupTurn(std::fs::File);

impl Drop for PopupTurn {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
        }
        #[cfg(windows)]
        {
            let _ = self.0.unlock();
        }
    }
}

fn popup_turn(state: &Path, actions: &(impl Actions + ?Sized)) -> Result<PopupTurn, MuxError> {
    let unavailable = |error: std::io::Error| MuxError::Unavailable(error.to_string());
    let directory = std::path::absolute(state).map_err(unavailable)?.join("hc");
    std::fs::create_dir_all(&directory).map_err(unavailable)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join("popup.lock"))
        .map_err(unavailable)?;
    // A holder normally finishes within about 7 s (two 3 s view waits); a hung app's
    // two 5 s mod.open calls can stretch that to about 16 s.
    let deadline = actions.now() + Duration::from_secs(20);
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = std::io::Error::last_os_error();
            if ![
                Some(libc::EWOULDBLOCK),
                Some(libc::EAGAIN),
                Some(libc::EINTR),
            ]
            .contains(&error.raw_os_error())
            {
                return Err(unavailable(error));
            }
            if actions.now() >= deadline {
                return Err(MuxError::Unavailable(
                    "Another Namedrop screen is still opening in the Herdr app.".into(),
                ));
            }
            actions.sleep(Duration::from_millis(50));
        }
    }
    #[cfg(windows)]
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                if actions.now() >= deadline {
                    return Err(MuxError::Unavailable(
                        "Another Namedrop screen is still opening in the Herdr app.".into(),
                    ));
                }
                actions.sleep(Duration::from_millis(50));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(unavailable(error)),
        }
    }
    Ok(PopupTurn(file))
}

fn write_popup_request(state: &Path, terminal: &str, socket: &Path) -> std::io::Result<()> {
    use crate::platform::fs::OpenOptionsExt;
    use std::{fs, io::Write};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let directory = std::path::absolute(state)?.join("hc");
    fs::create_dir_all(&directory)?;
    let temporary = directory.join(format!(
        ".popup-request-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let destination = directory.join("popup-request.json");
    let written = (|| {
        file.write_all(
            json!({"terminal":terminal,"socket":socket})
                .to_string()
                .as_bytes(),
        )?;
        drop(file);
        rename_popup_request(&temporary, &destination)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

fn rename_popup_request(temporary: &Path, destination: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::rename(temporary, destination)
    }
    #[cfg(windows)]
    {
        let start = Instant::now();
        loop {
            match std::fs::rename(temporary, destination) {
                Err(error)
                    if matches!(error.raw_os_error(), Some(5 | 32))
                        && !destination.is_dir()
                        && start.elapsed() < Duration::from_millis(200) =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                result => return result,
            }
        }
    }
}

fn new_pane(reply: &Value, cwd: &str) -> Result<NewPane, MuxError> {
    let id = reply["terminal"]
        .as_str()
        .ok_or_else(|| MuxError::Protocol("Herdr app returned no terminal".into()))?;
    wire::local_terminal(id)?;
    Ok(NewPane {
        id: PaneId::new(id),
        cwd: Some(cwd.into()),
    })
}
pub(super) fn open_space(mux: &impl Actions, cwd: &str, label: &str) -> Result<NewSpace, MuxError> {
    let reply = mux.app("space.new", json!({"name":label,"folder":cwd,"machine":""}))?;
    Ok(NewSpace {
        space: SpaceId::new(
            reply["space"]
                .as_str()
                .ok_or_else(|| MuxError::Protocol("Herdr app returned no space".into()))?,
        ),
        pane: new_pane(&reply, cwd)?,
    })
}
pub(super) fn open_tab(
    mux: &impl Actions,
    space: &SpaceId,
    cwd: &str,
    label: &str,
) -> Result<NewTab, MuxError> {
    local_layout_id(space.as_str())?;
    let reply = mux.app(
        "tab.new",
        json!({"space":space.as_str(),"name":label,"folder":cwd}),
    )?;
    Ok(NewTab {
        tab: TabId::new(
            reply["tab"]
                .as_str()
                .ok_or_else(|| MuxError::Protocol("Herdr app returned no tab".into()))?,
        ),
        pane: new_pane(&reply, cwd)?,
    })
}
pub(super) fn close(mux: &impl Actions, closing: &Closing) -> Result<(), MuxError> {
    let (command, id) = match closing {
        Closing::Space(id) => ("space.close", id.as_str()),
        Closing::Tab(id) => ("tab.close", id.as_str()),
    };
    local_layout_id(id)?;
    mux.app(command, json!({"id":id,"confirmed":true}))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        collections::VecDeque,
    };
    struct Fake {
        calls: RefCell<Vec<(String, Value)>>,
        replies: RefCell<VecDeque<Result<Value, MuxError>>>,
        app_directories: RefCell<Vec<PathBuf>>,
        views: RefCell<VecDeque<Result<bool, MuxError>>>,
        view_calls: RefCell<Vec<(PathBuf, String)>>,
        view_budgets: RefCell<Vec<Duration>>,
        probe_delay: Cell<Duration>,
        now: Cell<Instant>,
        ended: Cell<bool>,
        core_error: Cell<bool>,
        state_dir: PathBuf,
    }
    impl Default for Fake {
        fn default() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            Self {
                calls: RefCell::default(),
                replies: RefCell::default(),
                app_directories: RefCell::default(),
                views: RefCell::default(),
                view_calls: RefCell::default(),
                view_budgets: RefCell::default(),
                probe_delay: Cell::default(),
                now: Cell::new(Instant::now()),
                ended: Cell::new(false),
                core_error: Cell::new(false),
                state_dir: std::env::temp_dir().join(format!(
                    "nd-popup-state with spaces-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                )),
            }
        }
    }
    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.state_dir);
        }
    }
    impl Fake {
        fn request(&self, method: &str, params: Value) -> Result<Value, MuxError> {
            assert!(params.get("caller").is_none());
            self.calls.borrow_mut().push((method.into(), params));
            self.replies
                .borrow_mut()
                .pop_front()
                .unwrap_or(Ok(json!({})))
        }
    }
    fn fake_app_home() -> PathBuf {
        #[cfg(unix)]
        {
            PathBuf::from("/tmp/nd-fake-app")
        }
        #[cfg(windows)]
        {
            PathBuf::from(r"C:\nd-fake-app")
        }
    }
    fn test_launcher() -> PathBuf {
        #[cfg(unix)]
        {
            PathBuf::from("/bin/sh")
        }
        #[cfg(windows)]
        {
            windows_command_shell(|name| std::env::var_os(name))
        }
    }
    impl Actions for Fake {
        fn has_view(
            &self,
            socket: &Path,
            terminal: &str,
            timeout: Duration,
        ) -> Result<bool, MuxError> {
            self.view_calls
                .borrow_mut()
                .push((socket.to_owned(), terminal.to_owned()));
            self.view_budgets.borrow_mut().push(timeout);
            self.now
                .set(self.now.get() + self.probe_delay.get().min(timeout));
            self.views.borrow_mut().pop_front().unwrap_or(Ok(true))
        }
        fn now(&self) -> Instant {
            self.now.get()
        }
        fn sleep(&self, duration: Duration) {
            self.now.set(self.now.get() + duration);
        }
        fn core(&self, method: &str, params: Value) -> Result<Value, MuxError> {
            if method == "terminal.get" {
                assert_eq!(params, json!({"terminal":"t2"}));
                if self.core_error.get() {
                    return Err(MuxError::Unavailable("core restarting".into()));
                }
                return Ok(json!({"state": if self.ended.get() { "finished" } else { "live" }}));
            }
            self.request(method, params)
        }
        fn app_home(&self) -> Result<PathBuf, MuxError> {
            Ok(fake_app_home())
        }
        fn app_at(&self, directory: &Path, method: &str, params: Value) -> Result<Value, MuxError> {
            if method == "mod.open" {
                let request: Value = serde_json::from_slice(
                    &std::fs::read(self.state_dir.join("hc/popup-request.json")).unwrap(),
                )
                .unwrap();
                assert_eq!(
                    request,
                    json!({"terminal":"t2", "socket":directory.join("herdr-app.sock")})
                );
                assert!(
                    std::fs::read_dir(self.state_dir.join("hc"))
                        .unwrap()
                        .all(|entry| !entry
                            .unwrap()
                            .file_name()
                            .to_string_lossy()
                            .ends_with(".tmp"))
                );
            }
            self.app_directories.borrow_mut().push(directory.to_owned());
            self.request(method, params)
        }
    }
    fn texts() -> StateTexts {
        StateTexts {
            ready: "ready".into(),
            working: "working".into(),
            attention: "needs you".into(),
            unknown: "unknown".into(),
        }
    }
    fn effect(fake: &Fake, effect: Effect) -> Result<Applied, MuxError> {
        apply_with(fake, &effect, &Endpoint::parse("hc:core"))
    }
    #[test]
    fn every_effect_arm_has_an_explicit_observable_mapping() {
        let fake = Fake::default();
        assert_eq!(
            effect(
                &fake,
                Effect::Identify {
                    pane: PaneId::new("t1"),
                    alias: "alpha".into(),
                    texts: texts()
                }
            )
            .unwrap(),
            Applied::Done
        );
        assert_eq!(
            fake.calls.borrow()[0],
            (
                "terminal.label".into(),
                json!({"terminal":"t1","labels":{
            "namedrop.name":"alpha","namedrop.ready":"ready","namedrop.working":"working","namedrop.attention":"needs you","namedrop.unknown":"unknown"}})
            )
        );
        effect(
            &fake,
            Effect::Badges {
                pane: PaneId::new("t1"),
                badges: vec![
                    Badge::Awaiting(2),
                    Badge::Attention(3),
                    Badge::Relay {
                        alias: "beta".into(),
                        summary: "reply".into(),
                    },
                ],
            },
        )
        .unwrap();
        assert_eq!(
            fake.calls.borrow()[1].1["labels"],
            json!({"namedrop.awaiting":"2","namedrop.attention_count":"3","namedrop.relay":"beta: reply"})
        );
        effect(
            &fake,
            Effect::Badges {
                pane: PaneId::new("t1"),
                badges: vec![],
            },
        )
        .unwrap();
        assert_eq!(
            fake.calls.borrow()[2].1["labels"],
            json!({"namedrop.awaiting":"","namedrop.attention_count":"","namedrop.relay":""})
        );
        effect(
            &fake,
            Effect::RenameTab {
                tab: TabId::new("tb1"),
                label: "renamed".into(),
            },
        )
        .unwrap();
        assert_eq!(
            fake.calls.borrow()[3],
            ("tab.rename".into(), json!({"id":"tb1","name":"renamed"}))
        );
        let before_notify = fake.calls.borrow().len();
        for sound in [false, true] {
            assert_eq!(
                effect(
                    &fake,
                    Effect::Notify {
                        title: "reply".into(),
                        body: "from beta".into(),
                        sound,
                    }
                )
                .unwrap(),
                Applied::Unsupported
            );
        }
        assert_eq!(fake.calls.borrow().len(), before_notify);
        let count = fake.calls.borrow().len();
        assert_eq!(
            effect(&fake, Effect::ReloadKeybindings).unwrap(),
            Applied::Unsupported
        );
        assert_eq!(fake.calls.borrow().len(), count);
    }
    #[test]
    fn labels_are_bounded_and_checked_before_any_write() {
        let fake = Fake::default();
        for (key, value) in [
            ("Bad Key", "x".into()),
            ("herdr.space", "sp1".into()),
            ("namedrop.name", "x".repeat(513)),
            ("namedrop.name", "line\nbreak".into()),
        ] {
            let values = Value::Object([(key.into(), json!(value))].into_iter().collect());
            assert!(labels(&fake, &PaneId::new("t1"), values).is_err());
        }
        assert!(
            effect(
                &fake,
                Effect::Identify {
                    pane: PaneId::new("remote/t1"),
                    alias: "alpha".into(),
                    texts: texts()
                }
            )
            .is_err()
        );
        assert!(fake.calls.borrow().is_empty());
    }
    fn popup(screen: PopupScreen, state: &Path) -> PopupSpec {
        PopupSpec {
            screen,
            target: PaneFacts {
                id: PaneId::new("t1"),
                space: SpaceId::new("sp1"),
                tab: TabId::new("tb1"),
                terminal: TerminalId::new("t1"),
                agent: None,
                state: None,
                cwd: Some("/tmp".into()),
                title: None,
                idle_label: None,
                viewport_rows: None,
                reports_session: false,
            },
            state_dir: state.to_owned(),
            socket: "hc:core".into(),
        }
    }
    #[test]
    fn all_popup_screens_launch_without_parent_or_caller_and_open_an_overlay() {
        let launcher = test_launcher();
        let app_home = fake_app_home();
        let expected_socket = app_home.join("herdr-app.sock");
        for (screen, mode) in [
            (PopupScreen::Name, "name"),
            (PopupScreen::Manage, "manage"),
            (PopupScreen::Doctor, "doctor"),
            (PopupScreen::Status, "status"),
            (PopupScreen::Tour, "tour"),
        ] {
            let fake = Fake::default();
            let start = fake.now();
            fake.replies
                .borrow_mut()
                .extend([Ok(json!({"address":"t2"})), Ok(json!({"ok":true}))]);
            assert_eq!(
                popup_with(
                    &fake,
                    &popup(screen, &fake.state_dir),
                    &Endpoint::parse("hc:core"),
                    &launcher
                )
                .unwrap(),
                Applied::Opened(json!({"ok":true}))
            );
            assert_eq!(
                fake.view_calls.borrow().as_slice(),
                &[(expected_socket.clone(), "t2".into())]
            );
            assert_eq!(
                fake.now(),
                start,
                "the first positive probe returns without sleeping"
            );
            let calls = fake.calls.borrow();
            assert_eq!(calls[0].0, "terminal.run");
            assert_eq!(calls[0].1["rm"], true);
            assert_eq!(
                calls[0].1["labels"]["namedrop.popup_socket"],
                json!(&expected_socket),
                "janitor must address the window used by the dialog"
            );
            assert_eq!(calls[0].1["no_parent"], true);
            assert_eq!(calls[0].1["size"], json!({"cols":80,"rows":24}));
            assert!(calls[0].1.get("parent").is_none());
            assert_eq!(
                calls[0].1["argv"],
                json!([&launcher, "--endpoint", "hc:core", "ui", "run", mode])
            );
            assert_eq!(
                calls[0].1["env"],
                json!({"NAMEDROP_TARGET_WORKSPACE":"sp1","NAMEDROP_TARGET_PANE":"t1","NAMEDROP_TARGET_TERMINAL":"t1","NAMEDROP_TARGET_SESSION":"","NAMEDROP_STATE_DIR":fake.state_dir})
            );
            assert_eq!(
                calls[1],
                ("mod.open".into(), json!({"name":"namedrop-popup"}))
            );
            assert_eq!(
                fake.app_directories.borrow().as_slice(),
                [app_home.as_path()]
            );
        }
    }
    #[test]
    fn popup_retries_once_after_three_seconds_and_requires_its_exact_view() {
        let launcher = test_launcher();
        let expected_socket = fake_app_home().join("herdr-app.sock");
        for probe_errors in [false, true] {
            let fake = Fake::default();
            let start = fake.now();
            fake.replies.borrow_mut().extend([
                Ok(json!({"address":"t2"})),
                Ok(json!({"ok":true,"attempt":1})),
                Ok(json!({"ok":true,"attempt":2})),
            ]);
            fake.views.borrow_mut().extend((0..30).map(|_| {
                if probe_errors {
                    Err(MuxError::Protocol("unrecognized view result".into()))
                } else {
                    Ok(false)
                }
            }));
            assert_eq!(
                popup_with(
                    &fake,
                    &popup(PopupScreen::Name, &fake.state_dir),
                    &Endpoint::parse("hc:core"),
                    &launcher
                )
                .unwrap(),
                Applied::Opened(json!({"ok":true,"attempt":2}))
            );
            assert_eq!(fake.now() - start, Duration::from_secs(3));
            assert_eq!(
                fake.calls
                    .borrow()
                    .iter()
                    .map(|(method, _)| method.as_str())
                    .collect::<Vec<_>>(),
                ["terminal.run", "mod.open", "mod.open"]
            );
            assert_eq!(fake.view_calls.borrow().len(), 31);
            assert!(
                fake.view_calls
                    .borrow()
                    .iter()
                    .all(|(socket, terminal)| socket == &expected_socket && terminal == "t2")
            );
        }
    }

    #[test]
    fn a_popup_waits_its_turn_and_gives_up_without_starting_a_terminal() {
        let launcher = test_launcher();
        let fake = Fake::default();
        let hc = fake.state_dir.join("hc");
        std::fs::create_dir_all(&hc).unwrap();
        let held = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(hc.join("popup.lock"))
            .unwrap();
        held.lock().unwrap();
        let start = fake.now();
        let error = popup_with(
            &fake,
            &popup(PopupScreen::Name, &fake.state_dir),
            &Endpoint::parse("hc:core"),
            &launcher,
        )
        .unwrap_err();
        assert!(error.to_string().contains("still opening"), "{error}");
        assert!(fake.now() - start >= Duration::from_secs(20));
        assert!(fake.calls.borrow().is_empty());
        drop(held);
        fake.replies
            .borrow_mut()
            .extend([Ok(json!({"address":"t2"})), Ok(json!({"ok":true}))]);
        assert!(
            popup_with(
                &fake,
                &popup(PopupScreen::Name, &fake.state_dir),
                &Endpoint::parse("hc:core"),
                &launcher,
            )
            .is_ok()
        );
    }

    #[test]
    fn a_core_error_while_probing_keeps_waiting_for_the_view() {
        let launcher = test_launcher();
        let fake = Fake::default();
        fake.core_error.set(true);
        fake.replies
            .borrow_mut()
            .extend([Ok(json!({"address":"t2"})), Ok(json!({"ok":true}))]);
        fake.views
            .borrow_mut()
            .extend([Err(MuxError::Protocol("no view result".into())), Ok(true)]);
        assert!(
            popup_with(
                &fake,
                &popup(PopupScreen::Name, &fake.state_dir),
                &Endpoint::parse("hc:core"),
                &launcher,
            )
            .is_ok()
        );
    }

    #[test]
    fn popup_whose_screen_ends_before_its_view_fails_at_once() {
        let launcher = test_launcher();
        let fake = Fake::default();
        let start = fake.now();
        fake.ended.set(true);
        fake.replies
            .borrow_mut()
            .extend([Ok(json!({"address":"t2"})), Ok(json!({"ok":true}))]);
        fake.views
            .borrow_mut()
            .push_back(Err(MuxError::Protocol("no such terminal".into())));
        let error = popup_with(
            &fake,
            &popup(PopupScreen::Name, &fake.state_dir),
            &Endpoint::parse("hc:core"),
            &launcher,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("ended before it opened"),
            "{error}"
        );
        assert_eq!(fake.now(), start);
        assert_eq!(
            fake.calls
                .borrow()
                .iter()
                .map(|(m, _)| m.as_str())
                .collect::<Vec<_>>(),
            ["terminal.run", "mod.open", "terminal.kill"]
        );
    }

    #[test]
    fn popup_without_a_view_after_both_attempts_is_killed_and_reports_failure() {
        let launcher = test_launcher();
        let fake = Fake::default();
        let start = fake.now();
        fake.replies
            .borrow_mut()
            .push_back(Ok(json!({"address":"t2"})));
        fake.views.borrow_mut().extend((0..60).map(|_| Ok(false)));
        let error = popup_with(
            &fake,
            &popup(PopupScreen::Name, &fake.state_dir),
            &Endpoint::parse("hc:core"),
            &launcher,
        )
        .unwrap_err();
        assert!(matches!(error, MuxError::Unavailable(ref message)
            if message == "The Namedrop screen did not open in the Herdr app."));
        assert_eq!(fake.now() - start, Duration::from_secs(6));
        assert_eq!(fake.view_calls.borrow().len(), 60);
        let calls = fake.calls.borrow();
        assert_eq!(
            calls
                .iter()
                .map(|(method, _)| method.as_str())
                .collect::<Vec<_>>(),
            ["terminal.run", "mod.open", "mod.open", "terminal.kill"]
        );
        assert_eq!(calls[3].1, json!({"terminal":"t2"}));
    }

    #[test]
    fn confirmation_probes_receive_only_the_remaining_deadline_budget() {
        let launcher = test_launcher();
        let fake = Fake::default();
        let start = fake.now();
        fake.probe_delay.set(Duration::from_secs(2));
        fake.replies
            .borrow_mut()
            .push_back(Ok(json!({"address":"t2"})));
        fake.views.borrow_mut().extend((0..4).map(|_| Ok(false)));
        assert!(
            popup_with(
                &fake,
                &popup(PopupScreen::Name, &fake.state_dir),
                &Endpoint::parse("hc:core"),
                &launcher
            )
            .is_err()
        );
        assert_eq!(fake.now() - start, Duration::from_secs(6));
        assert_eq!(
            fake.view_budgets.borrow().as_slice(),
            &[
                Duration::from_secs(3),
                Duration::from_millis(900),
                Duration::from_secs(3),
                Duration::from_millis(900)
            ]
        );
    }

    #[test]
    fn popup_request_replaces_the_complete_file_without_truncating_old_readers() {
        let fake = Fake::default();
        let socket = fake_app_home().join("herdr-app.sock");
        write_popup_request(&fake.state_dir, "old", &socket).unwrap();
        let request = fake.state_dir.join("hc/popup-request.json");
        let previous = fake.state_dir.join("previous.json");
        std::fs::hard_link(&request, &previous).unwrap();
        write_popup_request(&fake.state_dir, "t2", &socket).unwrap();
        let read = |path| serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(read(request), json!({"terminal":"t2","socket":&socket}));
        assert_eq!(read(previous), json!({"terminal":"old","socket":&socket}));
        assert_eq!(
            std::fs::read_dir(fake.state_dir.join("hc"))
                .unwrap()
                .count(),
            1
        );
    }

    #[test]
    fn unwritable_state_starts_nothing_and_a_request_rename_failure_kills_before_open() {
        let launcher = test_launcher();
        for rename_failure in [false, true] {
            let fake = Fake::default();
            let hc = fake.state_dir.join("hc");
            std::fs::create_dir_all(&fake.state_dir).unwrap();
            let preserved = if rename_failure {
                let request = hc.join("popup-request.json");
                std::fs::create_dir_all(&request).unwrap();
                request.join("keep")
            } else {
                hc.clone()
            };
            std::fs::write(&preserved, "unchanged").unwrap();
            fake.replies
                .borrow_mut()
                .push_back(Ok(json!({"address":"t2"})));
            assert!(
                popup_with(
                    &fake,
                    &popup(PopupScreen::Name, &fake.state_dir),
                    &Endpoint::parse("hc:core"),
                    &launcher
                )
                .is_err()
            );
            let calls = fake.calls.borrow();
            if rename_failure {
                assert_eq!(calls.len(), 2);
                assert_eq!(calls[0].0, "terminal.run");
                assert_eq!(calls[1], ("terminal.kill".into(), json!({"terminal":"t2"})));
                // The kept request directory and the popup lock; no temporary file.
                assert_eq!(std::fs::read_dir(&hc).unwrap().count(), 2);
            } else {
                // Without a writable state directory the popup lock fails before anything starts.
                assert!(calls.is_empty());
            }
            assert_eq!(std::fs::read_to_string(&preserved).unwrap(), "unchanged");
            assert!(fake.view_calls.borrow().is_empty());
            assert!(fake.app_directories.borrow().is_empty());
        }
    }

    #[test]
    fn failed_overlay_kills_its_helper_and_invalid_targets_start_nothing() {
        let launcher = test_launcher();
        let fake = Fake::default();
        fake.replies.borrow_mut().extend([
            Ok(json!({"address":"t2"})),
            Err(MuxError::Unavailable("closed window".into())),
        ]);
        assert!(
            popup_with(
                &fake,
                &popup(PopupScreen::Name, &fake.state_dir),
                &Endpoint::parse("hc:core"),
                &launcher
            )
            .is_err()
        );
        assert_eq!(
            fake.calls.borrow()[2],
            ("terminal.kill".into(), json!({"terminal":"t2"}))
        );
        assert!(fake.view_calls.borrow().is_empty());
        let fake = Fake::default();
        let mut spec = popup(PopupScreen::Name, &fake.state_dir);
        spec.target.tab = TabId::new("");
        assert!(popup_with(&fake, &spec, &Endpoint::parse("hc:core"), &launcher).is_err());
        assert!(
            popup_with(
                &fake,
                &popup(PopupScreen::Name, &fake.state_dir),
                &Endpoint::parse("hc:core"),
                Path::new("/missing")
            )
            .is_err()
        );
        assert!(fake.calls.borrow().is_empty());
    }
    #[test]
    fn creation_replies_follow_recorded_app_shape_and_closes_are_explicit() {
        let fake = Fake::default();
        let records = include_str!("fixtures/app.jsonl")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        for (command, reply_key) in [("space.new", "space"), ("tab.new", "tab")] {
            let record = records.iter().find(|r| {
                r["dir"] == "note" && r["msg"]["note"] == format!("herdr-app do {command}")
            });
            let reply = record.expect("recorded app command")["msg"]["reply"].clone();
            assert!(reply[reply_key].is_string());
            fake.replies.borrow_mut().push_back(Ok(reply));
        }
        let space = open_space(&fake, "/tmp", "new").unwrap();
        let tab = open_tab(&fake, &space.space, "/tmp", "second").unwrap();
        close(&fake, &Closing::Tab(tab.tab)).unwrap();
        close(&fake, &Closing::Space(space.space)).unwrap();
        assert_eq!(fake.calls.borrow()[2].0, "tab.close");
        assert_eq!(fake.calls.borrow()[3].0, "space.close");
        assert_eq!(fake.calls.borrow()[2].1["confirmed"], true);
    }
    #[test]
    fn remote_layout_actions_are_refused_before_any_app_call() {
        let fake = Fake::default();
        assert!(
            effect(
                &fake,
                Effect::RenameTab {
                    tab: TabId::new("remote/tb1"),
                    label: "x".into()
                }
            )
            .is_err()
        );
        assert!(open_tab(&fake, &SpaceId::new("remote/sp1"), "/tmp", "x").is_err());
        assert!(close(&fake, &Closing::Space(SpaceId::new("remote/sp1"))).is_err());
        assert!(fake.calls.borrow().is_empty());
    }
    #[test]
    fn popup_effect_dispatches_to_the_overlay_handler() {
        let fake = Fake::default();
        fake.replies
            .borrow_mut()
            .extend([Ok(json!({"address":"t2"})), Ok(json!({"ok":true}))]);
        assert_eq!(
            effect(
                &fake,
                Effect::OpenPopup(Box::new(popup(PopupScreen::Doctor, &fake.state_dir)))
            )
            .unwrap(),
            Applied::Opened(json!({"ok":true}))
        );
        assert_eq!(fake.calls.borrow()[0].1["no_parent"], true);
        assert_eq!(fake.calls.borrow()[1].0, "mod.open");
    }

    #[cfg(windows)]
    #[test]
    fn app_home_uses_home_and_falls_back_to_userprofile_on_windows() {
        use std::ffi::OsString;
        let lookup = |entries: &[(&str, &str)]| {
            let entries: Vec<(String, OsString)> = entries
                .iter()
                .map(|(k, v)| ((*k).to_owned(), OsString::from(v)))
                .collect();
            move |name: &str| {
                entries
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.clone())
            }
        };

        assert_eq!(
            app_home_with(lookup(&[("HERDR_APP_HOME", r"C:\custom\herdr-app")])).unwrap(),
            PathBuf::from(r"C:\custom\herdr-app")
        );
        assert_eq!(
            app_home_with(lookup(&[
                ("HOME", r"C:\Users\home"),
                ("USERPROFILE", r"C:\Users\profile"),
            ]))
            .unwrap(),
            PathBuf::from(r"C:\Users\home\.config\herdr-app")
        );
        assert_eq!(
            app_home_with(lookup(&[
                ("HOME", ""),
                ("USERPROFILE", r"C:\Users\profile"),
            ]))
            .unwrap(),
            PathBuf::from(r"C:\Users\profile\.config\herdr-app")
        );
        assert_eq!(
            app_home_with(lookup(&[("USERPROFILE", r"C:\Users\profile")])).unwrap(),
            PathBuf::from(r"C:\Users\profile\.config\herdr-app")
        );
        assert_eq!(
            app_home_with(lookup(&[
                ("USERPROFILE", r"C:\Users\profile"),
                ("XDG_CONFIG_HOME", r"C:\cfg"),
            ]))
            .unwrap(),
            PathBuf::from(r"C:\cfg\herdr-app")
        );
        assert!(app_home_with(lookup(&[])).is_err());
        assert!(app_home_with(lookup(&[("HERDR_APP_HOME", r"relative\app")])).is_err());
        assert!(app_home_with(lookup(&[("HERDR_APP_HOME", r"\\server\share\app")])).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_cmd_launcher_wraps_with_command_shell_and_rejects_non_runnable() {
        let fake = Fake::default();
        std::fs::create_dir_all(&fake.state_dir).unwrap();
        let txt = fake.state_dir.join("not-runnable.txt");
        std::fs::write(&txt, "text").unwrap();
        assert!(
            popup_with(
                &fake,
                &popup(PopupScreen::Name, &fake.state_dir),
                &Endpoint::parse("hc:core"),
                &txt,
            )
            .is_err()
        );
        assert!(fake.calls.borrow().is_empty());

        let cmd = fake.state_dir.join("namedrop.cmd");
        std::fs::write(&cmd, "@echo off\r\n").unwrap();
        fake.replies
            .borrow_mut()
            .extend([Ok(json!({"address":"t2"})), Ok(json!({"ok":true}))]);
        assert_eq!(
            popup_with(
                &fake,
                &popup(PopupScreen::Name, &fake.state_dir),
                &Endpoint::parse("hc:core"),
                &cmd,
            )
            .unwrap(),
            Applied::Opened(json!({"ok":true}))
        );
        let shell = windows_command_shell(|name| std::env::var_os(name));
        assert_eq!(
            fake.calls.borrow()[0].1["argv"],
            json!([
                shell,
                "/d",
                "/c",
                &cmd,
                "--endpoint",
                "hc:core",
                "ui",
                "run",
                "name"
            ])
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_app_control_sends_do_command_over_af_unix_and_maps_errors() {
        use std::io::{BufRead, BufReader, Write};
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = TempDir(std::env::temp_dir().join(format!("nd-app-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        std::fs::create_dir_all(&dir.0).unwrap();
        let sock = dir.0.join("herdr-app.sock");
        let listener = super::super::popups::app_windows::TestUnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            for reply in [
                r#"{"ok":true,"tab":"tb1"}"#,
                r#"{"error":"tab not found"}"#,
                "not-json",
            ] {
                let (mut peer, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(peer.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(req["do"], "tab.rename");
                assert_eq!(req["args"], json!({"id":"tb1","name":"renamed"}));
                writeln!(peer, "{reply}").unwrap();
            }
        });
        let core_pipe = Path::new(r"\\.\pipe\herdr-core-unused");
        assert_eq!(
            app(
                core_pipe,
                &dir.0,
                "tab.rename",
                json!({"id":"tb1","name":"renamed"})
            )
            .unwrap(),
            json!({"ok":true,"tab":"tb1"})
        );
        assert_eq!(
            app(
                core_pipe,
                &dir.0,
                "tab.rename",
                json!({"id":"tb1","name":"renamed"})
            )
            .unwrap_err(),
            MuxError::Unavailable("tab not found".into())
        );
        assert!(matches!(
            app(
                core_pipe,
                &dir.0,
                "tab.rename",
                json!({"id":"tb1","name":"renamed"})
            ),
            Err(MuxError::Protocol(_))
        ));
        server.join().unwrap();
        std::fs::remove_file(&sock).unwrap();
        assert!(matches!(
            app(
                core_pipe,
                &dir.0,
                "tab.rename",
                json!({"id":"tb1","name":"renamed"})
            ),
            Err(MuxError::Unavailable(_))
        ));
    }
}
