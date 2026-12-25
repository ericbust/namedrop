use super::snapshot::RepoRef;
use crate::installed_runtime::{self, ExecutableIdentity};
#[cfg(unix)]
use crate::platform::fs::MetadataExt;
use crate::platform::fs::OpenOptionsExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    ops::Deref,
    path::{Component, Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant, SystemTime},
};
#[cfg(unix)]
use std::{
    ffi::CString,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, net::UnixStream},
    },
};

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum UiSource {
    #[default]
    Embedded,
    Directory(PathBuf),
}

impl UiSource {
    pub fn from_directory(directory: Option<&Path>) -> Result<Self, String> {
        let Some(path) = directory else {
            return Ok(Self::Embedded);
        };
        let canonical = crate::platform::fs::canonicalize(path)
            .map_err(|error| format!("dashboard UI directory {}: {error}", path.display()))?;
        if path.to_str().is_none() || canonical.to_str().is_none() {
            return Err(format!(
                "dashboard UI directory {} is not valid UTF-8",
                path.display()
            ));
        }
        open_directory(&canonical)
            .map_err(|error| format!("dashboard UI directory {}: {error}", path.display()))?;
        Ok(Self::Directory(canonical))
    }

    pub fn setting(&self) -> String {
        match self {
            Self::Embedded => "embedded UI (without --ui)".to_owned(),
            Self::Directory(path) => format!("--ui {}", path.display()),
        }
    }
}

const ENTRY_TTL: Duration = Duration::from_secs(10 * 60);
const UI_REQUEST: &str = "ui-request.json";
const BIND_FAILURE: &str = "bind-failed.json";

impl UiSource {
    /// Whether a server could serve this now.
    pub fn usable(&self) -> bool {
        match self {
            Self::Embedded => true,
            Self::Directory(path) => open_directory(path).is_ok(),
        }
    }
}

/// Left by a server that found its Tailscale backend port taken, and removed
/// by the next server that binds it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct BindFailure {
    pub port: u16,
    pub at_ms: i64,
}

impl BindFailure {
    /// How long startup hooks leave a taken port alone before trying again.
    pub const BACKOFF_MS: i64 = 60_000;

    pub fn read(state: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(state.join("dashboard").join(BIND_FAILURE)).ok()?).ok()
    }

    pub fn backs_off(&self, port: u16, now_ms: i64) -> bool {
        self.port == port && now_ms >= self.at_ms && now_ms - self.at_ms < Self::BACKOFF_MS
    }
}

struct Successor {
    executable: PathBuf,
    inherits_claim: bool,
    supports_ui: bool,
}

impl Successor {
    fn select(state: &Path, ui: &UiSource) -> Result<Self, String> {
        let runtime = state.join("runtime");
        let executable = if runtime.join("namedrop").exists() {
            crate::platform::fs::canonicalize(runtime.join("current/namedrop"))
                .map_err(|e| e.to_string())?
        } else {
            crate::platform::fs::canonicalize(crate::runtime_executable()?)
                .map_err(|e| e.to_string())?
        };
        let inherits_claim = probe_capability(&executable, "--inherit-claim")?;
        let supports_ui =
            matches!(ui, UiSource::Embedded) || probe_capability(&executable, "--ui")?;
        Ok(Self {
            executable,
            inherits_claim,
            supports_ui,
        })
    }
}

fn probe_capability(executable: &Path, flag: &str) -> Result<bool, String> {
    use crate::platform::process::CommandExt;
    let (reader, stdout, stderr) = probe_pipe().map_err(|e| e.to_string())?;
    let mut command = Command::new(executable);
    command.args(["dashboard-server", flag]);
    if flag == "--ui" {
        command.arg(".");
    }
    let mut child = command
        .arg("--help")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .spawn()
        .map_err(|e| {
            format!(
                "could not probe dashboard successor {}: {e}",
                executable.display()
            )
        })?;
    // On Windows the command holds the pipe's write ends, and the read ends
    // only once they close.
    #[cfg(windows)]
    drop(command);
    let result = probe_output(&mut child, reader, flag);
    if result.is_err() {
        crate::platform::kill_group(&child);
        let _ = child.wait();
    }
    result
}

const PROBE_LIMIT: usize = 64 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// A pipe for the probe's output: its read end, and its write end for the
/// probe's stdout and stderr.
#[cfg(unix)]
fn probe_pipe() -> io::Result<(UnixStream, Stdio, Stdio)> {
    let (reader, writer) = UnixStream::pair()?;
    reader.set_nonblocking(true)?;
    let stderr = writer.try_clone()?;
    Ok((
        reader,
        Stdio::from(OwnedFd::from(writer)),
        Stdio::from(OwnedFd::from(stderr)),
    ))
}

#[cfg(windows)]
fn probe_pipe() -> io::Result<(io::PipeReader, Stdio, Stdio)> {
    let (reader, writer) = io::pipe()?;
    let stderr = writer.try_clone()?;
    Ok((reader, Stdio::from(writer), Stdio::from(stderr)))
}

/// Reads the probe's output until it exits, within the probe's limits.
#[cfg(unix)]
fn probe_output(
    child: &mut std::process::Child,
    mut reader: UnixStream,
    flag: &str,
) -> Result<bool, String> {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut output = Vec::new();
    loop {
        let status = match child.try_wait() {
            Ok(status) => status,
            Err(error) => break Err(error.to_string()),
        };
        let mut buffer = [0; 4096];
        let read = reader.read(&mut buffer);
        let drained = matches!(read, Ok(0))
            || matches!(&read, Err(e) if e.kind() == io::ErrorKind::WouldBlock);
        match read {
            Ok(count) if output.len() + count > PROBE_LIMIT => {
                break Err(
                    "dashboard successor capability probe exceeded its output limit".to_owned(),
                );
            }
            Ok(count) => output.extend_from_slice(&buffer[..count]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => break Err(error.to_string()),
        }
        if drained {
            if let Some(status) = status {
                break capability_supported(status, &output, flag);
            }
            thread::sleep(Duration::from_millis(10));
        }
        if Instant::now() >= deadline {
            break Err("dashboard successor capability probe timed out after 5 seconds".to_owned());
        }
    }
}

/// Reads the probe's output on a thread, because Windows anonymous pipes
/// can't be read without blocking.
#[cfg(windows)]
fn probe_output(
    child: &mut std::process::Child,
    reader: io::PipeReader,
    flag: &str,
) -> Result<bool, String> {
    let (sender, received) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut output = Vec::new();
        let read = reader.take(PROBE_LIMIT as u64 + 1).read_to_end(&mut output);
        let _ = sender.send(read.map(|_| output));
    });
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match received.recv_timeout(Duration::from_millis(10)) {
            Ok(Ok(output)) if output.len() > PROBE_LIMIT => {
                break Err(
                    "dashboard successor capability probe exceeded its output limit".to_owned(),
                );
            }
            Ok(Ok(output)) => match child.wait() {
                Ok(status) => break capability_supported(status, &output, flag),
                Err(error) => break Err(error.to_string()),
            },
            Ok(Err(error)) => break Err(error.to_string()),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
            Err(_) => {
                break Err(
                    "dashboard successor capability probe timed out after 5 seconds".to_owned(),
                );
            }
        }
    }
}

fn capability_supported(status: ExitStatus, output: &[u8], flag: &str) -> Result<bool, String> {
    if status.success() {
        return Ok(true);
    }
    let output = String::from_utf8_lossy(output);
    if output.contains(&format!("error: unexpected argument '{flag}' found")) {
        return Ok(false);
    }
    Err(format!(
        "dashboard successor capability probe failed ({status}): {output}"
    ))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ServerInfo {
    pub pid: u32,
    pub port: u16,
    pub instance: String,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<PathBuf>,
    #[serde(default)]
    pub ui: UiSource,
}

pub(crate) fn outdated_runtime(state: &Path) -> Option<(ServerInfo, PathBuf)> {
    let installed =
        crate::platform::fs::canonicalize(state.join("runtime/current/namedrop")).ok()?;
    let files = ServerFiles {
        state: state.to_path_buf(),
        dir: state.join("dashboard"),
    };
    let info = files.info()?;
    let identity = ExecutableIdentity::read(&installed).ok()?;
    if identity.matches(
        info.executable
            .as_deref()
            .and_then(|path| ExecutableIdentity::read(path).ok()),
    ) {
        return None;
    }
    let token = fs::read_to_string(files.dir.join("token")).ok()?;
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    matches!(
        super::answers(&info, &Token(token)),
        Some(super::ServerPhase::Running)
    )
    .then_some((info, installed))
}

/// Held for the server's lifetime; the kernel releases it on any exit, so a
/// crashed server never leaves a stale claim behind.
pub(crate) struct SingletonLock {
    file: File,
}

#[derive(Clone)]
pub(crate) struct Token(String);

impl Token {
    pub fn matches(&self, candidate: &str) -> bool {
        let (a, b) = (self.0.as_bytes(), candidate.as_bytes());
        a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone)]
pub(crate) struct ServerFiles {
    state: PathBuf,
    dir: PathBuf,
}

#[derive(Clone)]
pub(crate) struct RunningServerFiles {
    files: ServerFiles,
    startup_executable: Option<PathBuf>,
    startup_identity: Option<ExecutableIdentity>,
}

impl RunningServerFiles {
    pub fn at(state: &Path) -> Result<Self, String> {
        let startup_executable = installed_runtime::executable_image().ok();
        let startup_identity = ExecutableIdentity::running().ok();
        Ok(Self {
            files: ServerFiles::at(state)?,
            startup_executable,
            startup_identity,
        })
    }

    pub fn recorded_executable(&self) -> Option<PathBuf> {
        self.startup_executable
            .as_ref()
            .filter(|path| path.to_str().is_some())
            .cloned()
    }

    pub fn runtime_changed(&self) -> bool {
        #[cfg(windows)]
        if let Some(path) = &self.startup_executable
            && path.ends_with("bin/namedrop.exe")
            && let Some(root) = path.parent().and_then(Path::parent)
            && root.join(".namedrop-install.json").is_file()
        {
            // The ZIP installer retires the running file and publishes the
            // replacement at the same path. Wait for the transaction to finish.
            return !root.join(".namedrop-tx.json").exists()
                && self
                    .startup_identity
                    .zip(ExecutableIdentity::read(path).ok())
                    .is_some_and(|(old, new)| old != new);
        }
        let runtime = self.state().join("runtime");
        runtime.join("namedrop").exists()
            && self.startup_identity.is_some_and(|image| {
                !image.matches(ExecutableIdentity::read(&runtime.join("current/namedrop")).ok())
            })
    }

    pub fn restarting(&self) -> bool {
        fs::symlink_metadata(self.state().join("runtime/migration.json")).is_ok()
            || self.runtime_changed()
    }
}

impl Deref for RunningServerFiles {
    type Target = ServerFiles;

    fn deref(&self) -> &Self::Target {
        &self.files
    }
}

impl ServerFiles {
    pub fn at(state: &Path) -> Result<Self, String> {
        let dir = state.join("dashboard");
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        crate::platform::fs::set_mode(&dir, 0o700).map_err(|e| e.to_string())?;
        Ok(Self {
            state: state.to_path_buf(),
            dir,
        })
    }

    pub fn state(&self) -> &Path {
        &self.state
    }

    fn lock_file(&self) -> Result<File, String> {
        private_file(&self.dir.join("server.lock"))
    }

    #[cfg(windows)]
    fn claim_transfer_lock(&self) -> Result<File, String> {
        private_file(&self.dir.join("claim-transfer.lock"))
    }

    /// `None` while another server holds the claim.
    pub fn claim(&self) -> Result<Option<SingletonLock>, String> {
        #[cfg(windows)]
        let _transfer = {
            let transfer = self.claim_transfer_lock()?;
            match transfer.try_lock_shared() {
                Ok(()) => transfer,
                Err(fs::TryLockError::WouldBlock) => return Ok(None),
                Err(fs::TryLockError::Error(error)) => return Err(error.to_string()),
            }
        };
        let file = self.lock_file()?;
        match file.try_lock() {
            Ok(()) => Ok(Some(SingletonLock { file })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) => Err(error.to_string()),
        }
    }

    /// A successor inherits the claim over a private handoff pipe on stdin,
    /// because Windows `LockFileEx` locks are not inherited across processes.
    #[cfg(windows)]
    pub fn inherit_claim(&self) -> Result<SingletonLock, String> {
        windows_handoff::inherit_claim(self)
    }

    #[cfg(unix)]
    pub fn inherit_claim(&self) -> Result<SingletonLock, String> {
        let file = File::from(
            io::stdin()
                .as_fd()
                .try_clone_to_owned()
                .map_err(|e| e.to_string())?,
        );
        let inherited = file.metadata().map_err(|e| e.to_string())?;
        let expected = self.lock_file()?.metadata().map_err(|e| e.to_string())?;
        if (inherited.dev(), inherited.ino()) != (expected.dev(), expected.ino()) {
            return Err("inherited dashboard claim does not match server.lock".to_owned());
        }
        file.try_lock()
            .map_err(|e| format!("could not acquire inherited dashboard claim: {e}"))?;
        let null = File::open("/dev/null").map_err(|e| e.to_string())?;
        // Keep only the owned claim so a later legacy handoff can release it.
        if unsafe { libc::dup2(null.as_raw_fd(), libc::STDIN_FILENO) } < 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(SingletonLock { file })
    }

    pub fn claimed(&self) -> Result<bool, String> {
        #[cfg(windows)]
        let _transfer = {
            let transfer = self.claim_transfer_lock()?;
            match transfer.try_lock_shared() {
                Ok(()) => transfer,
                Err(fs::TryLockError::WouldBlock) => return Ok(true),
                Err(fs::TryLockError::Error(error)) => return Err(error.to_string()),
            }
        };
        match self.lock_file()?.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(fs::TryLockError::WouldBlock) => Ok(true),
            Err(fs::TryLockError::Error(error)) => Err(error.to_string()),
        }
    }

    pub fn publish(&self, _claim: &SingletonLock, info: &ServerInfo) -> Result<(), String> {
        let bytes = serde_json::to_vec(info).map_err(|e| e.to_string())?;
        self.write_atomic("server.json", &bytes)
    }

    pub fn info(&self) -> Option<ServerInfo> {
        serde_json::from_slice(&fs::read(self.dir.join("server.json")).ok()?).ok()
    }

    pub fn token(&self) -> Result<Token, String> {
        self.secret("token")
    }

    /// Kept across a handoff so open tabs survive an upgrade.
    pub fn session(&self) -> Result<Token, String> {
        self.secret("session")
    }

    /// A tab that outlives an idle exit keeps retrying the freed port; a
    /// new session means whoever binds it next receives a dead cookie.
    pub fn rotate_session(&self) -> Result<(), String> {
        match fs::remove_file(self.dir.join("session")) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.to_string()),
            _ => Ok(()),
        }
    }

    fn entries(&self) -> PathBuf {
        self.dir.join("entry")
    }

    /// Mints the one-shot nonce an entry URL carries, so argv, terminal
    /// output and browser history hold nothing that opens a page later.
    pub fn mint_entry(&self) -> Result<String, String> {
        let entries = self.entries();
        fs::create_dir_all(&entries).map_err(|e| format!("{}: {e}", entries.display()))?;
        crate::platform::fs::set_mode(&entries, 0o700).map_err(|e| e.to_string())?;
        for entry in fs::read_dir(&entries).into_iter().flatten().flatten() {
            if !fresh(&entry.path()) {
                let _ = fs::remove_file(entry.path());
            }
        }
        let nonce = random_hex(16)?;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(entries.join(&nonce))
            .map_err(|e| e.to_string())?;
        Ok(nonce)
    }

    /// True once per minted nonce: removing the file is the atomic claim.
    pub fn consume_entry(&self, nonce: &str) -> bool {
        if nonce.len() != 32
            || !nonce
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return false;
        }
        let path = self.entries().join(nonce);
        let fresh = fresh(&path);
        fs::remove_file(&path).is_ok() && fresh
    }

    fn secret(&self, name: &str) -> Result<Token, String> {
        let path = self.dir.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                let token = random_hex(32)?;
                file.write_all(token.as_bytes())
                    .and_then(|()| file.sync_all())
                    .map_err(|e| e.to_string())?;
                Ok(Token(token))
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                // A concurrent creator may not have written it yet.
                for _ in 0..20 {
                    let token = fs::read_to_string(&path).map_err(|e| e.to_string())?;
                    if token.len() == 64 {
                        return Ok(Token(token));
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                Err(format!(
                    "dashboard {name} file is malformed; delete it to rotate"
                ))
            }
            Err(error) => Err(error.to_string()),
        }
    }

    pub fn labels(&self) -> HashMap<String, String> {
        fs::read(self.dir.join("labels.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// The CLI is the only writer; the server only reads.
    pub fn record_label(&self, key: &str, label: &str) -> Result<(), String> {
        let mut labels = self.labels();
        if labels.get(key).map(String::as_str) == Some(label) {
            return Ok(());
        }
        labels.insert(key.to_owned(), label.to_owned());
        let bytes = serde_json::to_vec(&labels).map_err(|e| e.to_string())?;
        self.write_atomic("labels.json", &bytes)
    }

    /// Kept apart from `labels.json`, which older servers parse as a map of strings.
    pub fn repos(&self) -> HashMap<String, RepoRef> {
        fs::read(self.dir.join("repos.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn record_repo(&self, key: &str, repo: Option<&RepoRef>) -> Result<(), String> {
        let mut repos = self.repos();
        if repos.get(key) == repo {
            return Ok(());
        }
        match repo {
            Some(repo) => repos.insert(key.to_owned(), repo.clone()),
            None => repos.remove(key),
        };
        let bytes = serde_json::to_vec(&repos).map_err(|e| e.to_string())?;
        self.write_atomic("repos.json", &bytes)
    }

    pub(super) fn write_atomic(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let target = self.dir.join(name);
        let temporary = self.dir.join(format!(".{name}.{}.tmp", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(|e| e.to_string())?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&temporary, &target))
            .map_err(|e| {
                let _ = fs::remove_file(&temporary);
                e.to_string()
            })
    }

    /// Asks the running server to hand off to a successor that serves `ui`.
    pub fn request_ui(&self, ui: &UiSource) -> Result<(), String> {
        let bytes = serde_json::to_vec(ui).map_err(|e| e.to_string())?;
        self.write_atomic(UI_REQUEST, &bytes)
    }

    pub fn requested_ui(&self) -> Option<UiSource> {
        serde_json::from_slice(&fs::read(self.dir.join(UI_REQUEST)).ok()?).ok()
    }

    pub fn take_ui_request(&self) -> Option<UiSource> {
        let requested = self.requested_ui();
        let _ = fs::remove_file(self.dir.join(UI_REQUEST));
        requested
    }

    /// The server could not bind the port its Tailscale handler forwards to.
    pub fn record_bind_failure(&self, port: u16) {
        let failure = BindFailure {
            port,
            at_ms: super::hub::now_ms(),
        };
        if let Ok(bytes) = serde_json::to_vec(&failure) {
            let _ = self.write_atomic(BIND_FAILURE, &bytes);
        }
    }

    pub fn clear_bind_failure(&self) {
        let _ = fs::remove_file(self.dir.join(BIND_FAILURE));
    }

    pub fn handoff(
        &self,
        ui: &UiSource,
        claim: SingletonLock,
        retire_listener: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let mut log = self.server_log()?;
        let result = (|| {
            let command_gate =
                crate::runtime_command_guard(&self.state, Some(Duration::from_secs(60)))?;
            let runtime = self.state.join("runtime");
            let packages = runtime
                .is_dir()
                .then(|| private_file(&runtime.join("packages.lock")))
                .transpose()?;
            if let Some(packages) = &packages {
                lock_for_handoff(packages, "runtime packages")?;
            }
            let selected = Successor::select(&self.state, ui)?;
            let phase = private_file(&self.dir.join("handoff.lock"))?;
            lock_for_handoff(&phase, "dashboard handoff")?;
            retire_listener()?;
            let previous = self.info();
            let effective_ui = if selected.supports_ui {
                ui
            } else {
                writeln!(
                    log,
                    "dashboard: dropping custom UI because successor {} does not support --ui",
                    selected.executable.display()
                )
                .map_err(|e| e.to_string())?;
                &UiSource::Embedded
            };
            let token = self.token()?;
            #[cfg(unix)]
            let (mut child, _claim_guard) = {
                let (claim, inherited_stdin) = if selected.inherits_claim {
                    let stdin = claim.file.try_clone().map_err(|e| e.to_string())?;
                    (Some(claim), Some(stdin))
                } else {
                    writeln!(
                        log,
                        "dashboard: successor {} rejected --inherit-claim; using legacy handoff compatibility",
                        selected.executable.display()
                    )
                    .map_err(|e| e.to_string())?;
                    drop(claim);
                    (None, None)
                };
                let child =
                    self.spawn_selected(&selected.executable, effective_ui, inherited_stdin)?;
                (child, claim)
            };
            #[cfg(windows)]
            let (mut child, mut claim_handoff) = {
                let (claim_handoff, inherited_stdin) = if selected.inherits_claim {
                    let (server, client_pipe) =
                        windows_handoff::ClaimHandoffServer::prepare(claim)?;
                    (Some(server), Some(client_pipe))
                } else {
                    writeln!(
                        log,
                        "dashboard: successor {} rejected --inherit-claim; using legacy handoff compatibility",
                        selected.executable.display()
                    )
                    .map_err(|e| e.to_string())?;
                    drop(claim);
                    (None, None)
                };
                let child =
                    self.spawn_selected(&selected.executable, effective_ui, inherited_stdin)?;
                (child, claim_handoff)
            };
            drop(packages);
            drop(command_gate);
            let deadline = Instant::now() + Duration::from_secs(65);
            #[cfg(windows)]
            let mut successor_pid: Option<u32> = None;
            let result = loop {
                #[cfg(windows)]
                if let Some(handoff) = claim_handoff.as_mut() {
                    match handoff.poll(self, child.id(), deadline) {
                        Ok(Some(pid)) => {
                            successor_pid = Some(pid);
                        }
                        Ok(None) => {}
                        Err(error) => {
                            if let Ok(Some(status)) = child.try_wait() {
                                break Err(format!(
                                    "dashboard successor exited before becoming ready: {status} ({error})"
                                ));
                            }
                            break Err(error);
                        }
                    }
                }
                match child.try_wait() {
                    Ok(Some(status)) => {
                        break Err(format!(
                            "dashboard successor exited before becoming ready: {status}"
                        ));
                    }
                    Ok(None) => {}
                    Err(error) => break Err(error.to_string()),
                }
                if let Some(info) = self.info() {
                    #[cfg(unix)]
                    let matches_child = info.pid == child.id();
                    #[cfg(windows)]
                    let matches_child = if claim_handoff.is_some() {
                        successor_pid == Some(info.pid)
                    } else {
                        windows_handoff::is_child_or_descendant(info.pid, child.id())
                    };
                    if matches_child
                        && previous
                            .as_ref()
                            .is_none_or(|old| info.instance != old.instance)
                        && super::answers(&info, &token).is_some()
                    {
                        break Ok(());
                    }
                }
                if Instant::now() >= deadline {
                    break Err(
                        "dashboard successor did not become ready within 65 seconds".to_owned()
                    );
                }
                #[cfg(unix)]
                let sleep = Duration::from_millis(50);
                #[cfg(windows)]
                let sleep = if claim_handoff.as_ref().is_some_and(|h| !h.is_completed()) {
                    Duration::from_millis(5)
                } else {
                    Duration::from_millis(50)
                };
                thread::sleep(sleep);
            };
            if result.is_err() {
                #[cfg(windows)]
                if let Some(handoff) = claim_handoff.as_mut() {
                    handoff.close_pipe();
                }
                crate::platform::kill_group(&child);
                let _ = child.wait();
            }
            #[cfg(windows)]
            drop(claim_handoff);
            #[cfg(unix)]
            drop(_claim_guard);
            drop(phase);
            result
        })();
        if let Err(error) = &result {
            let _ = writeln!(log, "dashboard: handoff failed: {error}");
        }
        result
    }

    pub fn handoff_reader(&self) -> Result<Option<File>, String> {
        let file = private_file(&self.dir.join("handoff.lock"))?;
        match file.try_lock_shared() {
            Ok(()) => Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) => Err(error.to_string()),
        }
    }

    fn server_log(&self) -> Result<File, String> {
        OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.dir.join("server.log"))
            .map_err(|e| e.to_string())
    }

    pub fn spawn(&self, ui: &UiSource) -> Result<(), String> {
        self.spawn_selected(&crate::runtime_executable()?, ui, None)?;
        Ok(())
    }

    fn spawn_selected(
        &self,
        executable: &Path,
        ui: &UiSource,
        inherited_stdin: Option<File>,
    ) -> Result<std::process::Child, String> {
        let log = self.server_log()?;
        let mut command = crate::daemon::command(
            executable,
            crate::daemon::Scope::None,
            crate::daemon::Starter::Caller,
        );
        command
            .arg("--plugin-state")
            .arg(&self.state)
            .arg("dashboard-server");
        if let UiSource::Directory(path) = ui {
            command.arg("--ui").arg(path);
        }
        let stdin = match inherited_stdin {
            Some(file) => {
                command.arg("--inherit-claim");
                Stdio::from(file)
            }
            None => Stdio::null(),
        };
        command
            .stdin(stdin)
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log);
        close_inherited_descriptors_on_exec();
        let child = command
            .spawn()
            .map_err(|e| format!("could not start the dashboard server: {e}"))?;
        drop(command);
        Ok(child)
    }
}

/// The server outlives the process that starts it, so it must not keep a
/// descriptor that process inherited without close-on-exec, such as its
/// caller's output pipe leaked by another thread's concurrent spawn: that
/// caller would wait on the pipe until the server exits. This process opens
/// every descriptor of its own with close-on-exec, so marking all of them is
/// harmless here.
#[cfg(windows)]
fn close_inherited_descriptors_on_exec() {
    // A child inherits only the handles marked inheritable, and this process
    // marks none.
}

#[cfg(unix)]
fn close_inherited_descriptors_on_exec() {
    let Ok(entries) = fs::read_dir("/dev/fd") else {
        return;
    };
    let descriptors: Vec<i32> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter(|&fd| fd > libc::STDERR_FILENO)
        .collect();
    for fd in descriptors {
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
}

fn lock_for_handoff(file: &File, name: &str) -> Result<(), String> {
    lock_for_handoff_until(
        file,
        name,
        Instant::now() + Duration::from_secs(65),
        Duration::from_millis(50),
    )
}

fn lock_for_handoff_until(
    file: &File,
    name: &str,
    deadline: Instant,
    interval: Duration,
) -> Result<(), String> {
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(interval);
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(format!(
                    "timed out waiting for {name} lock after 65 seconds"
                ));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error.to_string()),
        }
    }
}

#[cfg(windows)]
mod windows_handoff {
    use super::*;
    use std::{
        ffi::OsStr,
        os::windows::{
            ffi::OsStrExt,
            fs::OpenOptionsExt as _,
            io::{AsHandle, AsRawHandle, FromRawHandle, IntoRawHandle},
        },
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_BROKEN_PIPE, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType,
            PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
        },
        System::{
            Console::{
                GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
            },
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId,
                GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_TYPE_BYTE, PIPE_WAIT, PeekNamedPipe,
            },
        },
    };

    const PROTOCOL_VERSION: u32 = 1;
    const MAX_MESSAGE_BYTES: usize = 512;
    const PIPE_BUFFER_BYTES: u32 = 4096;
    const TRANSFER_ACK_TIMEOUT: Duration = Duration::from_secs(10);
    const CHILD_HANDOFF_TIMEOUT: Duration = Duration::from_secs(15);
    const CHILD_LOCK_RETRY_TIMEOUT: Duration = Duration::from_millis(500);
    const POLL_INTERVAL: Duration = Duration::from_millis(5);

    #[derive(Debug, Deserialize, Serialize)]
    #[serde(tag = "op", rename_all = "snake_case")]
    enum Message {
        Request {
            v: u32,
            pid: u32,
            volume: u64,
            file_id: String,
        },
        Released {
            v: u32,
            nonce: String,
        },
        Acquired {
            v: u32,
            pid: u32,
            nonce: String,
        },
        Failed {
            v: u32,
            nonce: String,
            error: String,
        },
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct LockIdentity {
        volume: u64,
        file_id: String,
    }

    enum PollMessage {
        Pending,
        Closed,
        Ready(Message),
    }

    enum ServerState {
        AwaitingRequest,
        AwaitingAck {
            successor_pid: u32,
            nonce: String,
            ack_deadline: Instant,
        },
        Completed {
            successor_pid: u32,
        },
    }

    pub(super) struct ClaimHandoffServer {
        claim: Option<SingletonLock>,
        lock_identity: LockIdentity,
        pipe: Option<File>,
        buffer: Vec<u8>,
        transfer_lock: Option<File>,
        state: ServerState,
    }

    impl ClaimHandoffServer {
        pub(super) fn prepare(claim: SingletonLock) -> Result<(Self, File), String> {
            let lock_identity = file_identity(&claim.file)?;
            let (server_pipe, client_pipe) = create_handoff_pipe()?;
            Ok((
                Self {
                    claim: Some(claim),
                    lock_identity,
                    pipe: Some(server_pipe),
                    buffer: Vec::new(),
                    transfer_lock: None,
                    state: ServerState::AwaitingRequest,
                },
                client_pipe,
            ))
        }

        pub(super) fn poll(
            &mut self,
            files: &ServerFiles,
            child_pid: u32,
            handoff_deadline: Instant,
        ) -> Result<Option<u32>, String> {
            self.poll_with_ack_timeout(files, child_pid, handoff_deadline, TRANSFER_ACK_TIMEOUT)
        }

        pub(super) fn poll_with_ack_timeout(
            &mut self,
            files: &ServerFiles,
            child_pid: u32,
            handoff_deadline: Instant,
            ack_timeout: Duration,
        ) -> Result<Option<u32>, String> {
            let awaiting_ack = match &self.state {
                ServerState::AwaitingRequest => None,
                ServerState::AwaitingAck {
                    successor_pid,
                    nonce,
                    ack_deadline,
                } => Some((*successor_pid, nonce.clone(), *ack_deadline)),
                ServerState::Completed { successor_pid } => return Ok(Some(*successor_pid)),
            };
            let polled = {
                let Some(pipe) = self.pipe.as_mut() else {
                    return Err("dashboard claim handoff pipe is closed".to_owned());
                };
                poll_message(pipe, &mut self.buffer)?
            };
            match (awaiting_ack, polled) {
                (None, PollMessage::Pending) => Ok(None),
                (None, PollMessage::Closed) => Err(
                    "dashboard successor closed the claim handoff pipe before requesting the claim"
                        .to_owned(),
                ),
                (
                    None,
                    PollMessage::Ready(Message::Request {
                        v,
                        pid,
                        volume,
                        file_id,
                    }),
                ) => {
                    if v != PROTOCOL_VERSION {
                        return Err(format!(
                            "unsupported dashboard claim handoff protocol version {v}"
                        ));
                    }
                    if !is_child_or_descendant(pid, child_pid) {
                        return Err(format!(
                            "unexpected process {pid} requested the dashboard claim"
                        ));
                    }
                    if volume != self.lock_identity.volume || file_id != self.lock_identity.file_id
                    {
                        return Err(
                            "dashboard successor requested a different server.lock file".to_owned(),
                        );
                    }
                    let transfer = files.claim_transfer_lock()?;
                    lock_for_handoff_until(
                        &transfer,
                        "dashboard claim transfer",
                        handoff_deadline,
                        Duration::from_millis(2),
                    )?;
                    self.transfer_lock = Some(transfer);
                    let claim = self
                        .claim
                        .as_ref()
                        .ok_or_else(|| "dashboard claim missing during handoff".to_owned())?;
                    claim.file.unlock().map_err(|e| {
                        format!("could not release dashboard claim for handoff: {e}")
                    })?;
                    let nonce = random_hex(16)?;
                    let Some(pipe) = self.pipe.as_mut() else {
                        return Err("dashboard claim handoff pipe is closed".to_owned());
                    };
                    write_message(
                        pipe,
                        &Message::Released {
                            v: PROTOCOL_VERSION,
                            nonce: nonce.clone(),
                        },
                    )?;
                    let ack_deadline = handoff_deadline.min(Instant::now() + ack_timeout);
                    self.state = ServerState::AwaitingAck {
                        successor_pid: pid,
                        nonce,
                        ack_deadline,
                    };
                    Ok(None)
                }
                (None, PollMessage::Ready(_)) => {
                    Err("unexpected dashboard claim handoff message before release".to_owned())
                }
                (Some((_, _, ack_deadline)), PollMessage::Pending) => {
                    if Instant::now() >= ack_deadline {
                        return Err(
                            "dashboard successor did not confirm claim acquisition in time"
                                .to_owned(),
                        );
                    }
                    Ok(None)
                }
                (Some(_), PollMessage::Closed) => Err(
                    "dashboard successor closed the claim handoff pipe before confirming claim acquisition"
                        .to_owned(),
                ),
                (
                    Some((successor_pid, nonce, _)),
                    PollMessage::Ready(Message::Acquired {
                        v,
                        pid,
                        nonce: got_nonce,
                    }),
                ) => {
                    if v != PROTOCOL_VERSION {
                        return Err(format!(
                            "unsupported dashboard claim handoff protocol version {v}"
                        ));
                    }
                    if pid != successor_pid || !constant_time_eq(&got_nonce, &nonce) {
                        return Err(
                            "dashboard successor confirmation did not match the active handoff"
                                .to_owned(),
                        );
                    }
                    let claim = self
                        .claim
                        .take()
                        .ok_or_else(|| "dashboard claim missing during handoff".to_owned())?;
                    match claim.file.try_lock_shared() {
                        Err(fs::TryLockError::WouldBlock) => {}
                        Ok(()) => {
                            let _ = claim.file.unlock();
                            return Err(
                                "dashboard successor confirmed claim handoff without holding server.lock"
                                    .to_owned(),
                            );
                        }
                        Err(fs::TryLockError::Error(error)) => {
                            return Err(format!(
                                "could not verify successor dashboard claim: {error}"
                            ));
                        }
                    }
                    drop(claim);
                    self.transfer_lock = None;
                    self.pipe = None;
                    self.state = ServerState::Completed { successor_pid };
                    Ok(Some(successor_pid))
                }
                (
                    Some((_, nonce, _)),
                    PollMessage::Ready(Message::Failed {
                        v,
                        nonce: got_nonce,
                        error,
                    }),
                ) => {
                    if v != PROTOCOL_VERSION || !constant_time_eq(&got_nonce, &nonce) {
                        return Err(
                            "dashboard successor reported failure with an invalid handoff token"
                                .to_owned(),
                        );
                    }
                    Err(format!(
                        "dashboard successor failed to acquire claim: {error}"
                    ))
                }
                (Some(_), PollMessage::Ready(_)) => Err(
                    "unexpected dashboard claim handoff message while waiting for confirmation"
                        .to_owned(),
                ),
            }
        }

        pub(super) fn is_completed(&self) -> bool {
            matches!(self.state, ServerState::Completed { .. })
        }

        pub(super) fn close_pipe(&mut self) {
            self.pipe = None;
        }
    }

    pub(super) fn inherit_claim(files: &ServerFiles) -> Result<SingletonLock, String> {
        inherit_claim_with_timeout(files, CHILD_HANDOFF_TIMEOUT)
    }

    pub(super) fn inherit_claim_with_timeout(
        files: &ServerFiles,
        timeout: Duration,
    ) -> Result<SingletonLock, String> {
        let lock_file = files.lock_file()?;
        // SAFETY: `GetStdHandle` takes no pointers.
        let raw_stdin = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        if raw_stdin.is_null() || raw_stdin == INVALID_HANDLE_VALUE {
            return Err("inherited dashboard claim does not match server.lock".to_owned());
        }
        // SAFETY: `raw_stdin` is this process's live standard input handle.
        let file_type = unsafe { GetFileType(raw_stdin) };
        if file_type == FILE_TYPE_DISK {
            let stdin_file = File::from(
                io::stdin()
                    .as_handle()
                    .try_clone_to_owned()
                    .map_err(|e| e.to_string())?,
            );
            if crate::platform::fs::same_file(&stdin_file, &lock_file).unwrap_or(false) {
                return Err(
                    "could not acquire inherited dashboard claim: Windows requires a claim handoff pipe"
                        .to_owned(),
                );
            }
            return Err("inherited dashboard claim does not match server.lock".to_owned());
        }
        if file_type != FILE_TYPE_PIPE {
            return Err("inherited dashboard claim does not match server.lock".to_owned());
        }
        let mut pipe = File::from(
            io::stdin()
                .as_handle()
                .try_clone_to_owned()
                .map_err(|e| e.to_string())?,
        );
        // Replace stdin with NUL and close the inherited pipe handle so only
        // this function holds it and a later handoff has clean stdio.
        let nul = OpenOptions::new()
            .read(true)
            .open("NUL")
            .map_err(|e| e.to_string())?;
        let nul_raw = nul.into_raw_handle();
        // SAFETY: `nul_raw` is a valid open handle to NUL transferred to stdin.
        if unsafe { SetStdHandle(STD_INPUT_HANDLE, nul_raw) } == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: `SetStdHandle` failed, so we still own `nul_raw`.
            unsafe { CloseHandle(nul_raw) };
            return Err(error.to_string());
        }
        // SAFETY: `GetStdHandle` takes no pointers; close `raw_stdin` only when
        // neither stdout nor stderr shares the same handle value.
        unsafe {
            if raw_stdin != GetStdHandle(STD_OUTPUT_HANDLE)
                && raw_stdin != GetStdHandle(STD_ERROR_HANDLE)
            {
                CloseHandle(raw_stdin);
            }
        }
        let mut server_pid = 0_u32;
        // SAFETY: `pipe` is open and `server_pid` is writable.
        if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server_pid) } == 0
            || server_pid == 0
            || server_pid == std::process::id()
        {
            return Err("inherited dashboard claim does not match server.lock".to_owned());
        }
        match lock_file.try_lock() {
            Ok(()) => {
                let _ = lock_file.unlock();
                return Err(
                    "could not acquire inherited dashboard claim: server.lock is not held by a predecessor"
                        .to_owned(),
                );
            }
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(error)) => {
                return Err(format!(
                    "could not acquire inherited dashboard claim: {error}"
                ));
            }
        }
        let lock_id = file_identity(&lock_file)?;
        write_message(
            &mut pipe,
            &Message::Request {
                v: PROTOCOL_VERSION,
                pid: std::process::id(),
                volume: lock_id.volume,
                file_id: lock_id.file_id,
            },
        )
        .map_err(|error| format!("could not acquire inherited dashboard claim: {error}"))?;
        let deadline = Instant::now() + timeout;
        let mut buffer = Vec::new();
        let nonce = loop {
            match poll_message(&mut pipe, &mut buffer)
                .map_err(|error| format!("could not acquire inherited dashboard claim: {error}"))?
            {
                PollMessage::Ready(Message::Released { v, nonce }) => {
                    if v != PROTOCOL_VERSION || !is_valid_nonce(&nonce) {
                        return Err(
                            "could not acquire inherited dashboard claim: invalid release message"
                                .to_owned(),
                        );
                    }
                    break nonce;
                }
                PollMessage::Ready(_) => {
                    return Err(
                        "could not acquire inherited dashboard claim: unexpected handoff message"
                            .to_owned(),
                    );
                }
                PollMessage::Closed => {
                    return Err(
                        "could not acquire inherited dashboard claim: predecessor closed handoff pipe"
                            .to_owned(),
                    );
                }
                PollMessage::Pending => {
                    if Instant::now() >= deadline {
                        return Err(
                            "could not acquire inherited dashboard claim: timed out waiting for predecessor"
                                .to_owned(),
                        );
                    }
                    thread::sleep(POLL_INTERVAL);
                }
            }
        };
        let transfer_probe = files.claim_transfer_lock()?;
        match transfer_probe.try_lock_shared() {
            Err(fs::TryLockError::WouldBlock) => {}
            Ok(()) => {
                let _ = transfer_probe.unlock();
                let _ = write_message(
                    &mut pipe,
                    &Message::Failed {
                        v: PROTOCOL_VERSION,
                        nonce,
                        error: "claim transfer lock was not held".to_owned(),
                    },
                );
                return Err(
                    "could not acquire inherited dashboard claim: transfer gate is not held"
                        .to_owned(),
                );
            }
            Err(fs::TryLockError::Error(error)) => {
                return Err(format!(
                    "could not acquire inherited dashboard claim: {error}"
                ));
            }
        }
        drop(transfer_probe);
        let lock_deadline = Instant::now() + CHILD_LOCK_RETRY_TIMEOUT;
        loop {
            match lock_file.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) if Instant::now() < lock_deadline => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(fs::TryLockError::WouldBlock) => {
                    let _ = write_message(
                        &mut pipe,
                        &Message::Failed {
                            v: PROTOCOL_VERSION,
                            nonce,
                            error: "server.lock remained locked".to_owned(),
                        },
                    );
                    return Err(
                        "could not acquire inherited dashboard claim: server.lock remained locked"
                            .to_owned(),
                    );
                }
                Err(fs::TryLockError::Error(error)) => {
                    let _ = write_message(
                        &mut pipe,
                        &Message::Failed {
                            v: PROTOCOL_VERSION,
                            nonce,
                            error: truncate_error(&error.to_string()),
                        },
                    );
                    return Err(format!(
                        "could not acquire inherited dashboard claim: {error}"
                    ));
                }
            }
        }
        if let Err(error) = write_message(
            &mut pipe,
            &Message::Acquired {
                v: PROTOCOL_VERSION,
                pid: std::process::id(),
                nonce,
            },
        ) {
            let _ = lock_file.unlock();
            return Err(format!(
                "could not acquire inherited dashboard claim: {error}"
            ));
        }
        drop(pipe);
        Ok(SingletonLock { file: lock_file })
    }

    pub(super) fn is_child_or_descendant(candidate: u32, root: u32) -> bool {
        if candidate == 0 {
            return false;
        }
        if candidate == root {
            return true;
        }
        let mut current = candidate;
        for _ in 0..16 {
            let Some(parent) = crate::platform::verified_parent(current) else {
                return false;
            };
            if parent == root {
                return true;
            }
            if parent == current {
                return false;
            }
            current = parent;
        }
        false
    }

    fn create_handoff_pipe() -> Result<(File, File), String> {
        let name = format!(
            r"\\.\pipe\namedrop-dashboard-claim-{}-{}",
            std::process::id(),
            random_hex(16)?
        );
        let wide: Vec<u16> = OsStr::new(&name).encode_wide().chain([0]).collect();
        // SAFETY: `wide` is NUL-terminated; creates a private single-instance
        // local duplex byte-mode pipe rejecting remote clients.
        let raw_server = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_BUFFER_BYTES,
                PIPE_BUFFER_BYTES,
                0,
                std::ptr::null(),
            )
        };
        if raw_server == INVALID_HANDLE_VALUE {
            return Err(format!(
                "could not create dashboard claim handoff pipe: {}",
                io::Error::last_os_error()
            ));
        }
        // SAFETY: `CreateNamedPipeW` returned a fresh handle owned only here.
        let server = unsafe { File::from_raw_handle(raw_server) };
        let client = OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&name)
            .map_err(|e| format!("could not connect dashboard claim handoff pipe: {e}"))?;
        // SAFETY: `server` is open and `client` already connected to its sole instance.
        let connected = unsafe { ConnectNamedPipe(server.as_raw_handle(), std::ptr::null_mut()) };
        if connected == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
                return Err(format!(
                    "could not confirm dashboard claim handoff pipe connection: {error}"
                ));
            }
        }
        let mut client_pid = 0_u32;
        // SAFETY: `server` is a connected named pipe handle and `client_pid` is writable.
        if unsafe { GetNamedPipeClientProcessId(server.as_raw_handle(), &mut client_pid) } == 0 {
            return Err(format!(
                "could not verify dashboard claim handoff pipe client: {}",
                io::Error::last_os_error()
            ));
        }
        if client_pid != std::process::id() {
            return Err(format!(
                "unexpected process {client_pid} connected to dashboard claim handoff pipe"
            ));
        }
        Ok((server, client))
    }

    fn file_identity(file: &File) -> Result<LockIdentity, String> {
        let (volume, id) = crate::platform::fs::identity(file).map_err(|e| e.to_string())?;
        Ok(LockIdentity {
            volume,
            file_id: crate::lower_hex(&id),
        })
    }

    fn take_buffered_line(buffer: &mut Vec<u8>) -> Result<Option<Message>, String> {
        if let Some(newline) = buffer.iter().position(|&byte| byte == b'\n') {
            if newline > MAX_MESSAGE_BYTES {
                return Err("dashboard claim handoff message exceeded limit".to_owned());
            }
            let line: Vec<u8> = buffer.drain(..=newline).collect();
            let message = serde_json::from_slice(&line[..newline])
                .map_err(|e| format!("invalid dashboard claim handoff message: {e}"))?;
            return Ok(Some(message));
        }
        if buffer.len() > MAX_MESSAGE_BYTES {
            return Err("dashboard claim handoff message exceeded limit".to_owned());
        }
        Ok(None)
    }

    fn poll_message(pipe: &mut File, buffer: &mut Vec<u8>) -> Result<PollMessage, String> {
        if let Some(message) = take_buffered_line(buffer)? {
            return Ok(PollMessage::Ready(message));
        }
        let mut available = 0_u32;
        // SAFETY: `pipe` stays open while borrowed and only the available byte count is queried.
        let ok = unsafe {
            PeekNamedPipe(
                pipe.as_raw_handle(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut available,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
                if !buffer.is_empty() {
                    return Err(
                        "dashboard claim handoff pipe closed with an incomplete message".to_owned(),
                    );
                }
                return Ok(PollMessage::Closed);
            }
            return Err(format!(
                "could not read dashboard claim handoff pipe: {error}"
            ));
        }
        if available == 0 {
            return Ok(PollMessage::Pending);
        }
        let remaining = (MAX_MESSAGE_BYTES + 1).saturating_sub(buffer.len());
        if remaining == 0 {
            return Err("dashboard claim handoff message exceeded limit".to_owned());
        }
        let to_read = (available as usize).min(remaining);
        let mut chunk = vec![0_u8; to_read];
        let read = pipe
            .read(&mut chunk)
            .map_err(|e| format!("could not read dashboard claim handoff pipe: {e}"))?;
        if read == 0 {
            if !buffer.is_empty() {
                return Err(
                    "dashboard claim handoff pipe closed with an incomplete message".to_owned(),
                );
            }
            return Ok(PollMessage::Closed);
        }
        buffer.extend_from_slice(&chunk[..read]);
        match take_buffered_line(buffer)? {
            Some(message) => Ok(PollMessage::Ready(message)),
            None => Ok(PollMessage::Pending),
        }
    }

    fn write_message(pipe: &mut File, message: &Message) -> Result<(), String> {
        let mut bytes = serde_json::to_vec(message).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        if bytes.len() > MAX_MESSAGE_BYTES + 1 {
            return Err("dashboard claim handoff message exceeded limit".to_owned());
        }
        pipe.write_all(&bytes)
            .map_err(|e| format!("could not write dashboard claim handoff message: {e}"))
    }

    fn is_valid_nonce(nonce: &str) -> bool {
        nonce.len() == 32 && nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
    }

    fn constant_time_eq(left: &str, right: &str) -> bool {
        let (a, b) = (left.as_bytes(), right.as_bytes());
        a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
    }

    fn truncate_error(error: &str) -> String {
        const LIMIT: usize = 200;
        if error.len() <= LIMIT {
            return error.to_owned();
        }
        let mut end = LIMIT;
        while end > 0 && !error.is_char_boundary(end) {
            end -= 1;
        }
        error[..end].to_owned()
    }

    #[cfg(test)]
    pub(super) fn test_pipe_pair() -> (File, File) {
        create_handoff_pipe().expect("create test handoff pipe pair")
    }

    #[cfg(test)]
    pub(super) fn test_send_released(pipe: &mut File, nonce: &str) {
        write_message(
            pipe,
            &Message::Released {
                v: PROTOCOL_VERSION,
                nonce: nonce.to_owned(),
            },
        )
        .expect("send test released message");
    }

    #[cfg(test)]
    pub(super) fn test_wait_request(pipe: &mut File, timeout: Duration) -> (u32, u64, String) {
        let deadline = Instant::now() + timeout;
        let mut buffer = Vec::new();
        loop {
            match poll_message(pipe, &mut buffer).expect("poll test request") {
                PollMessage::Ready(Message::Request {
                    v,
                    pid,
                    volume,
                    file_id,
                }) => {
                    assert_eq!(v, PROTOCOL_VERSION);
                    return (pid, volume, file_id);
                }
                PollMessage::Ready(other) => panic!("unexpected test message: {other:?}"),
                PollMessage::Closed => panic!("test pipe closed before request"),
                PollMessage::Pending => {
                    assert!(Instant::now() < deadline, "timed out waiting for request");
                    thread::sleep(POLL_INTERVAL);
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn test_send_request_raw(pipe: &mut File, pid: u32, volume: u64, file_id: &str) {
        write_message(
            pipe,
            &Message::Request {
                v: PROTOCOL_VERSION,
                pid,
                volume,
                file_id: file_id.to_owned(),
            },
        )
        .expect("send test request");
    }

    #[cfg(test)]
    pub(super) fn test_wait_released(pipe: &mut File, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        let mut buffer = Vec::new();
        loop {
            match poll_message(pipe, &mut buffer).expect("poll test released") {
                PollMessage::Ready(Message::Released { v, nonce }) => {
                    assert_eq!(v, PROTOCOL_VERSION);
                    return nonce;
                }
                PollMessage::Ready(other) => panic!("unexpected test message: {other:?}"),
                PollMessage::Closed => panic!("test pipe closed before release"),
                PollMessage::Pending => {
                    assert!(Instant::now() < deadline, "timed out waiting for release");
                    thread::sleep(POLL_INTERVAL);
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn test_lock_identity(files: &ServerFiles) -> (u64, String) {
        let lock = files.lock_file().expect("open test server.lock");
        let id = file_identity(&lock).expect("read test server.lock identity");
        (id.volume, id.file_id)
    }

    #[cfg(test)]
    pub(super) fn test_stdin_is_pipe() -> bool {
        // SAFETY: `GetStdHandle` takes no pointers.
        let raw = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            return false;
        }
        // SAFETY: `raw` is this process's live stdin handle.
        unsafe { GetFileType(raw) == FILE_TYPE_PIPE }
    }
}

fn fresh(path: &Path) -> bool {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| {
            SystemTime::now()
                .duration_since(modified)
                .is_ok_and(|age| age < ENTRY_TTL)
        })
}

pub(super) fn private_file(path: &Path) -> Result<File, String> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// The dashboard session current now, without minting one. None once it
/// rotated away or before any dashboard ran, which voids every review grant.
pub(crate) fn current_operator_session(
    state: &Path,
) -> Option<crate::store::coordination_review::OperatorSession> {
    let secret = fs::read_to_string(state.join("dashboard").join("session")).ok()?;
    (secret.len() == 64)
        .then(|| crate::store::coordination_review::OperatorSession::of_secret(&secret))
}

pub(crate) fn random_hex(bytes: usize) -> Result<String, String> {
    let mut buffer = vec![0u8; bytes];
    for chunk in buffer.chunks_mut(256) {
        crate::platform::fill_random(chunk)
            .map_err(|e| format!("could not read randomness: {e}"))?;
    }
    Ok(buffer.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Opens the directory at absolute `path` with no link anywhere in it.
#[cfg(windows)]
pub(super) fn open_directory(path: &Path) -> io::Result<File> {
    use crate::platform::fs::{O_DIRECTORY, O_NOFOLLOW};
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory path must be absolute",
        ));
    }
    let mut walked = PathBuf::new();
    for component in path.components() {
        walked.push(component);
        match component {
            Component::Prefix(_) | Component::RootDir => continue,
            Component::Normal(_) => {}
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid directory component",
                ));
            }
        }
        let metadata = fs::symlink_metadata(&walked)?;
        if metadata.is_symlink() || !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "directory path holds a link or a file",
            ));
        }
    }
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(O_DIRECTORY | O_NOFOLLOW)
        .open(path)?;
    if !directory.metadata()?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    Ok(directory)
}

#[cfg(unix)]
pub(super) fn open_directory(path: &Path) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory path must be absolute",
        ));
    }
    #[cfg(target_os = "linux")]
    let search = libc::O_PATH;
    #[cfg(target_os = "macos")]
    let search = libc::O_SEARCH;
    let flags = search | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let fd = unsafe { libc::open(c"/".as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut directory = unsafe { File::from_raw_fd(fd) };
    for component in path.components() {
        let Component::Normal(name) = component else {
            if component == Component::RootDir {
                continue;
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid directory component",
            ));
        };
        let name = CString::new(name.as_bytes())?;
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // openat returned a new owned descriptor.
        directory = unsafe { File::from_raw_fd(fd) };
    }
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            c".".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_require_success_or_explicit_flag_rejection() {
        for flag in ["--inherit-claim", "--ui"] {
            assert!(
                capability_supported(
                    crate::platform::testing::exit_status(0),
                    b"Usage: namedrop",
                    flag
                )
                .unwrap()
            );
            let old = format!("error: unexpected argument '{flag}' found\n");
            assert!(
                !capability_supported(
                    crate::platform::testing::exit_status(64),
                    old.as_bytes(),
                    flag
                )
                .unwrap()
            );
            for output in [
                b"error: unexpected argument '--other' found".as_slice(),
                b"could not acquire --inherit-claim",
                b"dashboard successor closed its readiness pipe",
            ] {
                assert!(
                    capability_supported(crate::platform::testing::exit_status(69), output, flag)
                        .is_err()
                );
            }
        }
    }

    #[cfg(windows)]
    mod windows_claim_handoff_tests {
        use super::*;
        use std::{
            os::windows::io::AsHandle,
            sync::{
                Arc,
                atomic::{AtomicBool, AtomicUsize, Ordering},
            },
        };

        const STATE_ENV: &str = "NAMEDROP_TEST_CLAIM_HANDOFF_STATE";
        const MODE_ENV: &str = "NAMEDROP_TEST_CLAIM_HANDOFF_MODE";
        const READY_ENV: &str = "NAMEDROP_TEST_CLAIM_HANDOFF_READY";
        const RELEASE_ENV: &str = "NAMEDROP_TEST_CLAIM_HANDOFF_RELEASE";

        struct TempDir(PathBuf);

        impl TempDir {
            fn new(label: &str) -> Self {
                let path = std::env::temp_dir().join(format!(
                    "namedrop-claim-handoff-{label}-{}-{}",
                    std::process::id(),
                    random_hex(6).unwrap()
                ));
                fs::create_dir_all(&path).unwrap();
                Self(path)
            }

            fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for TempDir {
            fn drop(&mut self) {
                let deadline = Instant::now() + Duration::from_secs(5);
                while fs::remove_dir_all(&self.0).is_err() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(20));
                }
            }
        }

        struct ChildGuard(Option<std::process::Child>);

        impl ChildGuard {
            fn new(child: std::process::Child) -> Self {
                Self(Some(child))
            }

            fn id(&self) -> u32 {
                self.0.as_ref().unwrap().id()
            }

            fn kill_and_wait(&mut self) {
                if let Some(mut child) = self.0.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }

            fn wait_output(&mut self) -> std::process::Output {
                self.0.take().unwrap().wait_with_output().unwrap()
            }
        }

        impl Drop for ChildGuard {
            fn drop(&mut self) {
                self.kill_and_wait();
            }
        }

        fn spawn_helper(
            test_name: &str,
            state: &Path,
            mode: &str,
            stdin: Stdio,
            ready: Option<&Path>,
            release: Option<&Path>,
        ) -> ChildGuard {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    &format!(
                        "dashboard::server_files::tests::windows_claim_handoff_tests::{test_name}"
                    ),
                    "--nocapture",
                ])
                .env(STATE_ENV, state)
                .env(MODE_ENV, mode)
                .stdin(stdin)
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            if let Some(ready) = ready {
                command.env(READY_ENV, ready);
            }
            if let Some(release) = release {
                command.env(RELEASE_ENV, release);
            }
            let child = command.spawn().unwrap();
            drop(command);
            ChildGuard::new(child)
        }

        fn clone_stdin_file() -> File {
            File::from(io::stdin().as_handle().try_clone_to_owned().unwrap())
        }

        #[test]
        fn transfers_exclusivity_across_processes_and_releases_on_crash() {
            if let Ok(mode) = std::env::var(MODE_ENV) {
                let state = PathBuf::from(std::env::var_os(STATE_ENV).unwrap());
                let files = ServerFiles::at(&state).unwrap();
                assert_eq!(mode, "adopt_and_hold");
                let _claim = files.inherit_claim().expect("child must inherit claim");
                assert!(
                    !windows_handoff::test_stdin_is_pipe(),
                    "stdin must be redirected to NUL after claim handoff"
                );
                assert!(
                    files.claim().unwrap().is_none(),
                    "server.lock must stay exclusively held by child"
                );
                let ready = PathBuf::from(std::env::var_os(READY_ENV).unwrap());
                fs::write(&ready, "ready").unwrap();
                let release = PathBuf::from(std::env::var_os(RELEASE_ENV).unwrap());
                let deadline = Instant::now() + Duration::from_secs(30);
                while !release.exists() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(10));
                }
                std::process::exit(0);
            }

            let temp = TempDir::new("transfer");
            let state = temp.path().join("state");
            let files = ServerFiles::at(&state).unwrap();
            let claim = files.claim().unwrap().expect("initial claim");
            let ready = temp.path().join("ready");
            let release = temp.path().join("release");

            let stop_contender = Arc::new(AtomicBool::new(false));
            let checks = Arc::new(AtomicUsize::new(0));
            let contender = {
                let files = files.clone();
                let stop = Arc::clone(&stop_contender);
                let checks = Arc::clone(&checks);
                thread::spawn(move || {
                    while !stop.load(Ordering::Acquire) {
                        assert!(
                            files.claimed().unwrap(),
                            "claimed() observed a gap during claim handoff"
                        );
                        assert!(
                            files.claim().unwrap().is_none(),
                            "contender stole server.lock during claim handoff"
                        );
                        checks.fetch_add(1, Ordering::Relaxed);
                        thread::yield_now();
                    }
                })
            };

            let (mut server, client_pipe) =
                windows_handoff::ClaimHandoffServer::prepare(claim).unwrap();
            let mut child = spawn_helper(
                "transfers_exclusivity_across_processes_and_releases_on_crash",
                &state,
                "adopt_and_hold",
                Stdio::from(client_pipe),
                Some(&ready),
                Some(&release),
            );
            let deadline = Instant::now() + Duration::from_secs(10);
            let adopted_pid = loop {
                if let Some(pid) = server.poll(&files, child.id(), deadline).unwrap() {
                    break pid;
                }
                assert!(Instant::now() < deadline, "handoff did not complete");
                thread::sleep(Duration::from_millis(5));
            };
            assert_eq!(adopted_pid, child.id());
            assert!(server.is_completed());
            drop(server);

            let ready_deadline = Instant::now() + Duration::from_secs(5);
            while !ready.exists() && Instant::now() < ready_deadline {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(ready.exists(), "child did not confirm holding the claim");

            // Keep contender hammering after parent dropped its handles.
            thread::sleep(Duration::from_millis(100));
            stop_contender.store(true, Ordering::Release);
            contender.join().unwrap();
            assert!(checks.load(Ordering::Relaxed) > 0);

            // Simulate successor crash: Windows must release server.lock immediately.
            child.kill_and_wait();
            assert!(!files.claimed().unwrap(), "crash must release claim");
            let reclaimed = files.claim().unwrap();
            assert!(reclaimed.is_some(), "new server must be able to claim lock");
        }

        #[test]
        fn validates_stdin_and_rejects_forged_or_cancelled_handoffs() {
            if let Ok(mode) = std::env::var(MODE_ENV) {
                let state = PathBuf::from(std::env::var_os(STATE_ENV).unwrap());
                let files = ServerFiles::at(&state).unwrap();
                let result = match mode.as_str() {
                    "inherit_err" => files.inherit_claim(),
                    "inherit_short_timeout" => windows_handoff::inherit_claim_with_timeout(
                        &files,
                        Duration::from_millis(200),
                    ),
                    other => panic!("unexpected mode {other}"),
                };
                match result {
                    Ok(_) => {
                        eprintln!("UNEXPECTED_SUCCESS");
                        std::process::exit(1);
                    }
                    Err(error) => {
                        eprintln!("ERR:{error}");
                        std::process::exit(0);
                    }
                }
            }

            let temp = TempDir::new("validate");
            let state = temp.path().join("state");
            let files = ServerFiles::at(&state).unwrap();

            // 1. Stdio::null() is rejected as non-matching.
            let mut child = spawn_helper(
                "validates_stdin_and_rejects_forged_or_cancelled_handoffs",
                &state,
                "inherit_err",
                Stdio::null(),
                None,
                None,
            );
            let out = child.wait_output();
            assert!(out.status.success(), "{out:?}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains("does not match server.lock"), "{stderr}");

            // 2. Foreign disk file on stdin is rejected as non-matching.
            let foreign_path = temp.path().join("foreign.lock");
            fs::write(&foreign_path, "other").unwrap();
            let foreign = File::open(&foreign_path).unwrap();
            let mut child = spawn_helper(
                "validates_stdin_and_rejects_forged_or_cancelled_handoffs",
                &state,
                "inherit_err",
                Stdio::from(foreign),
                None,
                None,
            );
            let out = child.wait_output();
            assert!(out.status.success(), "{out:?}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains("does not match server.lock"), "{stderr}");

            // 3. Separately opened server.lock disk handle is rejected while held.
            let owner = files.claim().unwrap().expect("owner claim");
            let separate = files.lock_file().unwrap();
            let mut child = spawn_helper(
                "validates_stdin_and_rejects_forged_or_cancelled_handoffs",
                &state,
                "inherit_err",
                Stdio::from(separate),
                None,
                None,
            );
            let out = child.wait_output();
            assert!(out.status.success(), "{out:?}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("could not acquire inherited dashboard claim"),
                "{stderr}"
            );
            drop(owner);

            // 4. Duplex pipe when no predecessor holds server.lock is rejected.
            let (_server_pipe, client_pipe) = windows_handoff::test_pipe_pair();
            let mut child = spawn_helper(
                "validates_stdin_and_rejects_forged_or_cancelled_handoffs",
                &state,
                "inherit_err",
                Stdio::from(client_pipe),
                None,
                None,
            );
            let out = child.wait_output();
            assert!(out.status.success(), "{out:?}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains("server.lock is not held"), "{stderr}");
            assert!(!files.claimed().unwrap());

            // 5. Forged release without holding claim-transfer.lock is rejected.
            let owner = files.claim().unwrap().expect("owner claim");
            let (mut server_pipe, client_pipe) = windows_handoff::test_pipe_pair();
            let mut child = spawn_helper(
                "validates_stdin_and_rejects_forged_or_cancelled_handoffs",
                &state,
                "inherit_err",
                Stdio::from(client_pipe),
                None,
                None,
            );
            let _ = windows_handoff::test_wait_request(&mut server_pipe, Duration::from_secs(5));
            drop(owner);
            windows_handoff::test_send_released(&mut server_pipe, &"ab".repeat(16));
            let out = child.wait_output();
            assert!(out.status.success(), "{out:?}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains("transfer gate is not held"), "{stderr}");
            assert!(!files.claimed().unwrap());

            // 6. Cancelled handoff (parent closes pipe before release) fails promptly.
            let owner = files.claim().unwrap().expect("owner claim");
            let (mut server_pipe, client_pipe) = windows_handoff::test_pipe_pair();
            let mut child = spawn_helper(
                "validates_stdin_and_rejects_forged_or_cancelled_handoffs",
                &state,
                "inherit_err",
                Stdio::from(client_pipe),
                None,
                None,
            );
            let _ = windows_handoff::test_wait_request(&mut server_pipe, Duration::from_secs(5));
            drop(server_pipe);
            let out = child.wait_output();
            assert!(out.status.success(), "{out:?}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("predecessor closed handoff pipe"),
                "{stderr}"
            );
            drop(owner);

            // 7. Stalled parent times out cleanly without hanging the successor.
            let owner = files.claim().unwrap().expect("owner claim");
            let (mut server_pipe, client_pipe) = windows_handoff::test_pipe_pair();
            let started = Instant::now();
            let mut child = spawn_helper(
                "validates_stdin_and_rejects_forged_or_cancelled_handoffs",
                &state,
                "inherit_short_timeout",
                Stdio::from(client_pipe),
                None,
                None,
            );
            let _ = windows_handoff::test_wait_request(&mut server_pipe, Duration::from_secs(5));
            let out = child.wait_output();
            assert!(out.status.success(), "{out:?}");
            assert!(started.elapsed() < Duration::from_secs(5));
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("timed out waiting for predecessor"),
                "{stderr}"
            );
            drop(server_pipe);
            drop(owner);
        }

        #[test]
        fn recovers_from_mismatch_early_exit_crash_and_ack_timeout() {
            if let Ok(mode) = std::env::var(MODE_ENV) {
                let state = PathBuf::from(std::env::var_os(STATE_ENV).unwrap());
                let files = ServerFiles::at(&state).unwrap();
                match mode.as_str() {
                    "exit_immediately" => std::process::exit(42),
                    "wrong_file_id" => {
                        let mut pipe = clone_stdin_file();
                        windows_handoff::test_send_request_raw(
                            &mut pipe,
                            std::process::id(),
                            0,
                            &"0".repeat(32),
                        );
                        thread::sleep(Duration::from_secs(5));
                        std::process::exit(0);
                    }
                    "crash_after_release" => {
                        let mut pipe = clone_stdin_file();
                        let (volume, file_id) = windows_handoff::test_lock_identity(&files);
                        windows_handoff::test_send_request_raw(
                            &mut pipe,
                            std::process::id(),
                            volume,
                            &file_id,
                        );
                        let _nonce =
                            windows_handoff::test_wait_released(&mut pipe, Duration::from_secs(5));
                        std::process::exit(1);
                    }
                    "stall_after_release" => {
                        let mut pipe = clone_stdin_file();
                        let (volume, file_id) = windows_handoff::test_lock_identity(&files);
                        windows_handoff::test_send_request_raw(
                            &mut pipe,
                            std::process::id(),
                            volume,
                            &file_id,
                        );
                        let _nonce =
                            windows_handoff::test_wait_released(&mut pipe, Duration::from_secs(5));
                        thread::sleep(Duration::from_secs(30));
                        std::process::exit(0);
                    }
                    other => panic!("unexpected mode {other}"),
                }
            }

            let temp = TempDir::new("recover");
            let state = temp.path().join("state");
            let files = ServerFiles::at(&state).unwrap();

            // 1. Early exit before request releases lock cleanly.
            {
                let claim = files.claim().unwrap().expect("claim 1");
                let (mut server, client_pipe) =
                    windows_handoff::ClaimHandoffServer::prepare(claim).unwrap();
                let mut child = spawn_helper(
                    "recovers_from_mismatch_early_exit_crash_and_ack_timeout",
                    &state,
                    "exit_immediately",
                    Stdio::from(client_pipe),
                    None,
                    None,
                );
                let deadline = Instant::now() + Duration::from_secs(5);
                let error = loop {
                    match server.poll(&files, child.id(), deadline) {
                        Ok(None) => {
                            assert!(Instant::now() < deadline);
                            thread::sleep(Duration::from_millis(5));
                        }
                        Ok(Some(_)) => panic!("early exit must not complete"),
                        Err(error) => break error,
                    }
                };
                assert!(error.contains("before requesting the claim"), "{error}");
                server.close_pipe();
                child.kill_and_wait();
                drop(server);
                assert!(!files.claimed().unwrap());
                assert!(files.claim().unwrap().is_some());
            }

            // 2. Wrong server.lock identity is rejected while server.lock remains held.
            {
                let claim = files.claim().unwrap().expect("claim 2");
                let (mut server, client_pipe) =
                    windows_handoff::ClaimHandoffServer::prepare(claim).unwrap();
                let mut child = spawn_helper(
                    "recovers_from_mismatch_early_exit_crash_and_ack_timeout",
                    &state,
                    "wrong_file_id",
                    Stdio::from(client_pipe),
                    None,
                    None,
                );
                let deadline = Instant::now() + Duration::from_secs(5);
                let error = loop {
                    match server.poll(&files, child.id(), deadline) {
                        Ok(None) => {
                            assert!(Instant::now() < deadline);
                            thread::sleep(Duration::from_millis(5));
                        }
                        Ok(Some(_)) => panic!("wrong lock identity must not complete"),
                        Err(error) => break error,
                    }
                };
                assert!(error.contains("different server.lock"), "{error}");
                assert!(
                    files.claimed().unwrap(),
                    "predecessor must keep claim locked when rejecting invalid request"
                );
                server.close_pipe();
                child.kill_and_wait();
                drop(server);
                assert!(!files.claimed().unwrap());
                assert!(files.claim().unwrap().is_some());
            }

            // 3. Crash after release aborts cleanly and releases transfer + server locks.
            {
                let claim = files.claim().unwrap().expect("claim 3");
                let (mut server, client_pipe) =
                    windows_handoff::ClaimHandoffServer::prepare(claim).unwrap();
                let mut child = spawn_helper(
                    "recovers_from_mismatch_early_exit_crash_and_ack_timeout",
                    &state,
                    "crash_after_release",
                    Stdio::from(client_pipe),
                    None,
                    None,
                );
                let deadline = Instant::now() + Duration::from_secs(5);
                let error = loop {
                    match server.poll(&files, child.id(), deadline) {
                        Ok(None) => {
                            assert!(Instant::now() < deadline);
                            thread::sleep(Duration::from_millis(5));
                        }
                        Ok(Some(_)) => panic!("crash after release must not complete"),
                        Err(error) => break error,
                    }
                };
                assert!(
                    error.contains("before confirming claim acquisition"),
                    "{error}"
                );
                server.close_pipe();
                child.kill_and_wait();
                drop(server);
                assert!(!files.claimed().unwrap());
                assert!(files.claim().unwrap().is_some());
            }

            // 4. Stalled child after release times out, gets killed, and releases all locks.
            {
                let claim = files.claim().unwrap().expect("claim 4");
                let (mut server, client_pipe) =
                    windows_handoff::ClaimHandoffServer::prepare(claim).unwrap();
                let mut child = spawn_helper(
                    "recovers_from_mismatch_early_exit_crash_and_ack_timeout",
                    &state,
                    "stall_after_release",
                    Stdio::from(client_pipe),
                    None,
                    None,
                );
                let deadline = Instant::now() + Duration::from_secs(5);
                let error = loop {
                    match server.poll_with_ack_timeout(
                        &files,
                        child.id(),
                        deadline,
                        Duration::from_millis(200),
                    ) {
                        Ok(None) => {
                            assert!(Instant::now() < deadline);
                            thread::sleep(Duration::from_millis(5));
                        }
                        Ok(Some(_)) => panic!("stalled child must not complete"),
                        Err(error) => break error,
                    }
                };
                assert!(
                    error.contains("did not confirm claim acquisition in time"),
                    "{error}"
                );
                server.close_pipe();
                child.kill_and_wait();
                drop(server);
                assert!(!files.claimed().unwrap());
                assert!(files.claim().unwrap().is_some());
            }
        }
    }
}
