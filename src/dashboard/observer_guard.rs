//! Minimal liveness guard. It owns/reaps one CLI group, never the source PTY.
use crate::platform::process::CommandExt;
use std::{
    env, io,
    process::{Command, ExitCode, Stdio},
};

pub(super) fn run(terminal: &str, rows: Option<u16>, cols: Option<u16>) -> ExitCode {
    let result = run_inner(terminal, rows, cols);
    // Child diagnostics and terminal bytes must not enter dashboard logs.
    ExitCode::from(result.unwrap_or(1))
}

fn run_inner(terminal: &str, rows: Option<u16>, cols: Option<u16>) -> io::Result<u8> {
    if terminal.is_empty()
        || terminal.len() > 512
        || terminal.starts_with('-')
        || terminal.chars().any(char::is_control)
    {
        return Ok(1);
    }
    let socket =
        env::var_os("HERDR_SOCKET_PATH").ok_or_else(|| io::Error::other("missing socket"))?;
    #[cfg(unix)]
    {
        // SAFETY: fstat writes to a valid stack allocation; fd 0 is borrowed stdin.
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe { libc::fstat(0, stat.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fstat succeeded above.
        if unsafe { stat.assume_init() }.st_mode & libc::S_IFMT != libc::S_IFIFO {
            return Ok(1);
        }
    }
    #[cfg(windows)]
    let parent = match win_guard::ParentWatcher::watch_stdin()? {
        Some(watcher) => watcher,
        None => return Ok(1),
    };
    #[cfg(windows)]
    if parent.is_gone() {
        return Ok(0);
    }
    let mut command = Command::new(env::var_os("HERDR_BIN_PATH").unwrap_or_else(|| "herdr".into()));
    command.args(["terminal", "session", "observe", terminal]);
    if let Some(rows) = rows {
        command.arg("--rows").arg(rows.to_string());
    }
    if let Some(cols) = cols {
        command.arg("--cols").arg(cols.to_string());
    }
    let mut child = command
        .env("HERDR_SOCKET_PATH", socket)
        .env_remove("HERDR_PANE_ID")
        .env_remove("HERDR_TAB_ID")
        .env_remove("HERDR_WORKSPACE_ID")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::null())
        .spawn()?;
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                break Ok(status
                    .code()
                    .and_then(|code| u8::try_from(code).ok())
                    .unwrap_or(1));
            }
            Ok(None) => {}
            Err(error) => break Err(error),
        }
        #[cfg(windows)]
        {
            if parent.is_gone() {
                break Ok(0);
            }
            parent.wait_for_child_or_parent(&child, std::time::Duration::from_millis(50))?;
        }
        #[cfg(unix)]
        let mut fd = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll borrows one valid pollfd. EOF/HUP on this private pipe
        // means our sole parent died or explicitly cancelled this observation.
        #[cfg(unix)]
        {
            let ready = unsafe { libc::poll(&mut fd, 1, 50) };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break Err(error);
            }
            if ready > 0 {
                break Ok(0);
            }
        }
    };
    crate::runtime::stop_process_group(&mut child);
    result
}

/// Watches the private stdin pipe from the parent dashboard process and wakes
/// the guard loop via a manual-reset Win32 event as soon as the pipe closes
/// (parent exit/kill/cancel) or receives unexpected bytes.
#[cfg(windows)]
mod win_guard {
    use std::{
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::Child,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread::{self, JoinHandle},
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::{
            DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_BROKEN_PIPE, HANDLE,
            INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType, ReadFile},
        System::{
            Console::{GetStdHandle, STD_INPUT_HANDLE},
            IO::CancelIoEx,
            Pipes::PeekNamedPipe,
            Threading::{
                CreateEventW, GetCurrentProcess, INFINITE, SetEvent, WaitForMultipleObjects,
            },
        },
    };

    pub(super) fn is_pipe_handle(handle: HANDLE) -> bool {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return false;
        }
        // SAFETY: `GetFileType` queries only the type of the given handle.
        unsafe { GetFileType(handle) == FILE_TYPE_PIPE }
    }

    pub(super) fn create_manual_reset_event(signaled: bool) -> io::Result<OwnedHandle> {
        // SAFETY: creating an unnamed manual-reset event takes no borrowed pointers.
        let raw =
            unsafe { CreateEventW(std::ptr::null(), 1, i32::from(signaled), std::ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CreateEventW` returned a fresh handle owned only by us.
        Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
    }

    fn peek_pipe_gone(handle: HANDLE) -> io::Result<bool> {
        let mut available = 0_u32;
        // SAFETY: `handle` is an open pipe handle and only `available` is requested.
        if unsafe {
            PeekNamedPipe(
                handle,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut available,
                std::ptr::null_mut(),
            )
        } != 0
        {
            return Ok(available > 0);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) {
            Ok(true)
        } else {
            Err(error)
        }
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

    pub(super) struct ParentWatcher {
        handle: Arc<OwnedHandle>,
        event: Arc<OwnedHandle>,
        gone: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
        finished: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl ParentWatcher {
        pub(super) fn watch_stdin() -> io::Result<Option<Self>> {
            // SAFETY: `GetStdHandle` takes no pointers.
            let stdin = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
            if !is_pipe_handle(stdin) {
                return Ok(None);
            }
            let mut duplicated: HANDLE = std::ptr::null_mut();
            // SAFETY: `GetCurrentProcess` returns a pseudo-handle; `stdin` is a
            // valid open pipe handle; `bInheritHandle = 0` keeps the duplicate private.
            if unsafe {
                let current = GetCurrentProcess();
                DuplicateHandle(
                    current,
                    stdin,
                    current,
                    &mut duplicated,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `DuplicateHandle` succeeded and produced a fresh handle.
            let owned = unsafe { OwnedHandle::from_raw_handle(duplicated) };
            Self::start(owned).map(Some)
        }

        pub(super) fn start(handle: OwnedHandle) -> io::Result<Self> {
            let already_gone = peek_pipe_gone(handle.as_raw_handle())?;
            let handle = Arc::new(handle);
            let event = Arc::new(create_manual_reset_event(already_gone)?);
            let gone = Arc::new(AtomicBool::new(already_gone));
            let stop = Arc::new(AtomicBool::new(false));
            let finished = Arc::new(AtomicBool::new(already_gone));
            let thread = if already_gone {
                None
            } else {
                let read_handle = Arc::clone(&handle);
                let read_event = Arc::clone(&event);
                let read_gone = Arc::clone(&gone);
                let read_stop = Arc::clone(&stop);
                let read_finished = Arc::clone(&finished);
                Some(
                    thread::Builder::new()
                        .name("observer-liveness".into())
                        .spawn(move || {
                            let mut byte = [0_u8; 1];
                            let mut read = 0_u32;
                            if !read_stop.load(Ordering::Acquire) {
                                // SAFETY: `read_handle` is kept alive by this Arc,
                                // and `byte`/`read` are valid writable stack slots.
                                let _ = unsafe {
                                    ReadFile(
                                        read_handle.as_raw_handle(),
                                        byte.as_mut_ptr(),
                                        1,
                                        &mut read,
                                        std::ptr::null_mut(),
                                    )
                                };
                                if !read_stop.load(Ordering::Acquire) {
                                    read_gone.store(true, Ordering::Release);
                                    // SAFETY: `read_event` is kept alive by this Arc.
                                    unsafe { SetEvent(read_event.as_raw_handle()) };
                                }
                            }
                            read_finished.store(true, Ordering::Release);
                        })?,
                )
            };
            Ok(Self {
                handle,
                event,
                gone,
                stop,
                finished,
                thread,
            })
        }

        pub(super) fn is_gone(&self) -> bool {
            self.gone.load(Ordering::Acquire)
        }

        pub(super) fn wait_for_child_or_parent(
            &self,
            child: &Child,
            timeout: Duration,
        ) -> io::Result<()> {
            self.wait_for_handle_or_parent(child.as_raw_handle(), timeout)
        }

        pub(super) fn wait_for_handle_or_parent(
            &self,
            other: HANDLE,
            timeout: Duration,
        ) -> io::Result<()> {
            let handles = [self.event.as_raw_handle(), other];
            let ms = wait_ms(timeout);
            // SAFETY: both handles remain open for the duration of this wait.
            let status = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) };
            if status == WAIT_OBJECT_0 || status == WAIT_OBJECT_0 + 1 || status == WAIT_TIMEOUT {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }

        #[cfg(test)]
        pub(super) fn wait_event(&self, timeout: Duration) -> io::Result<bool> {
            use windows_sys::Win32::System::Threading::WaitForSingleObject;
            // SAFETY: `self.event` remains open while `self` is borrowed.
            let status =
                unsafe { WaitForSingleObject(self.event.as_raw_handle(), wait_ms(timeout)) };
            if status == WAIT_OBJECT_0 {
                Ok(true)
            } else if status == WAIT_TIMEOUT {
                Ok(false)
            } else {
                Err(io::Error::last_os_error())
            }
        }
    }

    impl Drop for ParentWatcher {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            let Some(thread) = self.thread.take() else {
                return;
            };
            let deadline = Instant::now() + Duration::from_millis(250);
            while !self.finished.load(Ordering::Acquire) {
                // SAFETY: `self.handle` stays open while owned by `self` and the watcher thread.
                unsafe { CancelIoEx(self.handle.as_raw_handle(), std::ptr::null()) };
                if self.finished.load(Ordering::Acquire) || Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
            if self.finished.load(Ordering::Acquire) {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_rejects_invalid_terminal_names_before_spawning() {
        for invalid in [
            "",
            "-leading-dash",
            "has\nnewline",
            "has\0nul",
            &"a".repeat(513),
        ] {
            assert_eq!(run_inner(invalid, None, None).unwrap(), 1, "{invalid:?}");
        }
    }

    #[cfg(windows)]
    mod windows_tests {
        use super::super::win_guard::{ParentWatcher, create_manual_reset_event, is_pipe_handle};
        use std::{
            fs::File,
            io::{self, Write},
            os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
            thread,
            time::{Duration, Instant},
        };
        use windows_sys::Win32::{
            Foundation::{HANDLE, INVALID_HANDLE_VALUE},
            System::{Pipes::CreatePipe, Threading::SetEvent},
        };

        fn anon_pipe() -> (OwnedHandle, File) {
            let mut read: HANDLE = std::ptr::null_mut();
            let mut write: HANDLE = std::ptr::null_mut();
            // SAFETY: `CreatePipe` writes fresh handles to `read` and `write`.
            assert_ne!(
                unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) },
                0,
                "CreatePipe failed: {}",
                io::Error::last_os_error()
            );
            // SAFETY: both handles were freshly created with no other owners.
            unsafe {
                (
                    OwnedHandle::from_raw_handle(read),
                    File::from_raw_handle(write),
                )
            }
        }

        #[test]
        fn parent_watcher_detects_eof_unexpected_input_and_preclosed_pipes() {
            // 1. Closing the parent write end triggers EOF promptly.
            let (read, write) = anon_pipe();
            assert!(is_pipe_handle(read.as_raw_handle()));
            let watcher = ParentWatcher::start(read).unwrap();
            assert!(!watcher.is_gone());
            let closer = thread::spawn(move || {
                thread::sleep(Duration::from_millis(40));
                drop(write);
            });
            let started = Instant::now();
            assert!(watcher.wait_event(Duration::from_secs(2)).unwrap());
            assert!(watcher.is_gone());
            assert!(started.elapsed() < Duration::from_secs(1));
            closer.join().unwrap();

            // 2. Unexpected bytes written by the parent trigger cancellation promptly.
            let (read, mut write) = anon_pipe();
            let watcher = ParentWatcher::start(read).unwrap();
            assert!(!watcher.is_gone());
            let writer = thread::spawn(move || {
                thread::sleep(Duration::from_millis(40));
                write.write_all(b"x").unwrap();
                write
            });
            let started = Instant::now();
            assert!(watcher.wait_event(Duration::from_secs(2)).unwrap());
            assert!(watcher.is_gone());
            assert!(started.elapsed() < Duration::from_secs(1));
            drop(writer.join().unwrap());

            // 3. A pipe already closed before starting is reported gone immediately.
            let (read, write) = anon_pipe();
            drop(write);
            let watcher = ParentWatcher::start(read).unwrap();
            assert!(watcher.is_gone());
            assert!(watcher.wait_event(Duration::ZERO).unwrap());
        }

        #[test]
        fn parent_watcher_cancels_cleanly_on_drop_and_rejects_non_pipes() {
            assert!(!is_pipe_handle(std::ptr::null_mut()));
            assert!(!is_pipe_handle(INVALID_HANDLE_VALUE));
            let nul = File::open("NUL").unwrap();
            assert!(!is_pipe_handle(nul.as_raw_handle()));

            let (read, _write_kept_open) = anon_pipe();
            let watcher = ParentWatcher::start(read).unwrap();
            thread::sleep(Duration::from_millis(20));
            let started = Instant::now();
            drop(watcher);
            assert!(
                started.elapsed() < Duration::from_millis(500),
                "dropping ParentWatcher hung waiting on live pipe: {:?}",
                started.elapsed()
            );
        }

        #[test]
        fn wait_for_handle_or_parent_wakes_on_child_signal_parent_eof_or_timeout() {
            // 1. Wakes immediately when the child handle signals while parent stays open.
            let (read, _write_kept_open) = anon_pipe();
            let watcher = ParentWatcher::start(read).unwrap();
            let child_event = create_manual_reset_event(false).unwrap();
            let child_raw = child_event.as_raw_handle() as usize;
            let signaler = thread::spawn(move || {
                thread::sleep(Duration::from_millis(40));
                // SAFETY: `child_event` outlives the joined `signaler` thread.
                unsafe { SetEvent(child_raw as HANDLE) };
            });
            let started = Instant::now();
            watcher
                .wait_for_handle_or_parent(child_event.as_raw_handle(), Duration::from_secs(2))
                .unwrap();
            assert!(!watcher.is_gone());
            assert!(started.elapsed() < Duration::from_secs(1));
            signaler.join().unwrap();

            // 2. Returns after timeout when neither child nor parent signals.
            let quiet_child = create_manual_reset_event(false).unwrap();
            let started = Instant::now();
            watcher
                .wait_for_handle_or_parent(quiet_child.as_raw_handle(), Duration::from_millis(50))
                .unwrap();
            assert!(!watcher.is_gone());
            assert!(started.elapsed() >= Duration::from_millis(30));
            assert!(started.elapsed() < Duration::from_secs(1));

            // 3. Wakes promptly when parent pipe closes while child handle stays quiet.
            drop(_write_kept_open);
            let started = Instant::now();
            watcher
                .wait_for_handle_or_parent(quiet_child.as_raw_handle(), Duration::from_secs(2))
                .unwrap();
            assert!(watcher.is_gone());
            assert!(started.elapsed() < Duration::from_secs(1));
        }
    }
}
