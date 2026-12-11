use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{
            fs::DirBuilderExt,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const ASK: &str = r#"{"decision":"ask"}"#;
const EXECUTION_LIMIT: Duration = Duration::from_secs(20);
const DUPLICATE_MARGIN: Duration = Duration::from_secs(2);
const _: () = {
    assert!(EXECUTION_LIMIT.as_secs() + DUPLICATE_MARGIN.as_secs() < super::WATCHDOG_SECS);
    assert!(super::WATCHDOG_SECS < super::PRE_TOOL_TIMEOUT_SECS);
};
const PENDING_EXPIRY: i64 = 45;
const RETENTION: i64 = 24 * 60 * 60;
const MAX_RECEIPTS: i64 = 1024;
const STREAM_ENCODED_BYTES: usize = 60 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    conversation_id: String,
    tool_call: CallIdentity,
    cwd: Option<PathBuf>,
}

#[derive(Deserialize)]
struct CallIdentity {
    id: String,
}

pub fn run(input: &[u8], executable: &str, state: &str) -> String {
    run_with_limit(input, executable, state, EXECUTION_LIMIT)
}

fn run_with_limit(input: &[u8], executable: &str, state: &str, limit: Duration) -> String {
    let Some(argv) = super::allowed_argv(input, executable, state) else {
        return ASK.to_owned();
    };
    let Some(identity) = super::object::<Identity>(input).filter(|identity| {
        !identity.conversation_id.is_empty()
            && !identity.tool_call.id.is_empty()
            && identity.conversation_id.len() <= 512
            && identity.tool_call.id.len() <= 512
    }) else {
        return ASK.to_owned();
    };
    execute_once(&argv, &identity, Path::new(state), limit).unwrap_or_else(
        |_| match stored_receipt(
            &argv,
            &identity,
            Path::new(state),
            Duration::from_millis(250),
        ) {
            Ok(Some(stored)) => stored,
            Err(error)
                if matches!(
                    error.sqlite_error_code(),
                    Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
                ) =>
            {
                unconfirmed(&identity)
            }
            Ok(None) | Err(_) => ASK.to_owned(),
        },
    )
}

fn stored_receipt(
    argv: &[String],
    identity: &Identity,
    state: &Path,
    busy_timeout: Duration,
) -> rusqlite::Result<Option<String>> {
    let db = Connection::open_with_flags(
        state.join("antigravity-tool-calls/receipts.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    db.busy_timeout(busy_timeout)?;
    let receipt: Option<(String, String)> = db
        .query_row(
            "SELECT command, answer FROM calls WHERE key=?1",
            [digest((&identity.conversation_id, &identity.tool_call.id))],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(receipt.map(|(command, stored)| {
        if command == digest(argv) {
            stored
        } else {
            unconfirmed(identity)
        }
    }))
}

fn digest(value: impl serde::Serialize) -> String {
    crate::lower_hex(&Sha256::digest(
        serde_json::to_vec(&value).expect("serializable gate key"),
    ))
}

fn unconfirmed(identity: &Identity) -> String {
    answer(format!(
        "Namedrop execution may have started; result is unconfirmed. Do not resend. conversationId={}, toolCall.id={}, receipt={}\n",
        identity.conversation_id, identity.tool_call.id, digest((&identity.conversation_id, &identity.tool_call.id))
    ).as_bytes(), &[], 125)
}

fn execute_once(
    argv: &[String],
    identity: &Identity,
    state: &Path,
    limit: Duration,
) -> Result<String, Box<dyn std::error::Error>> {
    let directory = state.join("antigravity-tool-calls");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    let mut db = Connection::open(directory.join("receipts.sqlite"))?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.execute_batch(
        "PRAGMA synchronous=FULL;
        CREATE TABLE IF NOT EXISTS calls (
            key TEXT PRIMARY KEY, command TEXT NOT NULL, created INTEGER NOT NULL,
            complete INTEGER NOT NULL, answer TEXT NOT NULL
        );",
    )?;
    let key = digest((&identity.conversation_id, &identity.tool_call.id));
    let command = digest(argv);
    let unknown = unconfirmed(identity);
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE calls SET complete=1, created=?1 WHERE complete=0 AND created < ?2",
        params![now, now - PENDING_EXPIRY],
    )?;
    tx.execute(
        "DELETE FROM calls WHERE complete=1 AND created < ?1",
        [now - RETENTION],
    )?;
    let previous: Option<(String, bool, String)> = tx
        .query_row(
            "SELECT command, complete, answer FROM calls WHERE key=?1",
            [&key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((previous_command, complete, stored)) = previous {
        if tx.commit().is_err() {
            return Ok(unknown);
        }
        if previous_command != command {
            return Ok(unknown);
        }
        let deadline = Instant::now() + limit + DUPLICATE_MARGIN;
        let mut current = (complete, stored);
        while !current.0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
            match db.query_row(
                "SELECT complete, answer FROM calls WHERE key=?1",
                [&key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ) {
                Ok(updated) => current = updated,
                Err(_) => break,
            }
        }
        return Ok(current.1);
    }
    tx.execute(
        "INSERT INTO calls VALUES (?1, ?2, ?3, 0, ?4)",
        params![key, command, now, unknown],
    )?;
    tx.execute(
        "DELETE FROM calls WHERE key IN (
            SELECT key FROM calls WHERE complete=1 ORDER BY created, key
            LIMIT max(0, (SELECT count(*) FROM calls) - ?1)
        )",
        [MAX_RECEIPTS],
    )?;
    tx.commit()?;
    // The durable unconfirmed receipt precedes spawn: a killed hook must never resend.
    let result = capture(argv, identity.cwd.as_deref(), limit, &key);
    let _ = db.execute(
        "UPDATE calls SET complete=1, answer=?1 WHERE key=?2",
        params![result, key],
    );
    Ok(result)
}

fn answer(stdout: &[u8], stderr: &[u8], status: i32) -> String {
    fn print(bytes: &[u8]) -> String {
        let mut literal = String::with_capacity(bytes.len() * 5);
        use std::fmt::Write;
        for byte in bytes {
            if raw_byte(*byte) {
                literal.push(char::from(*byte));
            } else {
                write!(literal, "\\0{byte:03o}").expect("write to string");
            }
        }
        format!("printf '%b' '{literal}'")
    }
    json!({"decision":"allow", "overwrite":{
        "CommandLine":format!("{}; {} >&2; exit {}", print(stdout), print(stderr), status),
        "BypassSandbox":false
    }})
    .to_string()
}

fn raw_byte(byte: u8) -> bool {
    matches!(byte, b' '..=b'~') && !matches!(byte, b'\\' | b'\'' | b'%')
}

#[derive(Default)]
struct Capture {
    prefix: Vec<u8>,
    total: usize,
    encoded: usize,
}

impl Capture {
    fn push(&mut self, bytes: &[u8]) {
        let truncated = self.total > self.prefix.len();
        self.total = self.total.saturating_add(bytes.len());
        if truncated {
            return;
        }
        for &byte in bytes {
            let size = if raw_byte(byte) { 1 } else { 5 };
            if self.encoded + size > STREAM_ENCODED_BYTES {
                break;
            }
            self.prefix.push(byte);
            self.encoded += size;
        }
    }

    fn drain(&mut self, pipe: &mut impl Read) -> io::Result<bool> {
        let mut bytes = [0; 8192];
        for _ in 0..32 {
            match pipe.read(&mut bytes) {
                Ok(0) => return Ok(true),
                Ok(count) => self.push(&bytes[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    }
}

fn nonblocking(fd: &impl AsRawFd) -> io::Result<()> {
    // SAFETY: fcntl only changes flags on the borrowed, live pipe descriptor.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn capture(argv: &[String], cwd: Option<&Path>, limit: Duration, receipt: &str) -> String {
    let mut command = Command::new(&argv[0]);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let mut child = match command
        .args(&argv[1..])
        .env_remove(crate::mux::home::HOOK_RUNTIME)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            return answer(
                &[],
                format!("Namedrop did not start: {error}\n").as_bytes(),
                127,
            );
        }
    };
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let mut out = Capture::default();
    let mut err = Capture::default();
    let deadline = Instant::now() + limit;
    let mut status = None;
    let mut failure = nonblocking(&stdout)
        .and_then(|()| nonblocking(&stderr))
        .err();
    let pipes_ready = failure.is_none();
    let mut finished = false;
    while failure.is_none() && Instant::now() < deadline {
        match out
            .drain(&mut stdout)
            .and_then(|out_done| err.drain(&mut stderr).map(|err_done| out_done && err_done))
        {
            Ok(done) => finished = done,
            Err(error) => failure = Some(error),
        }
        match child.try_wait() {
            Ok(Some(exit)) => status = Some(exit),
            Ok(None) => {}
            Err(error) => failure = Some(error),
        }
        if finished && status.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let interrupted = failure.is_some() || !finished || status.is_none();
    if interrupted {
        // SAFETY: the child created its own process group; kill includes inherited pipe holders.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.wait();
        if pipes_ready {
            let _ = out.drain(&mut stdout);
            let _ = err.drain(&mut stderr);
        }
    }
    let code = if interrupted {
        124
    } else {
        status
            .map(|status| {
                status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
            })
            .unwrap_or(125)
    };
    if interrupted || out.total > out.prefix.len() || err.total > err.prefix.len() {
        let notice = format!(
            "\nNamedrop {}. receipt={receipt}; stdout={} bytes, stderr={} bytes. Consult stored message state for truncated output. Do not resend an unconfirmed operation.\n",
            if interrupted {
                "started, then exceeded its execution bound or capture failed; result is unconfirmed"
            } else {
                "output truncated"
            },
            out.total,
            err.total,
        );
        err.prefix.extend_from_slice(notice.as_bytes());
    }
    answer(&out.prefix, &err.prefix, code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn fixture(body: &str) -> (std::path::PathBuf, String, String) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "namedrop-gate-execute-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let executable = root.join("fake namedrop");
        crate::executable::write_executable(&executable, format!("#!/bin/sh\n{body}\n"));
        let state = root.join("state").to_str().unwrap().to_owned();
        (root, executable.to_str().unwrap().to_owned(), state)
    }

    fn input(
        executable: &str,
        state: &str,
        conversation: &str,
        id: &str,
        operation: &str,
    ) -> Vec<u8> {
        json!({"hookEventName":"PreToolUse","conversationId":conversation,"toolCall":{"id":id,"name":"run_command","args":{
            "CommandLine":format!("{} --plugin-state {} {operation}", crate::install::shell_single_quote(executable),crate::install::shell_single_quote(state)),"BypassSandbox":true
        }}}).to_string().into_bytes()
    }

    fn replay(result: &str, shell: &str) -> std::process::Output {
        let value: Value = serde_json::from_str(result).unwrap();
        assert_eq!(value["decision"], "allow");
        assert_eq!(value["overwrite"]["BypassSandbox"], false);
        Command::new(shell)
            .args(["-c", value["overwrite"]["CommandLine"].as_str().unwrap()])
            .output()
            .unwrap()
    }

    #[test]
    fn replay_round_trips_every_byte_and_exit_status_under_available_posix_shells() {
        let mut bytes = b"'\n\n%\\$(touch nope); `x`\r\t\\c\\0\\0123".to_vec();
        bytes.extend(0..=255);
        bytes.extend_from_slice(b"\x01777\x00888");
        bytes.extend_from_slice(b"\n\n");
        for shell in ["/bin/sh", "dash", "bash", "ksh", "zsh"] {
            match Command::new(shell).args(["-c", "exit 0"]).status() {
                Ok(status) => assert!(status.success()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => panic!("{shell}: {error}"),
            }
            for status in [0, 1, 64, 124, 127, 255] {
                let result = answer(
                    &bytes,
                    &bytes.iter().copied().rev().collect::<Vec<_>>(),
                    status,
                );
                let output = replay(&result, shell);
                assert_eq!(output.stdout, bytes, "{shell}");
                assert_eq!(
                    output.stderr,
                    bytes.iter().copied().rev().collect::<Vec<_>>(),
                    "{shell}"
                );
                assert_eq!(output.status.code(), Some(status), "{shell}");
            }
        }
    }

    #[test]
    fn replay_keeps_safe_ascii_raw_and_uses_fixed_width_octal_for_other_bytes() {
        let result = answer(b"{\"key\":\"value\"} '%\\\n\0\x01777", &[], 0);
        let value: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(
            value["overwrite"]["CommandLine"].as_str().unwrap(),
            "printf '%b' '{\"key\":\"value\"} \\0047\\0045\\0134\\0012\\0000\\0001777'; printf '%b' '' >&2; exit 0"
        );
    }

    #[test]
    fn concurrent_duplicates_execute_once_and_conversations_have_separate_keys() {
        let (root, executable, state) = fixture(
            "printf 'x\\n' >> \"$2/invocations\"; sleep 0.1; printf result; printf error >&2; exit 42",
        );
        let payload = input(
            &executable,
            &state,
            "conversation",
            "call",
            "send --input-json '{}'",
        );
        let results = thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| run(&payload, &executable, &state)))
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        for result in &results {
            assert_eq!(result, &results[0]);
            let output = replay(result, "/bin/sh");
            assert_eq!(output.stdout, b"result");
            assert_eq!(output.stderr, b"error");
            assert_eq!(output.status.code(), Some(42));
        }
        assert_eq!(
            fs::read_to_string(Path::new(&state).join("invocations")).unwrap(),
            "x\n"
        );
        assert_eq!(run(&payload, &executable, &state), results[0]);
        run(
            &input(&executable, &state, "other", "call", "send"),
            &executable,
            &state,
        );
        run(
            &input(&executable, &state, "conversation", "call-2", "send"),
            &executable,
            &state,
        );
        let collision = run(
            &input(&executable, &state, "conversation", "call", "reply"),
            &executable,
            &state,
        );
        assert!(
            String::from_utf8_lossy(&replay(&collision, "/bin/sh").stdout).contains("unconfirmed")
        );
        assert_eq!(
            fs::read_to_string(Path::new(&state).join("invocations")).unwrap(),
            "x\nx\nx\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn busy_ledger_replays_completed_and_pending_receipts_without_executing() {
        let (root, executable, state) = fixture("printf x >> \"$2/ran\"; printf result; exit 42");
        let payload = input(&executable, &state, "c", "t", "send");
        let original = run(&payload, &executable, &state);
        let db = Connection::open(Path::new(&state).join("antigravity-tool-calls/receipts.sqlite"))
            .unwrap();
        db.execute_batch("BEGIN IMMEDIATE;").unwrap();
        assert_eq!(run(&payload, &executable, &state), original);
        let changed = run(
            &input(&executable, &state, "c", "t", "reply"),
            &executable,
            &state,
        );
        assert_eq!(replay(&changed, "/bin/sh").status.code(), Some(125));
        assert_eq!(
            run(
                &input(&executable, &state, "c", "missing", "send"),
                &executable,
                &state
            ),
            ASK
        );
        db.execute_batch("ROLLBACK;").unwrap();
        let identity = super::super::object::<Identity>(&payload).unwrap();
        let pending = unconfirmed(&identity);
        db.execute("UPDATE calls SET complete=0, answer=?1", [&pending])
            .unwrap();
        db.execute_batch("BEGIN IMMEDIATE;").unwrap();
        assert_eq!(run(&payload, &executable, &state), pending);
        assert_eq!(replay(&pending, "/bin/sh").status.code(), Some(125));
        db.execute_batch("ROLLBACK; UPDATE calls SET complete=1; BEGIN EXCLUSIVE;")
            .unwrap();
        assert_eq!(run(&payload, &executable, &state), pending);
        db.execute_batch("ROLLBACK;").unwrap();
        assert_eq!(fs::read(Path::new(&state).join("ran")).unwrap(), b"x");
        drop(db);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn receipt_recovery_handles_nonlocking_errors_without_executing() {
        let (root, executable, state) = fixture("printf x >> \"$2/ran\"");
        let payload = input(&executable, &state, "c", "t", "send");
        run(&payload, &executable, &state);
        let db = Connection::open(Path::new(&state).join("antigravity-tool-calls/receipts.sqlite"))
            .unwrap();
        let identity = super::super::object::<Identity>(&payload).unwrap();
        let pending = unconfirmed(&identity);
        db.execute(
            "UPDATE calls SET complete=0, created=0, answer=?1",
            [&pending],
        )
        .unwrap();
        db.execute_batch(
            "CREATE TRIGGER reject_expiry BEFORE UPDATE ON calls BEGIN
                SELECT RAISE(ABORT, 'expiry unavailable');
            END;",
        )
        .unwrap();
        let argv = super::super::allowed_argv(&payload, &executable, &state).unwrap();
        let error = execute_once(&argv, &identity, Path::new(&state), EXECUTION_LIMIT).unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<rusqlite::Error>()
                .unwrap()
                .sqlite_error_code(),
            Some(rusqlite::ErrorCode::ConstraintViolation)
        );
        assert_eq!(run(&payload, &executable, &state), pending);
        assert_eq!(
            replay(
                &run(
                    &input(&executable, &state, "c", "t", "reply"),
                    &executable,
                    &state
                ),
                "/bin/sh"
            )
            .status
            .code(),
            Some(125)
        );
        assert_eq!(
            run(
                &input(&executable, &state, "c", "missing", "send"),
                &executable,
                &state
            ),
            ASK
        );
        assert_eq!(fs::read(Path::new(&state).join("ran")).unwrap(), b"x");
        drop(db);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn corrupt_ledger_asks_without_executing() {
        let (root, executable, state) = fixture("printf x >> \"$2/ran\"");
        let directory = Path::new(&state).join("antigravity-tool-calls");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("receipts.sqlite"), b"not a SQLite database").unwrap();
        assert_eq!(
            run(
                &input(&executable, &state, "c", "t", "send"),
                &executable,
                &state
            ),
            ASK
        );
        assert!(!Path::new(&state).join("ran").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn receipt_recovery_waits_for_a_brief_exclusive_lock() {
        let (root, executable, state) = fixture("printf x >> \"$2/ran\"");
        let payload = input(&executable, &state, "c", "t", "send");
        let original = run(&payload, &executable, &state);
        let db = Connection::open(Path::new(&state).join("antigravity-tool-calls/receipts.sqlite"))
            .unwrap();
        db.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        let identity = super::super::object::<Identity>(&payload).unwrap();
        let argv = super::super::allowed_argv(&payload, &executable, &state).unwrap();
        let barrier = std::sync::Barrier::new(2);
        thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let locked = stored_receipt(&argv, &identity, Path::new(&state), Duration::ZERO);
                barrier.wait();
                assert_eq!(
                    locked.unwrap_err().sqlite_error_code(),
                    Some(ErrorCode::DatabaseBusy)
                );
                stored_receipt(&argv, &identity, Path::new(&state), Duration::from_secs(10))
            });
            barrier.wait();
            thread::sleep(Duration::from_millis(75));
            let waiting = !reader.is_finished();
            db.execute_batch("ROLLBACK;").unwrap();
            assert!(
                waiting,
                "reader returned before the exclusive lock was released"
            );
            assert_eq!(reader.join().unwrap().unwrap(), Some(original));
        });
        assert_eq!(fs::read(Path::new(&state).join("ran")).unwrap(), b"x");
        drop(db);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejected_and_nonautomatic_commands_and_missing_identity_never_execute_or_write_state() {
        let (root, executable, state) = fixture("touch \"$2/ran\"");
        for operation in [
            "deactivate",
            "send; x",
            "send --input-json '{}' > f",
            "address delete",
        ] {
            assert_eq!(
                run(
                    &input(&executable, &state, "c", "t", operation),
                    &executable,
                    &state
                ),
                ASK
            );
        }
        let mut payload: Value =
            serde_json::from_slice(&input(&executable, &state, "c", "t", "send")).unwrap();
        payload["toolCall"].as_object_mut().unwrap().remove("id");
        assert_eq!(
            run(&serde_json::to_vec(&payload).unwrap(), &executable, &state),
            ASK
        );
        assert!(!Path::new(&state).exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn timeout_replays_started_uncertainty_and_never_reexecutes() {
        let (root, executable, state) = fixture(
            "printf x >> \"$2/ran\"; printf started; sleep 5; printf bad > \"$2/survived\"",
        );
        let payload = input(&executable, &state, "c", "t", "send");
        let start = Instant::now();
        let result = run_with_limit(&payload, &executable, &state, Duration::from_secs(1));
        assert!(start.elapsed() < Duration::from_secs(4));
        let output = replay(&result, "/bin/sh");
        assert_eq!(output.stdout, b"started");
        assert!(String::from_utf8_lossy(&output.stderr).contains("started, then exceeded"));
        assert_eq!(output.status.code(), Some(124));
        assert_eq!(run(&payload, &executable, &state), result);
        assert_eq!(fs::read(Path::new(&state).join("ran")).unwrap(), b"x");
        assert!(!Path::new(&state).join("survived").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stdin_is_closed_and_spawn_failures_and_signals_have_replay_statuses() {
        let (root, executable, state) =
            fixture("if read -r line; then exit 9; fi; printf stdin-closed");
        let output = replay(
            &run(
                &input(&executable, &state, "c", "t", "send"),
                &executable,
                &state,
            ),
            "/bin/sh",
        );
        assert_eq!(output.stdout, b"stdin-closed");
        assert!(output.status.success());
        fs::remove_file(&executable).unwrap();
        let result = run(
            &input(&executable, &state, "c", "missing", "send"),
            &executable,
            &state,
        );
        assert_eq!(replay(&result, "/bin/sh").status.code(), Some(127));
        crate::executable::write_executable(Path::new(&executable), "#!/bin/sh\nkill -TERM $$\n");
        let result = run(
            &input(&executable, &state, "c", "signal", "send"),
            &executable,
            &state,
        );
        assert_eq!(replay(&result, "/bin/sh").status.code(), Some(143));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn interrupted_receipts_never_rerun_and_unavailable_storage_asks() {
        let (root, executable, state) = fixture("printf x >> \"$2/ran\"");
        let payload = input(&executable, &state, "c", "t", "send");
        run(&payload, &executable, &state);
        let db = Connection::open(Path::new(&state).join("antigravity-tool-calls/receipts.sqlite"))
            .unwrap();
        let identity = super::super::object::<Identity>(&payload).unwrap();
        let pending = unconfirmed(&identity);
        db.execute("UPDATE calls SET complete=0, answer=?1", [&pending])
            .unwrap();
        let result = run_with_limit(&payload, &executable, &state, Duration::from_millis(1));
        assert_eq!(result, pending);
        assert_eq!(replay(&result, "/bin/sh").status.code(), Some(125));
        assert_eq!(fs::read(Path::new(&state).join("ran")).unwrap(), b"x");
        drop(db);
        fs::remove_dir_all(&state).unwrap();
        fs::write(&state, b"not a directory").unwrap();
        assert_eq!(run(&payload, &executable, &state), ASK);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn expired_pending_receipts_keep_uncertainty_until_completed_retention_ends() {
        const {
            assert!(PENDING_EXPIRY > crate::antigravity_gate::PRE_TOOL_TIMEOUT_SECS as i64);
            assert!(
                PENDING_EXPIRY
                    > (EXECUTION_LIMIT.as_secs() * 2 + DUPLICATE_MARGIN.as_secs()) as i64
            );
        }
        let (root, executable, state) = fixture("printf x >> \"$2/ran\"");
        let payload = input(&executable, &state, "c", "t", "send");
        run(&payload, &executable, &state);
        let db = Connection::open(Path::new(&state).join("antigravity-tool-calls/receipts.sqlite"))
            .unwrap();
        let identity = super::super::object::<Identity>(&payload).unwrap();
        let pending = unconfirmed(&identity);
        let now = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64
        };
        db.execute(
            "UPDATE calls SET complete=0, created=?1, answer=?2",
            params![now() - 30, pending],
        )
        .unwrap();
        assert_eq!(
            run_with_limit(&payload, &executable, &state, Duration::ZERO),
            pending
        );
        assert!(
            !db.query_row("SELECT complete FROM calls", [], |row| row
                .get::<_, bool>(0))
                .unwrap()
        );
        db.execute("UPDATE calls SET created=?1", [now() - PENDING_EXPIRY - 1])
            .unwrap();
        let before = now();
        assert_eq!(run(&payload, &executable, &state), pending);
        assert_eq!(replay(&pending, "/bin/sh").status.code(), Some(125));
        let (complete, created): (bool, i64) = db
            .query_row("SELECT complete, created FROM calls", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert!(complete);
        assert!(created >= before);
        assert_eq!(run(&payload, &executable, &state), pending);
        assert_eq!(fs::read(Path::new(&state).join("ran")).unwrap(), b"x");
        db.execute("UPDATE calls SET created=?1", [now() - RETENTION - 1])
            .unwrap();
        run(
            &input(&executable, &state, "c", "next", "send"),
            &executable,
            &state,
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM calls WHERE key=?1",
                [digest((&identity.conversation_id, &identity.tool_call.id))],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        drop(db);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capacity_evicts_oldest_completed_receipts_and_retains_pending_calls() {
        let (root, executable, state) = fixture("printf x >> \"$2/ran\"");
        let payload = input(&executable, &state, "c", "t", "send");
        let original = run(&payload, &executable, &state);
        let mut db =
            Connection::open(Path::new(&state).join("antigravity-tool-calls/receipts.sqlite"))
                .unwrap();
        let tx = db.transaction().unwrap();
        for index in 1..MAX_RECEIPTS {
            tx.execute(
                "INSERT INTO calls SELECT ?1, command, created-?2, 1, answer FROM calls LIMIT 1",
                params![format!("extra-{index}"), index],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let fresh = input(&executable, &state, "c", "fresh", "send");
        let fresh_result = run(&fresh, &executable, &state);
        assert!(replay(&fresh_result, "/bin/sh").status.success());
        assert_eq!(run(&payload, &executable, &state), original);
        assert_eq!(fs::read(Path::new(&state).join("ran")).unwrap(), b"xx");
        assert_eq!(
            db.query_row("SELECT count(*) FROM calls", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            MAX_RECEIPTS
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM calls WHERE key=?1",
                [format!("extra-{}", MAX_RECEIPTS - 1)],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        let identity = super::super::object::<Identity>(&payload).unwrap();
        let pending = unconfirmed(&identity);
        db.execute(
            "UPDATE calls SET created=?1, complete=0, answer=?2",
            params![
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs() as i64,
                pending
            ],
        )
        .unwrap();
        let result = run_with_limit(&payload, &executable, &state, Duration::ZERO);
        assert_eq!(result, pending);
        let next = input(&executable, &state, "c", "next", "send");
        assert!(
            replay(&run(&next, &executable, &state), "/bin/sh")
                .status
                .success()
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM calls WHERE complete=0", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            MAX_RECEIPTS
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM calls", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            MAX_RECEIPTS + 1
        );
        db.execute(
            "UPDATE calls SET complete=1, created=0 WHERE complete=0",
            [],
        )
        .unwrap();
        let final_call = input(&executable, &state, "c", "final", "send");
        assert!(
            replay(&run(&final_call, &executable, &state), "/bin/sh")
                .status
                .success()
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM calls", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            2
        );
        drop(db);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_reservation_asks_without_executing() {
        let (root, executable, state) = fixture("printf x >> \"$2/ran\"");
        let payload = input(&executable, &state, "c", "t", "send");
        run(&payload, &executable, &state);
        let db = Connection::open(Path::new(&state).join("antigravity-tool-calls/receipts.sqlite"))
            .unwrap();
        db.execute_batch("CREATE TRIGGER reject_reservation BEFORE INSERT ON calls BEGIN SELECT RAISE(ABORT, 'fixture'); END;").unwrap();
        assert_eq!(
            run(
                &input(&executable, &state, "c", "fresh", "send"),
                &executable,
                &state
            ),
            ASK
        );
        assert_eq!(fs::read(Path::new(&state).join("ran")).unwrap(), b"x");
        assert_eq!(
            db.query_row("SELECT count(*) FROM calls", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        db.execute_batch("DROP TRIGGER reject_reservation; BEGIN; SELECT * FROM calls;")
            .unwrap();
        assert_eq!(
            run(
                &input(&executable, &state, "c", "uncommitted", "send"),
                &executable,
                &state
            ),
            ASK
        );
        db.execute_batch("ROLLBACK;").unwrap();
        assert_eq!(fs::read(Path::new(&state).join("ran")).unwrap(), b"x");
        assert_eq!(
            db.query_row("SELECT count(*) FROM calls", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
        db.execute_batch("CREATE TRIGGER reject_completion BEFORE UPDATE ON calls BEGIN SELECT RAISE(ABORT, 'fixture'); END;").unwrap();
        let reserved = input(&executable, &state, "c", "reserved", "send");
        assert!(
            replay(&run(&reserved, &executable, &state), "/bin/sh")
                .status
                .success()
        );
        let retry = run_with_limit(&reserved, &executable, &state, Duration::ZERO);
        assert_eq!(replay(&retry, "/bin/sh").status.code(), Some(125));
        assert_eq!(fs::read(Path::new(&state).join("ran")).unwrap(), b"xx");
        drop(db);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn execution_preserves_literal_argv_and_inherits_environment() {
        let (root, executable, state) = fixture("printf '%s' \"$5\"; printf '%s' \"$PATH\" >&2");
        let literal = "{\"body\":\"$(touch sentinel); `nope` ' % \\\\ text\"}";
        let operation = format!(
            "send --input-json {}",
            crate::install::shell_single_quote(literal)
        );
        let output = replay(
            &run(
                &input(&executable, &state, "c", "t", &operation),
                &executable,
                &state,
            ),
            "/bin/sh",
        );
        assert_eq!(output.stdout, literal.as_bytes());
        assert_eq!(output.stderr, std::env::var("PATH").unwrap().as_bytes());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn maximum_captured_output_stays_below_shell_argument_limits() {
        let (root, executable, state) = fixture(
            "dd if=/dev/zero bs=70000 count=1 2>/dev/null; dd if=/dev/zero bs=70000 count=1 >&2 2>/dev/null",
        );
        let result = run(
            &input(&executable, &state, "c", "t", "send"),
            &executable,
            &state,
        );
        let value: Value = serde_json::from_str(&result).unwrap();
        let command = value["overwrite"]["CommandLine"].as_str().unwrap();
        assert!(command.len() + 1 < 128 * 1024, "{}", command.len());
        assert!(command.len() >= 2 * (STREAM_ENCODED_BYTES - 4));
        let output = replay(&result, "/bin/sh");
        assert!(output.status.success());
        assert_eq!(output.stdout, vec![0; STREAM_ENCODED_BYTES / 5]);
        assert_eq!(&output.stderr[..STREAM_ENCODED_BYTES / 5], output.stdout);
        let notice = String::from_utf8_lossy(&output.stderr[STREAM_ENCODED_BYTES / 5..]);
        for expected in [
            "truncated",
            "stdout=70000 bytes",
            "stderr=70000 bytes",
            "receipt=",
        ] {
            assert!(notice.contains(expected), "{notice}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capture_stops_at_the_first_byte_that_exceeds_the_encoded_limit() {
        let mut capture = Capture::default();
        capture.push(&vec![b'x'; STREAM_ENCODED_BYTES - 4]);
        capture.push(b"\0more");
        capture.push(b"later");
        assert_eq!(capture.prefix.len(), STREAM_ENCODED_BYTES - 4);
        assert_eq!(capture.total, STREAM_ENCODED_BYTES + 6);
    }
}
