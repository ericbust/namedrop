use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Retirement {
    HerdrHandoff {
        successor: PathBuf,
        at: String,
    },
    Removed {
        successor: Option<PathBuf>,
        at: String,
        #[serde(default)]
        host: RemovedHost,
    },
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum RemovedHost {
    #[default]
    Rex,
    Hc,
}

impl Retirement {
    pub fn message(&self) -> String {
        match self {
            Self::HerdrHandoff { successor, .. } => format!(
                "ND-INSTALL-001: Namedrop on Rex moved to Herdr's install in {}. In each Rex session, run Activate Namedrop again and name the panes again. Restart an agent there that shows Hook failed or does not answer a mention.",
                successor.display()
            ),
            Self::Removed { host, .. } => match host {
                RemovedHost::Rex => "Namedrop was removed from Rex. Run sh scripts/install.sh to install it again.".into(),
                RemovedHost::Hc => "Namedrop was removed from the Herdr app. Run sh scripts/install.sh --host hc, then namedrop hc install --input-json '{\"confirmed\":true}' to install it again.".into(),
            },
        }
    }
    pub(crate) fn hands_to(&self, state: &Path) -> bool {
        matches!(self, Self::HerdrHandoff { successor, .. } if super::packages::same(successor, state))
    }
}

pub fn retirement(state: &Path) -> Result<Option<Retirement>, String> {
    let path = state.join("runtime/retired.json");
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| format!("Could not read {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Could not read {}: {e}", path.display())),
    }
}

pub(crate) fn check(state: &Path, allow_removed: bool) -> Result<(), String> {
    match retirement(state)? {
        Some(Retirement::Removed { .. }) if allow_removed => Ok(()),
        Some(marker) => Err(marker.message()),
        None => Ok(()),
    }
}

pub(crate) fn utc_now() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = now.as_secs() as libc::time_t;
    let mut parts: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::gmtime_r(&seconds, &mut parts);
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:09}Z",
        parts.tm_year + 1900,
        parts.tm_mon + 1,
        parts.tm_mday,
        parts.tm_hour,
        parts.tm_min,
        parts.tm_sec,
        now.subsec_nanos()
    )
}

pub(crate) fn write(state: &Path, marker: &Retirement) -> Result<(), String> {
    let runtime = state.join("runtime");
    fs::create_dir_all(&runtime).map_err(|e| e.to_string())?;
    atomic_json(
        &runtime.join("retired.json"),
        &serde_json::to_value(marker).map_err(|e| e.to_string())?,
    )
}

pub(crate) fn atomic_json(path: &Path, value: &serde_json::Value) -> Result<(), String> {
    let parent = path.parent().ok_or("JSON file has no directory")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = parent.join(format!(
        ".namedrop-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        file.write_all(
            &(serde_json::to_string_pretty(value).map_err(|e| e.to_string())? + "\n").into_bytes(),
        )
        .map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        fs::rename(&temp, path).map_err(|e| e.to_string())?;
        fs::File::open(parent)
            .and_then(|f| f.sync_all())
            .map_err(|e| e.to_string())
    })();
    let _ = fs::remove_file(&temp);
    result
}

pub(crate) fn exclusive(state: &Path, wait: Duration, operation: &str) -> Result<fs::File, String> {
    let path = state.join("runtime/commands.lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|e| e.to_string())?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("runtime command lock is not a regular file".into());
    }
    let until = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Err(fs::TryLockError::WouldBlock) => {
                let hosts = if standalone(state).unwrap_or(false) {
                    std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .map(|home| super::packages::hosts(&home, state))
                        .unwrap_or_default()
                } else {
                    Default::default()
                };
                return Err(match (hosts.rex, hosts.hc) {
                    (false, true) => format!(
                        "Namedrop on the Herdr app is busy. Close any Namedrop screen that is open in the Herdr app, such as the tour, then run {operation} again."
                    ),
                    (true, true) => format!(
                        "Namedrop on Rex or the Herdr app is busy. Close any Namedrop screen that is open in Rex or the Herdr app, such as the tour, then run {operation} again."
                    ),
                    (false, false) | (true, false) => {
                        format!(
                            "Namedrop on Rex is busy. Close any Namedrop screen that is open in Rex, such as the tour, then run {operation} again."
                        )
                    }
                });
            }
            Err(fs::TryLockError::Error(e)) => return Err(e.to_string()),
        }
    }
}

pub fn standalone(state: &Path) -> Result<bool, String> {
    Ok(super::packages::owner(state)?.is_some_and(super::packages::Owner::standalone))
}

/// The command gate and original registration make a failed final retirement
/// retryable even after the host's files and packages have been removed.
#[derive(Debug)]
pub struct Removal {
    _gate: Option<fs::File>,
    state: PathBuf,
    home: PathBuf,
    host: RemovedHost,
    record: Option<serde_json::Value>,
    pending: Option<PathBuf>,
}

impl Removal {
    fn record_path(home: &Path, host: RemovedHost) -> PathBuf {
        home.join(".config/namedrop").join(match host {
            RemovedHost::Rex => "rex.json",
            RemovedHost::Hc => "hc.json",
        })
    }

    pub fn finish(&self) -> Result<bool, String> {
        if !standalone(&self.state)? {
            return Ok(false);
        }
        if !super::packages::checked_hosts(&self.home, &self.state)?.is_empty() {
            match self.host {
                RemovedHost::Rex => super::helpers::stop_rex(&self.state)?,
                RemovedHost::Hc => (),
            }
            self.clear_pending()?;
            return Ok(false);
        }
        if retirement(&self.state)?.is_none() {
            let result = write(
                &self.state,
                &Retirement::Removed {
                    successor: None,
                    at: utc_now(),
                    host: self.host,
                },
            );
            if let Err(error) = result {
                if let Some(record) = &self.record {
                    atomic_json(&Self::record_path(&self.home, self.host), record).map_err(
                        |restore| {
                            format!(
                                "{error}; could not restore the install record for retry: {restore}"
                            )
                        },
                    )?;
                }
                return Err(error);
            }
        }
        self.clear_pending()?;
        Ok(true)
    }

    fn clear_pending(&self) -> Result<(), String> {
        if let Some(path) = &self.pending {
            match fs::remove_file(path) {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok(())
    }
}

pub fn begin_removal(state: &Path, home: &Path, host: RemovedHost) -> Result<Removal, String> {
    let standalone = standalone(state)?;
    let gate = if standalone {
        let operation = match host {
            RemovedHost::Rex => "namedrop install --remove",
            RemovedHost::Hc => "namedrop hc install --remove",
        };
        let gate = exclusive(state, Duration::from_secs(60), operation)?;
        check(state, true)?;
        super::packages::checked_hosts(home, state)?;
        Some(gate)
    } else {
        super::command_guard_allow_removed(state, None)?
    };
    let mut pending = None;
    let record = if standalone {
        let path = Removal::record_path(home, host);
        let journal = state.join("runtime").join(match host {
            RemovedHost::Rex => "removing-rex.json",
            RemovedHost::Hc => "removing-hc.json",
        });
        let read = |path: &Path| -> Result<Option<serde_json::Value>, String> {
            match fs::read(path) {
                Ok(bytes) => serde_json::from_slice(&bytes)
                    .map(Some)
                    .map_err(|error| error.to_string()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error.to_string()),
            }
        };
        let mut record = read(&path)?;
        if record.is_none()
            && let Some(saved) = read(&journal)?
        {
            if !saved["state"]
                .as_str()
                .is_some_and(|saved| super::packages::same(Path::new(saved), state))
            {
                return Err("The pending removal names another state directory".into());
            }
            atomic_json(&path, &saved)?;
            record = Some(saved);
        }
        if let Some(record) = &record
            && record["state"]
                .as_str()
                .is_some_and(|record| super::packages::same(Path::new(record), state))
        {
            // This survives a crash after unlinking the registration and before
            // publishing retirement or finishing the survivor's package refresh.
            atomic_json(&journal, record)?;
            pending = Some(journal);
        }
        record
    } else {
        None
    };
    Ok(Removal {
        _gate: gate,
        state: state.to_owned(),
        home: home.to_owned(),
        host,
        record,
        pending,
    })
}

pub fn stop_removed_helpers(state: &Path) -> Result<bool, String> {
    let _gate = super::command_guard_allow_removed(state, None)?;
    if matches!(retirement(state)?, Some(Retirement::Removed { .. })) {
        super::helpers::stop(state)?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_crash_after_unlinking_the_last_record_can_finish_retirement() {
        let root = std::env::temp_dir().join(format!("nd-removal-crash-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let state = root.join("state");
        let home = root.join("home");
        fs::create_dir_all(state.join("runtime")).unwrap();
        fs::create_dir_all(home.join(".config/namedrop")).unwrap();
        fs::write(state.join("runtime/owner"), "standalone").unwrap();
        for host in [RemovedHost::Rex, RemovedHost::Hc] {
            let record = Removal::record_path(&home, host);
            let saved = serde_json::json!({"state":state});
            atomic_json(&record, &saved).unwrap();
            let removal = begin_removal(&state, &home, host).unwrap();
            fs::remove_file(&record).unwrap();
            drop(removal);
            let resumed = begin_removal(&state, &home, host).unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&fs::read(&record).unwrap()).unwrap(),
                saved
            );
            fs::remove_file(&record).unwrap();
            assert!(resumed.finish().unwrap());
            drop(resumed);
            assert!(
                matches!(retirement(&state).unwrap(), Some(Retirement::Removed {host:removed, ..}) if removed == host)
            );
            assert!(!state.join("runtime/removing-rex.json").exists());
            assert!(!state.join("runtime/removing-hc.json").exists());
            fs::remove_file(state.join("runtime/retired.json")).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_retired_state_creates_no_command_lock_and_removed_has_one_exception() {
        let root = std::env::temp_dir().join(format!("nd-u7-retire-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let marker = Retirement::Removed {
            successor: None,
            at: "2026-11-15T00:00:00Z".into(),
            host: RemovedHost::Rex,
        };
        write(&root, &marker).unwrap();
        assert_eq!(retirement(&root).unwrap(), Some(marker));
        assert!(super::super::command_guard(&root, None).is_err());
        assert!(!root.join("runtime/commands.lock").exists());
        assert!(super::super::command_guard_allow_removed(&root, None).is_ok());
        write(
            &root,
            &Retirement::HerdrHandoff {
                successor: root.join("new"),
                at: "now".into(),
            },
        )
        .unwrap();
        assert!(
            super::super::command_guard_allow_removed(&root, None)
                .unwrap_err()
                .contains("ND-INSTALL-001")
        );
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn an_unfinished_migration_is_refused_in_the_owner_s_words() {
        let root = std::env::temp_dir().join(format!("nd-u8-interrupted-{}", std::process::id()));
        fs::create_dir_all(root.join("runtime")).unwrap();
        fs::write(root.join("runtime/migration.json"), "{}").unwrap();
        for (owner, words) in [
            (
                "standalone\n",
                "Namedrop installation was interrupted. Run sh scripts/install.sh again to finish; this command made no changes.",
            ),
            (
                "herdr\n",
                "Namedrop activation was interrupted. Reopen Update Namedrop to finish; this command made no changes.",
            ),
        ] {
            fs::write(root.join("runtime/owner"), owner).unwrap();
            assert_eq!(super::super::command_guard(&root, None).unwrap_err(), words);
        }
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn an_exclusive_drain_waits_without_mutating_the_state_and_times_out() {
        let root = std::env::temp_dir().join(format!("nd-u7-drain-{}", std::process::id()));
        fs::create_dir_all(root.join("runtime")).unwrap();
        let shared = super::super::command_guard(&root, None).unwrap();
        let error = exclusive(&root, Duration::from_millis(40), "Activate Namedrop").unwrap_err();
        assert_eq!(
            error,
            "Namedrop on Rex is busy. Close any Namedrop screen that is open in Rex, such as the tour, then run Activate Namedrop again."
        );
        fs::write(root.join("runtime/owner"), "standalone").unwrap();
        for invalid in ["rex", "hc", "invalid"] {
            fs::write(root.join("runtime/owner"), invalid).unwrap();
            assert_eq!(
                exclusive(&root, Duration::ZERO, "Activate Namedrop").unwrap_err(),
                error
            );
        }
        assert!(retirement(&root).unwrap().is_none());
        drop(shared);
        assert!(exclusive(&root, Duration::ZERO, "Activate Namedrop").is_ok());
        fs::remove_dir_all(root).unwrap();
    }
}
