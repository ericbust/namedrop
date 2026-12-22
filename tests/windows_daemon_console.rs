//! Windows daemons started through `daemon::command` must not open or show
//! a console window.
#![cfg(windows)]

use namedrop::daemon::{self, Scope, Starter};
use std::env;
use windows_sys::Win32::{Foundation::HWND, System::Console::GetConsoleWindow};

// `Win32_UI_WindowsAndMessaging` is not enabled in Cargo.toml, so bind
// `IsWindowVisible` directly from `user32`.
#[link(name = "user32")]
unsafe extern "system" {
    fn IsWindowVisible(hwnd: HWND) -> i32;
}

const PARENT_CONSOLE: &str = "NAMEDROP_TEST_PARENT_CONSOLE";
const TEST_NAME: &str = "daemon_command_starts_without_a_visible_console_window";
const VERIFIED: i32 = 42;

fn console_window_state() -> (usize, bool) {
    // SAFETY: `GetConsoleWindow` takes no pointers and returns either null or
    // the console window handle for the current process.
    let hwnd = unsafe { GetConsoleWindow() };
    if hwnd.is_null() {
        return (0, false);
    }
    // SAFETY: `hwnd` is a non-null HWND returned by `GetConsoleWindow` for
    // this process.
    let visible = unsafe { IsWindowVisible(hwnd) } != 0;
    (hwnd.addr(), visible)
}

#[test]
fn daemon_command_starts_without_a_visible_console_window() {
    let (hwnd, visible) = console_window_state();
    if let Ok(parent) = env::var(PARENT_CONSOLE) {
        let parent: usize = parent.parse().unwrap();
        assert!(!visible, "daemon has a visible console");
        assert!(
            hwnd == 0 || hwnd != parent,
            "daemon inherited the parent's console"
        );
        // Distinguish success from a test filter that matched no tests.
        std::process::exit(VERIFIED);
    }

    let exe = env::current_exe().unwrap();
    let status = daemon::command(&exe, Scope::None, Starter::Caller)
        .args(["--exact", TEST_NAME])
        .env(PARENT_CONSOLE, hwnd.to_string())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(VERIFIED), "daemon console check failed");
}
