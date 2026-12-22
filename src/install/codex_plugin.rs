//! Windows: adds Namedrop's plugin to Codex after an install or activation.
//!
//! On macOS and Linux `scripts/runtime.py` does this. Windows installs run the
//! executable directly, so it does the same work under the same rules: only the
//! two known commands run, a marketplace of another source is left alone, and
//! approving the hooks in `/hooks` stays with the person.
use super::{
    AgentConfigDirectories, CodexMarketplaceConfiguration, codex_plugin_configuration,
    package_directory, user_hook_activation_guidance,
};
use crate::AgentRuntime;
use serde_json::{Value, json};
use std::{
    io::Read as _,
    os::windows::process::CommandExt as _,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

/// Both commands together, well inside the time the setup wizard gives one app.
const LIMIT: Duration = Duration::from_secs(20);
const CONFLICT: &str = "Codex marketplace configuration conflicts with Namedrop. Review the reported repair steps, then run setup again.";
const MISSING: &str =
    "Codex is not on PATH. If you use Codex, install it and run Activate Namedrop again.";

/// Completes the Codex part of `data`, the report of an install or activation.
/// A failure goes into the report, where Doctor's `ND-HOOK-001` also finds it,
/// and never fails the install.
pub fn finish_codex_setup(data: &mut Value, home: Option<&Path>, config: AgentConfigDirectories) {
    let deadline = Instant::now() + LIMIT;
    let codex = crate::agent_status_model::locate("codex", "codex").ok();
    finish(
        data,
        home,
        config,
        codex.is_some(),
        |arguments, codex_home| {
            let codex = codex.as_deref().ok_or(MISSING)?;
            run(codex, arguments, codex_home, deadline)
        },
    );
}

fn finish(
    data: &mut Value,
    home: Option<&Path>,
    config: AgentConfigDirectories,
    available: bool,
    mut run: impl FnMut(&[&str], &Path) -> Result<(), String>,
) {
    let Some(home) = home else { return };
    if data["integration_packages"]["codex"]["installed"] != true
        || !data["agent_integration_hook_activation"]["codex"].is_object()
    {
        return;
    }
    let package = package_directory(home, AgentRuntime::Codex);
    let Some(package_text) = package.to_str() else {
        return;
    };
    let (marketplace, current, _) = codex_plugin_configuration(home, &package, config);
    if marketplace == CodexMarketplaceConfiguration::Matching && current {
        return;
    }
    let report = &mut data["agent_integration_hook_activation"]["codex"];
    if !available {
        report["status"] = json!("setup_required");
        report["steps"] = json!([MISSING]);
        return;
    }
    let result = (|| {
        if marketplace == CodexMarketplaceConfiguration::Conflicting {
            return Err(CONFLICT.to_owned());
        }
        let codex_home = config.codex(home);
        if marketplace == CodexMarketplaceConfiguration::Missing {
            run(
                &["plugin", "marketplace", "add", package_text, "--json"],
                &codex_home,
            )?;
        }
        run(
            &["plugin", "add", "namedrop@namedrop", "--json"],
            &codex_home,
        )?;
        if super::codex_configuration_current(home, config) {
            Ok(())
        } else {
            Err(
                "Codex installation finished but its installed plugin cache could not be verified."
                    .to_owned(),
            )
        }
    })();
    match result {
        Ok(()) => {
            // The kind only words the app-server advice, which stays as it was.
            let mut refreshed = user_hook_activation_guidance(
                Some(home),
                config,
                crate::mux::MuxKind::Herdr,
            )["codex"]
                .take();
            match report.get("app_server") {
                Some(advice) => refreshed["app_server"] = advice.clone(),
                None => {
                    refreshed
                        .as_object_mut()
                        .map(|codex| codex.remove("app_server"));
                }
            }
            *report = refreshed;
        }
        Err(error) => {
            let mut steps = vec![
                json!(error),
                json!("Resolve the issue and run Activate Namedrop again."),
            ];
            steps.extend(report["steps"].as_array().cloned().unwrap_or_default());
            report["status"] = json!("setup_failed");
            report["error"] = json!(error);
            report["steps"] = json!(steps);
        }
    }
}

fn run(
    codex: &Path,
    arguments: &[&str],
    codex_home: &Path,
    deadline: Instant,
) -> Result<(), String> {
    let label = format!("codex {}", arguments.join(" "));
    let mut child = Command::new(codex)
        .args(arguments)
        .env("CODEX_HOME", codex_home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
        .spawn()
        .map_err(|error| format!("{label} could not start: {error}"))?;
    // Read on a thread, so a full pipe cannot stop Codex from exiting.
    let (sender, receiver) = mpsc::channel();
    let mut stderr = child.stderr.take().expect("stderr is piped");
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stderr.read_to_end(&mut text);
        let _ = sender.send(String::from_utf8_lossy(&text).trim().to_owned());
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{label} did not finish in time"));
            }
            Err(error) => return Err(format!("{label} failed: {error}")),
        }
    };
    if status.success() {
        return Ok(());
    }
    let detail = receiver
        .recv_timeout(Duration::from_secs(1))
        .unwrap_or_default();
    Err(format!("{label} failed: {detail}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, fs, path::PathBuf};

    struct Home(PathBuf);
    impl Home {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("nd-codex-plugin-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join(".codex")).unwrap();
            crate::install_integration_package(
                &root,
                AgentRuntime::Codex,
                &std::env::current_exe().unwrap(),
                &root.join("state"),
            )
            .unwrap();
            Self(root)
        }
        fn configure(&self, source: &Path) {
            fs::write(
                self.0.join(".codex/config.toml"),
                format!(
                    "[marketplaces.namedrop]\nsource_type = \"local\"\nsource = '{}'\n",
                    source.display()
                ),
            )
            .unwrap();
        }
        /// What `codex plugin add` leaves behind.
        fn add_plugin(&self) {
            let config = self.0.join(".codex/config.toml");
            let text = fs::read_to_string(&config).unwrap();
            fs::write(
                config,
                text + "\n[plugins.\"namedrop@namedrop\"]\nenabled = true\n",
            )
            .unwrap();
            let package = package_directory(&self.0, AgentRuntime::Codex);
            let manifest = fs::read(package.join(super::super::CODEX_MANIFEST_FILE)).unwrap();
            let manifest: Value = serde_json::from_slice(&manifest).unwrap();
            let cache = self
                .0
                .join(".codex/plugins/cache/namedrop/namedrop")
                .join(manifest["version"].as_str().unwrap());
            for file in super::super::CODEX_SNAPSHOT_FILES
                .into_iter()
                .chain(super::super::HOOK_SCRIPTS.map(super::super::HookScript::file))
            {
                let path = cache.join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::copy(package.join(file), path).unwrap();
            }
        }
        fn report(&self) -> Value {
            let mut codex = user_hook_activation_guidance(
                Some(&self.0),
                AgentConfigDirectories::default(),
                crate::mux::MuxKind::Rex,
            )["codex"]
                .take();
            codex["app_server"] = json!("advice");
            json!({"integration_packages":{"codex":{"installed":true}},
                   "agent_integration_hook_activation":{"codex":codex}})
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn codex(data: &Value) -> &Value {
        &data["agent_integration_hook_activation"]["codex"]
    }

    #[test]
    fn a_fresh_install_adds_the_plugin_and_a_repeat_runs_nothing() {
        let home = Home::new("fresh");
        let package = package_directory(&home.0, AgentRuntime::Codex);
        let calls = RefCell::new(Vec::new());
        let run = |arguments: &[&str], codex_home: &Path| {
            assert_eq!(codex_home, home.0.join(".codex"));
            calls.borrow_mut().push(arguments.join(" "));
            if arguments[1] == "marketplace" {
                home.configure(&package)
            } else {
                home.add_plugin()
            }
            Ok(())
        };
        let mut data = home.report();
        finish(
            &mut data,
            Some(&home.0),
            AgentConfigDirectories::default(),
            true,
            run,
        );
        assert_eq!(
            *calls.borrow(),
            [
                format!("plugin marketplace add {} --json", package.display()),
                "plugin add namedrop@namedrop --json".to_owned(),
            ]
        );
        assert_eq!(codex(&data)["cache_current"], true, "{data}");
        assert_eq!(codex(&data)["app_server"], "advice");
        // Only the hook approval is left for the person.
        let steps = codex(&data)["steps"].as_array().unwrap();
        assert!(
            steps.len() == 1 && steps[0].as_str().unwrap().contains("/hooks"),
            "{data}"
        );

        let before = data.clone();
        finish(
            &mut data,
            Some(&home.0),
            AgentConfigDirectories::default(),
            true,
            |_, _| panic!("a current plugin needs no command"),
        );
        assert_eq!(data, before);
    }

    #[test]
    fn another_marketplace_a_missing_codex_and_a_failure_are_reported() {
        let home = Home::new("refused");
        let steps = |data: &Value| codex(data)["steps"].to_string();

        let mut missing = home.report();
        finish(
            &mut missing,
            Some(&home.0),
            AgentConfigDirectories::default(),
            false,
            |_, _| panic!("there is no Codex to run"),
        );
        assert_eq!(codex(&missing)["steps"], json!([MISSING]));

        let mut failed = home.report();
        finish(
            &mut failed,
            Some(&home.0),
            AgentConfigDirectories::default(),
            true,
            |_, _| Err("codex broke".to_owned()),
        );
        assert_eq!(codex(&failed)["status"], "setup_failed");
        assert!(steps(&failed).contains("codex broke") && steps(&failed).contains("plugin add"));

        home.configure(&home.0.join("elsewhere"));
        let mut conflict = home.report();
        finish(
            &mut conflict,
            Some(&home.0),
            AgentConfigDirectories::default(),
            true,
            |_, _| panic!("another source is never replaced"),
        );
        assert_eq!(codex(&conflict)["error"], CONFLICT);
        assert!(steps(&conflict).contains("marketplace remove namedrop"));
    }

    #[test]
    fn a_package_that_did_not_install_is_left_alone() {
        let home = Home::new("uninstalled");
        let mut data = home.report();
        data["integration_packages"]["codex"]["installed"] = json!(false);
        let before = data.clone();
        finish(
            &mut data,
            Some(&home.0),
            AgentConfigDirectories::default(),
            true,
            |_, _| panic!("nothing to add"),
        );
        assert_eq!(data, before);
    }
}
