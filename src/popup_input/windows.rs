//! A popup owns its console input for the lifetime of this process.
use std::{
    cell::Cell,
    io::{self, IsTerminal, Read},
    os::windows::io::AsRawHandle,
    sync::{Mutex, OnceLock, mpsc},
    time::Duration,
};
use windows_sys::Win32::System::Console::{
    ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_VIRTUAL_TERMINAL_INPUT, GetConsoleMode,
    SetConsoleMode,
};

thread_local! {
    static POLLING: Cell<bool> = const { Cell::new(false) };
}

pub(crate) struct InputMode {
    previous: Option<u32>,
    polling: bool,
}

impl InputMode {
    pub(crate) fn enter() -> Result<Self, String> {
        Self::configure(false)
    }
    pub(crate) fn polling() -> Result<Self, String> {
        Self::configure(true)
    }

    fn configure(polling: bool) -> Result<Self, String> {
        let stdin = io::stdin();
        let previous = if stdin.is_terminal() {
            let mut saved = 0;
            // SAFETY: the live console handle is borrowed, and saved is writable.
            if unsafe { GetConsoleMode(stdin.as_raw_handle(), &mut saved) } == 0 {
                return Err(io::Error::last_os_error().to_string());
            }
            let mode =
                (saved & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT)) | ENABLE_VIRTUAL_TERMINAL_INPUT;
            // SAFETY: stdin remains open and retains ownership.
            if unsafe { SetConsoleMode(stdin.as_raw_handle(), mode) } == 0 {
                return Err(io::Error::last_os_error().to_string());
            }
            Some(saved)
        } else {
            None
        };
        Ok(Self {
            previous,
            polling: POLLING.replace(polling),
        })
    }
}

impl Drop for InputMode {
    fn drop(&mut self) {
        POLLING.set(self.polling);
        if let Some(mode) = self.previous {
            // SAFETY: restore the mode read from this console on entry.
            unsafe {
                SetConsoleMode(io::stdin().as_raw_handle(), mode);
            }
        }
    }
}

// A console handle can signal mouse or resize events without any bytes.
// Keep one reader across nested menus so a timed-out Escape read cannot
// swallow the next key. Redirected stdin retains its ordinary EOF behavior.
pub(crate) fn input() -> impl Read {
    ConsoleInput
}
struct ConsoleInput;
impl Read for ConsoleInput {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() || !io::stdin().is_terminal() {
            return io::stdin().read(bytes);
        }
        static KEYS: OnceLock<Mutex<mpsc::Receiver<io::Result<u8>>>> = OnceLock::new();
        let reader = KEYS.get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel(256);
            std::thread::spawn(move || {
                for byte in io::stdin().lock().bytes() {
                    let failed = byte.is_err();
                    if tx.send(byte).is_err() || failed {
                        break;
                    }
                }
            });
            Mutex::new(rx)
        });
        let rx = reader
            .lock()
            .map_err(|_| io::Error::other("Console input unavailable"))?;
        let next = if POLLING.get() {
            rx.recv_timeout(Duration::from_millis(100)).ok()
        } else {
            rx.recv().ok()
        };
        match next {
            Some(byte) => {
                bytes[0] = byte?;
                Ok(1)
            }
            None => Ok(0),
        }
    }
}
