use std::{
    ffi::OsString,
    io,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
};
/// Other systems name the peer by calls this code does not make, so no
/// server is proved local there.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn peer_pid(_stream: &UnixStream) -> io::Result<u32> {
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
pub(crate) fn peer_pid(stream: &UnixStream) -> io::Result<u32> {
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

/// The peer pid of one non-blocking connect to `socket`, which sends
/// nothing and closes at once. A listener whose queue is full refuses or
/// would block at once, and a connect that has not completed `within` fails
/// `TimedOut`.
pub(crate) fn peer_within(socket: &Path, within: std::time::Duration) -> io::Result<u32> {
    peer_pid(&connect_within(socket, within)?)
}

pub(crate) fn connect_within(socket: &Path, within: std::time::Duration) -> io::Result<UnixStream> {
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
    Ok(UnixStream::from(descriptor))
}

pub(crate) fn resolve_socket(get: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    let nonempty = |name| get(name).filter(|value| !value.is_empty());
    for name in ["HC_TERMINAL_SOCKET", "HC_SOCKET"] {
        if let Some(value) = nonempty(name) {
            return Ok(PathBuf::from(value));
        }
    }
    let home = nonempty("HOME").map(PathBuf::from);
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
                    return Ok(PathBuf::from(socket));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(format!("Could not read herdr-core config: {e}")),
        }
    }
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
            Path::new("/tmp/terminal.sock")
        );
        vars.remove("HC_TERMINAL_SOCKET");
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
