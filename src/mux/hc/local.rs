use crate::platform::net::LocalStream;
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};
/// Other Unix systems name the peer by calls this code does not make, so no
/// server is proved local there.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
pub(crate) fn peer_pid(_stream: &LocalStream) -> io::Result<u32> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "this system's Unix sockets name no peer pid that Namedrop reads",
    ))
}

/// The process at the other end of `stream`. A forwarder's peer is the
/// forwarder, not the server behind it. On macOS that is the last process
/// to use the server's end, and on Linux the process that called `listen`,
/// which for `herdr-core` are both the server.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn peer_pid(stream: &LocalStream) -> io::Result<u32> {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "macos")]
    let (level, option, mut pid) = (libc::SOL_LOCAL, libc::LOCAL_PEERPID, 0 as libc::pid_t);
    #[cfg(target_os = "linux")]
    let (level, option, mut pid) = (
        libc::SOL_SOCKET,
        libc::SO_PEERCRED,
        libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        },
    );
    let mut length = std::mem::size_of_val(&pid) as libc::socklen_t;
    // SAFETY: `pid` is a writable value of `length` bytes, the type this
    // option fills, and the descriptor stays open while `stream` is borrowed.
    let read = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            level,
            option,
            (&raw mut pid).cast(),
            &raw mut length,
        )
    };
    if read != 0 {
        return Err(io::Error::last_os_error());
    }
    #[cfg(target_os = "linux")]
    let pid = pid.pid;
    u32::try_from(pid).map_err(|_| io::Error::other(format!("the peer pid {pid} is not a pid")))
}

/// The process that serves the named pipe `stream` is connected to.
#[cfg(windows)]
pub(crate) fn peer_pid(stream: &LocalStream) -> io::Result<u32> {
    stream.server_pid()
}

/// The peer pid of one non-blocking connect to `socket`, which sends
/// nothing and closes at once. A listener whose queue is full refuses or
/// would block at once, and a connect that has not completed `within` fails
/// `TimedOut`.
pub(crate) fn peer_within(socket: &Path, within: std::time::Duration) -> io::Result<u32> {
    peer_pid(&connect_within(socket, within)?)
}

/// Wait at most `within` for `herdr-core` to offer a free local pipe instance.
#[cfg(windows)]
pub(crate) fn connect_within(
    socket: &Path,
    within: std::time::Duration,
) -> io::Result<LocalStream> {
    LocalStream::connect_within(socket, within)
}

#[cfg(unix)]
pub(crate) fn connect_within(
    socket: &Path,
    within: std::time::Duration,
) -> io::Result<LocalStream> {
    use std::os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    };
    // SAFETY: an all-zero sockaddr_un is a valid empty address.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let path = socket.as_os_str().as_bytes();
    if path.len() >= address.sun_path.len() || path.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} cannot name a Unix socket", socket.display()),
        ));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (slot, byte) in address.sun_path.iter_mut().zip(path) {
        *slot = *byte as libc::c_char;
    }
    // SAFETY: socket takes no pointers, and a non-negative result is a new
    // descriptor that `OwnedFd` then closes.
    let descriptor = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `descriptor` is open and owned by nothing else.
    let descriptor = unsafe { OwnedFd::from_raw_fd(descriptor) };
    let fd = descriptor.as_raw_fd();
    // SAFETY: fcntl reads and sets flags of a descriptor this function owns.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: as above.
    if flags < 0
        || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
        || unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `address` is a filled sockaddr_un of the length given.
    let connected = unsafe {
        libc::connect(
            fd,
            (&raw const address).cast(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if connected != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(error);
        }
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        let wait = libc::c_int::try_from(within.as_millis()).unwrap_or(libc::c_int::MAX);
        // SAFETY: `poll` is one valid pollfd.
        match unsafe { libc::poll(&raw mut poll, 1, wait) } {
            0 => return Err(io::ErrorKind::TimedOut.into()),
            ready if ready < 0 => return Err(io::Error::last_os_error()),
            _ => {}
        }
        let mut pending: libc::c_int = 0;
        let mut length = std::mem::size_of_val(&pending) as libc::socklen_t;
        // SAFETY: SO_ERROR fills one c_int of `length` bytes.
        let read = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&raw mut pending).cast(),
                &raw mut length,
            )
        };
        if read != 0 {
            return Err(io::Error::last_os_error());
        }
        if pending != 0 {
            return Err(io::Error::from_raw_os_error(pending));
        }
    }
    Ok(LocalStream::from(descriptor))
}

pub(crate) fn resolve_socket(get: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    let nonempty = |name: &str| get(name).filter(|value| !value.is_empty());
    if let Some(value) = nonempty("HC_SOCKET") {
        return checked_socket(PathBuf::from(value));
    }
    #[cfg(unix)]
    let home = nonempty("HOME").map(PathBuf::from);
    #[cfg(windows)]
    let config = nonempty("XDG_CONFIG_HOME")
        .or_else(|| nonempty("APPDATA"))
        .map(PathBuf::from)
        .or_else(|| {
            nonempty("USERPROFILE").map(|home| PathBuf::from(home).join("AppData/Roaming"))
        });
    #[cfg(unix)]
    let config = nonempty("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|p| p.join(".config")));
    if let Some(config) = config {
        match std::fs::read_to_string(config.join("herdr-core/config.toml")) {
            Ok(text) => {
                let doc = text
                    .parse::<toml_edit::DocumentMut>()
                    .map_err(|e| format!("Invalid herdr-core config: {e}"))?;
                if let Some(socket) = doc
                    .get("socket")
                    .and_then(toml_edit::Item::as_str)
                    .filter(|s| !s.is_empty())
                {
                    return checked_socket(PathBuf::from(socket));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(format!("Could not read herdr-core config: {e}")),
        }
    }
    default_socket(nonempty)
}

fn checked_socket(path: PathBuf) -> Result<PathBuf, String> {
    #[cfg(windows)]
    if !crate::platform::net::local_pipe(&path) {
        return Err("Expected a local herdr-core named pipe".into());
    }
    Ok(path)
}

#[cfg(windows)]
fn default_socket(nonempty: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    // Match herdr-core's Windows endpoints and its session-name validation.
    let session = nonempty("HC_SESSION").unwrap_or_default();
    let session = session.to_str().ok_or("Invalid HC_SESSION")?.trim();
    let session = if session.is_empty() {
        "default"
    } else {
        session
    };
    if matches!(session, "." | "..")
        || session
            .chars()
            .any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c))
    {
        return Err("Invalid HC_SESSION".into());
    }
    let user: String = nonempty("USERNAME")
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    checked_socket(PathBuf::from(format!(
        r"\\.\pipe\herdr-core-{user}-{session}.sock"
    )))
}

#[cfg(all(test, windows))]
#[test]
fn windows_core_endpoint_precedence_and_locality() {
    use std::collections::BTreeMap;
    let mut env = BTreeMap::from([("USERNAME", "user.22"), ("HC_SESSION", " test ")]);
    let resolve =
        |vars: &BTreeMap<&str, &str>| resolve_socket(|key| vars.get(key).map(OsString::from));
    assert_eq!(
        resolve(&env).unwrap(),
        Path::new(r"\\.\pipe\herdr-core-user22-test.sock")
    );
    env.insert("HC_SESSION", "../bad");
    assert!(resolve(&env).is_err());
    env.insert("HC_SOCKET", r"\\.\pipe\private.sock");
    assert_eq!(resolve(&env).unwrap(), Path::new(r"\\.\pipe\private.sock"));
    env.insert("HC_SOCKET", r"\\remote\pipe\private.sock");
    assert!(resolve(&env).is_err());
}

#[cfg(unix)]
fn default_socket(nonempty: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    let home = nonempty("HOME").map(PathBuf::from);
    let session = nonempty("HC_SESSION").unwrap_or_else(|| "default".into());
    let session = session.to_str().ok_or("Invalid HC_SESSION")?;
    if session.is_empty() || session.contains(['/', '\\']) || session == "." || session == ".." {
        return Err("Invalid HC_SESSION".into());
    }
    if let Some(runtime) = nonempty("XDG_RUNTIME_DIR") {
        return Ok(PathBuf::from(runtime)
            .join("herdr-core")
            .join(format!("{session}.sock")));
    }
    #[cfg(target_os = "linux")]
    {
        let runtime = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }));
        if runtime.is_dir() {
            return Ok(runtime.join("herdr-core").join(format!("{session}.sock")));
        }
    }
    let state = nonempty("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| home.map(|p| p.join(".local/state")))
        .ok_or("No home for the Herdr app socket")?;
    Ok(state
        .join("herdr-core")
        .join(session)
        .join(format!("{session}.sock")))
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    #[test]
    fn socket_resolution_matches_core_paths_without_starting_it() {
        let root = PathBuf::from(format!("/tmp/nd-hc-path-{}", std::process::id()));
        std::fs::create_dir_all(root.join("config/herdr-core")).unwrap();
        std::fs::write(
            root.join("config/herdr-core/config.toml"),
            "socket = '/tmp/config.sock'\n",
        )
        .unwrap();
        let mut vars: BTreeMap<&str, OsString> = BTreeMap::from([
            ("HOME", root.clone().into_os_string()),
            ("XDG_CONFIG_HOME", root.join("config").into_os_string()),
            ("XDG_RUNTIME_DIR", root.join("run").into_os_string()),
            ("HC_SOCKET", "/tmp/explicit.sock".into()),
            ("HC_TERMINAL_SOCKET", "/tmp/terminal.sock".into()),
            ("HC_SESSION", "work".into()),
        ]);
        assert_eq!(
            resolve_socket(|name| vars.get(name).cloned()).unwrap(),
            Path::new("/tmp/explicit.sock")
        );
        vars.remove("HC_SOCKET");
        assert_eq!(
            resolve_socket(|name| vars.get(name).cloned()).unwrap(),
            Path::new("/tmp/config.sock")
        );
        std::fs::remove_file(root.join("config/herdr-core/config.toml")).unwrap();
        assert_eq!(
            resolve_socket(|name| vars.get(name).cloned()).unwrap(),
            root.join("run/herdr-core/work.sock")
        );
        vars.insert("HC_SESSION", "../unsafe".into());
        assert!(resolve_socket(|name| vars.get(name).cloned()).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn default_socket_is_under_session_state() {
        assert_eq!(
            resolve_socket(|name| match name {
                "HOME" => Some("/tmp/fake-home".into()),
                _ => None,
            })
            .unwrap(),
            Path::new("/tmp/fake-home/.local/state/herdr-core/default/default.sock")
        );
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::{
        ffi::OsStr,
        fs::File,
        os::windows::{ffi::OsStrExt, io::FromRawHandle},
        sync::atomic::{AtomicU64, Ordering},
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::PIPE_ACCESS_DUPLEX,
        System::Pipes::{
            CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
            PIPE_WAIT,
        },
    };

    #[test]
    fn peer_pid_matches_local_pipe_server_and_rejects_non_local_paths() {
        let (_path, client, _server) = crate::platform::net::test_pipe_pair(4096);
        assert_eq!(peer_pid(&client).unwrap(), std::process::id());
        for bad in [
            r"\\.\pipe\",
            r"\\.\pipe\nested\name",
            r"\\.\pipe\nested/name",
            r"\\server\pipe\hc",
            r"C:\temp\not-a-pipe",
        ] {
            let err = connect_within(Path::new(bad), Duration::from_millis(50)).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad}: {err}");
            let err = peer_within(Path::new(bad), Duration::from_millis(50)).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad}: {err}");
        }
    }

    #[test]
    fn peer_within_connects_and_times_out_when_pipe_is_busy() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            r"\\.\pipe\nd-hc-local-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let wide: Vec<u16> = OsStr::new(&name).encode_wide().chain([0]).collect();
        // SAFETY: `wide` is NUL-terminated and requests a single-instance local pipe.
        let raw = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                4096,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(
            raw,
            INVALID_HANDLE_VALUE,
            "CreateNamedPipeW failed: {}",
            io::Error::last_os_error()
        );
        // SAFETY: `CreateNamedPipeW` returned a fresh pipe handle with no other owner.
        let server = unsafe { File::from_raw_handle(raw) };
        // The first instance accepts an immediate open. No data exchange
        // follows a PID probe, so the client can close before ConnectNamedPipe.
        assert_eq!(
            peer_within(Path::new(&name), Duration::from_secs(1)).unwrap(),
            std::process::id()
        );
        drop(server);

        let (busy_path, _client, _server) = crate::platform::net::test_pipe_pair(4096);
        let started = Instant::now();
        let err = peer_within(&busy_path, Duration::from_millis(60)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
