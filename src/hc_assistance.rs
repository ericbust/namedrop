//! One short-lived Doctor request per pane, independent of the pane input lock.
//! The submit hook runs while terminal.send can still hold that input lock.
use crate::platform::fs::{self as platform_fs, MetadataExt, OpenOptionsExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek},
    path::{Path, PathBuf},
};

const TTL_MS: u64 = 10 * 60 * 1000;
const LIMIT: u64 = 1024 * 1024;

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Destination {
    pub state_directory: PathBuf,
    pub endpoint: String,
    pub now_ms: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Request {
    session: String,
    prompt: String,
    created_ms: u64,
    expires_ms: u64,
}

pub(crate) fn note(prompt: &str) -> String {
    let digest = crate::lower_hex(&Sha256::digest(prompt.as_bytes()));
    format!(
        ": Namedrop Doctor request {digest} waiting. Read Namedrop hook context. If absent, run namedrop doctor."
    )
}

fn open(state: &Path, endpoint: &str, pane: &str, create: bool) -> io::Result<File> {
    let digest = crate::lower_hex(&Sha256::digest(serde_json::to_vec(&(endpoint, pane))?));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .mode(0o600)
        .custom_flags(platform_fs::O_NOFOLLOW | platform_fs::O_NONBLOCK | platform_fs::O_CLOEXEC)
        .open(state.join(format!("hc-doctor-{digest}.json")))?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != crate::platform::effective_uid()
        || meta.mode() & 0o077 != 0
        || platform_fs::link_count(&file)? != 1
    {
        return Err(io::Error::other(
            "Doctor request file is not private to you",
        ));
    }
    #[cfg(windows)]
    let locked = file.try_lock().map_err(io::Error::from);
    #[cfg(unix)]
    let locked = {
        use std::os::fd::AsRawFd;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    };
    if let Err(error) = locked {
        return Err(if error.kind() == io::ErrorKind::WouldBlock {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                "Doctor is already asking this agent; try again",
            )
        } else {
            error
        });
    }
    Ok(file)
}

pub(crate) fn save(
    state: &Path,
    endpoint: &str,
    pane: &str,
    session: &str,
    prompt: &str,
    now_ms: u64,
) -> io::Result<()> {
    // Leave room for the wrapper's roster marker and fallback roster text.
    if crate::persona::context_size(prompt) > crate::persona::CONTEXT_BUDGET - 1024 {
        return Err(io::Error::other(
            "Doctor guidance is too large to send. Run namedrop doctor in the invoking pane.",
        ));
    }
    let bytes = serde_json::to_vec(&Request {
        session: session.into(),
        prompt: prompt.into(),
        created_ms: now_ms,
        expires_ms: now_ms.saturating_add(TTL_MS),
    })?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other("Doctor guidance is too large to send"));
    }
    let mut file = open(state, endpoint, pane, true)?;
    file.set_len(0)?;
    use std::io::Write;
    file.write_all(&bytes)?;
    file.sync_all()
}

pub(crate) fn clear(state: &Path, endpoint: &str, pane: &str) -> io::Result<()> {
    let file = match open(state, endpoint, pane, false) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    file.set_len(0)?;
    file.sync_all()
}

pub(crate) fn take(
    state: &Path,
    endpoint: &str,
    pane: &str,
    session: &str,
    submitted: &str,
    now_ms: u64,
) -> Option<String> {
    if !submitted.starts_with(": Namedrop Doctor request ")
        || !crate::pointer::shell_inert(submitted)
    {
        return None;
    }
    let mut file = open(state, endpoint, pane, false).ok()?;
    let mut bytes = Vec::new();
    (&mut file).take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    let request: Request = serde_json::from_slice(&bytes).ok()?;
    if now_ms < request.created_ms || now_ms >= request.expires_ms {
        file.set_len(0).ok()?;
        return None;
    }
    if request.session != session || note(&request.prompt) != submitted {
        return None;
    }
    // Keep the inode as the lock: deleting it lets a concurrent opener bypass
    // flock. An empty file is the consumed record, including after a crash.
    file.set_len(0).ok()?;
    file.rewind().ok()?;
    file.sync_all().ok()?;
    Some(request.prompt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_keeps_the_locked_inode_and_removes_guidance() {
        let state = std::env::temp_dir().join(format!("ndhc-doctor-clear-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        save(&state, "hc:one", "t7", "session", "guidance", 100).unwrap();
        let held = open(&state, "hc:one", "t7", false).unwrap();
        let inode = held.metadata().unwrap().ino();
        assert_eq!(
            clear(&state, "hc:one", "t7").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(held);
        clear(&state, "hc:one", "t7").unwrap();
        let cleared = open(&state, "hc:one", "t7", false).unwrap();
        assert_eq!(cleared.metadata().unwrap().ino(), inode);
        assert_eq!(cleared.metadata().unwrap().len(), 0);
        drop(cleared);
        assert!(take(&state, "hc:one", "t7", "session", &note("guidance"), 101).is_none());
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn contended_request_explains_that_doctor_is_already_asking() {
        let state = std::env::temp_dir().join(format!("ndhc-doctor-lock-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        let held = open(&state, "hc:one", "t7", true).unwrap();
        let error = save(&state, "hc:one", "t7", "session", "guidance", 100).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Doctor is already asking this agent; try again"
        );
        drop(held);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn guidance_is_bound_expires_and_is_consumed_once() {
        let state = std::env::temp_dir().join(format!("ndhc-doctor-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        crate::platform::fs::set_mode(&state, 0o700).unwrap();
        let prompt = "Doctor guidance\n$(touch UNSAFE)\n#more";
        let note = note(prompt);
        assert!(crate::pointer::shell_inert(&note));
        assert!(note.contains("run namedrop doctor."));
        assert!(save(&state, "hc:one", "t7", "session", &"x".repeat(9500), 100).is_err());
        save(&state, "hc:one", "t7", "session", prompt, 100).unwrap();
        for (endpoint, pane, session, text) in [
            ("hc:two", "t7", "session", note.as_str()),
            ("hc:one", "t8", "session", note.as_str()),
            ("hc:one", "t7", "other", note.as_str()),
            (
                "hc:one",
                "t7",
                "session",
                ": Namedrop Doctor request wrong waiting",
            ),
        ] {
            assert!(take(&state, endpoint, pane, session, text, 101).is_none());
        }
        assert_eq!(
            take(&state, "hc:one", "t7", "session", &note, 101).as_deref(),
            Some(prompt)
        );
        assert!(take(&state, "hc:one", "t7", "session", &note, 101).is_none());
        save(&state, "hc:one", "t7", "session", prompt, 100).unwrap();
        assert!(take(&state, "hc:one", "t7", "session", &note, 100 + TTL_MS).is_none());
        assert!(take(&state, "hc:one", "t7", "session", &note, 101).is_none());
        save(&state, "hc:one", "t7", "session", prompt, 100).unwrap();
        let state = std::sync::Arc::new(state);
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let state = state.clone();
                let note = note.clone();
                std::thread::spawn(move || {
                    take(&state, "hc:one", "t7", "session", &note, 101).is_some()
                })
            })
            .collect();
        assert_eq!(
            workers
                .into_iter()
                .map(|w| usize::from(w.join().unwrap()))
                .sum::<usize>(),
            1
        );
        std::fs::remove_dir_all(&*state).unwrap();
    }
}
