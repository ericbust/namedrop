#[cfg(windows)]
use super::POLL_INTERVAL;
use super::{Limits, transport_error};
use crate::{mux::MuxError, platform::net::LocalStream};
#[cfg(windows)]
use std::time::Duration;
use std::{
    io::{Read, Write},
    path::Path,
    time::Instant,
};

pub(super) enum ReadStep {
    Bytes(usize),
    Retry,
    TimedOut,
}

#[cfg(unix)]
pub(super) fn connect(endpoint: &Path, budget: &Limits<'_>) -> Result<LocalStream, MuxError> {
    use std::os::{fd::FromRawFd, unix::ffi::OsStrExt};
    budget.check()?;
    let bytes = endpoint.as_os_str().as_bytes();
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        return Err(MuxError::Unavailable(
            "Invalid Herdr app RPC socket path".into(),
        ));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (target, byte) in address.sun_path.iter_mut().zip(bytes) {
        *target = *byte as libc::c_char;
    }
    let address_len = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        address.sun_len = address_len as u8;
    }
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(transport_error(std::io::Error::last_os_error()));
    }
    let socket = unsafe { LocalStream::from_raw_fd(fd) };
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(transport_error(std::io::Error::last_os_error()));
    }
    socket.set_nonblocking(true).map_err(transport_error)?;
    let result = unsafe {
        libc::connect(
            fd,
            &address as *const _ as *const libc::sockaddr,
            address_len as libc::socklen_t,
        )
    };
    if result < 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(transport_error(error));
        }
        loop {
            wait_fd(&socket, budget, libc::POLLOUT)?;
            if let Some(error) = socket.take_error().map_err(transport_error)? {
                return Err(transport_error(error));
            }
            if socket.peer_addr().is_ok() {
                break;
            }
        }
    }
    Ok(socket)
}

#[cfg(unix)]
fn wait_fd(stream: &LocalStream, limits: &Limits<'_>, events: i16) -> Result<(), MuxError> {
    use std::os::fd::AsRawFd;
    limits.check()?;
    let duration = limits
        .deadline
        .saturating_duration_since(Instant::now())
        .min(limits.poll_interval);
    let mut fd = libc::pollfd {
        fd: stream.as_raw_fd(),
        events,
        revents: 0,
    };
    #[cfg(test)]
    super::unix_tests::POLL_CALLS.with(|count| count.set(count.get() + 1));
    let result = unsafe {
        libc::poll(
            &mut fd,
            1,
            duration.as_millis().clamp(1, i32::MAX as u128) as i32,
        )
    };
    if result < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
        return Err(transport_error(std::io::Error::last_os_error()));
    }
    limits.check()
}

#[cfg(unix)]
pub(super) fn write_all(
    socket: &mut LocalStream,
    mut remaining: &[u8],
    limits: &Limits<'_>,
    closed_message: &str,
) -> Result<(), MuxError> {
    while !remaining.is_empty() {
        limits.check()?;
        match socket.write(remaining) {
            Ok(0) => return Err(MuxError::Unavailable(closed_message.into())),
            Ok(n) => remaining = &remaining[n..],
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                wait_fd(socket, limits, libc::POLLOUT)?
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => (),
            Err(e) => return Err(transport_error(e)),
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn read_step(
    socket: &mut LocalStream,
    buf: &mut [u8],
    limits: &Limits<'_>,
    closed_message: &str,
) -> Result<ReadStep, MuxError> {
    match socket.read(buf) {
        Ok(0) => Err(MuxError::Unavailable(closed_message.into())),
        Ok(n) => Ok(ReadStep::Bytes(n)),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
            if Instant::now() >= limits.deadline {
                return Ok(ReadStep::TimedOut);
            }
            match wait_fd(socket, limits, libc::POLLIN) {
                Ok(()) => Ok(ReadStep::Retry),
                Err(MuxError::Timeout(_)) => Ok(ReadStep::TimedOut),
                Err(error) => Err(error),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Ok(ReadStep::Retry),
        Err(e) => Err(transport_error(e)),
    }
}

#[cfg(windows)]
pub(super) fn connect(endpoint: &Path, limits: &Limits<'_>) -> Result<LocalStream, MuxError> {
    limits.check()?;
    if !crate::platform::net::local_pipe(endpoint) {
        return Err(MuxError::Unavailable(
            "Invalid Herdr app RPC socket path".into(),
        ));
    }
    loop {
        limits.check()?;
        let remaining = limits.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(MuxError::Timeout("Herdr app RPC timed out".into()));
        }
        let slice = remaining.min(limits.poll_interval.max(Duration::from_millis(1)));
        match LocalStream::connect_within(endpoint, slice) {
            Ok(stream) => return Ok(stream),
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {}
            Err(error) => return Err(transport_error(error)),
        }
    }
}

#[cfg(windows)]
pub(super) fn write_all(
    socket: &mut LocalStream,
    mut remaining: &[u8],
    limits: &Limits<'_>,
    closed_message: &str,
) -> Result<(), MuxError> {
    socket.set_nonblocking(false).map_err(transport_error)?;
    while !remaining.is_empty() {
        limits.check()?;
        let left = limits.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(MuxError::Timeout("Herdr app RPC timed out".into()));
        }
        socket
            .set_write_timeout(Some(left))
            .map_err(transport_error)?;
        match crate::platform::net::with_cancel(limits.cancelled, || socket.write(remaining)) {
            Ok(0) => return Err(MuxError::Unavailable(closed_message.into())),
            Ok(n) => remaining = &remaining[n..],
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                limits.check()?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                limits.check()?;
                return Err(MuxError::Timeout("Herdr app RPC timed out".into()));
            }
            Err(e) => return Err(transport_error(e)),
        }
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn read_step(
    socket: &mut LocalStream,
    buf: &mut [u8],
    limits: &Limits<'_>,
    closed_message: &str,
) -> Result<ReadStep, MuxError> {
    if limits.is_cancelled() {
        return Err(MuxError::Unavailable("Herdr app RPC cancelled".into()));
    }
    let remaining = limits.deadline.saturating_duration_since(Instant::now());
    let read_result = if remaining.is_zero() {
        socket.set_nonblocking(true).map_err(transport_error)?;
        let result = socket.read(buf);
        let _ = socket.set_nonblocking(false);
        result
    } else {
        socket.set_nonblocking(false).map_err(transport_error)?;
        let wait = if std::ptr::eq(limits.stop, limits.cancelled) {
            remaining
        } else {
            remaining.min(POLL_INTERVAL)
        };
        socket
            .set_read_timeout(Some(wait))
            .map_err(transport_error)?;
        crate::platform::net::with_cancel(limits.cancelled, || socket.read(buf))
    };
    match read_result {
        Ok(0) => Err(MuxError::Unavailable(closed_message.into())),
        Ok(n) => Ok(ReadStep::Bytes(n)),
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
            if limits.is_cancelled() {
                Err(MuxError::Unavailable("Herdr app RPC cancelled".into()))
            } else {
                Ok(ReadStep::Retry)
            }
        }
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            if limits.is_cancelled() {
                Err(MuxError::Unavailable("Herdr app RPC cancelled".into()))
            } else if Instant::now() >= limits.deadline {
                Ok(ReadStep::TimedOut)
            } else {
                Ok(ReadStep::Retry)
            }
        }
        Err(e) => Err(transport_error(e)),
    }
}

#[cfg(all(test, windows))]
pub(super) fn create_test_pipe(
    prefix: &str,
    buffer_bytes: u32,
) -> (std::path::PathBuf, std::fs::File) {
    use std::{
        ffi::OsStr,
        fs::File,
        os::windows::{ffi::OsStrExt, io::FromRawHandle},
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::PIPE_ACCESS_DUPLEX,
        System::Pipes::{
            CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
            PIPE_WAIT,
        },
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = format!(
        r"\\.\pipe\{prefix}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let wide: Vec<u16> = OsStr::new(&name).encode_wide().chain([0]).collect();
    // SAFETY: `wide` is NUL-terminated and requests a single-instance local byte-mode pipe.
    let raw = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            buffer_bytes,
            buffer_bytes,
            0,
            std::ptr::null(),
        )
    };
    assert_ne!(
        raw,
        INVALID_HANDLE_VALUE,
        "CreateNamedPipeW failed: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: `CreateNamedPipeW` returned a fresh handle with no other owner.
    let server = unsafe { File::from_raw_handle(raw) };
    (PathBuf::from(name), server)
}

#[cfg(all(test, windows))]
pub(super) fn accept_test_pipe(server: &std::fs::File) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{Foundation::ERROR_PIPE_CONNECTED, System::Pipes::ConnectNamedPipe};
    // SAFETY: `server` is a live server pipe handle waiting for one client.
    let connected = unsafe { ConnectNamedPipe(server.as_raw_handle(), std::ptr::null_mut()) };
    if connected == 0 {
        let err = std::io::Error::last_os_error();
        assert_eq!(
            err.raw_os_error(),
            Some(ERROR_PIPE_CONNECTED as i32),
            "ConnectNamedPipe failed: {err}"
        );
    }
}
