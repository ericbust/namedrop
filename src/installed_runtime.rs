//! Stable command paths and shared-package ownership across compatible updates.
pub(crate) mod helpers;
pub(crate) mod packages;
pub(crate) mod retirement;
pub(crate) use packages::{PackageLease, Writer, package_guard};
pub use retirement::{
    Removal, RemovedHost, Retirement, begin_removal, retirement, standalone, stop_removed_helpers,
};
#[cfg(test)]
pub(crate) fn test_package_lease() -> PackageLease {
    PackageLease::development()
}
#[cfg(unix)]
use crate::platform::fs::MetadataExt;
use crate::platform::fs::OpenOptionsExt;
use sha2::Digest;
use std::{
    env,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock},
};

/// Hold across the command, including dispatch and shared package writes. The
/// updater takes the exclusive lock while old commands drain and state migrates.
/// `wait` bounds how long to queue behind an update; `None` waits for it.
pub fn command_guard(
    state: &std::path::Path,
    wait: Option<std::time::Duration>,
) -> Result<Option<fs::File>, String> {
    command_guard_inner(state, wait, false)
}

pub fn command_guard_allow_removed(
    state: &std::path::Path,
    wait: Option<std::time::Duration>,
) -> Result<Option<fs::File>, String> {
    command_guard_inner(state, wait, true)
}

fn command_guard_inner(
    state: &std::path::Path,
    wait: Option<std::time::Duration>,
    allow_removed: bool,
) -> Result<Option<fs::File>, String> {
    retirement::check(state, allow_removed)?;
    let runtime = state.join("runtime");
    if !runtime.is_dir() {
        return Ok(None);
    }
    let path = runtime.join("commands.lock");
    if fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.is_file()) {
        return Err("runtime command lock is not a regular file".into());
    }
    let guard = fs::OpenOptions::new()
        .read(true)
        .custom_flags(crate::platform::fs::O_NOFOLLOW | crate::platform::fs::O_NONBLOCK)
        .open(&path)
        .or_else(|error| {
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(error);
            }
            fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .mode(0o600)
                .custom_flags(crate::platform::fs::O_NOFOLLOW | crate::platform::fs::O_NONBLOCK)
                .open(&path)
        })
        .map_err(|error| error.to_string())?;
    if !guard
        .metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("runtime command lock is not a regular file".into());
    }
    match wait {
        None => guard.lock_shared().map_err(|error| error.to_string())?,
        Some(wait) => {
            let deadline = std::time::Instant::now() + wait;
            loop {
                match guard.try_lock_shared() {
                    Ok(()) => break,
                    Err(fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    Err(fs::TryLockError::WouldBlock) => {
                        return Err(
                            "Namedrop is still updating; try again when it finishes.".into()
                        );
                    }
                    Err(fs::TryLockError::Error(error)) => return Err(error.to_string()),
                }
            }
        }
    }
    retirement::check(state, allow_removed)?;
    if fs::symlink_metadata(runtime.join("migration.json")).is_ok() {
        return Err(interrupted(state));
    }
    Ok(Some(guard))
}

/// The refusal while `migration.json` waits for the next runtime.py run,
/// worded for the host whose install that run is.
fn interrupted(state: &std::path::Path) -> String {
    if retirement::standalone(state).unwrap_or(false) {
        "Namedrop installation was interrupted. Run sh scripts/install.sh again to finish; this command made no changes.".into()
    } else {
        "Namedrop activation was interrupted. Reopen Update Namedrop to finish; this command made no changes.".into()
    }
}

/// A long-lived process that holds the command gate calls this right after
/// taking it: once an update has selected another runtime, it runs the
/// selected one with its own arguments instead of touching migrated state.
/// It returns only when this process is the selected runtime, or with the
/// reason the selected one could not start.
pub fn reexec_if_replaced(state: &std::path::Path) -> Result<(), String> {
    use crate::platform::process::CommandExt;
    match replacement(state)? {
        Some(mut command) => Err(command.exec().to_string()),
        None => Ok(()),
    }
}

/// The command that runs the selected runtime with this process's own
/// arguments, once an update has selected another runtime.
pub(crate) fn replacement(state: &Path) -> Result<Option<Command>, String> {
    let launcher = state.join("runtime/namedrop");
    if !launcher.exists() {
        forget_reexec_attempt();
        return Ok(None);
    }
    Ok(
        reexec_command(&launcher, &state.join("runtime/current/namedrop"))?.map(|mut command| {
            command.args(env::args_os().skip(1));
            command
        }),
    )
}

pub(crate) fn reexec_command(launcher: &Path, selected: &Path) -> Result<Option<Command>, String> {
    let identity = ExecutableIdentity::read(selected).map_err(|error| {
        format!(
            "Could not read the selected runtime {}: {error}",
            selected.display()
        )
    })?;
    let mut previous = incoming_reexec().lock().unwrap();
    if identity.is_running() {
        previous.take();
        return Ok(None);
    }

    // A retry of a rejected hop must wait for a different selection.
    let attempt = reexec_attempt_marker(identity);
    if previous.as_ref() == Some(&attempt) {
        let selected =
            crate::platform::fs::canonicalize(selected).unwrap_or_else(|_| selected.to_path_buf());
        return Err(format!(
            "The launcher did not select {}. The previous executable is still running.",
            selected.display()
        ));
    }
    previous.take();
    let mut command = Command::new(launcher);
    command.env(REEXEC_ATTEMPT, attempt);
    Ok(Some(command))
}

pub const REEXEC_ATTEMPT: &str = "NAMEDROP_RUNTIME_REEXEC";
static INCOMING_REEXEC: OnceLock<Mutex<Option<OsString>>> = OnceLock::new();

pub fn remember_reexec_attempt(attempt: Option<OsString>) {
    let _ = INCOMING_REEXEC.set(Mutex::new(attempt));
}

fn incoming_reexec() -> &'static Mutex<Option<OsString>> {
    INCOMING_REEXEC.get_or_init(|| Mutex::new(env::var_os(REEXEC_ATTEMPT)))
}

pub(crate) fn forget_reexec_attempt() {
    incoming_reexec().lock().unwrap().take();
}

fn reexec_attempt_marker(identity: ExecutableIdentity) -> OsString {
    format!(
        "{}:{}:{}",
        std::process::id(),
        identity.device,
        identity.inode
    )
    .into()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ExecutableIdentity {
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(windows)]
    inode: u128,
}

impl ExecutableIdentity {
    #[cfg(windows)]
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        let (device, inode) = crate::platform::fs::identity(&fs::File::open(path)?)?;
        Ok(Self {
            device,
            inode: u128::from_le_bytes(inode),
        })
    }

    #[cfg(unix)]
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    pub(crate) fn running() -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            // The kernel link can still be statted after its file is unlinked.
            Self::read(Path::new("/proc/self/exe"))
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::read(&executable_image()?)
        }
    }

    pub(crate) fn matches(self, other: Option<Self>) -> bool {
        other == Some(self)
    }

    fn is_running(self) -> bool {
        self.matches(Self::running().ok())
    }
}

pub fn running_executable_matches(path: &Path) -> io::Result<bool> {
    Ok(ExecutableIdentity::read(path)?.is_running())
}

/// The running executable image. On macOS current_exe can point through the
/// movable runtime/current link, whereas libproc reports the executable vnode.
pub fn executable_image() -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use crate::mux::processes::{LocalProcesses, ThisMachine};
        ThisMachine
            .executable(std::process::id())
            .ok_or_else(|| io::Error::other("could not read the running executable image"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        env::current_exe().and_then(crate::platform::fs::canonicalize)
    }
}

/// The state directory this installed runtime belongs to, or `None` for a
/// build that runs outside a runtime directory.
pub fn own_state() -> Option<PathBuf> {
    directory()
        .ok()
        .flatten()
        .and_then(|runtime| runtime.parent().map(std::path::Path::to_path_buf))
}

pub(crate) fn directory() -> Result<Option<PathBuf>, String> {
    let executable = executable_image().map_err(|error| error.to_string())?;
    let Some(release) = executable.parent() else {
        return Ok(None);
    };
    let Some(releases) = release.parent() else {
        return Ok(None);
    };
    if executable.file_name().is_none_or(|name| name != "namedrop")
        || releases.file_name().is_none_or(|name| name != "releases")
        || !release
            .file_name()
            .is_some_and(|name| is_release_name(&name.to_string_lossy()))
    {
        return Ok(None);
    }
    let Some(runtime) = releases.parent() else {
        return Ok(None);
    };
    let contract: serde_json::Value = serde_json::from_slice(
        &fs::read(release.join("runtime.json")).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    if contract
        != serde_json::from_str::<serde_json::Value>(include_str!("../runtime.json"))
            .map_err(|error| error.to_string())?
    {
        return Err(
            "the running runtime snapshot has an inconsistent compatibility declaration".into(),
        );
    }
    Ok(Some(runtime.to_path_buf()))
}

fn is_release_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|c| c.is_ascii_hexdigit())
}

pub(crate) struct StaleRelease {
    pub root: PathBuf,
    pub built: PathBuf,
    pub active_digest: String,
}

pub(crate) fn stale_release(
    state: &std::path::Path,
    plugin_root: impl FnOnce() -> Option<PathBuf>,
) -> Option<StaleRelease> {
    let runtime = state.join("runtime");
    if !fs::symlink_metadata(runtime.join("namedrop")).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let target = fs::read_link(runtime.join("current")).ok()?;
    let active_digest = target.strip_prefix("releases").ok()?.to_str()?;
    if !is_release_name(active_digest) {
        return None;
    }
    let active_len = fs::metadata(runtime.join("current/namedrop")).ok()?.len();
    let root = plugin_root()?;
    let built = staged_executable(&root);
    let built_len = fs::symlink_metadata(&built)
        .ok()
        .filter(|m| m.is_file())?
        .len();
    let same = built_len == active_len && sha256_hex(&built).ok()? == active_digest;
    (!same).then(|| StaleRelease {
        root,
        built,
        active_digest: active_digest.to_owned(),
    })
}

fn staged_executable(root: &std::path::Path) -> PathBuf {
    root.join("bin/namedrop")
}

fn sha256_hex(path: &std::path::Path) -> std::io::Result<String> {
    Ok(crate::lower_hex(&sha2::Sha256::digest(fs::read(path)?)))
}

/// The launcher remains a regular, stable path so cached hooks and exact command
/// permission rules survive replacement of the managed source checkout.
pub fn executable() -> Result<PathBuf, String> {
    match directory()? {
        Some(runtime) => {
            let launcher = runtime.join("namedrop");
            if !fs::symlink_metadata(&launcher).is_ok_and(|metadata| metadata.is_file()) {
                return Err(
                    "the stable runtime launcher is missing or is not a regular file".into(),
                );
            }
            Ok(launcher)
        }
        None => std::env::current_exe()
            .and_then(crate::platform::fs::canonicalize)
            .map_err(|error| error.to_string()),
    }
}

/// A live update must keep every host entrypoint behind the stable launcher.
pub fn validate_update_manifest(path: &std::path::Path) -> Result<(), String> {
    let manifest = fs::read_to_string(path)
        .map_err(|error| error.to_string())?
        .parse::<toml_edit::DocumentMut>()
        .map_err(|error| error.to_string())?;
    if manifest.get("id").and_then(toml_edit::Item::as_str) != Some("namedrop") {
        return Err("update manifest is not Namedrop".into());
    }
    for section in ["startup", "actions", "panes", "events"] {
        let entries = manifest
            .get(section)
            .and_then(toml_edit::Item::as_array_of_tables)
            .ok_or_else(|| format!("update manifest has no {section}"))?;
        for entry in entries {
            let args = entry
                .get("command")
                .and_then(toml_edit::Item::as_array)
                .ok_or("update entrypoint has no command")?
                .iter()
                .map(toml_edit::Value::as_str)
                .collect::<Option<Vec<_>>>()
                .ok_or("update command is not a string array")?;
            // The Windows PTY has its own PATH. Only its panes use
            // the fixed executable in the Windows package directly.
            if section == "panes"
                && entry
                    .get("platforms")
                    .and_then(toml_edit::Item::as_array)
                    .is_some_and(|p| {
                        p.len() == 1
                            && p.get(0).and_then(toml_edit::Value::as_str) == Some("windows")
                    })
                && matches!(
                    args.as_slice(),
                    ["./bin/namedrop.exe", "--windows-tab", "setup" | "update"]
                        | ["./bin/namedrop.exe", "ui", "run"]
                        | [
                            "./bin/namedrop.exe",
                            "ui",
                            "run",
                            "manage" | "doctor" | "status" | "tour"
                        ]
                )
            {
                continue;
            }
            if !matches!(
                args.as_slice(),
                ["sh", "./scripts/run.sh", ..]
                    | ["python", "./scripts/run.py", ..]
                    | ["sh", "./scripts/setup.sh", "activate", "--keep-open"]
                    | ["sh", "./scripts/update.sh"]
                    | ["sh", "./scripts/update.sh", "--open"]
            ) {
                return Err(format!(
                    "{section} entrypoint bypasses the stable runtime launcher"
                ));
            }
        }
    }
    Ok(())
}

/// The `ND-INSTALL-002` refusal this runtime's package refresh would report,
/// read without a lock or a write, for the status hook to print.
pub fn package_refusal(home: Option<&std::path::Path>, state: &std::path::Path) -> Option<String> {
    packages::refusal_notice(home, state)
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod image_tests;
