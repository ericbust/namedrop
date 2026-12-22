use crate::lifecycle::locate_agent_session_pane;
use crate::locator::{Locator, Name};
use crate::mux::{MuxError, MuxRead, PaneId, PaneProcess};
use crate::{ActorKind, Clock, DeliveryAttemptId, IdGenerator, MutationAttribution, StateStore};
use crate::{LifecycleRuntime, PaneType, discover_worktree, discover_worktree_for_workspace};
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    thread,
};

pub(crate) fn runner_command<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
    workspace: &str,
    pane: &str,
    attempt: &DeliveryAttemptId,
) -> Result<String, String> {
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\"'\"'"));
    let name = Name::for_endpoint(runtime.session_socket_id);
    Ok([
        crate::collaboration_executable()?,
        "--plugin-state".to_owned(),
        runtime.state_directory.display().to_string(),
        Locator::Endpoint.flag_for(name).to_owned(),
        runtime.session_socket_id.to_owned(),
        Locator::Space.flag_for(name).to_owned(),
        workspace.to_owned(),
        Locator::Pane.flag_for(name).to_owned(),
        pane.to_owned(),
        "terminal-execute".to_owned(),
        attempt.as_str().to_owned(),
    ]
    .iter()
    .map(|s| quote(s))
    .collect::<Vec<_>>()
    .join(" "))
}

/// Runs inside the target terminal. The atomic claim rejects replay and binds
/// execution to the physical terminal, not a potentially recycled pane label.
pub fn execute_terminal<M: MuxRead, C: Clock, I: IdGenerator>(
    attempt: &str,
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Result<i32, String> {
    let discovered = match runtime.workspace_id {
        Some(id) => discover_worktree_for_workspace(runtime.mux, id)?,
        None => discover_worktree(runtime.mux, runtime.cwd)?,
    };
    let ns = discovered.namespace(runtime.session_socket_id);
    let pane = discovered
        .panes
        .iter()
        .find(|p| Some(p.pane_id.as_str()) == runtime.current_pane_id)
        .ok_or(runtime.mux.endpoint().kind.text(
            "terminal runner requires its current Herdr pane",
            "terminal runner requires its current Rex pane",
            "terminal runner requires its current Herdr app pane",
        ))?;
    if pane.agent.is_some() {
        return Err("terminal pane now contains an agent; command was not executed".to_owned());
    }
    if !process_info(runtime.mux, &pane.pane_id)
        .is_some_and(|p| p.foreground_pids.contains(&std::process::id()))
    {
        return Err(
            "terminal runner must be running in the target pane's foreground process group"
                .to_owned(),
        );
    }
    let attempt = DeliveryAttemptId::new(attempt);
    let attribution = || {
        MutationAttribution::new(
            ActorKind::Plugin,
            "namedrop-terminal",
            runtime.clock.now_unix_ms(),
        )
    };
    let mut store = StateStore::open(runtime.state_directory).map_err(|e| e.to_string())?;
    let command = match store
        .transaction(|tx| tx.claim_terminal_execution(&ns, &attempt, pane, &attribution()))
        .map_err(|e| e.to_string())?
    {
        Ok(command) => command,
        Err(refusal) => {
            // The refusal is saved, so the caller still wakes the author.
            println!("[Namedrop: not run: {refusal}]");
            return Ok(65);
        }
    };
    println!("$ {command}");
    let (code, output) = match run_shell(&command) {
        Ok(result) => result,
        Err(error) => (127, error),
    };
    let output = crate::context::redact_disclosure_text(&output);
    store
        .transaction(|tx| tx.record_terminal_result(&ns, &attempt, code, &output, &attribution()))
        .map_err(|e| e.to_string())?;
    store
        .transaction(|tx| {
            tx.finish_terminal_execution(&ns, &attempt, code, &output, &attribution())
        })
        .map_err(|e| e.to_string())?;
    println!("[Namedrop: exit {code}]");
    Ok(code)
}

fn run_shell(command: &str) -> Result<(i32, String), String> {
    let mut child = Command::new("/bin/sh")
        .args(["-c", command])
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let out = thread::spawn(move || copy_output(stdout, std::io::stdout()));
    let err = thread::spawn(move || copy_output(stderr, std::io::stderr()));
    let status = child.wait().map_err(|e| e.to_string())?;
    let stdout = out.join().map_err(|_| "stdout reader failed")??;
    let stderr = err.join().map_err(|_| "stderr reader failed")??;
    use crate::platform::process::ExitStatusExt;
    Ok((
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
        format!("stdout:\n{stdout}\nstderr:\n{stderr}"),
    ))
}

fn copy_output(mut reader: impl Read, mut writer: impl Write) -> Result<String, String> {
    const LIMIT: usize = 32 * 1024;
    let mut captured = Vec::new();
    let mut buffer = [0; 4096];
    let mut truncated = false;
    loop {
        let n = reader.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        let _ = writer.write_all(&buffer[..n]);
        let _ = writer.flush();
        let keep = n.min(LIMIT - captured.len());
        captured.extend_from_slice(&buffer[..keep]);
        truncated |= keep < n;
    }
    let mut text = String::from_utf8_lossy(&captured).into_owned();
    if truncated {
        text.push_str("\n[output truncated at 32 KiB; full output was streamed to the terminal]");
    }
    Ok(text)
}

pub(crate) fn shell_is_available(mux: &impl MuxRead, pane_id: &str) -> bool {
    process_info(mux, pane_id).is_some_and(|p| p.shell_pid > 0 && p.shell_pid == p.foreground_group)
}

/// A process reply that names both the shell and the foreground group. The
/// terminal checks have always read a reply missing either as no reply.
struct ShellProcess {
    shell_pid: u32,
    foreground_group: u32,
    foreground_pids: Vec<u32>,
}

impl ShellProcess {
    fn from_reply(process: PaneProcess) -> Option<Self> {
        Some(Self {
            shell_pid: process.shell_pid?,
            foreground_group: process.foreground_group?,
            foreground_pids: process.foreground_pids,
        })
    }
}

fn process_info(mux: &impl MuxRead, pane_id: &str) -> Option<ShellProcess> {
    ShellProcess::from_reply(mux.process(&PaneId::new(pane_id)).ok()?)
}

/// A pane ID inherited from the environment only identifies this process when
/// the process runs inside that pane, under its shell, or its agent session is
/// the one Herdr says runs in that pane (Claude Code's Bash can sit outside the
/// shell's process tree). A daemon keeps the variables of the pane it was first
/// started from, so the inherited value can name a pane the caller left long
/// ago. Acting as that pane is a silent identity error, so the check refuses
/// instead of falling back. When Herdr does not answer, nothing was learned
/// about the pane, so its own error is the reason given. `name` says which
/// variable held the pane ID.
pub fn verify_inherited_pane(
    mux: &impl MuxRead,
    name: Name,
    pane_id: &str,
    agent_session_ids: &[&str],
) -> Result<(), String> {
    let variable = Locator::Pane.var(name);
    let remedy = format!(
        "Pass {} <pane-id> to say which pane this command acts for.",
        Locator::Pane.flag_for(name)
    );
    let shell_pid = match mux.process(&PaneId::new(pane_id)) {
        Ok(process) => ShellProcess::from_reply(process).map(|p| p.shell_pid),
        Err(MuxError::Protocol(_)) => None,
        Err(error) => {
            return Err(format!(
                "could not verify the inherited {variable}={pane_id}: {error} {remedy}"
            ));
        }
    }
    .filter(|pid| *pid > 0)
    .ok_or_else(|| {
        format!(
            "{variable}={pane_id} was inherited from the environment, but Herdr reports \
             no shell for pane {pane_id}, so the pane could not be verified. {remedy}"
        )
    })?;
    let caller = std::process::id();
    if own_ancestor_pids().any(|pid| pid == shell_pid) {
        return Ok(());
    }
    if agent_session_ids.iter().any(|session| {
        locate_agent_session_pane(mux, session).is_some_and(|(_, pane)| pane == pane_id)
    }) {
        return Ok(());
    }
    let sessions = if agent_session_ids.is_empty() {
        "There is no CODEX_SESSION_ID or CLAUDE_CODE_SESSION_ID in the environment to vouch \
         for it."
            .to_owned()
    } else {
        format!(
            "None of the {} agent session ID(s) in the environment runs in pane {pane_id}.",
            agent_session_ids.len()
        )
    };
    Err(format!(
        "{variable}={pane_id} was inherited from the environment, but this process (pid \
         {caller}) is not running inside pane {pane_id}: the pane's shell (pid {shell_pid}) is \
         not one of its ancestors. {sessions} A background daemon keeps the pane variables it \
         was started with. {remedy}"
    ))
}

/// This process's ancestors, nearest first, at most 1024 of them.
pub(crate) fn own_ancestor_pids() -> impl Iterator<Item = u32> {
    #[cfg(windows)]
    return crate::mux::processes::own_ancestors().into_iter();
    #[cfg(not(windows))]
    std::iter::successors(parent_pid(std::process::id()), |pid| parent_pid(*pid)).take(1024)
}

/// The pids the host reports in a pane's foreground process group, or `None`
/// when it names no foreground group. Unlike the shell checks, this needs no
/// shell: a Rex block can run an agent as its own program, with none.
pub(crate) fn foreground_process_ids(mux: &impl MuxRead, pane_id: &str) -> Option<Vec<u32>> {
    let process = mux.process(&PaneId::new(pane_id)).ok()?;
    process.foreground_group?;
    Some(process.foreground_pids)
}

/// A process's argv, or `None` when the process is gone or unreadable.
///
/// One read call per attempt: the kernel serves each read of `cmdline` from
/// the memory map the process has at that moment, so a read in pieces that
/// spans the process's `exec` splices the old argv with the new one.
#[cfg(target_os = "linux")]
pub(crate) fn process_arguments(pid: u32) -> Option<Vec<String>> {
    use crate::platform::fs::FileExt;
    let file = std::fs::File::open(format!("/proc/{pid}/cmdline")).ok()?;
    let mut buffer = vec![0; 4096];
    loop {
        let read = file.read_at(&mut buffer, 0).ok()?;
        if read < buffer.len() {
            buffer.truncate(read);
            break;
        }
        buffer = vec![0; buffer.len() * 2];
    }
    let bytes = buffer.strip_suffix(&[0]).unwrap_or(&buffer);
    (!bytes.is_empty()).then(|| split_arguments(bytes).collect())
}

/// A process's argv, or `None` when the process is gone or unreadable.
#[cfg(target_os = "macos")]
pub(crate) fn process_arguments(pid: u32) -> Option<Vec<String>> {
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut argument_max: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    // SAFETY: sysctl writes at most `size` bytes, the size of `argument_max`.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            (&raw mut argument_max).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    let mut buffer = vec![0_u8; usize::try_from(argument_max).ok()?];
    let mut size = buffer.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    // SAFETY: sysctl writes at most `size` bytes, the length of `buffer`, and
    // sets `size` to the number it wrote.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    buffer.truncate(size);
    // KERN_PROCARGS2 is argc, the executable path, NUL padding, then argv.
    let (argc, rest) = buffer.split_first_chunk::<4>()?;
    let argc = usize::try_from(libc::c_int::from_ne_bytes(*argc)).ok()?;
    let rest = &rest[rest.iter().position(|b| *b == 0)?..];
    let rest = &rest[rest.iter().position(|b| *b != 0)?..];
    let arguments = split_arguments(rest).take(argc).collect::<Vec<_>>();
    (arguments.len() == argc).then_some(arguments)
}

/// A process's argv, or `None` when the process is gone or unreadable.
///
/// Queries the command line through a `PROCESS_QUERY_LIMITED_INFORMATION`
/// handle via `NtQueryInformationProcess(ProcessCommandLineInformation)` and
/// splits it with `CommandLineToArgvW`, without `ReadProcessMemory` or debug
/// privileges, failing closed on any error or malformed kernel reply.
#[cfg(windows)]
pub(crate) fn process_arguments(pid: u32) -> Option<Vec<String>> {
    windows_cmdline::process_arguments(pid)
}

#[cfg(windows)]
mod windows_cmdline {
    use std::ffi::c_void;
    use std::mem::{align_of, size_of};
    use std::ptr;
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    /// `PROCESSINFOCLASS::ProcessCommandLineInformation` (Windows 8.1+).
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    const STATUS_SUCCESS: i32 = 0;
    const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005_u32 as i32;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
    const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023_u32 as i32;

    /// Initial query buffer size in bytes (covers typical command lines in one call).
    const INITIAL_BUFFER_BYTES: usize = 4096;
    /// Hard upper bound in bytes for a single command-line query.
    /// A `UNICODE_STRING` holds at most `u16::MAX` bytes of UTF-16 data plus header.
    const MAX_BUFFER_BYTES: usize = 128 * 1024;
    /// Maximum query attempts when growing the buffer to fit `return_length`.
    const MAX_QUERY_ATTEMPTS: usize = 3;

    type NtQueryInformationProcessFn =
        unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct UnicodeString {
        pub(super) length: u16,
        pub(super) maximum_length: u16,
        pub(super) buffer: *const u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn CommandLineToArgvW(lp_cmd_line: *const u16, p_num_args: *mut i32) -> *mut *mut u16;
    }

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid non-null process handle returned by `OpenProcess`.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    struct LocalAllocGuard(*mut c_void);
    impl Drop for LocalAllocGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a non-null buffer allocated by `CommandLineToArgvW`
            // that must be freed with `LocalFree`.
            unsafe {
                LocalFree(self.0);
            }
        }
    }

    fn nt_query_information_process() -> Option<NtQueryInformationProcessFn> {
        static FN: OnceLock<Option<NtQueryInformationProcessFn>> = OnceLock::new();
        *FN.get_or_init(|| {
            // "ntdll.dll\0" in UTF-16; ntdll is always loaded in every Windows process.
            const NTDLL: [u16; 10] = [
                b'n' as u16,
                b't' as u16,
                b'd' as u16,
                b'l' as u16,
                b'l' as u16,
                b'.' as u16,
                b'd' as u16,
                b'l' as u16,
                b'l' as u16,
                0,
            ];
            // SAFETY: `NTDLL` is a NUL-terminated UTF-16 module name.
            let module = unsafe { GetModuleHandleW(NTDLL.as_ptr()) };
            if module.is_null() {
                return None;
            }
            // SAFETY: `module` is a valid module handle and the symbol name is NUL-terminated.
            let proc =
                unsafe { GetProcAddress(module, c"NtQueryInformationProcess".as_ptr().cast()) };
            if proc.is_null() {
                return None;
            }
            // SAFETY: `NtQueryInformationProcess` in `ntdll.dll` uses the `system`
            // calling convention with the signature of `NtQueryInformationProcessFn`.
            Some(unsafe { std::mem::transmute::<*const c_void, NtQueryInformationProcessFn>(proc) })
        })
    }

    pub(super) fn process_arguments(pid: u32) -> Option<Vec<String>> {
        if pid == 0 {
            return None;
        }
        let query = nt_query_information_process()?;
        // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` requests
        // only limited query access (no VM read or debug privileges) and returns
        // null on failure.
        let raw_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if raw_handle.is_null() {
            return None;
        }
        let handle = OwnedHandle(raw_handle);

        let command_line = query_command_line_utf16(handle.0, query)?;
        split_windows_command_line(&command_line)
    }

    fn words_for_bytes(bytes: usize) -> Option<usize> {
        if bytes == 0 || bytes > MAX_BUFFER_BYTES {
            return None;
        }
        let word = size_of::<usize>();
        let words = bytes.div_ceil(word);
        let actual_bytes = words.checked_mul(word)?;
        (actual_bytes <= MAX_BUFFER_BYTES).then_some(words)
    }

    fn query_command_line_utf16(
        handle: HANDLE,
        query: NtQueryInformationProcessFn,
    ) -> Option<Vec<u16>> {
        let mut requested_bytes = INITIAL_BUFFER_BYTES;
        for _ in 0..MAX_QUERY_ATTEMPTS {
            let words = words_for_bytes(requested_bytes)?;
            let mut buffer = vec![0usize; words];
            let buffer_bytes = buffer.len().checked_mul(size_of::<usize>())?;
            let buffer_len_u32 = u32::try_from(buffer_bytes).ok()?;
            let mut return_length: u32 = 0;

            // SAFETY: `handle` is a valid process handle, `buffer` is pointer-aligned
            // and writable for `buffer_len_u32` bytes, and `return_length` is valid.
            let status = unsafe {
                query(
                    handle,
                    PROCESS_COMMAND_LINE_INFORMATION,
                    buffer.as_mut_ptr().cast(),
                    buffer_len_u32,
                    &mut return_length,
                )
            };

            if status == STATUS_SUCCESS {
                let valid_bytes = usize::try_from(return_length).ok()?;
                return extract_command_line_utf16(&buffer, valid_bytes);
            }

            if matches!(
                status,
                STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL | STATUS_BUFFER_OVERFLOW
            ) {
                let needed = usize::try_from(return_length).ok()?;
                if needed == 0 || needed > MAX_BUFFER_BYTES {
                    return None;
                }
                let next = needed
                    .max(buffer_bytes.saturating_mul(2))
                    .min(MAX_BUFFER_BYTES);
                if next <= buffer_bytes {
                    return None;
                }
                requested_bytes = next;
                continue;
            }

            return None;
        }
        None
    }

    /// Validates the `UNICODE_STRING` returned by `ProcessCommandLineInformation`
    /// inside `buffer` and copies out a NUL-terminated UTF-16 command line.
    pub(super) fn extract_command_line_utf16(
        buffer: &[usize],
        return_length: usize,
    ) -> Option<Vec<u16>> {
        const {
            assert!(align_of::<usize>() >= align_of::<UnicodeString>());
        }
        let buffer_bytes = buffer.len().checked_mul(size_of::<usize>())?;
        let header_size = size_of::<UnicodeString>();
        if return_length < header_size || return_length > buffer_bytes {
            return None;
        }
        let base_addr = buffer.as_ptr() as usize;
        let header_end = base_addr.checked_add(header_size)?;
        let valid_end = base_addr.checked_add(return_length)?;

        // SAFETY: `buffer` is aligned to `align_of::<usize>()` (at least
        // `align_of::<UnicodeString>()`) and has at least `size_of::<UnicodeString>()` bytes.
        let header = unsafe { ptr::read(buffer.as_ptr().cast::<UnicodeString>()) };
        let byte_len = usize::from(header.length);
        if byte_len == 0
            || !byte_len.is_multiple_of(size_of::<u16>())
            || header.maximum_length < header.length
            || header.buffer.is_null()
        {
            return None;
        }
        let str_addr = header.buffer as usize;
        if !str_addr.is_multiple_of(align_of::<u16>()) {
            return None;
        }
        let str_end = str_addr.checked_add(byte_len)?;
        if str_addr < header_end || str_end > valid_end {
            return None;
        }

        let code_units = byte_len / size_of::<u16>();
        // SAFETY: `header.buffer` is non-null, 2-byte aligned, and `[str_addr, str_end)`
        // lies strictly within `buffer[..return_length]`.
        let raw_units = unsafe { std::slice::from_raw_parts(header.buffer, code_units) };
        if raw_units.first().copied().unwrap_or(0) == 0 {
            return None;
        }
        let mut command_line = Vec::with_capacity(code_units.checked_add(1)?);
        command_line.extend_from_slice(raw_units);
        command_line.push(0);
        Some(command_line)
    }

    /// Splits a NUL-terminated, non-empty UTF-16 Windows command line into argv
    /// using `CommandLineToArgvW`.
    pub(super) fn split_windows_command_line(command_line: &[u16]) -> Option<Vec<String>> {
        if command_line.last().copied() != Some(0) {
            return None;
        }
        // `CommandLineToArgvW` returns the caller's executable path for an empty
        // string; reject empty, NUL-leading, or whitespace-only input so we fail closed.
        if command_line
            .iter()
            .take_while(|&&unit| unit != 0)
            .all(|&unit| unit == u16::from(b' ') || unit == u16::from(b'\t'))
        {
            return None;
        }
        let max_arg_units = command_line.len();
        let mut argc: i32 = 0;
        // SAFETY: `command_line` is non-empty and NUL-terminated UTF-16.
        let argv_ptr = unsafe { CommandLineToArgvW(command_line.as_ptr(), &mut argc) };
        if argv_ptr.is_null() {
            return None;
        }
        let _guard = LocalAllocGuard(argv_ptr.cast());

        let argc = usize::try_from(argc).ok()?;
        if argc == 0 {
            return None;
        }
        let mut args = Vec::with_capacity(argc);
        for index in 0..argc {
            // SAFETY: `CommandLineToArgvW` populated `argc` pointers at `argv_ptr`.
            let arg_ptr = unsafe { *argv_ptr.add(index) };
            if arg_ptr.is_null() {
                return None;
            }
            let mut len = 0;
            loop {
                if len >= max_arg_units {
                    return None;
                }
                // SAFETY: `arg_ptr` points to a NUL-terminated UTF-16 string allocated
                // by `CommandLineToArgvW` whose length cannot exceed the input length.
                let unit = unsafe { *arg_ptr.add(len) };
                if unit == 0 {
                    break;
                }
                len += 1;
            }
            // SAFETY: `arg_ptr` is valid for `len` `u16` elements before its NUL.
            let slice = unsafe { std::slice::from_raw_parts(arg_ptr, len) };
            args.push(String::from_utf16_lossy(slice));
        }
        Some(args)
    }
}

#[cfg(unix)]
fn split_arguments(bytes: &[u8]) -> impl Iterator<Item = String> {
    bytes
        .split(|b| *b == 0)
        .map(|argument| String::from_utf8_lossy(argument).into_owned())
}

/// The path of the executable a process runs, or `None` when unreadable.
#[cfg(target_os = "linux")]
pub(crate) fn process_executable(pid: u32) -> Option<std::path::PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

/// The path of the executable a process runs, or `None` when unreadable.
#[cfg(target_os = "macos")]
pub(crate) fn process_executable(pid: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let pid = libc::c_int::try_from(pid).ok()?;
    let mut buffer = vec![0_u8; usize::try_from(libc::PROC_PIDPATHINFO_MAXSIZE).ok()?];
    // SAFETY: proc_pidpath writes at most the given size into `buffer` and
    // returns the length of the path it wrote.
    let written = unsafe {
        libc::proc_pidpath(
            pid,
            buffer.as_mut_ptr().cast(),
            u32::try_from(buffer.len()).ok()?,
        )
    };
    let written = usize::try_from(written).ok().filter(|n| *n > 0)?;
    Some(std::ffi::OsStr::from_bytes(&buffer[..written]).into())
}

/// The path of the executable a process runs, or `None` when unreadable.
#[cfg(windows)]
pub(crate) fn process_executable(pid: u32) -> Option<std::path::PathBuf> {
    crate::platform::process_executable(pid)
}

#[cfg(target_os = "linux")]
fn parent_pid(pid: u32) -> Option<u32> {
    // `/proc/<pid>/stat` is `pid (comm) state ppid ...`; comm may hold spaces
    // and parentheses, so the fields start after the last `)`.
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, after_comm) = stat.rsplit_once(')')?;
    let parent = after_comm.split_whitespace().nth(1)?.parse::<u32>().ok()?;
    (parent != 0).then_some(parent)
}

#[cfg(target_os = "macos")]
fn parent_pid(pid: u32) -> Option<u32> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: proc_pidinfo writes at most `size` bytes into `info`, and only a
    // return value equal to `size` means the whole struct was filled.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if written != size {
        return None;
    }
    // SAFETY: the call above filled every byte of the struct.
    let info = unsafe { info.assume_init() };
    (info.pbi_ppid != 0).then_some(info.pbi_ppid)
}

/// Detection never infers a terminal merely from a missing native session ID.
pub fn detect_pane_type<M: MuxRead, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Result<Option<PaneType>, String> {
    let discovered = match runtime.workspace_id {
        Some(id) => discover_worktree_for_workspace(runtime.mux, id)?,
        None => discover_worktree(runtime.mux, runtime.cwd)?,
    };
    let pane = discovered
        .panes
        .iter()
        .find(|p| Some(p.pane_id.as_str()) == runtime.current_pane_id)
        .ok_or_else(|| {
            runtime
                .mux
                .endpoint()
                .kind
                .text(
                    "name must run from the Herdr pane being named",
                    "name must run from the Rex pane being named",
                    "name must run from the Herdr app pane being named",
                )
                .to_owned()
        })?;
    if pane.agent.is_some() {
        return Ok(Some(PaneType::Agent));
    }
    Ok(process_info(runtime.mux, &pane.pane_id)
        .is_some_and(|p| {
            p.shell_pid > 0
                && (p.shell_pid == p.foreground_group
                    || p.foreground_pids.contains(&std::process::id()))
        })
        .then_some(PaneType::Terminal))
}

/// Both naming surfaces retain a saved type before considering live detection.
/// Opening/cancelling a prompt must not create or migrate persisted state.
pub fn default_pane_type<M: MuxRead, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Result<Option<PaneType>, String> {
    let discovered = match runtime.workspace_id {
        Some(id) => discover_worktree_for_workspace(runtime.mux, id)?,
        None => discover_worktree(runtime.mux, runtime.cwd)?,
    };
    if let Some(mut store) =
        StateStore::open_read_only(runtime.state_directory).map_err(|e| e.to_string())?
        && let Some(kind) = store
            .transaction(|tx| {
                Ok(tx
                    .list_pane_addresses(&discovered.namespace(runtime.session_socket_id))?
                    .into_iter()
                    .find(|a| a.pane_id.as_deref() == runtime.current_pane_id)
                    .map(|a| a.pane_type))
            })
            .map_err(|e| e.to_string())?
    {
        return Ok(Some(kind));
    }
    detect_pane_type(runtime)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProcessIds, SystemClock, mux::fake::FakeMux};
    use std::path::Path;

    /// The line a terminal attempt types names its location with the flags of
    /// the endpoint's kind: Herdr's for Herdr, as before, and the neutral
    /// ones for Rex.
    #[test]
    fn a_runner_line_passes_its_location_with_the_flags_of_the_endpoint_s_kind() {
        let mux = FakeMux::world().build();
        let ids = ProcessIds::default();
        let line = |endpoint: &str| {
            let runtime = LifecycleRuntime {
                state_directory: Path::new("/state"),
                home_directory: None,
                agent_config: Default::default(),
                cwd: Path::new("/repo"),
                workspace_id: None,
                current_pane_id: None,
                session_socket_id: endpoint,
                mux: &mux,
                clock: &SystemClock,
                ids: &ids,
            };
            let line = runner_command(&runtime, "s1", "p1", &DeliveryAttemptId::new("a1")).unwrap();
            let executable = crate::collaboration_executable().unwrap();
            line.strip_prefix(&format!("'{executable}' "))
                .unwrap()
                .to_owned()
        };
        assert_eq!(
            line("/tmp/h.sock"),
            "'--plugin-state' '/state' '--herdr-socket' '/tmp/h.sock' '--herdr-workspace' 's1' '--herdr-pane' 'p1' 'terminal-execute' 'a1'"
        );
        assert_eq!(
            line("rex:/tmp/r.sock"),
            "'--plugin-state' '/state' '--endpoint' 'rex:/tmp/r.sock' '--space' 's1' '--pane' 'p1' 'terminal-execute' 'a1'"
        );
    }

    #[test]
    fn process_arguments_fails_closed_for_invalid_pid_and_reads_self() {
        assert!(process_arguments(0).is_none());
        let own = process_arguments(std::process::id()).expect("current process argv");
        assert!(!own.is_empty());
        assert!(!own[0].is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn windows_command_line_parser_enforces_bounds_and_splits_arguments() {
        use std::mem::size_of;
        use windows_cmdline::{
            UnicodeString, extract_command_line_utf16, split_windows_command_line,
        };

        assert!(split_windows_command_line(&[]).is_none());
        assert!(split_windows_command_line(&[0]).is_none());
        let spaces: Vec<u16> = "   \t\0".encode_utf16().collect();
        assert!(split_windows_command_line(&spaces).is_none());
        let unterminated: Vec<u16> = "codex --no-daemon".encode_utf16().collect();
        assert!(split_windows_command_line(&unterminated).is_none());

        let cmd: Vec<u16> =
            "\"C:\\Program Files\\codex.exe\" \"two words\" \"\" \"naïve café\" --no-daemon\0"
                .encode_utf16()
                .collect();
        assert_eq!(
            split_windows_command_line(&cmd).unwrap(),
            [
                "C:\\Program Files\\codex.exe",
                "two words",
                "",
                "naïve café",
                "--no-daemon",
            ]
        );

        let payload: Vec<u16> = "codex --no-daemon\0".encode_utf16().collect();
        let header_size = size_of::<UnicodeString>();
        let payload_bytes = (payload.len() - 1) * size_of::<u16>();
        let total_bytes = header_size + payload.len() * size_of::<u16>();
        let mut buffer = vec![0usize; total_bytes.div_ceil(size_of::<usize>())];
        // SAFETY: `buffer` holds `header_size + payload` bytes and `header_size` is 2-byte aligned.
        let payload_ptr = unsafe {
            buffer
                .as_mut_ptr()
                .cast::<u8>()
                .add(header_size)
                .cast::<u16>()
        };
        // SAFETY: `payload_ptr` lies within `buffer` with room for `payload.len()` `u16`s,
        // and `buffer` is aligned for `UnicodeString`.
        unsafe {
            std::ptr::copy_nonoverlapping(payload.as_ptr(), payload_ptr, payload.len());
            std::ptr::write(
                buffer.as_mut_ptr().cast::<UnicodeString>(),
                UnicodeString {
                    length: u16::try_from(payload_bytes).unwrap(),
                    maximum_length: u16::try_from(payload.len() * size_of::<u16>()).unwrap(),
                    buffer: payload_ptr.cast_const(),
                },
            );
        }
        assert_eq!(
            extract_command_line_utf16(&buffer, total_bytes).as_deref(),
            Some(payload.as_slice())
        );

        assert!(extract_command_line_utf16(&buffer, header_size - 1).is_none());
        assert!(
            extract_command_line_utf16(&buffer, buffer.len() * size_of::<usize>() + 1).is_none()
        );
        assert!(extract_command_line_utf16(&buffer, header_size + 2).is_none());

        let malformed = [
            UnicodeString {
                length: 0,
                maximum_length: 2,
                buffer: payload_ptr.cast_const(),
            },
            UnicodeString {
                length: 3,
                maximum_length: 4,
                buffer: payload_ptr.cast_const(),
            },
            UnicodeString {
                length: 6,
                maximum_length: 4,
                buffer: payload_ptr.cast_const(),
            },
            UnicodeString {
                length: 4,
                maximum_length: 6,
                buffer: std::ptr::null(),
            },
            UnicodeString {
                length: 4,
                maximum_length: 6,
                buffer: buffer.as_ptr().cast::<u16>(),
            },
            UnicodeString {
                length: 4,
                maximum_length: 6,
                // SAFETY: computing the one-past-the-end pointer within the allocated buffer.
                buffer: unsafe { payload_ptr.add(payload.len()) }.cast_const(),
            },
        ];
        for header in malformed {
            // SAFETY: `buffer` is aligned and sized for `UnicodeString`.
            unsafe {
                std::ptr::write(buffer.as_mut_ptr().cast::<UnicodeString>(), header);
            }
            assert!(extract_command_line_utf16(&buffer, total_bytes).is_none());
        }
    }
}
