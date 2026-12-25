//! Windows AF_UNIX client for Herdr Desktop's local control socket (`herdr-app.sock`).
//!
//! Herdr Desktop serves its control socket via `uds_windows` on a local
//! filesystem `AF_UNIX` socket, separate from `herdr-core`'s named-pipe RPC.
//! This module implements a local-only, timeout-bounded client over Winsock
//! `AF_UNIX` wrapped in `std::net::TcpStream`.

use crate::mux::MuxError;
use serde_json::Value;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    mem::{offset_of, size_of, zeroed},
    net::TcpStream,
    os::windows::io::{AsRawSocket, FromRawSocket, OwnedSocket, RawSocket},
    path::{Component, Path, Prefix},
    ptr,
    sync::OnceLock,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation},
    Networking::WinSock::{
        AF_UNIX, FD_SET, FIONBIO, INVALID_SOCKET, SO_ERROR, SOCK_STREAM, SOCKADDR, SOCKET,
        SOCKET_ERROR, SOL_SOCKET, TIMEVAL, WSADATA, WSAEINPROGRESS, WSAEINTR, WSAEWOULDBLOCK,
        WSAGetLastError, WSAStartup, connect, getsockopt, ioctlsocket, select, socket,
    },
};

/// Matches `UNIX_PATH_MAX` in Windows `<afunix.h>`.
const UNIX_PATH_MAX: usize = 108;

#[repr(C)]
struct SockAddrUn {
    sun_family: u16,
    sun_path: [u8; UNIX_PATH_MAX],
}

/// Returns `true` only for an absolute local-drive filesystem path without
/// `..` traversal components. Rejects relative paths, UNC network shares
/// (`\\server\share\...`), verbatim UNC paths, and device/named-pipe paths
/// (`\\.\pipe\...`).
pub(crate) fn is_local_socket_path(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let mut components = path.components();
    match components.next() {
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)) => {}
        _ => return false,
    }
    !components.any(|component| matches!(component, Component::ParentDir))
}

fn encode_sockaddr_un(path: &Path) -> io::Result<(SockAddrUn, i32)> {
    if !is_local_socket_path(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Herdr app socket path must be an absolute local path: {}",
                path.display()
            ),
        ));
    }
    let text = path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Herdr app socket path must be valid UTF-8",
        )
    })?;
    let normalized = text.replace('/', "\\");
    let bytes = normalized.as_bytes();
    if bytes.is_empty() || bytes.len() >= UNIX_PATH_MAX || bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Herdr app socket path is invalid or exceeds {} bytes: {}",
                UNIX_PATH_MAX - 1,
                path.display()
            ),
        ));
    }
    let mut addr = SockAddrUn {
        sun_family: AF_UNIX,
        sun_path: [0; UNIX_PATH_MAX],
    };
    addr.sun_path[..bytes.len()].copy_from_slice(bytes);
    let addr_len = (offset_of!(SockAddrUn, sun_path) + bytes.len() + 1) as i32;
    Ok((addr, addr_len))
}

fn ensure_winsock() -> io::Result<()> {
    static INIT: OnceLock<Result<(), i32>> = OnceLock::new();
    match *INIT.get_or_init(|| {
        // SAFETY: `WSAStartup` initializes `WSADATA` for Winsock 2.2.
        let mut data: WSADATA = unsafe { zeroed() };
        let status = unsafe { WSAStartup(0x0202, &mut data) };
        if status == 0 { Ok(()) } else { Err(status) }
    }) {
        Ok(()) => Ok(()),
        Err(code) => Err(io::Error::from_raw_os_error(code)),
    }
}

fn wsa_error() -> io::Error {
    // SAFETY: `WSAGetLastError` reads thread-local Winsock error state.
    io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}

fn create_unix_socket() -> io::Result<OwnedSocket> {
    ensure_winsock()?;
    // SAFETY: Creates a fresh local `AF_UNIX` stream socket; on success ownership
    // is immediately transferred to `OwnedSocket`.
    let raw = unsafe { socket(i32::from(AF_UNIX), SOCK_STREAM, 0) };
    if raw == INVALID_SOCKET {
        return Err(wsa_error());
    }
    // SAFETY: `raw` is a newly created valid socket with no other owner.
    let owned = unsafe { OwnedSocket::from_raw_socket(raw as RawSocket) };
    // Best-effort prevent child process handle inheritance.
    // SAFETY: `raw` is a valid socket handle owned by `owned`.
    unsafe { SetHandleInformation(raw as HANDLE, HANDLE_FLAG_INHERIT, 0) };
    Ok(owned)
}

fn set_nonblocking(raw: SOCKET, nonblocking: bool) -> io::Result<()> {
    let mut mode: u32 = u32::from(nonblocking);
    // SAFETY: `raw` is an open socket and `mode` is a valid `u_long` pointer.
    if unsafe { ioctlsocket(raw, FIONBIO, &mut mode) } == SOCKET_ERROR {
        return Err(wsa_error());
    }
    Ok(())
}

/// Connects to a local Windows `AF_UNIX` stream socket at `path` within `timeout`,
/// returning a blocking `std::net::TcpStream` wrapping the connected socket.
pub(crate) fn connect_timeout(path: &Path, timeout: Duration) -> io::Result<TcpStream> {
    let (addr, addr_len) = encode_sockaddr_un(path)?;
    if timeout.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Herdr app control socket connect timed out",
        ));
    }
    let deadline = Instant::now() + timeout;
    let sock = create_unix_socket()?;
    let raw = sock.as_raw_socket() as SOCKET;
    set_nonblocking(raw, true)?;

    // SAFETY: `addr` is a valid NUL-terminated `SockAddrUn` of length `addr_len`.
    let result = unsafe { connect(raw, (&raw const addr).cast::<SOCKADDR>(), addr_len) };
    if result == SOCKET_ERROR {
        let code = unsafe { WSAGetLastError() };
        if code != WSAEWOULDBLOCK && code != WSAEINPROGRESS {
            return Err(io::Error::from_raw_os_error(code));
        }
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Herdr app control socket connect timed out",
                ));
            }
            // SAFETY: Zeroed `FD_SET` is valid before setting `fd_count` and `fd_array[0]`.
            let mut writefds: FD_SET = unsafe { zeroed() };
            writefds.fd_count = 1;
            writefds.fd_array[0] = raw;
            let mut exceptfds: FD_SET = unsafe { zeroed() };
            exceptfds.fd_count = 1;
            exceptfds.fd_array[0] = raw;
            let tv_sec = remaining.as_secs().min(i32::MAX as u64) as i32;
            let tv_usec = if tv_sec == 0 && remaining.subsec_micros() == 0 {
                1
            } else {
                remaining.subsec_micros() as i32
            };
            let tv = TIMEVAL { tv_sec, tv_usec };
            // SAFETY: `writefds`, `exceptfds`, and `tv` are valid pointers for this call.
            let ready = unsafe { select(0, ptr::null_mut(), &mut writefds, &mut exceptfds, &tv) };
            if ready == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Herdr app control socket connect timed out",
                ));
            }
            if ready == SOCKET_ERROR {
                let err = unsafe { WSAGetLastError() };
                if err == WSAEINTR {
                    continue;
                }
                return Err(io::Error::from_raw_os_error(err));
            }
            let mut so_err: i32 = 0;
            let mut so_len: i32 = size_of::<i32>() as i32;
            // SAFETY: `so_err` is writable for `so_len` bytes and `raw` is open.
            if unsafe {
                getsockopt(
                    raw,
                    SOL_SOCKET,
                    SO_ERROR,
                    (&raw mut so_err).cast(),
                    &mut so_len,
                )
            } == SOCKET_ERROR
            {
                return Err(wsa_error());
            }
            if so_err != 0 {
                return Err(io::Error::from_raw_os_error(so_err));
            }
            if writefds.fd_count == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "Herdr app control socket connect failed",
                ));
            }
            break;
        }
    }

    set_nonblocking(raw, false)?;
    Ok(TcpStream::from(sock))
}

/// Sends `request` over a local Windows `AF_UNIX` control socket and reads one
/// newline-terminated UTF-8 reply line (up to `max_bytes`), bounded by a single
/// overall `timeout` deadline across connect, write, and read.
pub(crate) fn request_line(
    socket: &Path,
    request: &str,
    timeout: Duration,
    max_bytes: usize,
) -> Result<String, MuxError> {
    let deadline = Instant::now() + timeout;
    let remaining = || {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            Err(MuxError::Timeout(
                "Herdr app control request timed out".into(),
            ))
        } else {
            Ok(left)
        }
    };
    let io_error = |error: io::Error| match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => MuxError::Timeout(error.to_string()),
        _ => MuxError::Unavailable(error.to_string()),
    };

    let mut peer = connect_timeout(socket, remaining()?).map_err(io_error)?;
    let mut bytes = request.as_bytes();
    while !bytes.is_empty() {
        peer.set_write_timeout(Some(remaining()?.max(Duration::from_millis(1))))
            .map_err(io_error)?;
        match peer.write(bytes) {
            Ok(0) => return Err(io_error(io::ErrorKind::WriteZero.into())),
            Ok(count) => bytes = &bytes[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(io_error(error)),
        }
    }

    let mut reader = BufReader::new(peer).take(max_bytes as u64);
    let mut line = Vec::new();
    loop {
        reader
            .get_mut()
            .get_mut()
            .set_read_timeout(Some(remaining()?.max(Duration::from_millis(1))))
            .map_err(io_error)?;
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(io_error(error)),
        };
        if chunk.is_empty() {
            break;
        }
        let end = chunk
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|index| index + 1);
        let count = end.unwrap_or(chunk.len());
        line.extend_from_slice(&chunk[..count]);
        reader.consume(count);
        if end.is_some() {
            break;
        }
    }
    remaining()?;
    String::from_utf8(line).map_err(|error| MuxError::Protocol(error.to_string()))
}

/// Sends a JSON line command to `herdr-app.sock` and decodes one JSON reply line.
pub(crate) fn request_json(
    socket: &Path,
    request: &Value,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Value, MuxError> {
    let payload = format!("{request}\n");
    let line = request_line(socket, &payload, timeout, max_bytes)?;
    serde_json::from_str(&line).map_err(|error| MuxError::Protocol(error.to_string()))
}

#[cfg(test)]
pub(crate) struct TestUnixListener(OwnedSocket);

#[cfg(test)]
impl TestUnixListener {
    pub(crate) fn bind(path: &Path) -> io::Result<Self> {
        use windows_sys::Win32::Networking::WinSock::{bind, listen};
        let (addr, addr_len) = encode_sockaddr_un(path)?;
        let sock = create_unix_socket()?;
        let raw = sock.as_raw_socket() as SOCKET;
        // SAFETY: `addr` is a valid NUL-terminated `SockAddrUn` of length `addr_len`.
        if unsafe { bind(raw, (&raw const addr).cast::<SOCKADDR>(), addr_len) } == SOCKET_ERROR {
            return Err(wsa_error());
        }
        // SAFETY: `raw` is a bound `AF_UNIX` stream socket.
        if unsafe { listen(raw, 128) } == SOCKET_ERROR {
            return Err(wsa_error());
        }
        Ok(Self(sock))
    }

    pub(crate) fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        set_nonblocking(self.0.as_raw_socket() as SOCKET, nonblocking)
    }

    pub(crate) fn accept(&self) -> io::Result<(TcpStream, ())> {
        use windows_sys::Win32::Networking::WinSock::accept;
        let raw = self.0.as_raw_socket() as SOCKET;
        // SAFETY: `raw` is a listening `AF_UNIX` stream socket.
        let accepted = unsafe { accept(raw, ptr::null_mut(), ptr::null_mut()) };
        if accepted == INVALID_SOCKET {
            return Err(wsa_error());
        }
        // SAFETY: `accepted` is a newly created valid socket with no other owner.
        let owned = unsafe { OwnedSocket::from_raw_socket(accepted as RawSocket) };
        // SAFETY: `accepted` is owned by `owned`.
        unsafe { SetHandleInformation(accepted as HANDLE, HANDLE_FLAG_INHERIT, 0) };
        Ok((TcpStream::from(owned), ()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_socket_path(label: &str) -> std::path::PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "nd-hc-win-{label}-{}-{}.sock",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn local_socket_path_rejects_unc_pipes_relative_parent_and_oversized_paths() {
        assert!(is_local_socket_path(Path::new(
            r"C:\Users\alice\.config\herdr-app\herdr-app.sock"
        )));
        assert!(is_local_socket_path(Path::new(
            "C:/Users/alice/.config/herdr-app/herdr-app.sock"
        )));
        for bad in [
            r"\\server\share\herdr-app.sock",
            "//server/share/herdr-app.sock",
            r"\\?\UNC\server\share\herdr-app.sock",
            r"\\.\pipe\herdr-app.sock",
            r"\\?\C:\Users\alice\herdr-app.sock",
            r"C:herdr-app.sock",
            r"\herdr-app.sock",
            "/tmp/herdr-app.sock",
            "relative/herdr-app.sock",
            r"C:\Users\alice\..\bob\herdr-app.sock",
        ] {
            assert!(!is_local_socket_path(Path::new(bad)), "{bad}");
            let err = connect_timeout(Path::new(bad), Duration::from_millis(50)).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad}: {err}");
        }
        let oversized = format!(r"C:\{}\herdr-app.sock", "a".repeat(UNIX_PATH_MAX));
        let err = connect_timeout(Path::new(&oversized), Duration::from_millis(50)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn af_unix_client_round_trips_and_enforces_timeouts() {
        let path = temp_socket_path("rt");
        let _ = std::fs::remove_file(&path);
        let listener = TestUnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(peer.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap(),
                json!({"do":"tab.rename","args":{"id":"tb1","name":"renamed"}})
            );
            writeln!(peer, "{}", json!({"ok":true})).unwrap();

            // Second connection stalls without replying so read timeout fires.
            let (_stalled, _) = listener.accept().unwrap();
            std::thread::sleep(Duration::from_millis(250));
        });

        let reply = request_json(
            &path,
            &json!({"do":"tab.rename","args":{"id":"tb1","name":"renamed"}}),
            Duration::from_secs(2),
            64 * 1024,
        )
        .unwrap();
        assert_eq!(reply, json!({"ok":true}));

        let started = Instant::now();
        let err = request_json(
            &path,
            &json!({"do":"tab.rename","args":{"id":"tb1","name":"slow"}}),
            Duration::from_millis(80),
            64 * 1024,
        )
        .unwrap_err();
        assert!(matches!(err, MuxError::Timeout(_)), "{err:?}");
        assert!(started.elapsed() < Duration::from_millis(500));

        server.join().unwrap();

        // Closed listener socket file is refused -> Unavailable.
        assert!(matches!(
            request_json(&path, &json!({"do":"status"}), Duration::from_secs(1), 4096),
            Err(MuxError::Unavailable(_))
        ));
        std::fs::remove_file(&path).unwrap();
        // Absent socket file -> Unavailable.
        assert!(matches!(
            request_json(&path, &json!({"do":"status"}), Duration::from_secs(1), 4096),
            Err(MuxError::Unavailable(_))
        ));
    }
}
