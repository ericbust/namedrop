//! Windows-specific Rex Lua module rendering and standalone install helpers.

use crate::installed_runtime::PackageLease;
use std::{fs, path::Path};

/// Records standalone runtime ownership when `namedrop install` initializes a
/// fresh Windows state directory directly (without `scripts/install.sh`).
/// Leaves any existing owner or `runtime/current` layout untouched.
pub(super) fn ensure_standalone_owner(lease: &PackageLease, state: &Path) -> Result<(), String> {
    lease.require_write()?;
    if crate::installed_runtime::packages::owner(state)?.is_none() {
        let runtime = state.join("runtime");
        fs::create_dir_all(&runtime).map_err(|e| e.to_string())?;
        crate::install::replace_if_changed(
            lease,
            &runtime.join("owner"),
            "standalone\n",
            Some(0o600),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::module_text;
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "nd-rex-win-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn windows_module_uses_named_pipe_transport_and_quotes_paths() {
        let root = TempDir::new("module");
        let launcher = root.0.join("bin with space").join("namedrop.exe");
        let state = root.0.join("state_caf\u{00e9}");
        let text = module_text(&launcher, &state).unwrap();
        assert_eq!(text.lines().next(), Some(super::super::MANAGED_LINE));
        assert!(text.contains(r#"listener.transport == "named_pipe""#));
        assert!(!text.contains(r#"listener.transport == "unix""#));
        assert!(text.contains("cannot find the file"));
        assert!(text.contains("namedrop_about"));
        assert!(text.contains("rex.exec.start"));
        for action in super::super::ACTIONS {
            assert!(
                text.contains(&format!("\"{}\"", action.name)),
                "missing action {}",
                action.name
            );
        }
        assert!(text.contains(&format!(
            "local NAMEDROP = {}",
            super::super::lua_string(launcher.to_str().unwrap())
        )));
        assert!(text.contains(&format!(
            "local STATE = {}",
            super::super::lua_string(state.to_str().unwrap())
        )));
        assert!(module_text(Path::new("relative/namedrop.exe"), &state).is_err());
    }

    #[test]
    fn packaged_actions_use_the_windowless_launcher_only_for_palette_requests() {
        let root = TempDir::new("action");
        let launcher = root.0.join("namedrop.exe");
        let state = root.0.join("state");
        assert!(
            module_text(&launcher, &state)
                .unwrap()
                .contains("local ACTION = NAMEDROP")
        );
        let helper = root.0.join("namedrop-rex.exe");
        fs::write(&helper, b"fixture").unwrap();
        let module = module_text(&launcher, &state).unwrap();
        assert!(module.contains(&format!(
            "local ACTION = {}",
            super::super::lua_string(helper.to_str().unwrap())
        )));
        assert!(module.contains(r#"local argv = { ACTION, "rex", "action""#));
        assert!(module.contains(r#"rex.exec.start({ NAMEDROP, "rex", "ensure""#));
    }

    #[test]
    fn windows_module_does_not_recursively_substitute_placeholders() {
        let root = TempDir::new("placeholders");
        let launcher = root.0.join("__STATE__");
        let state = root.0.join("__LAUNCHER__");
        let text = module_text(&launcher, &state).unwrap();
        assert!(text.contains(&format!(
            "local NAMEDROP = {}",
            super::super::lua_string(launcher.to_str().unwrap())
        )));
        assert!(text.contains(&format!(
            "local STATE = {}",
            super::super::lua_string(state.to_str().unwrap())
        )));
    }

    #[test]
    fn ensure_standalone_owner_initializes_once_and_respects_existing_owner() {
        let root = TempDir::new("owner");
        let lease = crate::installed_runtime::test_package_lease();

        // Fresh state directory gets standalone owner.
        let fresh = root.0.join("fresh");
        ensure_standalone_owner(&lease, &fresh).unwrap();
        assert_eq!(
            fs::read_to_string(fresh.join("runtime/owner")).unwrap(),
            "standalone\n"
        );
        // Second call is idempotent.
        ensure_standalone_owner(&lease, &fresh).unwrap();
        assert_eq!(
            fs::read_to_string(fresh.join("runtime/owner")).unwrap(),
            "standalone\n"
        );

        // Existing non-standalone owner is preserved.
        let existing = root.0.join("existing");
        fs::create_dir_all(existing.join("runtime")).unwrap();
        fs::write(existing.join("runtime/owner"), "herdr\n").unwrap();
        ensure_standalone_owner(&lease, &existing).unwrap();
        assert_eq!(
            fs::read_to_string(existing.join("runtime/owner")).unwrap(),
            "herdr\n"
        );

        // Legacy runtime/current without owner file is not overwritten.
        let legacy = root.0.join("legacy");
        fs::create_dir_all(legacy.join("runtime/current")).unwrap();
        ensure_standalone_owner(&lease, &legacy).unwrap();
        assert!(!legacy.join("runtime/owner").exists());
    }

    #[test]
    #[cfg(windows)]
    fn windows_targets_include_cmd_launcher() {
        let root = TempDir::new("targets");
        let home = root.0.join("home");
        let listed =
            crate::install::package_targets(&home, crate::AgentConfigDirectories::default());
        assert!(listed.contains(&(
            "Windows shell command",
            home.join(".local/bin/namedrop.cmd")
        )));
    }
}
