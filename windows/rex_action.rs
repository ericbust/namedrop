//! Rex can start a console application before it can hide its window.
//! Keep the CLI console-enabled for interactive use and start actions here.
#![windows_subsystem = "windows"]

use std::{
    env, io,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// Keep Rex's original pipe handles out of grandchildren. Command duplicates
// the handles it needs for the CLI, which also clears its inheritance flags.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
    fn SetHandleInformation(handle: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
}

fn run() -> io::Result<i32> {
    for which in [-10i32, -11, -12] {
        // SAFETY: these are our own stdin, stdout and stderr handles.
        unsafe {
            let handle = GetStdHandle(which as u32);
            if !handle.is_null() && handle as isize != -1 {
                SetHandleInformation(handle, 1, 0);
            }
        }
    }
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() != Some("rex".as_ref())
        || args.next().as_deref() != Some("action".as_ref())
    {
        return Ok(64);
    }
    let exe = env::current_exe()?.with_file_name("namedrop.exe");
    let mut child = Command::new(exe)
        .args(["rex", "action"])
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .spawn()?;
    // Allow time to stop and reap the command before Rex's 25-second deadline.
    let deadline = Instant::now() + Duration::from_secs(24);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.code().unwrap_or(1));
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Rex action timed out",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn main() {
    std::process::exit(run().unwrap_or_else(|err| {
        eprintln!("Could not run Namedrop: {err}");
        1
    }));
}
