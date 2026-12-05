use super::{AgentConfigDirectories, command, user_package_directories};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, PartialEq)]
enum Contents {
    Missing,
    File(Vec<u8>, u32),
    Link(PathBuf),
    Directory(Vec<(std::ffi::OsString, Contents)>),
}

impl Contents {
    fn read(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::Missing),
            Err(error) => return Err(error),
        };
        if metadata.is_symlink() {
            Ok(Self::Link(fs::read_link(path)?))
        } else if metadata.is_dir() {
            let mut entries = fs::read_dir(path)?
                .map(|entry| {
                    let entry = entry?;
                    Ok((entry.file_name(), Self::read(&entry.path())?))
                })
                .collect::<io::Result<Vec<_>>>()?;
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(Self::Directory(entries))
        } else if metadata.is_file() {
            Ok(Self::File(fs::read(path)?, metadata.permissions().mode()))
        } else {
            Err(io::Error::other(
                "install target is not a regular file or directory",
            ))
        }
    }

    fn restore(&self, path: &Path) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let current = Self::read(path)?;
        if self == &current {
            return Ok(());
        }
        if let Self::Directory(entries) = self {
            if !matches!(current, Self::Directory(_)) {
                remove(path)?;
                fs::create_dir_all(path)?;
            }
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                if !entries.iter().any(|(name, _)| *name == entry.file_name()) {
                    remove(&entry.path())?;
                }
            }
            for (name, contents) in entries {
                contents.restore(&path.join(name))?;
            }
            return Ok(());
        }
        remove(path)?;
        match self {
            Self::Missing => Ok(()),
            Self::File(bytes, mode) => {
                fs::create_dir_all(path.parent().unwrap())?;
                fs::write(path, bytes)?;
                fs::set_permissions(path, fs::Permissions::from_mode(*mode))
            }
            Self::Link(target) => std::os::unix::fs::symlink(target, path),
            Self::Directory(_) => unreachable!(),
        }
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Snapshots are taken only while the caller holds the package write lease.
/// A released lease permits another installer to take ownership of these files;
/// rollback restores only unchanged postimages. Settings and their journal stay paired.
pub(crate) struct Transaction {
    targets: Vec<PathBuf>,
    record: PathBuf,
    settings: PathBuf,
    home: PathBuf,
    before: Option<Vec<Contents>>,
    after: Option<Vec<Contents>>,
    started: bool,
    permission_targets: Vec<PathBuf>,
}

impl Transaction {
    fn snapshot(&self) -> Result<Vec<Contents>, String> {
        self.targets
            .iter()
            .map(|path| {
                Contents::read(path).map_err(|error| format!("{}: {error}", path.display()))
            })
            .collect()
    }

    pub(crate) fn is_first(&self) -> bool {
        self.before.is_some()
    }

    pub(crate) fn write<T>(
        &mut self,
        lease: &crate::installed_runtime::PackageLease,
        write: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        lease.require_write()?;
        if !self.started {
            self.started = true;
            if !self.record.exists() {
                let settings = super::claude_permissions::target(&self.settings, &self.home)?;
                self.permission_targets.push(settings.clone());
                self.targets.push(settings);
                self.targets.sort();
                self.targets.dedup();
                self.before = Some(self.snapshot()?);
            }
        }
        if let Some(after) = &self.after {
            let current = self.snapshot()?;
            let before = self.before.as_mut().unwrap();
            for ((before, after), current) in before.iter_mut().zip(after).zip(current) {
                if current != *after {
                    *before = current;
                }
            }
        }
        let result = write();
        if self.before.is_some() {
            self.after = Some(self.snapshot()?);
        }
        result
    }

    fn rollback(&self) -> Result<(), String> {
        let (Some(before), Some(after)) = (&self.before, &self.after) else {
            return Ok(());
        };
        let current = self.snapshot()?;
        let permissions_changed =
            self.targets
                .iter()
                .zip(after)
                .zip(&current)
                .any(|((path, after), current)| {
                    self.permission_targets.contains(path) && current != after
                });
        let mut failures = Vec::new();
        for (((path, before), after), current) in self
            .targets
            .iter()
            .zip(before)
            .zip(after)
            .zip(&current)
            .rev()
        {
            if current != after || (permissions_changed && self.permission_targets.contains(path)) {
                continue;
            }
            if let Err(error) = before.restore(path) {
                failures.push(format!("{}: {error}", path.display()));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join("; "))
        }
    }
}

/// Existing registrations keep the repair path and converge on retry.
pub(crate) fn first<T>(
    home: &Path,
    state: &Path,
    config: AgentConfigDirectories<'_>,
    record: &Path,
    mut targets: Vec<PathBuf>,
    install: impl FnOnce(&mut Transaction) -> Result<T, String>,
) -> Result<T, String> {
    let _install_lock = crate::installed_runtime::packages::install_lock(home)?;
    targets.extend(
        user_package_directories(home)
            .into_iter()
            .map(|(_, path)| path),
    );
    targets.extend(command::shell_startup_files(home));
    targets.extend([
        home.join(".local/bin/namedrop"),
        config.codex(home).join("config.toml"),
        config.codex(home).join("rules/namedrop.rules"),
        config.claude(home).join("settings.json"),
        config.install_record(home),
        crate::locator::install_record(home),
        state.join("runtime/owner"),
        state.join("codex-sandbox.json"),
        state.join("claude-permissions.json"),
        record.to_owned(),
    ]);
    let mut transaction = Transaction {
        targets,
        record: record.to_owned(),
        settings: config.claude(home),
        home: home.to_owned(),
        before: None,
        after: None,
        started: false,
        permission_targets: vec![
            config.claude(home).join("settings.json"),
            state.join("claude-permissions.json"),
        ],
    };
    let result = install(&mut transaction);
    if let Err(error) = &result
        && transaction.is_first()
    {
        let rollback = (|| {
            let lease = crate::installed_runtime::packages::install_package_guard(
                Some(home),
                state,
                crate::installed_runtime::Writer::Activation,
            )?;
            lease.require_write()?;
            transaction.rollback()
        })();
        if let Err(rollback) = rollback {
            return Err(format!(
                "{error}; first-install rollback failed: {rollback}"
            ));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn root() -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "nd-rollback-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn identical_install_child() {
        let Some(home) = std::env::var_os("NAMEDROP_TEST_INSTALL_LOCK_HOME").map(PathBuf::from)
        else {
            return;
        };
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(home.join(".config/namedrop/install.lock"))
            .unwrap();
        assert!(matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)));
        fs::write(home.join("child-blocked"), "yes").unwrap();
        first(
            &home,
            &home.join("state"),
            AgentConfigDirectories::default(),
            &home.join("membership.json"),
            vec![home.join("module")],
            |tx| {
                tx.write(&crate::installed_runtime::test_package_lease(), || {
                    fs::write(home.join("membership.json"), "identical registration").unwrap();
                    fs::write(home.join("module"), "identical module").unwrap();
                    Ok(())
                })
            },
        )
        .unwrap();
    }

    #[test]
    fn identical_successful_install_waits_until_failed_install_rolls_back() {
        use std::time::{Duration, Instant};
        let home = root();
        let record = home.join("membership.json");
        let mut child = None;
        let result: Result<(), String> = first(
            &home,
            &home.join("state"),
            AgentConfigDirectories::default(),
            &record,
            vec![home.join("module")],
            |tx| {
                tx.write(&crate::installed_runtime::test_package_lease(), || {
                    fs::write(&record, "identical registration").unwrap();
                    fs::write(home.join("module"), "identical module").unwrap();
                    Ok(())
                })?;
                child = Some(
                    std::process::Command::new(std::env::current_exe().unwrap())
                        .env_clear()
                        .env("NAMEDROP_TEST_INSTALL_LOCK_HOME", &home)
                        .args([
                            "--exact",
                            "install::transaction::tests::identical_install_child",
                            "--nocapture",
                        ])
                        .spawn()
                        .unwrap(),
                );
                let deadline = Instant::now() + Duration::from_secs(10);
                while !home.join("child-blocked").exists() {
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err("RPC validation failed".into())
            },
        );
        assert!(result.is_err());
        assert!(child.unwrap().wait().unwrap().success());
        assert_eq!(
            fs::read_to_string(record).unwrap(),
            "identical registration"
        );
        assert_eq!(
            fs::read_to_string(home.join("module")).unwrap(),
            "identical module"
        );
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn failed_install_restores_absent_or_existing_locator() {
        for original in [None, Some("/prior/state\n")] {
            let home = root();
            let locator = crate::locator::install_record(&home);
            if let Some(original) = original {
                fs::create_dir_all(locator.parent().unwrap()).unwrap();
                fs::write(&locator, original).unwrap();
            }
            let result: Result<(), String> = first(
                &home,
                &home.join("state"),
                AgentConfigDirectories::default(),
                &home.join("membership.json"),
                vec![],
                |tx| {
                    let lease = crate::installed_runtime::test_package_lease();
                    tx.write(&lease, || {
                        crate::locator::write_install_record(&lease, &locator, &home.join("state"))
                            .unwrap();
                        Err("installation failed".into())
                    })
                },
            );
            assert!(result.is_err());
            assert_eq!(fs::read_to_string(locator).ok().as_deref(), original);
            fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn concurrent_target_edit_preserves_edit_but_removes_attempt_membership() {
        let home = root();
        let record = home.join("membership.json");
        let package = home.join("package");
        let result: Result<(), String> = first(
            &home,
            &home.join("state"),
            AgentConfigDirectories::default(),
            &record,
            vec![package.clone()],
            |tx| {
                tx.write(&crate::installed_runtime::test_package_lease(), || {
                    fs::write(&record, "attempt").unwrap();
                    fs::write(&package, "attempt").unwrap();
                    Ok(())
                })?;
                fs::write(&package, "concurrent successful install").unwrap();
                Err("RPC failed".into())
            },
        );
        assert!(result.is_err());
        assert!(!record.exists());
        assert_eq!(
            fs::read_to_string(&package).unwrap(),
            "concurrent successful install"
        );
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn concurrent_membership_is_not_removed() {
        let home = root();
        let record = home.join("membership.json");
        let result: Result<(), String> = first(
            &home,
            &home.join("state"),
            AgentConfigDirectories::default(),
            &record,
            vec![],
            |tx| {
                tx.write(&crate::installed_runtime::test_package_lease(), || {
                    fs::write(&record, "attempt").unwrap();
                    Ok(())
                })?;
                fs::write(&record, "concurrent successful install").unwrap();
                Err("RPC failed".into())
            },
        );
        assert!(result.is_err());
        assert_eq!(
            fs::read_to_string(&record).unwrap(),
            "concurrent successful install"
        );
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn registration_created_before_write_lease_uses_reinstall_path() {
        let home = root();
        let record = home.join("membership.json");
        let result: Result<(), String> = first(
            &home,
            &home.join("state"),
            AgentConfigDirectories::default(),
            &record,
            vec![],
            |tx| {
                fs::write(&record, "concurrent install").unwrap();
                tx.write(&crate::installed_runtime::test_package_lease(), || {
                    fs::write(&record, "reinstall progress").unwrap();
                    Err("installation failed".into())
                })
            },
        );
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&record).unwrap(), "reinstall progress");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn restores_settings_referent_and_its_journal() {
        let home = root();
        let settings = home.join("account-settings.json");
        let link = home.join(".claude/settings.json");
        let journal = home.join("state/claude-permissions.json");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        fs::create_dir_all(journal.parent().unwrap()).unwrap();
        fs::write(&settings, "original settings").unwrap();
        std::os::unix::fs::symlink(&settings, &link).unwrap();
        let result: Result<(), String> = first(
            &home,
            &home.join("state"),
            AgentConfigDirectories::default(),
            &home.join("membership.json"),
            vec![],
            |tx| {
                tx.write(&crate::installed_runtime::test_package_lease(), || {
                    fs::write(&settings, "added permissions").unwrap();
                    fs::write(&journal, "ownership").unwrap();
                    Err("installation failed".into())
                })
            },
        );
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&settings).unwrap(), "original settings");
        assert!(link.is_symlink());
        assert!(!journal.exists());
        fs::remove_dir_all(home).unwrap();
    }
}
