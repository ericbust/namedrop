//! Unix: the standard library's Unix traits and `libc`, unchanged.

use std::{io, process::Child};

pub mod fs {
    use std::{fs, io, path::Path};

    pub use libc::{O_CLOEXEC, O_DIRECTORY, O_NOCTTY, O_NOFOLLOW, O_NONBLOCK};
    pub use std::os::unix::fs::{
        DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink,
    };

    /// `path` when it is a file someone may execute.
    pub fn runnable(path: &Path) -> Option<std::path::PathBuf> {
        fs::metadata(path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .then(|| path.to_path_buf())
    }

    pub(crate) fn same_file(left: &fs::File, right: &fs::File) -> io::Result<bool> {
        let left = left.metadata()?;
        let right = right.metadata()?;
        Ok((left.dev(), left.ino()) == (right.dev(), right.ino()))
    }

    /// How many names the open file has.
    pub(crate) fn link_count(file: &fs::File) -> io::Result<u64> {
        Ok(file.metadata()?.nlink())
    }

    /// Sets the path's permission bits to `mode`.
    pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }

    /// Sets an open file's permission bits to `mode`.
    pub fn set_file_mode(file: &fs::File, mode: u32) -> io::Result<()> {
        file.set_permissions(fs::Permissions::from_mode(mode))
    }

    /// Makes a directory's entries durable: `fsync(2)` on the directory.
    pub fn sync_directory(path: impl AsRef<Path>) -> io::Result<()> {
        fs::File::open(path)?.sync_all()
    }

    /// The absolute path with links resolved: `fs::canonicalize`.
    pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<std::path::PathBuf> {
        fs::canonicalize(path)
    }
}

/// Calls relative to an open directory: `openat(2)` and its siblings.
pub mod dir {
    use std::{
        ffi::CStr,
        fs::File,
        io,
        os::fd::{AsRawFd, FromRawFd},
    };

    fn checked(result: libc::c_int) -> io::Result<libc::c_int> {
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(result)
        }
    }

    /// `openat(2)` of `name` in `directory` with `flags` and `mode`.
    pub fn open_at(directory: &File, name: &CStr, flags: i32, mode: u32) -> io::Result<File> {
        // SAFETY: `name` is a live C string, and the descriptor stays open
        // while `directory` is borrowed.
        let fd = checked(unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                flags,
                mode as libc::c_uint,
            )
        })?;
        // SAFETY: openat returned a new descriptor that nothing else owns.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub fn mkdir_at(directory: &File, name: &CStr, mode: u32) -> io::Result<()> {
        // SAFETY: as in `open_at`.
        checked(unsafe {
            libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), mode as libc::mode_t)
        })
        .map(drop)
    }

    /// Renames `from` to `to`, both in `directory`, replacing `to`.
    pub fn rename_at(directory: &File, from: &CStr, to: &CStr) -> io::Result<()> {
        // SAFETY: as in `open_at`.
        checked(unsafe {
            libc::renameat(
                directory.as_raw_fd(),
                from.as_ptr(),
                directory.as_raw_fd(),
                to.as_ptr(),
            )
        })
        .map(drop)
    }

    pub fn unlink_at(directory: &File, name: &CStr) -> io::Result<()> {
        // SAFETY: as in `open_at`.
        checked(unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) }).map(drop)
    }

    /// Makes the directory's entries durable.
    pub fn sync(directory: &File) -> io::Result<()> {
        directory.sync_all()
    }
}

pub mod net {
    /// A local stream connection: a Unix socket.
    pub use std::os::unix::net::UnixStream as LocalStream;
}

pub mod process {
    pub use std::os::unix::process::{CommandExt, ExitStatusExt, parent_id};
}

/// The POSIX error number of an operating-system error.
pub fn errno(error: &io::Error) -> Option<i32> {
    error.raw_os_error()
}

/// An operating-system error with the POSIX error number `errno`.
pub fn os_error(errno: i32) -> io::Error {
    io::Error::from_raw_os_error(errno)
}

pub use libc::{EDQUOT, ESTALE};

/// The effective user ID, which owns Namedrop's private files.
pub fn effective_uid() -> u32 {
    // SAFETY: geteuid(2) takes nothing and cannot fail.
    unsafe { libc::geteuid() }
}

/// The real user ID.
pub fn uid() -> u32 {
    // SAFETY: getuid(2) takes nothing and cannot fail.
    unsafe { libc::getuid() }
}

/// Whether a process exists, as `kill(pid, 0)` tells.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Liveness {
    Alive,
    Gone,
    /// The check failed for another reason.
    Unknown,
}

pub fn liveness(pid: u32) -> Liveness {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return Liveness::Unknown;
    };
    // SAFETY: kill(2) with signal 0 only checks the process.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return Liveness::Alive;
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::EPERM) => Liveness::Alive,
        Some(libc::ESRCH) => Liveness::Gone,
        _ => Liveness::Unknown,
    }
}

/// Asks a process to stop (SIGTERM).
pub fn terminate(pid: u32) {
    if let Ok(pid) = libc::pid_t::try_from(pid) {
        // SAFETY: kill(2) only takes a pid and a signal.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
}

/// A child gets only the descriptors 0 to 2 it is given, and Namedrop opens
/// every other descriptor close-on-exec, so there is nothing to do.
pub fn keep_stdio_private() {}

/// Stops a process at once (SIGKILL).
pub fn kill(pid: u32) {
    if let Ok(pid) = libc::pid_t::try_from(pid) {
        // SAFETY: kill(2) only takes a pid and a signal.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

/// Stops the process group that `child` leads, which it does when it was
/// spawned with `process_group(0)`. The signal goes through the syscall
/// because procps `/bin/kill` parses `-<pid>` as an option and signals the
/// wrong group.
pub fn kill_group(child: &Child) {
    if let Some(pid) = libc::pid_t::try_from(child.id())
        .ok()
        .filter(|pid| *pid > 1)
    {
        // SAFETY: kill(2) only takes a pid and a signal.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
}

/// Waits for `pid`, a child of this process, to exit, and reaps it. A pid
/// already reaped is no child of this process, and the wait fails at once.
pub fn reap(pid: i32) {
    let mut status = 0;
    // SAFETY: waits only for `pid` and writes its status to a live integer.
    while unsafe { libc::waitpid(pid, &mut status, 0) } == -1
        && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
    {}
}

/// The width of the terminal stdout writes to, or `None` when it isn't a
/// terminal or reports no width.
pub fn stdout_columns() -> Option<usize> {
    let mut size = std::mem::MaybeUninit::<libc::winsize>::uninit();
    // SAFETY: TIOCGWINSZ only reads stdout's descriptor, and fills the
    // winsize allocation when it succeeds.
    let size = unsafe {
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, size.as_mut_ptr()) != 0 {
            return None;
        }
        size.assume_init()
    };
    (size.ws_col > 0).then_some(usize::from(size.ws_col))
}

/// This machine's host name, or `None` when the system doesn't give one.
pub fn host_name() -> Option<String> {
    let mut buffer = [0_u8; 256];
    // SAFETY: `gethostname` writes at most the buffer's length into it.
    if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } != 0 {
        return None;
    }
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(buffer.len());
    Some(String::from_utf8_lossy(&buffer[..end]).into_owned())
}

/// Fills `bytes` from the system's secure random source. At most 256 bytes.
pub fn fill_random(bytes: &mut [u8]) -> io::Result<()> {
    assert!(bytes.len() <= 256);
    // SAFETY: `bytes` is writable for its length, at most 256, the most
    // getentropy fills in one call.
    if unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
