use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{
            fs::DirBuilderExt,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const ASK: &str = r#"{"decision":"ask"}"#;
const EXECUTION_LIMIT: Duration = Duration::from_secs(20);
const DUPLICATE_MARGIN: Duration = Duration::from_secs(2);
const RETENTION: i64 = 7 * 24 * 60 * 60;
const MAX_RECEIPTS: i64 = 1024;
const STREAM_BYTES: usize = 8192;
const ID_BYTES: usize = 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    conversation_id: String,
    tool_call: CallIdentity,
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
    execute_once(&argv, &identity, Path::new(state), limit)
        .unwrap_or_else(|_| unconfirmed(&identity))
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
    db.busy_timeout(Duration::from_millis(500))?;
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
    tx.execute("DELETE FROM calls WHERE created < ?1", [now - RETENTION])?;
    let previous: Option<(String, bool, String)> = tx
        .query_row(
            "SELECT command, complete, answer FROM calls WHERE key=?1",
            [&key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((previous_command, complete, stored)) = previous {
        tx.commit()?;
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
    let count: i64 = tx.query_row("SELECT count(*) FROM calls", [], |row| row.get(0))?;
    if count >= MAX_RECEIPTS {
        return Ok(ASK.to_owned());
    }
    tx.execute(
        "INSERT INTO calls VALUES (?1, ?2, ?3, 0, ?4)",
        params![key, command, now, unknown],
    )?;
    tx.commit()?;
    // The durable unconfirmed receipt precedes spawn: a killed hook must never resend.
    let result = capture(argv, limit, &key);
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
            write!(literal, "\\0{byte:03o}").expect("write to string");
        }
        format!("printf '%b' '{literal}'")
    }
    json!({"decision":"allow", "overwrite":{
        "CommandLine":format!("{}; {} >&2; exit {}", print(stdout), print(stderr), status),
        "BypassSandbox":false
    }})
    .to_string()
}

pub fn validate_answer(input: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Answer {
        decision: String,
        overwrite: Option<Overwrite>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Overwrite {
        #[serde(rename = "CommandLine")]
        command: String,
        #[serde(rename = "BypassSandbox")]
        bypass: bool,
    }
    let parsed: Answer = super::object(input)?;
    match (parsed.decision.as_str(), parsed.overwrite) {
        ("allow" | "ask", None) => Some(json!({"decision":parsed.decision}).to_string()),
        ("allow", Some(overwrite)) if !overwrite.bypass => Some(json!({
            "decision":"allow", "overwrite":{"CommandLine":overwrite.command,"BypassSandbox":false}
        }).to_string()),
        _ => None,
    }
}

#[derive(Default)]
struct Capture {
    prefix: Vec<u8>,
    total: usize,
    ids: BTreeSet<String>,
    ids_limited: bool,
    token: Vec<u8>,
    token_overflow: bool,
    in_string: bool,
    escaped: bool,
    key: Option<String>,
    value_key: Option<String>,
}

impl Capture {
    fn push(&mut self, bytes: &[u8]) {
        self.total = self.total.saturating_add(bytes.len());
        self.prefix.extend_from_slice(
            &bytes[..bytes
                .len()
                .min(STREAM_BYTES.saturating_sub(self.prefix.len()))],
        );
        for &byte in bytes {
            if self.in_string {
                if byte == b'"' && !self.escaped {
                    self.in_string = false;
                    self.token.push(byte);
                    let text = if self.token_overflow {
                        None
                    } else {
                        serde_json::from_slice::<String>(&self.token).ok()
                    };
                    if let Some(key) = self.value_key.take() {
                        if let Some(value) = &text {
                            let id = format!("{key}={value}");
                            if self.ids.contains(&id)
                                || self.ids.iter().map(String::len).sum::<usize>() + id.len()
                                    <= ID_BYTES
                            {
                                self.ids.insert(id);
                            } else {
                                self.ids_limited = true;
                            }
                        } else {
                            self.ids_limited = true;
                        }
                    }
                    self.key = text.filter(|key| key.ends_with("_id"));
                } else {
                    self.escaped = byte == b'\\' && !self.escaped;
                }
                if self.in_string {
                    if self.token.len() < 1024 {
                        self.token.push(byte);
                    } else {
                        self.token_overflow = true;
                        if self.value_key.is_some() {
                            self.ids_limited = true;
                        }
                    }
                }
            } else if byte == b'"' {
                self.in_string = true;
                self.escaped = false;
                self.token.clear();
                self.token_overflow = false;
                self.token.push(byte);
            } else if byte == b':' {
                self.value_key = self.key.take();
            } else if !byte.is_ascii_whitespace() {
                self.key = None;
                self.value_key = None;
            }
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

fn capture(argv: &[String], limit: Duration, receipt: &str) -> String {
    let mut child = match Command::new(&argv[0])
        .args(&argv[1..])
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
    if interrupted || out.total > STREAM_BYTES || err.total > STREAM_BYTES {
        let mut ids = Capture::default();
        for pair in argv.windows(2).filter(|pair| pair[0] == "--input-json") {
            ids.push(pair[1].as_bytes());
        }
        let identifiers: BTreeSet<_> = out
            .ids
            .iter()
            .chain(&err.ids)
            .chain(&ids.ids)
            .cloned()
            .collect();
        let notice = format!(
            "\nNamedrop {}. receipt={receipt}; stdout={} bytes, stderr={} bytes; identifiers: {}. Do not resend an unconfirmed operation.\n",
            if interrupted {
                "started, then exceeded its execution bound or capture failed; result is unconfirmed"
            } else {
                "output truncated"
            },
            out.total,
            err.total,
            identifiers.into_iter().collect::<Vec<_>>().join(", ")
        );
        err.prefix.extend_from_slice(notice.as_bytes());
        if out.ids_limited || err.ids_limited || ids.ids_limited {
            err.prefix.extend_from_slice(b"Identifier summary capped; consult the original request and stored message state.\n");
        }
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
        bytes.extend_from_slice(b"\n\n");
        for shell in ["/bin/sh", "dash", "bash", "ksh"] {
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
    fn large_output_is_bounded_and_keeps_ids_even_after_the_capture_prefix() {
        let (root, executable, state) = fixture(
            "printf '{\"padding\":\"'; i=0; while [ $i -lt 2000 ]; do printf '0123456789'; i=$((i+1)); done; printf '\",\"message_id\":\"result-id\",\"attempt_id\":\"attempt-id\"}'",
        );
        let result = run(
            &input(
                &executable,
                &state,
                "c",
                "t",
                "send --input-json '{\"request_id\":\"request-id\"}'",
            ),
            &executable,
            &state,
        );
        assert!(result.len() < 120_000, "{}", result.len());
        let output = replay(&result, "/bin/sh");
        assert_eq!(output.stdout.len(), STREAM_BYTES);
        let notice = String::from_utf8(output.stderr).unwrap();
        for expected in [
            "truncated",
            "request_id=request-id",
            "message_id=result-id",
            "attempt_id=attempt-id",
            "receipt=",
        ] {
            assert!(notice.contains(expected), "{notice}");
        }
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
    fn validator_accepts_only_complete_supported_answers() {
        for good in [
            ASK.to_owned(),
            r#"{"decision":"allow"}"#.to_owned(),
            answer(b"\0'\n", b"err", 3),
        ] {
            assert!(validate_answer(good.as_bytes()).is_some());
            for end in 0..good.len() {
                assert!(validate_answer(&good.as_bytes()[..end]).is_none());
            }
        }
        for bad in [
            r#"{"decision":"allow","extra":true}"#,
            r#"{"decision":"ask","decision":"allow"}"#,
            r#"{"decision":"allow","overwrite":{"CommandLine":"x","BypassSandbox":true}}"#,
            r#"{"decision":"ask","overwrite":{"CommandLine":"x","BypassSandbox":false}}"#,
            r#"{"decision":"allow"}{}"#,
        ] {
            assert!(validate_answer(bad.as_bytes()).is_none(), "{bad}");
        }
    }
    #[test]
    fn interrupted_receipts_and_unavailable_storage_never_rerun() {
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
        assert_eq!(run(&payload, &executable, &state), pending);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capacity_refuses_new_execution_and_retention_reclaims_expired_receipts() {
        let (root, executable, state) = fixture("printf x >> \"$2/ran\"");
        let payload = input(&executable, &state, "c", "t", "send");
        let original = run(&payload, &executable, &state);
        let mut db =
            Connection::open(Path::new(&state).join("antigravity-tool-calls/receipts.sqlite"))
                .unwrap();
        let tx = db.transaction().unwrap();
        for index in 1..MAX_RECEIPTS {
            tx.execute("INSERT INTO calls SELECT ?1, command, created, complete, answer FROM calls LIMIT 1", [format!("extra-{index}")]).unwrap();
        }
        tx.commit().unwrap();
        let fresh = input(&executable, &state, "c", "fresh", "send");
        assert_eq!(run(&fresh, &executable, &state), ASK);
        assert_eq!(run(&payload, &executable, &state), original);
        assert_eq!(fs::read(Path::new(&state).join("ran")).unwrap(), b"x");
        db.execute("UPDATE calls SET created=0", []).unwrap();
        assert!(
            replay(&run(&fresh, &executable, &state), "/bin/sh")
                .status
                .success()
        );
        assert_eq!(fs::read(Path::new(&state).join("ran")).unwrap(), b"xx");
        assert_eq!(
            db.query_row("SELECT count(*) FROM calls", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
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
    fn identifiers_survive_chunk_boundaries_and_report_summary_limits() {
        let mut capture = Capture::default();
        let bytes = br#"{"body":"fake \"message_id\":\"inside-body\"", "message_id":"actual\"id", "nested":{"request_id":"request"}}"#;
        for byte in bytes {
            capture.push(&[*byte]);
        }
        assert!(
            capture.ids.contains("message_id=actual\"id"),
            "{:?}",
            capture.ids
        );
        assert!(capture.ids.contains("request_id=request"));
        assert_eq!(capture.ids.len(), 2);
        capture.push(format!("{{\"message_id\":\"{}\"}}", "x".repeat(2048)).as_bytes());
        assert!(capture.ids_limited);
        assert_eq!(capture.ids.len(), 2);
        assert!(capture.token.len() <= 1025);
    }
    #[test]
    fn maximum_captured_output_stays_below_shell_argument_limits() {
        let ids: Vec<_> = (0..80)
            .map(|id| json!({"message_id":format!("message-{id:064}")}))
            .collect();
        let bytes = json!({"padding":"x".repeat(20_000),"ids":ids}).to_string();
        let literal = crate::install::shell_single_quote(&bytes);
        let (root, executable, state) =
            fixture(&format!("printf '%s' {literal}; printf '%s' {literal} >&2"));
        let operation = format!(
            "send --input-json {}",
            crate::install::shell_single_quote(&json!({"ids":ids}).to_string())
        );
        let result = run(
            &input(&executable, &state, "c", "t", &operation),
            &executable,
            &state,
        );
        let value: Value = serde_json::from_str(&result).unwrap();
        assert!(value["overwrite"]["CommandLine"].as_str().unwrap().len() < 128 * 1024);
        let output = replay(&result, "/bin/sh");
        assert!(output.status.success());
        assert_eq!(output.stdout, &bytes.as_bytes()[..STREAM_BYTES]);
        assert!(String::from_utf8_lossy(&output.stderr).contains("Identifier summary capped"));
        fs::remove_dir_all(root).unwrap();
    }
}
