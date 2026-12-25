//! Windows (beta): the same names as the Unix module, mapped to Windows.
//!
//! Windows has no Unix owners or permission bits. Namedrop's state lives in
//! the user's profile, which Windows already keeps private to that user, so
//! the owner and mode checks that Unix needs pass here. `docs/windows.md`
//! lists this and the other gaps.

use std::{io, process::Child};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
            TerminateProcess,
        },
    },
};

pub mod fs {
    use std::{fs, io, path::Path};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    /// Compare open handles, including hard links and renamed lock files.
    pub(crate) fn same_file(left: &fs::File, right: &fs::File) -> io::Result<bool> {
        Ok(identity(left)? == identity(right)?)
    }

    pub(crate) fn identity(file: &fs::File) -> io::Result<(u64, [u8; 16])> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
        };

        let mut id = FILE_ID_INFO::default();
        // SAFETY: the handle stays open and the destination matches FileIdInfo.
        if unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&raw mut id).cast(),
                std::mem::size_of_val(&id) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok((id.VolumeSerialNumber, id.FileId.Identifier))
    }

    /// How many names the open file has. `MetadataExt::nlink` can't tell.
    pub(crate) fn link_count(file: &fs::File) -> io::Result<u64> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandleEx,
        };

        let mut info = FILE_STANDARD_INFO::default();
        // SAFETY: the handle stays open and the destination matches FileStandardInfo.
        if unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileStandardInfo,
                (&raw mut info).cast(),
                std::mem::size_of_val(&info) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(info.NumberOfLinks.into())
    }

    /// Opens a link itself, not what it names. Callers then check that what
    /// they opened is a regular file or directory, which a link is not. Its
    /// bit is above the `libc` access and creation flags, which
    /// `dir::open_at` also takes.
    pub const O_NOFOLLOW: i32 = 1 << 16;
    /// Lets the open name a directory, which Windows refuses without it.
    pub const O_DIRECTORY: i32 = 1 << 17;
    /// Windows has no FIFOs whose open blocks, so this does nothing.
    pub const O_NONBLOCK: i32 = 0;
    /// Windows handles aren't inherited unless asked, so this does nothing.
    pub const O_CLOEXEC: i32 = 0;
    /// Windows has no controlling terminal, so this does nothing.
    pub const O_NOCTTY: i32 = 0;

    pub trait OpenOptionsExt {
        /// Windows has no permission bits, so this does nothing.
        fn mode(&mut self, mode: u32) -> &mut Self;
        /// Takes this module's `O_*` flags.
        fn custom_flags(&mut self, flags: i32) -> &mut Self;
    }

    impl OpenOptionsExt for fs::OpenOptions {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }

        fn custom_flags(&mut self, flags: i32) -> &mut Self {
            let mut windows = 0;
            if flags & O_NOFOLLOW != 0 {
                windows |= FILE_FLAG_OPEN_REPARSE_POINT;
            }
            if flags & O_DIRECTORY != 0 {
                windows |= FILE_FLAG_BACKUP_SEMANTICS;
            }
            std::os::windows::fs::OpenOptionsExt::custom_flags(self, windows)
        }
    }

    pub trait DirBuilderExt {
        /// Windows has no permission bits, so this does nothing.
        fn mode(&mut self, mode: u32) -> &mut Self;
    }

    impl DirBuilderExt for fs::DirBuilder {
        fn mode(&mut self, _mode: u32) -> &mut Self {
            self
        }
    }

    pub trait PermissionsExt {
        /// 0o400 for a read-only file, otherwise 0o600.
        fn mode(&self) -> u32;
        /// Makes the file read-only when `mode` gives nobody write access.
        fn set_mode(&mut self, mode: u32);
    }

    impl PermissionsExt for fs::Permissions {
        fn mode(&self) -> u32 {
            if self.readonly() { 0o400 } else { 0o600 }
        }

        fn set_mode(&mut self, mode: u32) {
            self.set_readonly(mode & 0o222 == 0);
        }
    }

    const S_IFDIR: u32 = 0o040_000;
    const S_IFREG: u32 = 0o100_000;
    const S_IFLNK: u32 = 0o120_000;

    /// What Unix metadata Windows can give. The owner is always the current
    /// user, and the mode is private to that user, as the module docs say.
    pub trait MetadataExt {
        fn uid(&self) -> u32;
        fn mode(&self) -> u32;
        fn nlink(&self) -> u64;
        /// Windows doesn't give a file's index without an open handle, so
        /// this is 0. `docs/windows.md` lists the checks that depend on it.
        fn ino(&self) -> u64;
        fn dev(&self) -> u64;
        fn mtime(&self) -> i64;
        fn mtime_nsec(&self) -> i64;
        /// Windows has no change time, so this is the modification time.
        fn ctime(&self) -> i64;
        fn ctime_nsec(&self) -> i64;
    }

    impl MetadataExt for fs::Metadata {
        fn uid(&self) -> u32 {
            super::effective_uid()
        }

        fn mode(&self) -> u32 {
            let kind = if self.is_symlink() {
                S_IFLNK
            } else if self.is_dir() {
                S_IFDIR
            } else {
                S_IFREG
            };
            let permissions = if self.is_dir() {
                0o700
            } else {
                PermissionsExt::mode(&self.permissions())
            };
            kind | permissions
        }

        /// Always 1; `link_count` reads the real number from an open file.
        fn nlink(&self) -> u64 {
            1
        }

        fn ino(&self) -> u64 {
            0
        }

        fn dev(&self) -> u64 {
            0
        }

        fn mtime(&self) -> i64 {
            since_epoch(self).map_or(0, |time| time.as_secs() as i64)
        }

        fn mtime_nsec(&self) -> i64 {
            since_epoch(self).map_or(0, |time| i64::from(time.subsec_nanos()))
        }

        fn ctime(&self) -> i64 {
            self.mtime()
        }

        fn ctime_nsec(&self) -> i64 {
            self.mtime_nsec()
        }
    }

    fn since_epoch(metadata: &fs::Metadata) -> Option<std::time::Duration> {
        metadata
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
    }

    pub trait FileExt {
        fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize>;
        fn read_exact_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<()>;
        fn write_all_at(&self, buffer: &[u8], offset: u64) -> io::Result<()>;
    }

    impl FileExt for fs::File {
        fn read_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
            std::os::windows::fs::FileExt::seek_read(self, buffer, offset)
        }

        fn read_exact_at(&self, mut buffer: &mut [u8], mut offset: u64) -> io::Result<()> {
            while !buffer.is_empty() {
                match self.read_at(buffer, offset) {
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(read) => {
                        buffer = &mut buffer[read..];
                        offset += read as u64;
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        }

        fn write_all_at(&self, mut buffer: &[u8], mut offset: u64) -> io::Result<()> {
            while !buffer.is_empty() {
                match std::os::windows::fs::FileExt::seek_write(self, buffer, offset) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(written) => {
                        buffer = &buffer[written..];
                        offset += written as u64;
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        }
    }

    /// Does nothing: NTFS journals a directory's entries itself, and Windows
    /// flushes no directory handle opened for reading.
    pub fn sync_directory(_path: impl AsRef<Path>) -> io::Result<()> {
        Ok(())
    }

    /// The absolute path with links resolved, in the plain form other
    /// programs such as Git read: `C:\dir` rather than the `\\?\C:\dir` that
    /// `fs::canonicalize` returns, and `\\server\share` rather than
    /// `\\?\UNC\server\share`. A verbatim path with no plain form stays as is.
    pub fn canonicalize(path: impl AsRef<Path>) -> io::Result<std::path::PathBuf> {
        let verbatim = fs::canonicalize(path)?;
        let Some(text) = verbatim.to_str() else {
            return Ok(verbatim);
        };
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return Ok(format!(r"\\{rest}").into());
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            let drive = rest.as_bytes();
            if drive.len() >= 3 && drive[0].is_ascii_alphabetic() && &drive[1..3] == br":\" {
                return Ok(rest.into());
            }
        }
        Ok(verbatim)
    }

    /// Makes a symbolic link to a file or a directory, as `original` is.
    pub fn symlink(original: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
        let link = link.as_ref();
        // Windows can't follow a link whose target contains `/`.
        let original: std::path::PathBuf = original.as_ref().components().collect();
        let resolved = link
            .parent()
            .map_or(original.clone(), |parent| parent.join(&original));
        if resolved.is_dir() {
            std::os::windows::fs::symlink_dir(original, link)
        } else {
            std::os::windows::fs::symlink_file(original, link)
        }
    }

    /// The program `path` names as Windows runs it: `path` itself when its
    /// extension is one `PATHEXT` lists, or else `path` with the first such
    /// extension that names a file, as `claude` names `claude.exe`.
    pub fn runnable(path: &Path) -> Option<std::path::PathBuf> {
        let extensions = std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned())
            .split(';')
            .filter(|extension| extension.starts_with('.'))
            .map(str::to_ascii_lowercase)
            .collect::<Vec<_>>();
        let is_file = |path: &Path| fs::metadata(path).is_ok_and(|meta| meta.is_file());
        let listed = path.extension().is_some_and(|extension| {
            let extension = format!(".{}", extension.to_string_lossy().to_ascii_lowercase());
            extensions.contains(&extension)
        });
        if listed && is_file(path) {
            return Some(path.to_path_buf());
        }
        extensions.iter().find_map(|extension| {
            let mut candidate = path.as_os_str().to_owned();
            candidate.push(extension);
            let candidate = std::path::PathBuf::from(candidate);
            is_file(&candidate).then_some(candidate)
        })
    }

    /// Makes `path` read-only when `mode` gives nobody write access.
    pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
        let mut permissions = fs::metadata(path)?.permissions();
        PermissionsExt::set_mode(&mut permissions, mode);
        fs::set_permissions(path, permissions)
    }

    /// Makes an open file read-only when `mode` gives nobody write access.
    pub fn set_file_mode(file: &fs::File, mode: u32) -> io::Result<()> {
        let mut permissions = file.metadata()?.permissions();
        PermissionsExt::set_mode(&mut permissions, mode);
        file.set_permissions(permissions)
    }
}

/// Calls relative to an open directory. Windows can't open relative to a
/// directory handle through the calls Namedrop makes, so each call names the
/// entry by the path Windows gives for the handle. A directory renamed after
/// it was opened is followed to its new place, as with Unix descriptors, but
/// a path replaced between the lookup and the call is not detected, which
/// `docs/windows.md` lists.
pub mod dir {
    use super::fs::{O_DIRECTORY, O_NOFOLLOW, OpenOptionsExt};
    use std::{
        ffi::CStr,
        fs::{self, File, OpenOptions},
        io,
        path::PathBuf,
    };

    /// The path of the directory `directory` is open on.
    fn path_of(directory: &File) -> io::Result<PathBuf> {
        use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW,
        };
        let mut buffer = vec![0_u16; 1024];
        loop {
            // SAFETY: the handle is open while `directory` is borrowed, and
            // the call writes at most the buffer's length.
            let length = unsafe {
                GetFinalPathNameByHandleW(
                    directory.as_raw_handle(),
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    FILE_NAME_NORMALIZED,
                )
            } as usize;
            if length == 0 {
                return Err(io::Error::last_os_error());
            }
            if length < buffer.len() {
                buffer.truncate(length);
                return Ok(std::ffi::OsString::from_wide(&buffer).into());
            }
            buffer.resize(length + 1, 0);
        }
    }

    /// The path of `name` in `directory`. `name` is one component.
    fn entry(directory: &File, name: &CStr) -> io::Result<PathBuf> {
        let name = name
            .to_str()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name is not UTF-8"))?;
        if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "name is not one path component",
            ));
        }
        Ok(path_of(directory)?.join(name))
    }

    /// Opens `name` in `directory`. `flags` are `libc`'s access and creation
    /// flags with this module's `O_NOFOLLOW` and `O_DIRECTORY`. Windows has
    /// no permission bits, so `mode` does nothing.
    pub fn open_at(directory: &File, name: &CStr, flags: i32, _mode: u32) -> io::Result<File> {
        let path = entry(directory, name)?;
        let mut options = OpenOptions::new();
        match flags & (libc::O_WRONLY | libc::O_RDWR) {
            libc::O_WRONLY => options.write(true),
            libc::O_RDWR => options.read(true).write(true),
            _ => options.read(true),
        };
        if flags & libc::O_CREAT != 0 {
            if flags & libc::O_EXCL != 0 {
                options.create_new(true);
            } else {
                options.create(true);
            }
        }
        options
            .truncate(flags & libc::O_TRUNC != 0)
            .append(flags & libc::O_APPEND != 0)
            .custom_flags(flags & (O_NOFOLLOW | O_DIRECTORY));
        let file = options.open(path)?;
        if flags & O_DIRECTORY != 0 && !file.metadata()?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(file)
    }

    pub fn mkdir_at(directory: &File, name: &CStr, _mode: u32) -> io::Result<()> {
        fs::create_dir(entry(directory, name)?)
    }

    /// Renames `from` to `to`, both in `directory`, replacing `to`.
    pub fn rename_at(directory: &File, from: &CStr, to: &CStr) -> io::Result<()> {
        fs::rename(entry(directory, from)?, entry(directory, to)?)
    }

    pub fn unlink_at(directory: &File, name: &CStr) -> io::Result<()> {
        fs::remove_file(entry(directory, name)?)
    }

    /// Windows needs no directory sync for a rename to last.
    pub fn sync(_directory: &File) -> io::Result<()> {
        Ok(())
    }
}

pub mod net {
    use std::{
        cell::Cell,
        fs::{File, OpenOptions},
        io::{self, Read, Write},
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        path::Path,
        sync::atomic::{AtomicBool, AtomicU64, Ordering},
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::{
            ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, HANDLE,
            WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Storage::FileSystem::{FILE_FLAG_OVERLAPPED, ReadFile, SECURITY_IDENTIFICATION, WriteFile},
        System::{
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            Pipes::{GetNamedPipeServerProcessId, PeekNamedPipe},
            Threading::{
                CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
            },
        },
    };

    // Refuse ordinary files, remote shares and nested paths before opening.
    pub(crate) fn local_pipe(path: &Path) -> bool {
        path.to_str()
            .and_then(|s| s.strip_prefix(r"\\.\pipe\"))
            .is_some_and(|name| !name.is_empty() && !name.contains(['/', '\\']))
    }

    fn create_manual_reset_event() -> io::Result<OwnedHandle> {
        // SAFETY: creating an unnamed, unsignaled manual-reset event takes no
        // borrowed pointers and returns a new handle owned by the caller.
        let raw = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CreateEventW` returned a fresh handle with no other owner.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    /// A Win32 manual-reset event that wakes a sleeper or cancels pending
    /// overlapped pipe I/O.
    #[derive(Debug)]
    pub(crate) struct WakeEvent(OwnedHandle);

    impl WakeEvent {
        pub(crate) fn new() -> io::Result<Self> {
            create_manual_reset_event().map(Self)
        }

        pub(crate) fn signal(&self) {
            // SAFETY: the event handle stays open while `self` is borrowed.
            unsafe { SetEvent(self.0.as_raw_handle()) };
        }

        pub(crate) fn wait(&self, within: Duration) -> bool {
            let deadline = Instant::now().checked_add(within);
            let zero_wait = within.is_zero();
            loop {
                let wait_for = match deadline {
                    Some(deadline) => {
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() && !zero_wait {
                            return false;
                        }
                        Some(left)
                    }
                    None => None,
                };
                let ms = wait_for.map_or(INFINITE, wait_ms);
                // SAFETY: the event handle stays open while `self` is borrowed.
                let status = unsafe { WaitForSingleObject(self.0.as_raw_handle(), ms) };
                if status == WAIT_OBJECT_0 {
                    return true;
                }
                if status != WAIT_TIMEOUT || zero_wait {
                    return false;
                }
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    return false;
                }
            }
        }

        fn raw(&self) -> HANDLE {
            self.0.as_raw_handle()
        }
    }

    #[derive(Clone, Copy)]
    struct CancelScope {
        flag: *const AtomicBool,
        event: Option<HANDLE>,
    }

    thread_local! {
        static ACTIVE_CANCEL: Cell<Option<CancelScope>> = const { Cell::new(None) };
    }

    struct RestoreCancel(Option<CancelScope>);

    impl Drop for RestoreCancel {
        fn drop(&mut self) {
            ACTIVE_CANCEL.with(|cell| cell.set(self.0));
        }
    }

    /// Runs `operation` with `cancelled` polled during pending overlapped pipe
    /// I/O on this thread, without cancelling the kernel I/O until `cancelled`
    /// is set or the stream's timeout expires. If an outer `with_cancel_event`
    /// is active for the same flag, its wake event is preserved.
    pub(crate) fn with_cancel<R>(cancelled: &AtomicBool, operation: impl FnOnce() -> R) -> R {
        let flag = std::ptr::from_ref(cancelled);
        let event = ACTIVE_CANCEL
            .with(Cell::get)
            .filter(|prev| std::ptr::eq(prev.flag, flag))
            .and_then(|prev| prev.event);
        let previous = ACTIVE_CANCEL.with(|cell| cell.replace(Some(CancelScope { flag, event })));
        let _restore = RestoreCancel(previous);
        operation()
    }

    /// Runs `operation` with `cancelled` (and an optional manual-reset
    /// `WakeEvent`) cancelling pending overlapped pipe I/O on this thread.
    pub(crate) fn with_cancel_event<R>(
        cancelled: &AtomicBool,
        event: Option<&WakeEvent>,
        operation: impl FnOnce() -> R,
    ) -> R {
        let scope = CancelScope {
            flag: std::ptr::from_ref(cancelled),
            event: event.map(WakeEvent::raw),
        };
        let previous = ACTIVE_CANCEL.with(|cell| cell.replace(Some(scope)));
        let _restore = RestoreCancel(previous);
        operation()
    }

    fn current_cancel() -> Option<CancelScope> {
        ACTIVE_CANCEL.with(Cell::get)
    }

    fn cancel_is_set(scope: Option<CancelScope>) -> bool {
        scope.is_some_and(|scope| {
            // SAFETY: `scope` is installed only by `with_cancel_event` on this
            // thread and restored by `RestoreCancel` before `cancelled` ends.
            unsafe { (&*scope.flag).load(Ordering::Relaxed) }
        })
    }

    fn encode_timeout(timeout: Option<Duration>) -> u64 {
        match timeout {
            None => 0,
            Some(duration) if duration.is_zero() => 1,
            Some(duration) => u64::try_from(duration.as_micros())
                .unwrap_or(u64::MAX - 1)
                .max(1)
                .saturating_add(1),
        }
    }

    fn decode_timeout(raw: u64) -> Option<Duration> {
        (raw != 0).then(|| Duration::from_micros(raw - 1))
    }

    fn wait_ms(duration: Duration) -> u32 {
        if duration.is_zero() {
            return 0;
        }
        let ms = duration.as_millis().saturating_add(u128::from(
            !duration.subsec_nanos().is_multiple_of(1_000_000),
        ));
        u32::try_from(ms).unwrap_or(INFINITE - 1).min(INFINITE - 1)
    }

    fn timeout_error(zero_timeout: bool) -> io::Error {
        if zero_timeout {
            io::ErrorKind::WouldBlock.into()
        } else {
            io::ErrorKind::TimedOut.into()
        }
    }

    enum WaitOutcome {
        Completed,
        TimedOut,
        Cancelled,
        Error(io::Error),
    }

    fn wait_overlapped(
        io_event: HANDLE,
        timeout: Option<Duration>,
        cancel: Option<CancelScope>,
    ) -> WaitOutcome {
        const CANCEL_POLL: Duration = Duration::from_millis(10);
        let deadline = timeout.and_then(|budget| Instant::now().checked_add(budget));
        let zero_timeout = timeout == Some(Duration::ZERO);
        loop {
            if cancel_is_set(cancel) {
                return WaitOutcome::Cancelled;
            }
            let remaining = match (timeout, deadline) {
                (None, _) => None,
                (Some(_), Some(deadline)) => {
                    Some(deadline.saturating_duration_since(Instant::now()))
                }
                (Some(_), None) => None,
            };
            let wait_for = match (remaining, cancel) {
                (Some(left), _) if left.is_zero() && !zero_timeout => return WaitOutcome::TimedOut,
                (Some(left), Some(CancelScope { event: None, .. })) => Some(left.min(CANCEL_POLL)),
                (None, Some(CancelScope { event: None, .. })) => Some(CANCEL_POLL),
                (left, _) => left,
            };
            let ms = wait_for.map_or(INFINITE, wait_ms);
            let status = if let Some(CancelScope {
                event: Some(cancel_event),
                ..
            }) = cancel
            {
                let handles = [cancel_event, io_event];
                // SAFETY: both handles stay open for the duration of this wait.
                unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) }
            } else {
                // SAFETY: `io_event` stays open for the duration of this wait.
                unsafe { WaitForSingleObject(io_event, ms) }
            };
            match (status, cancel.and_then(|scope| scope.event)) {
                (s, Some(_)) if s == WAIT_OBJECT_0 => return WaitOutcome::Cancelled,
                (s, Some(_)) if s == WAIT_OBJECT_0 + 1 => return WaitOutcome::Completed,
                (s, None) if s == WAIT_OBJECT_0 => return WaitOutcome::Completed,
                (s, _) if s == WAIT_TIMEOUT => {
                    if zero_timeout || deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                        return WaitOutcome::TimedOut;
                    }
                }
                _ => return WaitOutcome::Error(io::Error::last_os_error()),
            }
        }
    }

    struct PendingIo<'a> {
        handle: HANDLE,
        overlapped: &'a mut OVERLAPPED,
        active: bool,
    }

    impl<'a> PendingIo<'a> {
        fn new(handle: HANDLE, overlapped: &'a mut OVERLAPPED) -> Self {
            Self {
                handle,
                overlapped,
                active: true,
            }
        }

        fn finish(mut self, transferred: &mut u32) -> i32 {
            self.active = false;
            // SAFETY: `handle` is open and `overlapped` belongs to this pending
            // operation; `bWait = 1` waits until the kernel releases both
            // `overlapped` and the caller's I/O buffer.
            unsafe { GetOverlappedResult(self.handle, self.overlapped, transferred, 1) }
        }

        fn cancel_and_finish(mut self, transferred: &mut u32) -> i32 {
            self.active = false;
            // SAFETY: `handle` is open and `overlapped` identifies this
            // operation; waiting with `bWait = 1` guarantees the kernel no
            // longer references `overlapped` or the caller's buffer on return.
            unsafe {
                CancelIoEx(self.handle, self.overlapped);
                GetOverlappedResult(self.handle, self.overlapped, transferred, 1)
            }
        }
    }

    impl Drop for PendingIo<'_> {
        fn drop(&mut self) {
            if self.active {
                let mut transferred = 0;
                // SAFETY: same as `cancel_and_finish`; ensures no kernel
                // reference to stack `overlapped` or caller buffer survives unwind.
                unsafe {
                    CancelIoEx(self.handle, self.overlapped);
                    GetOverlappedResult(self.handle, self.overlapped, &mut transferred, 1);
                }
            }
        }
    }

    fn complete_pending(
        pending: PendingIo<'_>,
        outcome: WaitOutcome,
        zero_timeout: bool,
        eof_on_broken_pipe: bool,
    ) -> io::Result<usize> {
        let mut transferred = 0;
        let ok = match outcome {
            WaitOutcome::Completed => pending.finish(&mut transferred),
            WaitOutcome::TimedOut | WaitOutcome::Cancelled | WaitOutcome::Error(_) => {
                pending.cancel_and_finish(&mut transferred)
            }
        };
        if ok != 0 {
            return Ok(transferred as usize);
        }
        let error = io::Error::last_os_error();
        if eof_on_broken_pipe && error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
            return Ok(0);
        }
        if error.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) {
            return Err(match outcome {
                WaitOutcome::Cancelled => {
                    io::Error::new(io::ErrorKind::Interrupted, "pipe operation cancelled")
                }
                WaitOutcome::TimedOut => timeout_error(zero_timeout),
                WaitOutcome::Error(wait_error) => wait_error,
                WaitOutcome::Completed => error,
            });
        }
        Err(error)
    }

    /// A local named pipe opened for overlapped I/O. A zero timeout field means
    /// blocking; otherwise it holds the budget in microseconds plus one.
    #[derive(Debug)]
    pub struct LocalStream {
        file: File,
        nonblocking: AtomicBool,
        read_timeout: AtomicU64,
        write_timeout: AtomicU64,
    }

    impl LocalStream {
        /// Connects to the named pipe at `path`, such as `\\.\pipe\name`.
        pub fn connect(path: impl AsRef<Path>) -> io::Result<Self> {
            Self::connect_within(path.as_ref(), Duration::from_secs(1))
        }

        pub(crate) fn connect_within(path: &Path, within: Duration) -> io::Result<Self> {
            if !local_pipe(path) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected a local named pipe",
                ));
            }
            Self::open_pipe(path, within)
        }

        /// Herdr TUI uses a drive-qualified filesystem path as its local
        /// pipe name. Keep these names separate from Rex and herdr-core.
        pub(crate) fn connect_herdr(path: &Path, within: Duration) -> io::Result<Self> {
            let name = path.as_os_str().as_encoded_bytes();
            if !matches!(name, [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic())
                || name.contains(&b'/')
                || name
                    .split(|&b| b == b'\\')
                    .any(|part| matches!(part, b"" | b"." | b".."))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected a local Herdr path",
                ));
            }
            let mut pipe = std::ffi::OsString::from(r"\\.\pipe\");
            pipe.push(path);
            Self::open_pipe(Path::new(&pipe), within)
        }

        fn open_pipe(path: &Path, within: Duration) -> io::Result<Self> {
            use std::os::windows::fs::OpenOptionsExt;
            // Rex needs the caller's identity, but never needs to act as the caller.
            let mut options = OpenOptions::new();
            options
                .security_qos_flags(SECURITY_IDENTIFICATION)
                .custom_flags(FILE_FLAG_OVERLAPPED)
                .read(true)
                .write(true);
            // The peer probe may finish before Rex posts its next listener.
            // Retry only a busy pipe and respect the caller's connect budget.
            let start = Instant::now();
            loop {
                match options.open(path) {
                    Ok(file) => {
                        return Ok(Self {
                            file,
                            nonblocking: AtomicBool::new(false),
                            read_timeout: AtomicU64::new(0),
                            write_timeout: AtomicU64::new(0),
                        });
                    }
                    Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                        let left = within.saturating_sub(start.elapsed());
                        if left.is_zero() {
                            return Err(io::ErrorKind::TimedOut.into());
                        }
                        std::thread::sleep(left.min(Duration::from_millis(2)));
                    }
                    Err(error) => return Err(error),
                }
            }
        }

        /// The pid of the process that serves the pipe.
        pub fn server_pid(&self) -> io::Result<u32> {
            let mut pid = 0;
            // SAFETY: the handle is open while `self` is borrowed, and `pid`
            // is writable.
            if unsafe { GetNamedPipeServerProcessId(self.file.as_raw_handle(), &mut pid) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(pid)
        }

        pub fn try_clone(&self) -> io::Result<Self> {
            self.file.try_clone().map(|file| Self {
                file,
                nonblocking: AtomicBool::new(self.nonblocking.load(Ordering::Relaxed)),
                read_timeout: AtomicU64::new(self.read_timeout.load(Ordering::Relaxed)),
                write_timeout: AtomicU64::new(self.write_timeout.load(Ordering::Relaxed)),
            })
        }

        pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
            self.nonblocking.store(nonblocking, Ordering::Relaxed);
            Ok(())
        }

        pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.read_timeout
                .store(encode_timeout(timeout), Ordering::Relaxed);
            Ok(())
        }

        pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
            self.write_timeout
                .store(encode_timeout(timeout), Ordering::Relaxed);
            Ok(())
        }

        fn effective_read_timeout(&self) -> Option<Duration> {
            if self.nonblocking.load(Ordering::Relaxed) {
                Some(Duration::ZERO)
            } else {
                decode_timeout(self.read_timeout.load(Ordering::Relaxed))
            }
        }

        fn effective_write_timeout(&self) -> Option<Duration> {
            if self.nonblocking.load(Ordering::Relaxed) {
                Some(Duration::ZERO)
            } else {
                decode_timeout(self.write_timeout.load(Ordering::Relaxed))
            }
        }
    }

    impl Read for LocalStream {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            (&*self).read(buffer)
        }
    }

    impl Read for &LocalStream {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if buffer.is_empty() {
                return Ok(0);
            }
            let cancel = current_cancel();
            if cancel_is_set(cancel) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "pipe read cancelled",
                ));
            }
            let handle = self.file.as_raw_handle();
            let timeout = self.effective_read_timeout();
            let zero_timeout = timeout == Some(Duration::ZERO);
            let mut max_len = buffer.len().min(u32::MAX as usize);
            if zero_timeout {
                let mut available = 0;
                // SAFETY: the borrowed pipe stays open, and only the byte count is requested.
                if unsafe {
                    PeekNamedPipe(
                        handle,
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null_mut(),
                        &mut available,
                        std::ptr::null_mut(),
                    )
                } == 0
                {
                    let error = io::Error::last_os_error();
                    return if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
                        Ok(0)
                    } else {
                        Err(error)
                    };
                }
                if available == 0 {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                max_len = max_len.min(available as usize);
            }
            let event = create_manual_reset_event()?;
            // SAFETY: an all-zero OVERLAPPED is valid once `hEvent` is set.
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.as_raw_handle();
            // SAFETY: `handle` is open for overlapped I/O, `buffer` is writable
            // for `max_len` bytes, and if the call pends `PendingIo` guarantees
            // `CancelIoEx` + `GetOverlappedResult(..., TRUE)` finishes before
            // `overlapped`, `event`, or `buffer` is released.
            let ok = unsafe {
                ReadFile(
                    handle,
                    buffer.as_mut_ptr(),
                    max_len as u32,
                    std::ptr::null_mut(),
                    &mut overlapped,
                )
            };
            if ok != 0 {
                let mut transferred = 0;
                // SAFETY: the synchronous overlapped read completed on `handle`.
                if unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, 1) } != 0 {
                    return Ok(transferred as usize);
                }
                let error = io::Error::last_os_error();
                return if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
                    Ok(0)
                } else {
                    Err(error)
                };
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
                return Ok(0);
            }
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(error);
            }
            let pending = PendingIo::new(handle, &mut overlapped);
            let outcome = wait_overlapped(event.as_raw_handle(), timeout, cancel);
            complete_pending(pending, outcome, zero_timeout, true)
        }
    }

    impl Write for LocalStream {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            (&*self).write(buffer)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Write for &LocalStream {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            if buffer.is_empty() {
                return Ok(0);
            }
            let cancel = current_cancel();
            if cancel_is_set(cancel) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "pipe write cancelled",
                ));
            }
            let handle = self.file.as_raw_handle();
            let timeout = self.effective_write_timeout();
            let zero_timeout = timeout == Some(Duration::ZERO);
            let len = buffer.len().min(u32::MAX as usize) as u32;
            let event = create_manual_reset_event()?;
            // SAFETY: an all-zero OVERLAPPED is valid once `hEvent` is set.
            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            overlapped.hEvent = event.as_raw_handle();
            // SAFETY: `handle` is open for overlapped I/O, `buffer` is readable
            // for `len` bytes, and if the call pends `PendingIo` guarantees
            // `CancelIoEx` + `GetOverlappedResult(..., TRUE)` finishes before
            // `overlapped`, `event`, or `buffer` is released.
            let ok = unsafe {
                WriteFile(
                    handle,
                    buffer.as_ptr(),
                    len,
                    std::ptr::null_mut(),
                    &mut overlapped,
                )
            };
            if ok != 0 {
                let mut transferred = 0;
                // SAFETY: the synchronous overlapped write completed on `handle`.
                if unsafe { GetOverlappedResult(handle, &overlapped, &mut transferred, 1) } != 0 {
                    return Ok(transferred as usize);
                }
                return Err(io::Error::last_os_error());
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(error);
            }
            let pending = PendingIo::new(handle, &mut overlapped);
            let outcome = wait_overlapped(event.as_raw_handle(), timeout, cancel);
            complete_pending(pending, outcome, zero_timeout, false)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[cfg(test)]
    pub(crate) fn test_pipe_pair(buffer_bytes: u32) -> (std::path::PathBuf, LocalStream, File) {
        use std::{
            ffi::OsStr,
            os::windows::{ffi::OsStrExt, io::FromRawHandle as _},
            path::PathBuf,
            sync::atomic::AtomicU64,
        };
        use windows_sys::Win32::{
            Foundation::{ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE},
            Storage::FileSystem::PIPE_ACCESS_DUPLEX,
            System::Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_TYPE_BYTE, PIPE_WAIT,
            },
        };
        static NEXT_PIPE: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            r"\\.\pipe\namedrop-test-{}-{}",
            std::process::id(),
            NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
        );
        let wide: Vec<u16> = OsStr::new(&name).encode_wide().chain([0]).collect();
        // SAFETY: `wide` is NUL-terminated and all flags request a private,
        // single-instance local byte-mode pipe that rejects remote clients.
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
            io::Error::last_os_error()
        );
        // SAFETY: `CreateNamedPipeW` returned a fresh pipe handle with no other owner.
        let server = unsafe { File::from_raw_handle(raw) };
        let path = PathBuf::from(name);
        let connect_path = path.clone();
        let connector = std::thread::spawn(move || LocalStream::connect(&connect_path));
        // SAFETY: `server` is a live server pipe handle waiting for one client.
        let connected = unsafe { ConnectNamedPipe(server.as_raw_handle(), std::ptr::null_mut()) };
        if connected == 0 {
            let err = io::Error::last_os_error();
            assert_eq!(
                err.raw_os_error(),
                Some(ERROR_PIPE_CONNECTED as i32),
                "ConnectNamedPipe failed: {err}"
            );
        }
        let client = connector
            .join()
            .expect("client connect thread panicked")
            .expect("client connect failed");
        (path, client, server)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::Arc;

        fn peek_available(file: &File) -> io::Result<u32> {
            let mut available = 0;
            // SAFETY: `file` is open and only the available byte count is queried.
            if unsafe {
                PeekNamedPipe(
                    file.as_raw_handle(),
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut available,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(available)
        }

        #[test]
        fn local_pipe_rejects_non_local_and_nested_paths_and_round_trips() {
            assert!(local_pipe(Path::new(r"\\.\pipe\rex-test")));
            for bad in [
                r"\\.\pipe\",
                r"\\.\pipe\nested\name",
                r"\\.\pipe\nested/name",
                r"\\server\pipe\rex-test",
                r"C:\temp\not-a-pipe",
            ] {
                assert!(!local_pipe(Path::new(bad)), "{bad}");
                let err = LocalStream::connect(bad).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad}: {err}");
            }

            let (_path, mut client, mut server) = test_pipe_pair(4096);
            assert_eq!(client.server_pid().unwrap(), std::process::id());

            // Small write and read round-trip.
            client
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            client.write_all(b"hello pipe").unwrap();
            let mut small = [0_u8; 10];
            server.read_exact(&mut small).unwrap();
            assert_eq!(&small, b"hello pipe");
            server.write_all(b"pong reply").unwrap();
            let mut reply = [0_u8; 10];
            client.read_exact(&mut reply).unwrap();
            assert_eq!(&reply, b"pong reply");

            // Large write (> pipe buffer) succeeds intact when reader drains concurrently.
            let payload: Vec<u8> = (0..(128 * 1024)).map(|i| (i % 251) as u8).collect();
            let expected_len = payload.len();
            let reader = std::thread::spawn(move || {
                let mut received = vec![0_u8; expected_len];
                server.read_exact(&mut received).unwrap();
                received
            });
            client.write_all(&payload).unwrap();
            let received = reader.join().unwrap();
            assert_eq!(received, payload);

            // Server dropped -> EOF returns Ok(0).
            let mut eof = [0_u8; 8];
            assert_eq!(client.read(&mut eof).unwrap(), 0);
        }

        #[test]
        fn stalled_local_reader_times_out_write_without_lingering_bytes() {
            let (_path, mut client, mut server) = test_pipe_pair(4096);
            client
                .set_write_timeout(Some(Duration::from_millis(120)))
                .unwrap();
            let payload = vec![b'w'; 256 * 1024];
            let started = Instant::now();
            let err = client.write(&payload).unwrap_err();
            let waited = started.elapsed();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err:?}");
            assert!(
                waited >= Duration::from_millis(100) && waited < Duration::from_secs(1),
                "{waited:?}"
            );

            // Drain whatever fit into the pipe buffer before cancellation while
            // keeping `client` open; no lingering write may continue afterwards.
            std::thread::sleep(Duration::from_millis(80));
            let mut drained = 0usize;
            let mut chunk = [0_u8; 4096];
            while let Ok(avail) = peek_available(&server) {
                if avail == 0 {
                    break;
                }
                let to_read = (avail as usize).min(chunk.len());
                drained += server.read(&mut chunk[..to_read]).unwrap();
            }
            assert!(
                drained < payload.len(),
                "stalled write must not complete: drained {drained} of {}",
                payload.len()
            );
            std::thread::sleep(Duration::from_millis(80));
            assert_eq!(
                peek_available(&server).unwrap(),
                0,
                "no bytes may arrive after a timed-out write was cancelled"
            );
            drop(client);
            let mut rest = Vec::new();
            let _ = server.read_to_end(&mut rest);
            assert!(rest.is_empty(), "unexpected trailing bytes: {}", rest.len());
        }

        #[test]
        fn cancel_flag_and_wake_event_abort_blocked_write_and_read_promptly() {
            // 1. Flag cancels a blocked write against a stalled reader.
            let (_path, mut client, mut server) = test_pipe_pair(4096);
            client
                .set_write_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let flag = Arc::new(AtomicBool::new(false));
            let setter = {
                let flag = Arc::clone(&flag);
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(80));
                    flag.store(true, Ordering::SeqCst);
                    Instant::now()
                })
            };
            let payload = vec![b'c'; 256 * 1024];
            let err = with_cancel(&flag, || client.write(&payload)).unwrap_err();
            let cancelled_at = setter.join().unwrap();
            assert_eq!(err.kind(), io::ErrorKind::Interrupted, "{err:?}");
            assert!(
                cancelled_at.elapsed() < Duration::from_millis(250),
                "{:?}",
                cancelled_at.elapsed()
            );
            drop(client);
            let mut received = Vec::new();
            let _ = server.read_to_end(&mut received);
            assert!(received.len() < payload.len());

            // 2. WakeEvent cancels a blocked read immediately.
            let (_path, mut client, _server) = test_pipe_pair(4096);
            client
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let flag = Arc::new(AtomicBool::new(false));
            let wake = Arc::new(WakeEvent::new().unwrap());
            let waker = {
                let flag = Arc::clone(&flag);
                let wake = Arc::clone(&wake);
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(80));
                    flag.store(true, Ordering::SeqCst);
                    wake.signal();
                    Instant::now()
                })
            };
            let mut buf = [0_u8; 32];
            let err = with_cancel_event(&flag, Some(&wake), || client.read(&mut buf)).unwrap_err();
            let woken_at = waker.join().unwrap();
            assert_eq!(err.kind(), io::ErrorKind::Interrupted, "{err:?}");
            assert!(
                woken_at.elapsed() < Duration::from_millis(200),
                "{:?}",
                woken_at.elapsed()
            );

            // 3. WakeEvent cancels a blocked write immediately.
            let (_path, mut client, _server) = test_pipe_pair(4096);
            client
                .set_write_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let flag = Arc::new(AtomicBool::new(false));
            let wake = Arc::new(WakeEvent::new().unwrap());
            let waker = {
                let flag = Arc::clone(&flag);
                let wake = Arc::clone(&wake);
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(80));
                    flag.store(true, Ordering::SeqCst);
                    wake.signal();
                    Instant::now()
                })
            };
            let err = with_cancel_event(&flag, Some(&wake), || client.write(&payload)).unwrap_err();
            let woken_at = waker.join().unwrap();
            assert_eq!(err.kind(), io::ErrorKind::Interrupted, "{err:?}");
            assert!(
                woken_at.elapsed() < Duration::from_millis(200),
                "{:?}",
                woken_at.elapsed()
            );
        }

        #[test]
        fn read_timeouts_nonblocking_and_try_clone_work_together() {
            let (_path, mut client, mut server) = test_pipe_pair(4096);
            client
                .set_read_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            client
                .set_write_timeout(Some(Duration::from_millis(120)))
                .unwrap();

            // Timed read fails with TimedOut.
            let mut buf = [0_u8; 16];
            let started = Instant::now();
            let err = client.read(&mut buf).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err:?}");
            assert!(started.elapsed() >= Duration::from_millis(80));

            // Nonblocking read returns WouldBlock immediately when empty, then
            // reads bytes once written.
            client.set_nonblocking(true).unwrap();
            let started = Instant::now();
            let err = client.read(&mut buf).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::WouldBlock, "{err:?}");
            assert!(started.elapsed() < Duration::from_millis(50));

            server.write_all(b"ready").unwrap();
            let n = client.read(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"ready");

            // Restoring blocking preserves previously set read & write timeouts.
            client.set_nonblocking(false).unwrap();
            let started = Instant::now();
            let err = client.read(&mut buf).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err:?}");
            assert!(started.elapsed() >= Duration::from_millis(80));

            // Cloned handle supports concurrent read and write on the same pipe.
            let mut writer = client.try_clone().unwrap();
            writer
                .set_write_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let echo = std::thread::spawn(move || {
                let mut msg = [0_u8; 9];
                server.read_exact(&mut msg).unwrap();
                server.write_all(&msg).unwrap();
            });
            let reader_thread = std::thread::spawn(move || {
                let mut got = [0_u8; 9];
                client.read_exact(&mut got).unwrap();
                got
            });
            writer.write_all(b"full-dupl").unwrap();
            assert_eq!(&reader_thread.join().unwrap(), b"full-dupl");
            echo.join().unwrap();
        }
    }
}

pub mod process {
    use std::{io, process::Command};
    use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

    pub trait CommandExt {
        /// Starts the child in a new process group, the nearest Windows
        /// has to a Unix process group.
        fn process_group(&mut self, pgroup: i32) -> &mut Command;
        /// Windows passes no separate program name, so this does nothing.
        fn arg0<S: AsRef<std::ffi::OsStr>>(&mut self, arg: S) -> &mut Command;
        /// Windows can't replace a running program, so this runs the command,
        /// waits, and exits with its status. It returns only when the command
        /// couldn't start.
        fn exec(&mut self) -> io::Error;
    }

    impl CommandExt for Command {
        fn process_group(&mut self, _pgroup: i32) -> &mut Command {
            // Redirected stdio alone does not prevent a console window when
            // Rex or another GUI process starts a background helper.
            std::os::windows::process::CommandExt::creation_flags(
                self,
                CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW,
            )
        }

        fn arg0<S: AsRef<std::ffi::OsStr>>(&mut self, _arg: S) -> &mut Command {
            self
        }

        fn exec(&mut self) -> io::Error {
            match self.status() {
                Ok(status) => std::process::exit(status.code().unwrap_or(1)),
                Err(error) => error,
            }
        }
    }

    pub trait ExitStatusExt {
        /// Windows has no signals.
        fn signal(&self) -> Option<i32>;
    }

    impl ExitStatusExt for std::process::ExitStatus {
        fn signal(&self) -> Option<i32> {
            None
        }
    }

    /// This process's parent, or 0 when Windows doesn't know it.
    pub fn parent_id() -> u32 {
        super::parent_pid(std::process::id()).unwrap_or(0)
    }
}

/// Win32 error codes and the POSIX error numbers they mean. `errno` reads a
/// code through this table, so code that sorts errors by errno sorts Windows
/// errors the same way.
const WIN32_ERRNO: &[(i32, i32)] = &[
    (2, libc::ENOENT),           // ERROR_FILE_NOT_FOUND
    (3, libc::ENOENT),           // ERROR_PATH_NOT_FOUND
    (4, libc::EMFILE),           // ERROR_TOO_MANY_OPEN_FILES
    (5, libc::EACCES),           // ERROR_ACCESS_DENIED
    (6, libc::EBADF),            // ERROR_INVALID_HANDLE
    (8, libc::ENOMEM),           // ERROR_NOT_ENOUGH_MEMORY
    (14, libc::ENOMEM),          // ERROR_OUTOFMEMORY
    (19, libc::EROFS),           // ERROR_WRITE_PROTECT
    (39, libc::ENOSPC),          // ERROR_HANDLE_DISK_FULL
    (80, libc::EEXIST),          // ERROR_FILE_EXISTS
    (87, libc::EINVAL),          // ERROR_INVALID_PARAMETER
    (109, libc::EPIPE),          // ERROR_BROKEN_PIPE
    (112, libc::ENOSPC),         // ERROR_DISK_FULL
    (121, libc::ETIMEDOUT),      // ERROR_SEM_TIMEOUT
    (145, libc::ENOTEMPTY),      // ERROR_DIR_NOT_EMPTY
    (183, libc::EEXIST),         // ERROR_ALREADY_EXISTS
    (231, libc::EAGAIN),         // ERROR_PIPE_BUSY
    (267, libc::ENOTDIR),        // ERROR_DIRECTORY
    (995, libc::EINTR),          // ERROR_OPERATION_ABORTED
    (1006, ESTALE),              // ERROR_FILE_INVALID: the volume changed
    (1117, libc::EIO),           // ERROR_IO_DEVICE
    (1295, EDQUOT),              // ERROR_DISK_QUOTA_EXCEEDED
    (1314, libc::EPERM),         // ERROR_PRIVILEGE_NOT_HELD
    (1460, libc::ETIMEDOUT),     // ERROR_TIMEOUT
    (1921, libc::ELOOP),         // ERROR_CANT_RESOLVE_FILENAME
    (10035, libc::EWOULDBLOCK),  // WSAEWOULDBLOCK
    (10061, libc::ECONNREFUSED), // WSAECONNREFUSED
];

/// Bit 29 marks an application-defined Win32 code. `os_error` carries an
/// errno that no Win32 code means in that range, and `errno` reads it back.
const APPLICATION_CODE: i32 = 1 << 29;

/// The POSIX error number of an operating-system error: a Win32 code read
/// through `WIN32_ERRNO`, or `None` for a code the table doesn't list.
pub fn errno(error: &io::Error) -> Option<i32> {
    let code = error.raw_os_error()?;
    if code & APPLICATION_CODE != 0 {
        return Some(code & !APPLICATION_CODE);
    }
    WIN32_ERRNO
        .iter()
        .find(|(win32, _)| *win32 == code)
        .map(|(_, errno)| *errno)
}

/// An operating-system error with the POSIX error number `errno`: the first
/// Win32 code that means it, or an application-defined code.
pub fn os_error(errno: i32) -> io::Error {
    let code = WIN32_ERRNO
        .iter()
        .find(|(_, mapped)| *mapped == errno)
        .map_or(APPLICATION_CODE | errno, |(win32, _)| *win32);
    io::Error::from_raw_os_error(code)
}

/// Errnos the Windows C runtime doesn't define, numbered past its own.
pub const ESTALE: i32 = 200;
pub const EDQUOT: i32 = 201;

/// Windows has no user IDs. Every file is the current user's, as the module
/// docs say, so this is a fixed value that matches `MetadataExt::uid`.
pub fn effective_uid() -> u32 {
    0
}

pub fn uid() -> u32 {
    effective_uid()
}

/// Whether `candidate` is a canonical Windows string SID (`S-...`) that names
/// the same security principal as this process's token user, verified via
/// Windows token and SID APIs.
pub(crate) fn same_account_sid(candidate: &str) -> bool {
    // Compare only with the canonical text returned by the OS. No caller-supplied
    // SID, alias, or display name is converted to a native pointer.
    current_user_sid().is_ok_and(|sid| sid == candidate)
}

pub(crate) fn current_user_sid() -> io::Result<String> {
    account_sid::current_user()
}

mod account_sid {
    use super::Handle;
    use std::{ffi::c_void, io, mem::MaybeUninit, ptr, slice};
    use windows_sys::Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE, LocalFree},
        Security::{
            Authorization::ConvertSidToStringSidW, GetTokenInformation, IsValidSid, PSID,
            TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    struct LocalMem(*mut c_void);

    impl Drop for LocalMem {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was allocated by `ConvertSidToStringSidW` via `LocalAlloc`, and only this guard
                // frees it.
                unsafe { LocalFree(self.0) };
            }
        }
    }

    pub(super) fn current_user() -> io::Result<String> {
        let mut raw_token: HANDLE = ptr::null_mut();
        // SAFETY: `GetCurrentProcess()` returns a pseudo-handle that requires
        // no closing, and `raw_token` receives a fresh token handle on success.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if raw_token.is_null() {
            return Err(io::Error::other("OpenProcessToken returned a null handle"));
        }
        let token = Handle(raw_token);

        let mut needed = 0_u32;
        // SAFETY: querying the required `TokenUser` buffer size with a null
        // buffer and zero length writes the byte count into `needed`.
        let first =
            unsafe { GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut needed) };
        if first != 0 {
            return Err(io::Error::other(
                "GetTokenInformation unexpectedly succeeded with a zero-length buffer",
            ));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            return Err(error);
        }
        let unit = std::mem::size_of::<TOKEN_USER>();
        if (needed as usize) < unit {
            return Err(io::Error::other("TokenUser buffer size was too small"));
        }
        let count = (needed as usize).div_ceil(unit);
        let capacity = count
            .checked_mul(unit)
            .and_then(|bytes| u32::try_from(bytes).ok())
            .ok_or_else(|| io::Error::other("TokenUser buffer size overflow"))?;
        let mut buffer: Vec<MaybeUninit<TOKEN_USER>> =
            (0..count).map(|_| MaybeUninit::zeroed()).collect();
        let mut returned = 0_u32;
        // SAFETY: `token.0` is an open token handle with `TOKEN_QUERY`, and
        // `buffer` is properly aligned for `TOKEN_USER` and writable for
        // `capacity` bytes.
        if unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                capacity,
                &mut returned,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if (returned as usize) < unit {
            return Err(io::Error::other("TokenUser information was truncated"));
        }
        // SAFETY: `GetTokenInformation` wrote a valid `TOKEN_USER` at the start
        // of `buffer`, and `buffer` stays alive during conversion.
        let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        // SAFETY: `IsValidSid` validates the SID structure pointed to by `sid`.
        if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
            return Err(io::Error::other("process token user SID is invalid"));
        }
        sid_to_string(sid)
    }

    fn sid_to_string(sid: PSID) -> io::Result<String> {
        let mut raw: *mut u16 = ptr::null_mut();
        // SAFETY: `sid` was validated with `IsValidSid`, and `raw` receives a
        // `LocalAlloc`-allocated NUL-terminated UTF-16 string on success.
        if unsafe { ConvertSidToStringSidW(sid, &mut raw) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _guard = LocalMem(raw.cast());
        if raw.is_null() {
            return Err(io::Error::other("ConvertSidToStringSidW returned null"));
        }
        let mut len = 0_usize;
        // SAFETY: `ConvertSidToStringSidW` guarantees a NUL-terminated UTF-16
        // string alive until `_guard` drops.
        let wide = unsafe {
            while *raw.add(len) != 0 {
                len += 1;
            }
            slice::from_raw_parts(raw, len)
        };
        String::from_utf16(wide)
            .map_err(|_| io::Error::other("Windows SID string was not valid UTF-16"))
    }
}

/// Whether a process exists.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Liveness {
    Alive,
    Gone,
    /// The check failed for another reason.
    Unknown,
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is open, and only this owner closes it.
        unsafe { CloseHandle(self.0) };
    }
}

fn open_process(pid: u32, access: u32) -> Option<Handle> {
    // SAFETY: OpenProcess only takes flags and a pid.
    let handle = unsafe { OpenProcess(access, 0, pid) };
    // Construct the owner only on success. Dropping a null handle would
    // overwrite OpenProcess's last error before liveness can inspect it.
    if handle.is_null() {
        None
    } else {
        Some(Handle(handle))
    }
}

#[test]
fn a_missing_process_is_gone_and_preserves_the_open_error() {
    assert_eq!(liveness(std::process::id()), Liveness::Alive);
    assert_eq!(liveness(u32::MAX), Liveness::Gone);
}

pub fn liveness(pid: u32) -> Liveness {
    const ERROR_INVALID_PARAMETER: i32 = 87;
    const ERROR_ACCESS_DENIED: i32 = 5;
    let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION) else {
        return match io::Error::last_os_error().raw_os_error() {
            Some(ERROR_INVALID_PARAMETER) => Liveness::Gone,
            Some(ERROR_ACCESS_DENIED) => Liveness::Alive,
            _ => Liveness::Unknown,
        };
    };
    let mut code = 0;
    // SAFETY: the handle is open with query access, and `code` is writable.
    if unsafe { GetExitCodeProcess(process.0, &mut code) } == 0 {
        return Liveness::Unknown;
    }
    if code == STILL_ACTIVE as u32 {
        Liveness::Alive
    } else {
        Liveness::Gone
    }
}

/// Windows has no SIGTERM, so this stops the process at once.
pub fn terminate(pid: u32) {
    kill(pid);
}

/// Keeps this process's stdin, stdout and stderr out of the processes it
/// starts unless a spawn hands them on. Windows gives a child every handle
/// marked inheritable, so a detached worker would otherwise hold its
/// caller's pipes open, and a caller waiting for end of file would wait for
/// the worker to exit. A spawn that inherits stdio still gets it: Rust
/// passes the child an inheritable duplicate.
pub fn keep_stdio_private() {
    use windows_sys::Win32::{
        Foundation::{HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation},
        System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
    };
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: GetStdHandle takes no pointers.
        let handle = unsafe { GetStdHandle(which) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        // SAFETY: the handle is this process's own; only its flag changes.
        // A handle that refuses, such as a console's, is left as it is.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
}

pub fn kill(pid: u32) {
    if let Some(process) = open_process(pid, PROCESS_TERMINATE) {
        // SAFETY: the handle is open with terminate access.
        unsafe { TerminateProcess(process.0, 1) };
    }
}

/// Stops `child` and every process it started, the nearest Windows has to
/// stopping a Unix process group.
///
/// Windows reuses pids and keeps a process's parent pid after the parent
/// exits, so a process can name a parent pid that now belongs to another
/// process. Only a process that started after the parent it names is that
/// parent's child, so no other process is stopped.
pub fn kill_group(child: &Child) {
    let mut doomed = vec![(child.id(), started(child.id()))];
    let processes = processes();
    let mut index = 0;
    while index < doomed.len() {
        let (parent, parent_started) = doomed[index];
        index += 1;
        let Some(parent_started) = parent_started else {
            continue;
        };
        for (pid, owner) in &processes {
            if *owner != parent || doomed.iter().any(|(known, _)| known == pid) {
                continue;
            }
            let started = started(*pid);
            if started.is_some_and(|started| started >= parent_started) {
                doomed.push((*pid, started));
            }
        }
    }
    for (pid, _) in doomed {
        kill(pid);
    }
}

/// When a process started, in 100 ns units since 1601, or `None` when
/// Windows doesn't say.
fn started(pid: u32) -> Option<u64> {
    use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetProcessTimes};
    let process = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: the handle is open with query access, and the four times are
    // writable.
    if unsafe { GetProcessTimes(process.0, &mut created, &mut exited, &mut kernel, &mut user) } == 0
    {
        return None;
    }
    Some(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

/// Live creation-time read of a Windows process from one open handle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProcessStart {
    /// The process is still running, with its creation time in 100 ns units
    /// since 1601.
    Alive(u64),
    /// No process has this PID, or it has already exited.
    Gone,
    /// The process may exist, and its exit state or creation time cannot be
    /// read.
    Unreadable,
}

/// Reads a process's creation time and exit state on a single open handle so
/// both facts belong to the same process incarnation.
pub(crate) fn live_process_started(pid: u32) -> ProcessStart {
    use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetProcessTimes};
    use windows_sys::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::WaitForSingleObject,
    };
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    if pid == 0 {
        return ProcessStart::Gone;
    }
    let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE) else {
        return match io::Error::last_os_error().raw_os_error() {
            Some(ERROR_INVALID_PARAMETER) => ProcessStart::Gone,
            _ => ProcessStart::Unreadable,
        };
    };
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: the handle is open with query access, and the four times are
    // writable.
    if unsafe { GetProcessTimes(process.0, &mut created, &mut exited, &mut kernel, &mut user) } == 0
    {
        return ProcessStart::Unreadable;
    }
    // A running process has no defined exit time, and an exited one can
    // return STILL_ACTIVE as its exit code. Test the handle's signal instead.
    // SAFETY: the process handle is open with SYNCHRONIZE access.
    match unsafe { WaitForSingleObject(process.0, 0) } {
        WAIT_OBJECT_0 => return ProcessStart::Gone,
        WAIT_TIMEOUT => {}
        _ => return ProcessStart::Unreadable,
    }
    let creation = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
    if creation == 0 {
        return ProcessStart::Unreadable;
    }
    ProcessStart::Alive(creation)
}

/// Each process's ID and its parent's ID.
pub fn processes() -> Vec<(u32, u32)> {
    // SAFETY: the snapshot call only takes flags.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let snapshot = Handle(snapshot);
    // SAFETY: an all-zero PROCESSENTRY32W is valid once its size is set.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut found = Vec::new();
    // SAFETY: the snapshot is open and `entry` has its size set.
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
    while more {
        found.push((entry.th32ProcessID, entry.th32ParentProcessID));
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
    }
    found
}

/// A process's parent, or `None` when it isn't running.
pub fn parent_pid(pid: u32) -> Option<u32> {
    processes()
        .into_iter()
        .find(|(id, _)| *id == pid)
        .map(|(_, parent)| parent)
        .filter(|parent| *parent != 0)
}

/// Stop the ancestry walk at a missing parent or a PID reused since the child started.
pub(crate) fn verified_parent(pid: u32) -> Option<u32> {
    verified_parents()(pid)
}

/// `verified_parent` for many processes, from one listing of them.
pub(crate) fn verified_parents() -> impl Fn(u32) -> Option<u32> {
    let parents: std::collections::HashMap<u32, u32> = processes().into_iter().collect();
    move |pid| {
        let child_started = started(pid)?;
        // A parent that exited can still be opened while anything holds a
        // handle to it, so it counts only while it is listed.
        let parent = parents
            .get(&pid)
            .copied()
            .filter(|parent| *parent != 0 && parents.contains_key(parent))?;
        (started(parent)? <= child_started).then_some(parent)
    }
}

/// The processes on this process's console, itself included, or none when it
/// has no console.
pub(crate) fn console_processes() -> Vec<u32> {
    use windows_sys::Win32::System::Console::GetConsoleProcessList;
    let mut pids = vec![0_u32; 64];
    loop {
        // SAFETY: the call writes at most the buffer's length. When the list
        // is longer, it writes nothing and returns the length it needs.
        let count = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), pids.len() as u32) } as usize;
        if count <= pids.len() {
            pids.truncate(count);
            return pids;
        }
        pids.resize(count * 2, 0);
    }
}

/// The path of the executable a process runs, or `None` when unreadable.
pub fn process_executable(pid: u32) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Threading::{PROCESS_NAME_WIN32, QueryFullProcessImageNameW};
    let process = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let mut buffer = vec![0_u16; 32_768];
    let mut length = buffer.len() as u32;
    // SAFETY: the handle is open with query access, and `length` is the
    // buffer's size in UTF-16 units; the call writes at most that many.
    if unsafe {
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &mut length,
        )
    } == 0
    {
        return None;
    }
    buffer.truncate(length as usize);
    Some(std::ffi::OsString::from_wide(&buffer).into())
}

/// Waits for `pid` to exit. Windows keeps no zombies, so nothing is reaped.
pub fn reap(pid: i32) {
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForSingleObject};
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let Some(process) = u32::try_from(pid)
        .ok()
        .and_then(|pid| open_process(pid, SYNCHRONIZE))
    else {
        return;
    };
    // SAFETY: the handle is open with synchronize access.
    unsafe { WaitForSingleObject(process.0, INFINITE) };
}

/// The width of the console stdout writes to, or `None` when it isn't a
/// console.
pub fn stdout_columns() -> Option<usize> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo,
    };
    // SAFETY: an all-zero CONSOLE_SCREEN_BUFFER_INFO is a valid value.
    let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: stdout's handle stays open for the process, and `info` is
    // writable.
    if unsafe { GetConsoleScreenBufferInfo(std::io::stdout().as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    let width = i32::from(info.srWindow.Right) - i32::from(info.srWindow.Left) + 1;
    usize::try_from(width).ok().filter(|width| *width > 0)
}

pub fn host_name() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|name| !name.is_empty())
}

pub fn fill_random(bytes: &mut [u8]) -> io::Result<()> {
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    // SAFETY: `bytes` is writable for its length.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(io::Error::other(format!(
            "BCryptGenRandom failed with status {status:#x}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod process_start_tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    #[test]
    fn live_process_started_tracks_current_missing_and_exiting_child_processes() {
        const CHILD_ENV: &str = "NAMEDROP_TEST_LIVE_PROCESS_STARTED_EXIT_CODE";
        if let Ok(code) = std::env::var(CHILD_ENV) {
            let code: i32 = code.parse().unwrap();
            let _ = writeln!(std::io::stderr(), "READY");
            let _ = std::io::stderr().flush();
            let mut sink = Vec::new();
            let _ = std::io::stdin().read_to_end(&mut sink);
            std::process::exit(code);
        }

        let self_pid = std::process::id();
        let ProcessStart::Alive(self_created) = live_process_started(self_pid) else {
            panic!("current process must read as alive");
        };
        assert!(self_created > 0);
        assert_eq!(
            live_process_started(self_pid),
            ProcessStart::Alive(self_created)
        );
        assert_eq!(live_process_started(0), ProcessStart::Gone);
        assert_eq!(live_process_started(u32::MAX), ProcessStart::Gone);

        // Cover both a normal exit (0) and STILL_ACTIVE (259), while the
        // parent still holds the child handle and again after wait/drop.
        for exit_code in [0_i32, STILL_ACTIVE] {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "platform::windows::process_start_tests::live_process_started_tracks_current_missing_and_exiting_child_processes",
                    "--nocapture",
                ])
                .env(CHILD_ENV, exit_code.to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let child_pid = child.id();
            let mut stderr = BufReader::new(child.stderr.take().unwrap());
            let mut ready = String::new();
            loop {
                ready.clear();
                let n = stderr.read_line(&mut ready).unwrap();
                assert!(n > 0, "child exited before signaling readiness");
                if ready.trim() == "READY" {
                    break;
                }
            }

            let ProcessStart::Alive(child_created) = live_process_started(child_pid) else {
                panic!("running child {child_pid} must read as alive");
            };
            assert!(child_created >= self_created);
            assert_eq!(
                live_process_started(child_pid),
                ProcessStart::Alive(child_created)
            );
            assert_eq!(verified_parent(child_pid), Some(self_pid));
            assert_eq!(
                fs::canonicalize(process_executable(child_pid).unwrap()).unwrap(),
                fs::canonicalize(std::env::current_exe().unwrap()).unwrap()
            );

            // Release stdin so the child exits, while keeping `child` (and its
            // process handle) open so OpenProcess still succeeds on the dead
            // process object.
            drop(child.stdin.take());
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut state = live_process_started(child_pid);
            while state != ProcessStart::Gone && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
                state = live_process_started(child_pid);
            }
            assert_eq!(
                state,
                ProcessStart::Gone,
                "exited child with code {exit_code} must read as Gone while handle stays open"
            );

            let status = child.wait().unwrap();
            assert_eq!(status.code(), Some(exit_code));
            drop(child);
            assert_eq!(live_process_started(child_pid), ProcessStart::Gone);
        }
    }
}
