//! Operating-system services that differ between Unix and Windows.
//!
//! On Unix, `fs` and `process` re-export the standard library's Unix
//! extension traits and `libc`'s open flags, so Unix behavior doesn't change.
//! On Windows, which is beta, they provide traits and constants with the same
//! names. Where Windows has no equivalent, the Windows version does what keeps
//! Namedrop working, and `docs/windows.md` lists the gap.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// The id of a Herdr plugin action or pane on this system. Windows starts
/// Namedrop through other commands than `sh`, and Herdr refuses two actions or
/// panes with one id even for different platforms, so each Windows entry in
/// `herdr-plugin.toml` adds `-windows` to its id.
#[cfg(not(windows))]
macro_rules! herdr_entry {
    ($id:literal) => {
        $id
    };
}
#[cfg(windows)]
macro_rules! herdr_entry {
    ($id:literal) => {
        concat!($id, "-windows")
    };
}
pub(crate) use herdr_entry;

/// Helpers for Namedrop's tests on either system, the integration tests
/// among them.
#[doc(hidden)]
pub mod testing {
    use std::process::ExitStatus;

    /// The status of a process that exited with `code`.
    pub fn exit_status(code: i32) -> ExitStatus {
        #[cfg(unix)]
        return std::os::unix::process::ExitStatusExt::from_raw(code << 8);
        #[cfg(windows)]
        return std::os::windows::process::ExitStatusExt::from_raw(code as u32);
    }

    /// Whether this process may make symbolic links. Windows withholds the
    /// privilege unless Developer Mode is on or the process is elevated; a
    /// test that needs a link returns early without it, and says so. CI's
    /// Windows runners hold the privilege, so there every such test runs.
    pub fn can_symlink() -> bool {
        #[cfg(unix)]
        return true;
        #[cfg(windows)]
        {
            static ALLOWED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let allowed = *ALLOWED.get_or_init(|| {
                let probe = std::env::temp_dir()
                    .join(format!("namedrop-symlink-probe-{}", std::process::id()));
                let _ = std::fs::remove_file(&probe);
                match super::fs::symlink(std::env::temp_dir(), &probe) {
                    Ok(()) => {
                        let _ = std::fs::remove_dir(&probe);
                        true
                    }
                    // ERROR_PRIVILEGE_NOT_HELD
                    Err(error) if error.raw_os_error() == Some(1314) => false,
                    Err(error) => panic!("could not probe for symbolic links: {error}"),
                }
            });
            if !allowed {
                eprintln!("skipped: Windows withholds the symbolic-link privilege");
            }
            allowed
        }
    }
    /// Removes a symbolic link to a directory, which Windows removes as a
    /// directory and Unix as a file.
    pub fn remove_directory_link(link: &std::path::Path) -> std::io::Result<()> {
        if cfg!(windows) {
            std::fs::remove_dir(link)
        } else {
            std::fs::remove_file(link)
        }
    }
    /// Makes closing `stream` reset the connection rather than finish it, as
    /// a client that vanishes does: `SO_LINGER` with a zero timeout.
    pub fn reset_on_close(stream: &std::net::TcpStream) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let linger = libc::linger {
                l_onoff: 1,
                l_linger: 0,
            };
            // SAFETY: the descriptor is open, and `linger` outlives the call.
            let set = unsafe {
                libc::setsockopt(
                    stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_LINGER,
                    (&raw const linger).cast(),
                    std::mem::size_of_val(&linger) as libc::socklen_t,
                )
            };
            assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawSocket;
            use windows_sys::Win32::Networking::WinSock::{
                LINGER, SO_LINGER, SOL_SOCKET, setsockopt,
            };
            let linger = LINGER {
                l_onoff: 1,
                l_linger: 0,
            };
            // SAFETY: the socket is open, and `linger` outlives the call.
            let set = unsafe {
                setsockopt(
                    stream.as_raw_socket() as usize,
                    SOL_SOCKET,
                    SO_LINGER,
                    (&raw const linger).cast(),
                    std::mem::size_of_val(&linger) as i32,
                )
            };
            assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
        }
    }
}
