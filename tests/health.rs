#![cfg(feature = "test-support")]

#[path = "support/binary.rs"]
mod binary;

#[path = "support/cleanup.rs"]
mod cleanup;

#[path = "support/codex_app_server.rs"]
mod codex_app_server;
#[path = "support/executable.rs"]
mod executable;
#[path = "support/sync_cell.rs"]
mod sync_cell;
#[path = "support/update_profile.rs"]
mod update_profile;

use namedrop::mux::{
    AgentKind, Depth, Effect, InputOutcome, MuxError, PaneProcess,
    fake::{CHECKOUT_LISTINGS, FakeMux, Read, ScopeKind, SentInput, StrictSpace, Takes},
};
use namedrop::*;
use serde_json::json;
use std::{
    fs,
    ops::Deref,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use sync_cell::{Cell, RefCell};

static NEXT: AtomicU64 = AtomicU64::new(1);

#[test]
fn cached_update_is_informational_and_doctor_remains_healthy_and_read_only() {
    let f = Fixture::new();
    if update_profile::isolate(&f.root, &f.home) {
        return;
    }
    f.register();
    let baseline = diagnose_collaboration(&f.runtime());
    assert_eq!(baseline.status, HealthStatus::Healthy, "{baseline:?}");
    let cache = json!({"schema_version":1,"checked_at":100,"last_success_at":90,"last_error":"offline",
        "source":{"owner":"owner","repo":"repo","requested_ref":"main","resolved_commit":"a".repeat(40),"subdir":""},
        "remote_commit":"b".repeat(40),"remote_version":"9.10.0"});
    fs::write(f.root.join("update-check.json"), cache.to_string()).unwrap();
    let before = fs::read(f.root.join("namedrop.sqlite3")).unwrap();
    let report = diagnose_collaboration(&f.runtime());
    assert_eq!(report.status, HealthStatus::Healthy);
    let update = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-UPDATE-001")
        .unwrap();
    assert_eq!(update.severity, HealthSeverity::Info);
    assert!(update.summary.contains("9.10.0"));
    assert!(update.summary.contains(env!("CARGO_PKG_VERSION")));
    assert_eq!(update.diagnostic["last_success_at"], 90);
    assert_eq!(update.diagnostic["last_error"], "offline");
    let text = render_health_report_to_text(&report);
    // The baseline's one note, which names the Claude Code program, comes last
    // in both, after the update notice.
    let mut quiet = baseline.clone();
    quiet.issues.retain(|issue| issue.code != "ND-MODEL-002");
    assert!(text.starts_with(&render_health_report_to_text(&quiet)));
    let baseline_text = render_health_report_to_text(&baseline);
    let note = baseline_text.lines().last().unwrap();
    assert!(
        note.starts_with("Namedrop's own Claude Code calls run"),
        "{baseline_text}"
    );
    assert_eq!(text.lines().last(), Some(note), "{text}");
    assert!(text.contains("herdr plugin action invoke update --plugin namedrop"));
    assert_eq!(before, fs::read(f.root.join("namedrop.sqlite3")).unwrap());
    assert!(!f.root.join("update-notice.json").exists());
    let runtime = LifecycleRuntime {
        workspace_id: Some("workspace-1"),
        ..f.runtime()
    };
    assert!(
        request_doctor_assistance(&runtime, "session-old")
            .unwrap_err()
            .contains("No issues remain")
    );

    for version in [
        env!("CARGO_PKG_VERSION"),
        "0.99.0",
        "9.0.0\nmalice",
        "9.0.0\"",
        "\u{1b}[31m9.0.0",
        &"9".repeat(10_000),
    ] {
        let mut cache = cache.clone();
        cache["remote_version"] = version.into();
        fs::write(f.root.join("update-check.json"), cache.to_string()).unwrap();
        assert!(
            !diagnose_collaboration(&f.runtime())
                .issues
                .iter()
                .any(|issue| issue.code == "ND-UPDATE-001")
        );
    }
}

#[test]
fn standalone_doctor_uses_download_guidance_without_a_herdr_command() {
    let f = Fixture::new();
    if update_profile::isolate(&f.root, &f.home) {
        return;
    }
    f.register();
    fs::create_dir_all(f.root.join("runtime")).unwrap();
    fs::write(f.root.join("runtime/owner"), "standalone\n").unwrap();
    fs::write(
        f.root.join("update-check.json"),
        json!({
            "schema_version":1, "checked_at":100, "last_success_at":100,
            "last_error":null, "remote_version":"9.10.0"
        })
        .to_string(),
    )
    .unwrap();
    let report = diagnose_collaboration(&f.runtime());
    let update = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-UPDATE-001")
        .unwrap();
    assert!(
        update
            .explanation
            .contains("Update: download Namedrop 9.10.0 and run sh scripts/install.sh"),
        "{update:?}"
    );
    assert_eq!(update.repair.command, None);
    assert!(!render_health_report_to_text(&report).contains("herdr plugin action invoke update"));
}

#[test]
fn invalid_update_settings_are_visible_in_doctor_and_stop_namedrops_claude_calls() {
    let f = Fixture::new();
    if update_profile::isolate(&f.root, &f.home) {
        return;
    }
    f.register();
    let path = f
        .home
        .join(".config/herdr/plugins/config/namedrop/settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    for settings in [
        "{",
        "{\"check_for_update\":false}",
        "{\"check_for_updates\":\"false\"}",
    ] {
        fs::write(&path, settings).unwrap();
        let report = diagnose_collaboration(&f.runtime());
        // The update check alone is no health failure. Namedrop's own Claude
        // Code calls fail closed on the same file, which does need attention.
        assert_eq!(report.status, HealthStatus::NeedsAttention, "{report:?}");
        let claude = report
            .issues
            .iter()
            .find(|issue| issue.code == "ND-MODEL-002")
            .unwrap();
        assert_eq!(claude.severity, HealthSeverity::Notice, "{claude:?}");
        assert!(
            report
                .issues
                .iter()
                .all(|issue| issue.code == "ND-MODEL-002" || issue.severity == HealthSeverity::Info),
            "{report:?}"
        );
        let setting = report
            .issues
            .iter()
            .find(|issue| issue.code == "ND-UPDATE-002")
            .unwrap();
        assert_eq!(setting.severity, HealthSeverity::Info);
        assert_eq!(setting.diagnostic["path"], path.to_string_lossy().as_ref());
    }
    fs::write(path, "{\"check_for_updates\":false}").unwrap();
    assert!(
        !diagnose_collaboration(&f.runtime())
            .issues
            .iter()
            .any(|issue| issue.code.starts_with("ND-UPDATE-"))
    );
}

#[test]
fn doctor_names_the_claude_command_namedrop_runs() {
    let f = Fixture::new();
    if update_profile::isolate(&f.root, &f.home) {
        return;
    }
    f.register();
    let claude = |report: &HealthReport| {
        report
            .issues
            .iter()
            .find(|issue| issue.code == "ND-MODEL-002")
            .cloned()
    };
    let path = f
        .home
        .join(".config/herdr/plugins/config/namedrop/settings.json");
    let launcher = f.home.join("claude-launcher");
    executable::write_executable(&launcher, "#!/bin/sh\n");
    // Safety: update_profile::isolate runs this test alone in a child process.
    unsafe {
        std::env::set_var("PATH", &f.root);
        std::env::remove_var("NAMEDROP_AGENT_STATUS_CLAUDE_BIN");
    }
    let unset = diagnose_collaboration(&f.runtime());
    assert_eq!(unset.status, HealthStatus::Healthy, "{unset:?}");
    let default = claude(&unset).unwrap();
    assert_eq!(default.severity, HealthSeverity::Info);
    assert_eq!(
        default.summary,
        "Namedrop's own Claude Code calls run claude. Doctor found no executable on PATH or in ~/.local/bin."
    );
    assert!(
        default
            .explanation
            .contains("because the Namedrop settings file sets no claude_command"),
        "{default:?}"
    );
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, json!({"claude_command": launcher}).to_string()).unwrap();
    let report = diagnose_collaboration(&f.runtime());
    assert_eq!(report.status, HealthStatus::Healthy, "{report:?}");
    assert!(
        !report
            .issues
            .iter()
            .any(|issue| issue.code == "ND-UPDATE-002"),
        "claude_command is a known setting: {report:?}"
    );
    let set = claude(&report).unwrap();
    assert_eq!(set.severity, HealthSeverity::Info);
    assert_eq!(
        set.summary,
        format!(
            "Namedrop's own Claude Code calls run {}.",
            launcher.display()
        )
    );
    assert_eq!(set.diagnostic["path"], path.to_string_lossy().as_ref());
    // A program that cannot run needs attention: the calls fail.
    fs::write(&path, r#"{"claude_command":""}"#).unwrap();
    let report = diagnose_collaboration(&f.runtime());
    assert_eq!(report.status, HealthStatus::NeedsAttention, "{report:?}");
    let invalid = claude(&report).unwrap();
    assert_eq!(invalid.severity, HealthSeverity::Notice);
    assert_eq!(
        invalid.summary,
        "Namedrop's own Claude Code calls cannot run."
    );
    assert!(
        invalid.explanation.contains("claude_command is empty"),
        "{invalid:?}"
    );
    assert!(
        invalid.repair.prompt.contains("Fix claude_command"),
        "{invalid:?}"
    );
    // So does a claude_command in the file this install does not read.
    fs::remove_file(&path).unwrap();
    let standalone = f.home.join(".config/namedrop/settings.json");
    fs::create_dir_all(standalone.parent().unwrap()).unwrap();
    fs::write(&standalone, json!({"claude_command": launcher}).to_string()).unwrap();
    let report = diagnose_collaboration(&f.runtime());
    assert_eq!(report.status, HealthStatus::NeedsAttention, "{report:?}");
    let misplaced = claude(&report).unwrap();
    assert_eq!(misplaced.severity, HealthSeverity::Notice);
    // The target is the file the reason is about: here, the misplaced one.
    assert_eq!(
        misplaced.diagnostic["path"],
        standalone.to_string_lossy().as_ref(),
        "{misplaced:?}"
    );
    assert!(
        misplaced.explanation.contains(&format!(
            "claude_command is set in {}, but this install reads {}",
            standalone.display(),
            path.display()
        )),
        "{misplaced:?}"
    );
    // And a settings file that exists but cannot be read: one that does not
    // parse, and a link that leads nowhere.
    fs::write(&standalone, r#"{"claude_command":"claude-launcher",}"#).unwrap();
    let unreadable = claude(&diagnose_collaboration(&f.runtime())).unwrap();
    assert_eq!(
        unreadable.severity,
        HealthSeverity::Notice,
        "{unreadable:?}"
    );
    assert!(
        unreadable
            .explanation
            .contains("is invalid, so Namedrop cannot tell"),
        "{unreadable:?}"
    );
    fs::remove_file(&standalone).unwrap();
    std::os::unix::fs::symlink(f.home.join("nowhere.json"), &path).unwrap();
    let dangling = claude(&diagnose_collaboration(&f.runtime())).unwrap();
    assert_eq!(dangling.severity, HealthSeverity::Notice, "{dangling:?}");
    assert!(
        dangling
            .explanation
            .contains(&format!("{} is invalid", path.display())),
        "{dangling:?}"
    );
}

#[test]
fn doctor_names_the_claude_command_from_the_runtime_home() {
    let f = Fixture::new();
    let process_home = f.root.join("process-home");
    if update_profile::isolate(&f.root, &process_home) {
        return;
    }
    f.register();
    let claude = f.home.join(".local/bin/claude");
    fs::create_dir_all(claude.parent().unwrap()).unwrap();
    executable::write_executable(&claude, "#!/bin/sh\n");
    // Safety: update_profile::isolate runs this test alone in a child process.
    unsafe {
        std::env::set_var("PATH", &f.root);
        std::env::remove_var("NAMEDROP_AGENT_STATUS_CLAUDE_BIN");
    }
    let report = diagnose_collaboration(&f.runtime());
    let finding = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-MODEL-002")
        .unwrap();
    assert_eq!(finding.severity, HealthSeverity::Info);
    assert_eq!(
        finding.summary,
        format!("Namedrop's own Claude Code calls run {}.", claude.display())
    );
}

/// Doctor reads the settings under the runtime's home, which is this
/// process's own in production. A test's Doctor therefore never reads the
/// machine's settings, which could otherwise turn its status.
#[test]
fn doctor_reads_claude_settings_under_the_runtimes_home() {
    let f = Fixture::new();
    let machine = f.root.join("machine-home");
    if update_profile::isolate(&f.root, &machine) {
        return;
    }
    f.register();
    for broken in [
        machine.join(".config/herdr/plugins/config/namedrop/settings.json"),
        machine.join(".config/namedrop/settings.json"),
    ] {
        fs::create_dir_all(broken.parent().unwrap()).unwrap();
        fs::write(&broken, "{").unwrap();
    }
    let report = diagnose_collaboration(&f.runtime());
    let claude = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-MODEL-002")
        .unwrap();
    assert_eq!(claude.severity, HealthSeverity::Info, "{claude:?}");
    assert_eq!(report.status, HealthStatus::Healthy, "{report:?}");
}

/// The U10 review's F5: an owner that is not `standalone` or `herdr`, an
/// empty one, or a directory, keeps Herdr's settings file and notice. Doctor
/// names Herdr's file for invalid settings and never blames an owner it
/// cannot read on settings.json.
#[test]
fn doctor_keeps_herdrs_settings_and_notice_under_an_invalid_owner() {
    let f = Fixture::new();
    if update_profile::isolate(&f.root, &f.home) {
        return;
    }
    f.register();
    let herdr = f
        .home
        .join(".config/herdr/plugins/config/namedrop/settings.json");
    fs::create_dir_all(herdr.parent().unwrap()).unwrap();
    let standalone = f.home.join(".config/namedrop/settings.json");
    fs::create_dir_all(standalone.parent().unwrap()).unwrap();
    fs::write(&standalone, "{").unwrap();
    let owner = f.root.join("runtime/owner");
    fs::create_dir_all(owner.parent().unwrap()).unwrap();
    for (label, contents) in [
        ("Herdr", Some(&b"Herdr\n"[..])),
        ("empty", Some(&b""[..])),
        ("not UTF-8", Some(&b"\xffstandalone"[..])),
        ("a directory", None),
    ] {
        let _ = fs::remove_file(&owner);
        let _ = fs::remove_dir(&owner);
        match contents {
            Some(contents) => fs::write(&owner, contents).unwrap(),
            None => fs::create_dir(&owner).unwrap(),
        }
        fs::write(&herdr, "{\"check_for_updates\":true}").unwrap();
        fs::write(
            f.root.join("update-check.json"),
            json!({"schema_version":1, "checked_at":100, "last_success_at":100,
                "last_error":null, "remote_version":"9.10.0"})
            .to_string(),
        )
        .unwrap();
        let report = diagnose_collaboration(&f.runtime());
        assert!(
            !report
                .issues
                .iter()
                .any(|issue| issue.code == "ND-UPDATE-002"),
            "{label}: {report:?}"
        );
        let update = report
            .issues
            .iter()
            .find(|issue| issue.code == "ND-UPDATE-001")
            .unwrap_or_else(|| panic!("{label}: no update notice: {report:?}"));
        assert!(
            update.explanation.contains(
                "Run `herdr plugin action invoke update --plugin namedrop` from a plain shell tab."
            ),
            "{label}: {update:?}"
        );
        assert_eq!(
            update.repair.command.as_deref(),
            Some(
                &[
                    "herdr", "plugin", "action", "invoke", "update", "--plugin", "namedrop"
                ]
                .map(str::to_owned)[..]
            ),
            "{label}"
        );
        // Namedrop's own Claude Code calls cannot tell which file applies, and
        // Doctor points at the owner, not at a settings file.
        let claude = diagnose_collaboration(&f.runtime())
            .issues
            .into_iter()
            .find(|issue| issue.code == "ND-MODEL-002")
            .unwrap();
        assert_eq!(
            claude.severity,
            HealthSeverity::Notice,
            "{label}: {claude:?}"
        );
        assert_eq!(
            claude.diagnostic["path"],
            owner.to_string_lossy().as_ref(),
            "{label}"
        );
        fs::write(&herdr, "{").unwrap();
        let setting = diagnose_collaboration(&f.runtime())
            .issues
            .into_iter()
            .find(|issue| issue.code == "ND-UPDATE-002")
            .unwrap_or_else(|| panic!("{label}: invalid Herdr settings unreported"));
        assert_eq!(
            setting.diagnostic["path"],
            herdr.to_string_lossy().as_ref(),
            "{label}"
        );
        assert!(setting.explanation.contains("Fix settings.json"), "{label}");
    }
}

/// The U6 review's F3: Doctor reads the Rex module only on a Rex endpoint,
/// and a module it cannot confirm is a notice that needs attention.
#[test]
fn doctor_reports_an_unconfirmed_rex_module_as_a_notice_and_only_on_rex() {
    for endpoint in ["socket-a", "rex:/tmp/u6-doctor-never-listens.sock"] {
        let f = Fixture::at(endpoint);
        if update_profile::isolate(&f.root, &f.home) {
            return;
        }
        // The isolated run gives every fixture one root, so each endpoint
        // starts with no registration.
        let record = f.home.join(".config/namedrop/rex.json");
        let _ = fs::remove_file(&record);
        f.register();
        let healthy = diagnose_collaboration(&f.runtime());
        assert_eq!(
            healthy.status,
            HealthStatus::Healthy,
            "{endpoint}: {healthy:?}"
        );
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        fs::write(
            &record,
            json!({"module": f.root.join("namedrop.lua"), "config": f.root.join("init.lua"), "line": "inserted", "server": endpoint})
                .to_string(),
        )
        .unwrap();
        let report = diagnose_collaboration(&f.runtime());
        let module = report.issues.iter().find(|i| i.code == "ND-REX-001");
        if !endpoint.starts_with("rex:") {
            assert!(module.is_none(), "{module:?}");
            assert_eq!(report.status, HealthStatus::Healthy);
            continue;
        }
        let module = module.unwrap();
        assert_eq!(module.severity, HealthSeverity::Notice, "{module:?}");
        assert_eq!(module.summary, "The Rex module is not confirmed.");
        assert_eq!(report.status, HealthStatus::NeedsAttention);
    }
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    host: Host,
    ids: Ids,
    endpoint: &'static str,
}
impl Fixture {
    fn new() -> Self {
        Self::at("socket-a")
    }
    /// The fixture's world and state under `endpoint`.
    fn at(endpoint: &'static str) -> Self {
        let root = update_profile::root(std::env::temp_dir().join(format!(
            "namedrop-health-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )));
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        Self {
            root,
            home,
            host: Host::new(endpoint),
            ids: Ids(AtomicU64::new(1)),
            endpoint,
        }
    }
    fn runtime(&self) -> LifecycleRuntime<'_, FakeMux, Time, Ids> {
        LifecycleRuntime {
            state_directory: &self.root,
            home_directory: Some(&self.home),
            agent_config: namedrop::AgentConfigDirectories::default(),
            cwd: Path::new("/repo"),
            workspace_id: None,
            current_pane_id: Some("pane-1"),
            session_socket_id: self.endpoint,
            mux: &self.host,
            clock: &Time,
            ids: &self.ids,
        }
    }
    fn register(&self) {
        let ns = StateNamespace::for_space(self.endpoint, "workspace-1");
        let attr = MutationAttribution::new(ActorKind::Human, "test", 100);
        let address = PaneAddressId::new("reviewer");
        StateStore::open(&self.root)
            .unwrap()
            .transaction(|tx| {
                tx.activate_worktree(&ns, &attr)?;
                tx.create_pane_address(
                    &ns,
                    &PaneAddressDraft {
                        id: address.clone(),
                        role_id: PaneRoleId::new("role"),
                        role_name: "Reviewer".into(),
                        role_description: "Review code".into(),
                        alias: "reviewer".into(),
                    },
                    &attr,
                )?;
                tx.bind_pane(
                    &ns,
                    &PaneBindingId::new("binding-1"),
                    &address,
                    "pane-1",
                    &attr,
                )?;
                tx.observe_agent_session(
                    &ns,
                    "observation-1",
                    &address,
                    &AgentSessionId::new("session-old"),
                    "idle",
                    &attr,
                )?;
                tx.complete_reconciliation(&ns)?;
                Ok(())
            })
            .unwrap();
        let challenge =
            issue_registration_challenge(&address, AgentRuntime::ClaudeCode, &self.runtime())
                .unwrap();
        execute_integration_operation("register",json!({"runtime":"claude-code","protocol_version":"collab/v1","nonce":challenge.nonce,"capabilities":complete_capability_profile()}),&self.runtime()).unwrap();
        install_integration_package(
            &self.home,
            AgentRuntime::ClaudeCode,
            &fs::canonicalize(std::env::current_exe().unwrap()).unwrap(),
            &self.root,
        )
        .unwrap();
    }
}
impl Fixture {
    fn stage_runtime(&self, active: &[u8], built: Option<&[u8]>, launcher: bool) -> PathBuf {
        use sha2::Digest;
        let digest = namedrop::lower_hex(&sha2::Sha256::digest(active));
        let runtime = self.root.join("runtime");
        let release = runtime.join("releases").join(&digest);
        fs::create_dir_all(&release).unwrap();
        fs::write(release.join("namedrop"), active).unwrap();
        std::os::unix::fs::symlink(format!("releases/{digest}"), runtime.join("current")).unwrap();
        if launcher {
            fs::write(runtime.join("namedrop"), "#!/bin/sh\n").unwrap();
        }
        let root = self.root.join("plugin");
        fs::create_dir_all(root.join("bin")).unwrap();
        if let Some(built) = built {
            fs::write(root.join("bin/namedrop"), built).unwrap();
        }
        *self.host.plugin_root.borrow_mut() = Some(root.clone());
        root
    }
}
fn stale_runtime(report: &HealthReport) -> Option<&HealthIssue> {
    report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-SETUP-004")
}
impl Drop for Fixture {
    fn drop(&mut self) {
        update_profile::cleanup(&self.root);
    }
}
/// The old executor's switches, which a read hook and an input decider apply,
/// and its records, which the hooks fill. The space is last, so it judges
/// the world after the switches drop.
struct Host {
    session: Arc<RefCell<String>>,
    missing_session: Arc<Cell<bool>>,
    prompts: Arc<RefCell<Vec<(String, String)>>>,
    prompt_error: Arc<RefCell<Option<String>>>,
    plugin_root: Arc<RefCell<Option<PathBuf>>>,
    plugin_lists: Arc<Cell<u32>>,
    space: StrictSpace,
}
impl Host {
    /// `/repo` open in workspace-1, listed by `workspace list`, `worktree
    /// list --cwd` and `--workspace`, and `pane list --workspace`, and one
    /// idle Claude pane. It takes prompts to any pane and `pane
    /// report-metadata`, and reads no screen, process, or tab label. The
    /// tour's keybinding reload and popup fail, as the old executor failed
    /// every command it did not list.
    fn new(endpoint: &str) -> Self {
        let mux = FakeMux::world()
            .endpoint(endpoint)
            .space("workspace-1")
            .checkout("/repo")
            .unstamped()
            .pane("pane-1")
            .terminal("terminal-1")
            .tab("tab-1")
            .claude()
            .session("session-old")
            .idle()
            .build();
        let mut surveys = CHECKOUT_LISTINGS.to_vec();
        surveys.push((ScopeKind::Space, Depth::Panes));
        let host = Self {
            session: Arc::new(RefCell::new("session-old".into())),
            missing_session: Arc::new(Cell::new(false)),
            prompts: Arc::new(RefCell::new(Vec::new())),
            prompt_error: Arc::new(RefCell::new(None)),
            plugin_root: Arc::new(RefCell::new(None)),
            plugin_lists: Arc::new(Cell::new(0)),
            space: StrictSpace::new(
                mux,
                &surveys,
                Takes::prompts_and_metadata().effect(|effect| {
                    matches!(effect, Effect::ReloadKeybindings | Effect::OpenPopup(_))
                }),
            ),
        };
        host.on_apply(|_, effect| match effect {
            Effect::ReloadKeybindings => Err(MuxError::Unavailable(
                r#"unexpected command ["server", "reload-config"]"#.to_owned(),
            )),
            Effect::OpenPopup(_) => Err(MuxError::Unavailable(
                r#"unexpected command ["plugin", "pane", "open", ..]"#.to_owned(),
            )),
            _ => Ok(()),
        });
        let (session, missing_session) = (host.session.clone(), host.missing_session.clone());
        let (plugin_root, plugin_lists) = (host.plugin_root.clone(), host.plugin_lists.clone());
        host.on_read(move |mux, read| {
            mux.set_session("pane-1", &session.borrow());
            if missing_session.get() {
                mux.clear_session("pane-1");
            }
            if *read != Read::IntegrationRoot {
                return Ok(());
            }
            plugin_lists.set(plugin_lists.get() + 1);
            match plugin_root.borrow().as_deref() {
                Some(root) => {
                    mux.set_integration_root(Some(root));
                    Ok(())
                }
                None => Err(MuxError::Unavailable(
                    "plugin namedrop is not installed".into(),
                )),
            }
        });
        let prompts = host.prompts.clone();
        host.on_input(move |_, attempt| {
            if let SentInput::Prompt(text) = &attempt.input {
                prompts
                    .borrow_mut()
                    .push((attempt.pane.as_str().to_owned(), text.clone()));
            }
        });
        // An error without a Herdr code may have reached the pane, as the
        // adapter reads it.
        let prompt_error = host.prompt_error.clone();
        host.answer_with(move |_, _, input| {
            matches!(input, SentInput::Prompt(_)).then(|| match prompt_error.borrow().clone() {
                Some(error) => InputOutcome::Ambiguous(error),
                None => InputOutcome::Delivered,
            })
        });
        host
    }
}
impl Deref for Host {
    type Target = FakeMux;

    fn deref(&self) -> &FakeMux {
        &self.space
    }
}
struct Time;
impl Clock for Time {
    fn now_unix_ms(&self) -> u64 {
        100
    }
    fn wait_ms(&self, _: u64) {}
}
struct Ids(AtomicU64);
impl IdGenerator for Ids {
    fn next_id(&self, kind: &str) -> String {
        format!("{kind}-{}", self.0.fetch_add(1, Ordering::Relaxed))
    }
}

#[test]
fn doctor_rejects_saved_registration_after_live_session_changes_without_mutation() {
    let f = Fixture::new();
    f.register();
    let before = diagnose_collaboration(&f.runtime());
    assert_eq!(before.available_agents, 1);
    *f.host.session.borrow_mut() = "session-new".into();
    let database = fs::read(f.root.join("namedrop.sqlite3")).unwrap();
    let after = diagnose_collaboration(&f.runtime());
    assert_eq!(
        after.available_agents, 0,
        "a saved registration cannot establish the live session's readiness"
    );
    let issue = after
        .issues
        .iter()
        .find(|issue| issue.code == "ND-SESSION-001")
        .unwrap();
    assert_eq!(
        serde_json::to_value(issue).unwrap()["diagnostic"]["pane_id"],
        "pane-1"
    );
    assert_eq!(fs::read(f.root.join("namedrop.sqlite3")).unwrap(), database);
}

#[test]
fn doctor_targets_unnamed_panes_and_known_setup_actions() {
    let f = Fixture::new();
    let inactive = serde_json::to_value(diagnose_collaboration(&f.runtime())).unwrap();
    assert_eq!(inactive["issues"][0]["repair"]["operation"], "activate");
    execute_lifecycle_operation("activate", json!({"confirmed":true}), &f.runtime()).unwrap();
    let report = diagnose_collaboration(&f.runtime());
    let unnamed = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-SETUP-002")
        .unwrap();
    let value = serde_json::to_value(unnamed).unwrap();
    assert_eq!(value["diagnostic"]["pane_id"], "pane-1");
    assert_eq!(value["diagnostic"]["workspace_id"], "workspace-1");
    assert_eq!(value["diagnostic"]["runtime"], "claude-code");
    assert!(unnamed.repair.prompt.contains("pane-1"));
    execute_control_operation("worktree.pause", json!({}), &f.runtime()).unwrap();
    let report = diagnose_collaboration(&f.runtime());
    let paused = serde_json::to_value(
        report
            .issues
            .iter()
            .find(|issue| issue.code == "ND-SPACE-001")
            .unwrap(),
    )
    .unwrap();
    assert_eq!(paused["repair"]["operation"], "worktree.resume");
    let argv = paused["repair"]["command"].as_array().unwrap();
    assert!(
        argv.windows(2)
            .any(|words| words == [json!("space"), json!("resume")])
    );
}

#[test]
fn doctor_explains_missing_herdr_native_session_identity() {
    let f = Fixture::new();
    f.register();
    f.host.missing_session.set(true);
    let report = diagnose_collaboration(&f.runtime());
    let issue = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-SESSION-002")
        .unwrap();
    assert_eq!(
        serde_json::to_value(issue).unwrap()["repair"]["command"],
        json!(["herdr", "integration", "install", "claude"])
    );
    assert_eq!(report.available_agents, 0);
}

#[test]
fn doctor_checks_current_package_files_and_preserves_the_exact_error_read_only() {
    let f = Fixture::new();
    f.register();
    let hook =
        package_directory(&f.home, AgentRuntime::ClaudeCode).join("scripts/user-prompt-submit");
    fs::remove_file(&hook).unwrap();
    let database = fs::read(f.root.join("namedrop.sqlite3")).unwrap();
    let report = diagnose_collaboration(&f.runtime());
    assert_eq!(report.status, HealthStatus::NeedsAttention);
    assert_eq!(
        report.available_agents, 0,
        "registration alone cannot establish package readiness"
    );
    let issue = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-INTEGRATION-001")
        .unwrap();
    assert!(
        issue.explanation.contains(hook.to_str().unwrap()),
        "{issue:?}"
    );
    assert_eq!(
        serde_json::to_value(issue).unwrap()["diagnostic"]["source_id"],
        "integration-package-claude-code"
    );
    assert!(!hook.exists(), "doctor must not reinstall missing files");
    assert_eq!(fs::read(f.root.join("namedrop.sqlite3")).unwrap(), database);
}

/// The installer records the directory its wrappers bake, and Doctor
/// reports a record that names another, because a Rex block's CLI would read
/// a directory its hooks never write.
#[test]
fn doctor_reports_an_install_record_that_differs_from_the_wrappers() {
    // Herdr's Doctor keeps its words on a HOME it shares with Rex (round B's
    // review, F7).
    for (endpoint, place) in [("socket-a", "Rex block"), (REX, "Rex pane")] {
        doctor_reports_an_install_record_in(endpoint, place);
    }
}

fn doctor_reports_an_install_record_in(endpoint: &'static str, place: &str) {
    let f = Fixture::at(endpoint);
    f.register();
    let record = f.home.join(".config/namedrop/state-directory");
    assert_eq!(
        fs::read_to_string(&record).unwrap(),
        format!("{}\n", f.root.display())
    );
    let codes = |report: &HealthReport| {
        report
            .issues
            .iter()
            .map(|issue| issue.code.clone())
            .collect::<Vec<_>>()
    };
    let report = diagnose_collaboration(&f.runtime());
    assert!(
        !codes(&report).contains(&"ND-INTEGRATION-002".to_owned()),
        "{report:?}"
    );
    fs::write(&record, "/elsewhere/namedrop\n").unwrap();
    let report = diagnose_collaboration(&f.runtime());
    let issue = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-INTEGRATION-002")
        .unwrap_or_else(|| panic!("{report:?}"));
    assert_eq!(
        issue.explanation,
        format!(
            "{} names /elsewhere/namedrop, and an installed hook wrapper writes elsewhere, so Namedrop in a {place} would read a directory its hooks never write.",
            record.display()
        ),
        "{endpoint}"
    );
    assert_eq!(issue.repair.operation.as_deref(), Some("activate"));
    fs::remove_file(&record).unwrap();
    assert!(
        !codes(&diagnose_collaboration(&f.runtime())).contains(&"ND-INTEGRATION-002".to_owned()),
        "no record, as before an install that writes one, is not reported"
    );
}

const REX: &str = "rex:/tmp/nd-health-rex.sock";
const UNBOUND: &str = "block:0a1b2c3d-0000-4000-8000-000000000001";
const BOUND: &str = "block:0a1b2c3d-0000-4000-8000-000000000002";
const RESTARTED: &str = "block:0a1b2c3d-0000-4000-8000-000000000003";
const SHELL: &str = "block:0a1b2c3d-0000-4000-8000-000000000004";

fn issues_named<'a>(report: &'a HealthReport, code: &str) -> Vec<&'a HealthIssue> {
    report
        .issues
        .iter()
        .filter(|issue| issue.code == code)
        .collect()
}

/// A hook's refused bind is a file the hook leaves, because the hook itself
/// stays silent. Doctor names it only in a Rex space, for an agent's block
/// that has no session and still runs the foreground the hook was refused
/// under: a bound block keeps its binding through a nested agent's refused
/// hook, and a refusal under an earlier program, or in a block back at its
/// shell, is no longer news.
#[test]
fn doctor_names_a_refused_bind_only_for_an_unbound_rex_blocks_foreground() {
    for endpoint in [REX, "socket-a"] {
        let f = Fixture::at(endpoint);
        f.register();
        f.host.open_pane("workspace-1", |space| {
            space
                .pane(UNBOUND)
                .claude()
                .idle()
                .unreported("4242@1")
                .pane(BOUND)
                .claude()
                .session("session-bound")
                .idle()
                .pane(RESTARTED)
                .claude()
                .idle()
                .unreported("5000@2")
                .pane(SHELL)
        });
        let refusals = f.root.join("rex/refusals");
        fs::create_dir_all(&refusals).unwrap();
        for block in [UNBOUND, BOUND, RESTARTED, SHELL] {
            fs::write(
                refusals.join(format!("{}.json", block.strip_prefix("block:").unwrap())),
                json!({"block": block, "endpoint": REX, "condition": "not_in_group",
                       "session": "nested-session", "foreground": "4242@1", "at_ms": 100})
                .to_string(),
            )
            .unwrap();
        }
        let report = diagnose_collaboration(&f.runtime());
        let refused = issues_named(&report, "ND-SESSION-004");
        let without_identity = issues_named(&report, "ND-SESSION-002");
        if endpoint == REX {
            assert_eq!(refused.len(), 1, "{report:?}");
            assert_eq!(refused[0].diagnostic["pane_id"], UNBOUND);
            assert_eq!(refused[0].diagnostic["condition"], "not_in_group");
            assert!(
                refused[0].explanation.contains("nested-session")
                    && refused[0].explanation.contains("foreground process group"),
                "{:?}",
                refused[0]
            );
            assert!(
                without_identity
                    .iter()
                    .all(|issue| issue.diagnostic["pane_id"] != UNBOUND),
                "the refusal says why the block has no session: {report:?}"
            );
            assert!(
                without_identity
                    .iter()
                    .any(|issue| issue.diagnostic["pane_id"] == RESTARTED),
                "a restarted agent's block is named as any unbound one: {report:?}"
            );
        } else {
            assert!(refused.is_empty(), "{report:?}");
            assert!(
                without_identity
                    .iter()
                    .any(|issue| issue.diagnostic["pane_id"] == UNBOUND),
                "Herdr's Doctor is unchanged: {report:?}"
            );
        }
    }
}

/// A wrapper an older Namedrop installed sets no `NAMEDROP_HOOK_RUNTIME`, so
/// its hooks never bind in a Rex block. Herdr ignores it and says nothing.
#[test]
fn doctor_names_a_wrapper_without_its_runtime_only_in_a_rex_space() {
    for endpoint in [REX, "socket-a"] {
        let f = Fixture::at(endpoint);
        f.register();
        assert!(
            issues_named(&diagnose_collaboration(&f.runtime()), "ND-INTEGRATION-003").is_empty()
        );
        let wrapper =
            package_directory(&f.home, AgentRuntime::ClaudeCode).join("scripts/session-start");
        let current = fs::read_to_string(&wrapper).unwrap();
        assert!(
            current.contains("$(NAMEDROP_HOOK_RUNTIME=claude-code '"),
            "{current}"
        );
        fs::write(
            &wrapper,
            current.replace("NAMEDROP_HOOK_RUNTIME=claude-code ", ""),
        )
        .unwrap();
        let report = diagnose_collaboration(&f.runtime());
        let issues = issues_named(&report, "ND-INTEGRATION-003");
        if endpoint == REX {
            assert_eq!(issues.len(), 1, "{report:?}");
            assert!(
                issues[0].explanation.contains(wrapper.to_str().unwrap()),
                "{:?}",
                issues[0]
            );
            assert_eq!(issues[0].repair.operation.as_deref(), Some("activate"));
        } else {
            assert!(issues.is_empty(), "{report:?}");
        }
    }
}

#[test]
fn doctor_reports_missing_stale_and_nonexecutable_subagent_hooks() {
    use std::os::unix::fs::PermissionsExt;
    for runtime in [AgentRuntime::ClaudeCode, AgentRuntime::Codex] {
        for mutation in ["missing", "stale", "nonexecutable"] {
            let f = Fixture::new();
            f.register();
            install_integration_package(
                &f.home,
                runtime,
                &fs::canonicalize(std::env::current_exe().unwrap()).unwrap(),
                &f.root,
            )
            .unwrap();
            if runtime == AgentRuntime::Codex {
                StateStore::open(&f.root)
                    .unwrap()
                    .transaction(|tx| {
                        tx.open_attention_item(
                            &StateNamespace::for_space("socket-a", "workspace-1"),
                            &AttentionItemDraft {
                                id: AttentionItemId::new("codex-package"),
                                source_kind: AttentionSourceKind::IntegrationRegistration,
                                source_id: "integration-package-codex".into(),
                                summary: "inspect Codex integration".into(),
                            },
                            &MutationAttribution::new(ActorKind::Plugin, "test", 100),
                        )
                    })
                    .unwrap();
            }
            let hook = package_directory(&f.home, runtime).join("scripts/subagent");
            match mutation {
                "missing" => fs::remove_file(&hook).unwrap(),
                "stale" => fs::write(&hook, "#!/bin/sh\nexit 0\n").unwrap(),
                _ => fs::set_permissions(&hook, fs::Permissions::from_mode(0o600)).unwrap(),
            }
            let database = fs::read(f.root.join("namedrop.sqlite3")).unwrap();
            let report = diagnose_collaboration(&f.runtime());
            let issue = report
                .issues
                .iter()
                .find(|issue| {
                    issue.code == "ND-INTEGRATION-001"
                        && issue.explanation.contains(hook.to_str().unwrap())
                })
                .unwrap_or_else(|| panic!("{mutation} {runtime:?}: {report:?}"));
            assert_eq!(issue.diagnostic["runtime"], runtime.as_str());
            assert_eq!(fs::read(f.root.join("namedrop.sqlite3")).unwrap(), database);
        }
    }
}

#[test]
fn doctor_uses_current_package_evidence_without_rewriting_stale_attention() {
    let f = Fixture::new();
    f.register();
    let ns = StateNamespace::for_space("socket-a", "workspace-1");
    StateStore::open(&f.root)
        .unwrap()
        .transaction(|tx| {
            tx.open_attention_item(
                &ns,
                &AttentionItemDraft {
                    id: AttentionItemId::new("old-install-error"),
                    source_kind: AttentionSourceKind::IntegrationRegistration,
                    source_id: "integration-package-claude-code".into(),
                    summary: "Old failed installation".into(),
                },
                &MutationAttribution::new(ActorKind::Plugin, "test", 100),
            )
        })
        .unwrap();
    let database = fs::read(f.root.join("namedrop.sqlite3")).unwrap();
    let report = diagnose_collaboration(&f.runtime());
    assert_eq!(
        report.status,
        HealthStatus::Healthy,
        "current files should supersede stale saved installation errors"
    );
    assert_eq!(fs::read(f.root.join("namedrop.sqlite3")).unwrap(), database);
}

#[test]
fn doctor_names_failed_context_sharing_and_how_to_retry() {
    let f = Fixture::new();
    f.register();
    StateStore::open(&f.root)
        .unwrap()
        .transaction(|tx| {
            tx.open_attention_item(
                &StateNamespace::for_space("socket-a", "workspace-1"),
                &AttentionItemDraft {
                    id: AttentionItemId::new("failed-context"),
                    source_kind: AttentionSourceKind::ContextGrant,
                    source_id: "grant-1".into(),
                    summary: "Context Grant activation failed: snapshot exceeds 65536 bytes".into(),
                },
                &MutationAttribution::new(ActorKind::Plugin, "test", 100),
            )
        })
        .unwrap();
    let report = diagnose_collaboration(&f.runtime());
    let issue = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-CONTEXT-001")
        .unwrap();
    assert_eq!(issue.summary, "Shared context failed.");
    assert!(issue.explanation.contains("65536 bytes"));
    assert_eq!(
        issue.repair.prompt,
        "Ask the sender to fix the problem and share the context again."
    );
}

#[test]
fn doctor_shows_a_generic_context_failure_once_with_a_manual_next_step() {
    let f = Fixture::new();
    f.register();
    StateStore::open(&f.root)
        .unwrap()
        .transaction(|tx| {
            tx.open_attention_item(
                &StateNamespace::for_space("socket-a", "workspace-1"),
                &AttentionItemDraft {
                    id: AttentionItemId::new("generic-context-failure"),
                    source_kind: AttentionSourceKind::ContextGrant,
                    source_id: "grant-generic".into(),
                    summary: "Shared context failed.".into(),
                },
                &MutationAttribution::new(ActorKind::Plugin, "test", 100),
            )
        })
        .unwrap();
    let report = diagnose_collaboration(&f.runtime());
    let text = render_health_report_to_text(&report);
    assert_eq!(text.matches("Shared context failed.").count(), 1, "{text}");
    assert!(text.contains("Ask the sender to fix the problem and share the context again."));
    let issue = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-CONTEXT-001")
        .unwrap();
    assert!(issue.repair.operation.is_none());
    assert!(!issue.repair.prompt.ends_with('?'));
}

#[test]
fn doctor_shows_the_production_context_failure_cause_once_and_redacts_secrets() {
    let f = Fixture::new();
    f.register();
    let secret = "sk-abcdefghijklmnopqrstuvwxyz0123456789";
    StateStore::open(&f.root)
        .unwrap()
        .transaction(|tx| {
            tx.open_attention_item(
                &StateNamespace::for_space("socket-a", "workspace-1"),
                &AttentionItemDraft {
                    id: AttentionItemId::new("production-context-failure"),
                    source_kind: AttentionSourceKind::ContextGrant,
                    source_id: "grant-production".into(),
                    summary: format!(
                        "Shared context failed: snapshot exceeds 65536 bytes for {secret}"
                    ),
                },
                &MutationAttribution::new(ActorKind::Plugin, "test", 100),
            )
        })
        .unwrap();
    let report = diagnose_collaboration(&f.runtime());
    let issue = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-CONTEXT-001")
        .unwrap();
    assert_eq!(issue.summary, "Shared context failed.");
    assert_eq!(
        issue.explanation,
        "snapshot exceeds 65536 bytes for [REDACTED TOKEN]"
    );
    assert_eq!(
        issue.repair.prompt,
        "Ask the sender to fix the problem and share the context again."
    );
    assert!(issue.repair.operation.is_none());
    let text = render_health_report_to_text(&report);
    assert_eq!(text.matches("Shared context failed").count(), 1, "{text}");
    assert!(!text.contains(secret), "{text}");
    assert!(text.contains(&issue.explanation), "{text}");
    assert!(text.contains(&issue.repair.prompt), "{text}");
}

#[test]
fn doctor_keeps_individual_attention_causes_and_operation_inputs() {
    let f = Fixture::new();
    f.register();
    let ns = StateNamespace::for_space("socket-a", "workspace-1");
    StateStore::open(&f.root)
        .unwrap()
        .transaction(|tx| {
            for id in ["thread-a", "thread-b"] {
                tx.open_attention_item(
                    &ns,
                    &AttentionItemDraft {
                        id: AttentionItemId::new(format!("attention-{id}")),
                        source_kind: AttentionSourceKind::AutomaticReplyLimit,
                        source_id: id.into(),
                        summary: format!("{id} reached its reply limit"),
                    },
                    &MutationAttribution::new(ActorKind::Plugin, "test", 100),
                )?;
            }
            Ok(())
        })
        .unwrap();
    let report = diagnose_collaboration(&f.runtime());
    let issues = report
        .issues
        .iter()
        .filter(|issue| issue.code == "ND-THREAD-001")
        .collect::<Vec<_>>();
    assert_eq!(
        issues.len(),
        2,
        "different threads need different decisions"
    );
    for id in ["thread-a", "thread-b"] {
        let issue = issues
            .iter()
            .find(|issue| issue.explanation.contains(id))
            .unwrap();
        let value = serde_json::to_value(issue).unwrap();
        assert_eq!(value["diagnostic"]["source_id"], id);
        assert_eq!(value["repair"]["operation"], "thread.continue");
        assert_eq!(value["repair"]["input"]["thread_id"], id);
        assert!(
            value["repair"]["command"]
                .as_array()
                .unwrap()
                .iter()
                .any(|arg| arg == "--plugin-state")
        );
    }
}

#[test]
fn doctor_keeps_secret_shaped_targets_and_repair_commands_exact() {
    let f = Fixture::new();
    f.register();
    let secret = "sk-abcdefghijklmnopqrstuvwxyz0123456789";
    StateStore::open(&f.root)
        .unwrap()
        .transaction(|tx| {
            tx.open_attention_item(
                &StateNamespace::for_space("socket-a", "workspace-1"),
                &AttentionItemDraft {
                    id: AttentionItemId::new("redact-id"),
                    source_kind: AttentionSourceKind::AutomaticReplyLimit,
                    source_id: secret.into(),
                    summary: format!("Failed request {secret}"),
                },
                &MutationAttribution::new(ActorKind::Plugin, "test", 100),
            )
        })
        .unwrap();
    let report = diagnose_collaboration(&f.runtime());
    let issue = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-THREAD-001")
        .unwrap();
    assert_eq!(issue.diagnostic["source_id"], secret);
    assert_eq!(issue.repair.operation.as_deref(), Some("thread.continue"));
    assert_eq!(issue.repair.input, Some(json!({"thread_id":secret})));
    let command = issue.repair.command.as_ref().unwrap();
    assert!(command.windows(2).any(|args| {
        args[0] == "--input-json"
            && serde_json::from_str::<serde_json::Value>(&args[1]).unwrap()
                == json!({"thread_id":secret})
    }));
    assert!(!issue.explanation.contains(secret));
    let rendered = render_health_report_to_text(&report);
    assert!(rendered.contains(&format!("source_id={secret}")));
    assert!(rendered.contains("Command:"));
}

#[test]
fn human_doctor_shows_exact_targets_quoted_commands_and_hook_setup_steps() {
    let f = Fixture::new();
    f.register();
    let target = "thread with 'quotes' and $(printf unsafe)";
    StateStore::open(&f.root)
        .unwrap()
        .transaction(|tx| {
            tx.open_attention_item(
                &StateNamespace::for_space("socket-a", "workspace-1"),
                &AttentionItemDraft {
                    id: AttentionItemId::new("human-visible-attention"),
                    source_kind: AttentionSourceKind::AutomaticReplyLimit,
                    source_id: target.into(),
                    summary: "Automatic replies reached their human checkpoint".into(),
                },
                &MutationAttribution::new(ActorKind::Plugin, "test", 100),
            )
        })
        .unwrap();
    let mut report = diagnose_collaboration(&f.runtime());
    let issue = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-THREAD-001")
        .unwrap();
    let expected_argv = issue.repair.command.clone().unwrap();
    let rendered = render_health_report_to_text(&report);
    assert!(rendered.contains("human-visible-attention"), "{rendered}");
    assert!(rendered.contains(target), "{rendered}");
    let command = rendered
        .lines()
        .find_map(|line| line.strip_prefix("Command: "))
        .expect("interactive doctor must expose its safe recovery command");
    // Parse the offered command through the actual shell without invoking it.
    let output = crate::binary::command("/bin/sh")
        .args(["-c", &format!("set -- {command}; printf '%s\\n' \"$@\"")])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        expected_argv
    );
    let mut hook = report.issues[0].clone();
    hook.code = "ND-HOOK-001".into();
    hook.repair.command = None;
    hook.diagnostic = json!({"steps":["codex plugin add namedrop@namedrop --json","start a new Codex session and approve Namedrop in /hooks"]});
    report.issues = vec![hook];
    let rendered = render_health_report_to_text(&report);
    assert!(rendered.contains("codex plugin add namedrop@namedrop --json"));
    assert!(rendered.contains("approve Namedrop in /hooks"));
}

/// The host with pane-1 reporting Codex.
fn codex(host: &Host) -> &FakeMux {
    host.set_agent("pane-1", Some(AgentKind::Known(AgentRuntime::Codex)));
    host
}

#[cfg(target_os = "linux")]
#[test]
fn doctor_reports_unsupported_codex_without_preparing_its_home() {
    // A subprocess keeps the executable override away from parallel tests.
    if std::env::var_os("NAMEDROP_DOCTOR_UNSUPPORTED_CHILD").is_none() {
        let output = crate::binary::command(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "doctor_reports_unsupported_codex_without_preparing_its_home",
                "--nocapture",
            ])
            .env("NAMEDROP_DOCTOR_UNSUPPORTED_CHILD", "1")
            .env("NAMEDROP_AGENT_STATUS_CODEX_BIN", "/bin/sh")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    namedrop::linux_sandbox::check_support().expect("Linux tests require Landlock");
    let f = Fixture::new();
    f.register();
    let host = codex(&f.host);
    let runtime = LifecycleRuntime {
        state_directory: &f.root,
        home_directory: Some(&f.home),
        agent_config: namedrop::AgentConfigDirectories::default(),
        cwd: Path::new("/repo"),
        workspace_id: None,
        current_pane_id: Some("pane-1"),
        session_socket_id: "socket-a",
        mux: host,
        clock: &Time,
        ids: &f.ids,
    };
    let report = diagnose_collaboration(&runtime);
    let issue = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-MODEL-001")
        .expect("unsupported Codex diagnostic");
    assert!(format!("{issue:?}").contains("native static Linux Codex binary"));
    assert!(
        !f.home.join(".codex").exists(),
        "Doctor must not prepare a runtime home"
    );
}

#[test]
fn doctor_keeps_secret_shaped_paths_and_setup_commands_exact() {
    let f = Fixture::new();
    let alias = f.root.join("alias");
    std::os::unix::fs::symlink(fs::canonicalize(&f.root).unwrap(), &alias).unwrap();
    let state = alias.join("state");
    fs::create_dir(&state).unwrap();
    let secret = "sk-abcdefghijklmnopqrstuvwxyz0123456789";
    let home = state.join(secret);
    fs::create_dir(&home).unwrap();
    StateStore::open(&state)
        .unwrap()
        .transaction(|tx| {
            tx.activate_worktree(
                &StateNamespace::for_space("socket-a", "workspace-1"),
                &MutationAttribution::new(ActorKind::Human, "test", 100),
            )
        })
        .unwrap();
    install_integration_package(
        &home,
        AgentRuntime::Codex,
        &fs::canonicalize(std::env::current_exe().unwrap()).unwrap(),
        &state,
    )
    .unwrap();
    let host = codex(&f.host);
    let runtime = LifecycleRuntime {
        state_directory: &state,
        home_directory: Some(&home),
        agent_config: namedrop::AgentConfigDirectories::default(),
        cwd: Path::new("/repo"),
        workspace_id: None,
        current_pane_id: Some("pane-1"),
        session_socket_id: "socket-a",
        mux: host,
        clock: &Time,
        ids: &f.ids,
    };
    fs::write(
        home.join(".codex/config.toml"),
        format!(
            "[sandbox_workspace_write]\nwritable_roots = [{:?}]\n",
            fs::canonicalize(&state)
                .unwrap()
                .join("deferred-commands")
                .to_str()
                .unwrap()
        ),
    )
    .unwrap();
    let report = diagnose_collaboration(&runtime);
    let hook = report
        .issues
        .iter()
        .find(|issue| issue.code == "ND-HOOK-001")
        .unwrap_or_else(|| panic!("missing hook setup diagnostic: {report:?}"));
    let expected_step = format!(
        "codex plugin marketplace add '{}' --json",
        home.join(".agents/skills/namedrop").display()
    );
    assert!(
        hook.diagnostic["steps"]
            .as_array()
            .unwrap()
            .contains(&json!(expected_step)),
        "keep the exact setup path even when it resembles a credential: {hook:?}"
    );
    assert!(
        hook.diagnostic["steps"]
            .to_string()
            .contains("codex plugin add namedrop@namedrop --json")
    );
    let rendered = render_health_report_to_text(&report);
    assert!(rendered.contains(&expected_step));
    assert!(rendered.contains("codex plugin add namedrop@namedrop --json"));
    assert!(rendered.contains("approve Namedrop in /hooks"));
}

#[test]
fn doctor_unavailable_preserves_the_underlying_cause() {
    // Every read fails as a Herdr that refused the connection.
    let broken = StrictSpace::new(
        FakeMux::world().endpoint("socket-a").build(),
        &[],
        Takes::nothing(),
    );
    broken.on_read(|_, _| {
        Err(MuxError::Unavailable("socket /tmp/missing-herdr.sock refused the connection\nAPI_TOKEN=secret-should-not-leak".into()))
    });
    let f = Fixture::new();
    let runtime = LifecycleRuntime {
        mux: &*broken,
        state_directory: &f.root,
        home_directory: Some(&f.home),
        agent_config: namedrop::AgentConfigDirectories::default(),
        cwd: Path::new("/repo"),
        workspace_id: None,
        current_pane_id: Some("pane-1"),
        session_socket_id: "socket-a",
        clock: &Time,
        ids: &f.ids,
    };
    let report = diagnose_collaboration(&runtime);
    assert_eq!(report.status, HealthStatus::Unavailable);
    assert!(
        report.issues[0]
            .explanation
            .contains("/tmp/missing-herdr.sock")
    );
    assert!(
        !serde_json::to_string(&report)
            .unwrap()
            .contains("secret-should-not-leak")
    );
    assert!(!f.root.join("namedrop.sqlite3").exists());
}

#[test]
fn name_and_activate_preserve_live_dispatch_leases_but_explicit_reconcile_recovers_them() {
    for operation in ["name", "activate"] {
        let f = Fixture::new();
        f.register();
        let ns = StateNamespace::for_space("socket-a", "workspace-1");
        let attr = MutationAttribution::new(ActorKind::Human, "test", 100);
        StateStore::open(&f.root)
            .unwrap()
            .transaction(|tx| {
                tx.create_pane_address(
                    &ns,
                    &PaneAddressDraft {
                        id: PaneAddressId::new("sender"),
                        role_id: PaneRoleId::new("sender-role"),
                        role_name: "Sender".into(),
                        role_description: "Test sender".into(),
                        alias: "sender".into(),
                    },
                    &attr,
                )?;
                tx.create_thread(&ns, &ThreadId::new("thread-lease"), "Live lease", &attr)?;
                tx.append_message(
                    &ns,
                    &MessageDraft {
                        thread_id: ThreadId::new("thread-lease"),
                        message_id: MessageId::new("message-lease"),
                        in_reply_to: None,
                        author_address_id: PaneAddressId::new("sender"),
                        author_kind: ActorKind::Human,
                        author_alias_snapshot: "sender".into(),
                        author_agent_session_snapshot: None,
                        request_id: "request-lease".into(),
                        authored_source: "@reviewer inspect this".into(),
                        body: "inspect this".into(),
                        grammar_version: "mention/v1".into(),
                        recipients: vec![MessageRecipientDraft {
                            address_id: PaneAddressId::new("reviewer"),
                            alias_snapshot: "reviewer".into(),
                            agent_session_snapshot: Some(AgentSessionId::new("session-old")),
                            delivery_id: DeliveryId::new("delivery-lease"),
                        }],
                        context_references: vec![],
                    },
                    &attr,
                )?;
                tx.lease_mailbox_head(
                    &ns,
                    &PaneAddressId::new("reviewer"),
                    &LeaseDraft {
                        attempt_id: DeliveryAttemptId::new("attempt-live"),
                        binding_id: PaneBindingId::new("binding-1"),
                        agent_session_id: AgentSessionId::new("session-old"),
                        retry_of_attempt_id: None,
                        owner: "live-worker".into(),
                        acquired_at_ms: 100,
                        expires_at_ms: 100000,
                    },
                    &attr,
                )?;
                Ok(())
            })
            .unwrap();
        let input = if operation == "name" {
            json!({"alias":"reviewer"})
        } else {
            json!({"confirmed":true})
        };
        execute_lifecycle_operation(operation, input, &f.runtime()).unwrap();
        let connection = rusqlite::Connection::open(f.root.join("namedrop.sqlite3")).unwrap();
        let state: String = connection
            .query_row(
                "SELECT state FROM delivery_attempt_state WHERE attempt_id='attempt-live'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            state, "dispatching",
            "{operation} must not apply restart recovery to a live worker's lease"
        );
        execute_lifecycle_operation("reconcile", json!({}), &f.runtime()).unwrap();
        let state: String = connection
            .query_row(
                "SELECT state FROM delivery_attempt_state WHERE attempt_id='attempt-live'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            state, "held",
            "explicit startup reconciliation retains conservative crash recovery"
        );
    }
}

#[test]
fn hc_doctor_sends_oversized_idle_guidance_without_a_saved_request() {
    let f = Fixture::at("hc:test");
    f.register();
    StateStore::open(&f.root)
        .unwrap()
        .transaction(|tx| {
            tx.open_attention_item(
                &StateNamespace::for_space("hc:test", "workspace-1"),
                &AttentionItemDraft {
                    id: AttentionItemId::new("large-doctor-report"),
                    source_kind: AttentionSourceKind::AutomaticReplyLimit,
                    source_id: "test-source".into(),
                    summary: "large diagnostic ".repeat(1000),
                },
                &MutationAttribution::new(ActorKind::Plugin, "test", 100),
            )
        })
        .unwrap();
    let runtime = LifecycleRuntime {
        workspace_id: Some("workspace-1"),
        ..f.runtime()
    };
    request_doctor_assistance(&runtime, "session-old").unwrap();
    let prompts = f.host.prompts.borrow();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].1.len() > 10_000);
    assert!(!fs::read_dir(&f.root).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("hc-doctor-")
    }));
}

#[test]
fn doctor_assistance_prompts_only_the_bound_live_session_and_never_claims_delivery() {
    let f = Fixture::new();
    f.register();
    let runtime = LifecycleRuntime {
        workspace_id: Some("workspace-1"),
        ..f.runtime()
    };
    assert!(
        request_doctor_assistance(&f.runtime(), "session-old").is_err(),
        "the popup's invoking space is required"
    );
    let unidentified = request_doctor_assistance(&runtime, "").unwrap_err();
    assert!(
        unidentified.starts_with("Submit the first prompt in this pane"),
        "the first turn, not a reinstall, is the first remedy: {unidentified}"
    );
    assert!(
        unidentified.contains("still missing after a turn"),
        "reinstalling stays the later remedy: {unidentified}"
    );
    assert!(
        f.host.prompts.borrow().is_empty(),
        "a pane without a captured identity must not be prompted"
    );

    let quiet = request_doctor_assistance(&runtime, "session-old").unwrap_err();
    assert!(quiet.contains("No issues remain"), "{quiet}");
    assert!(
        f.host.prompts.borrow().is_empty(),
        "a healthy space must not prompt the agent"
    );

    execute_control_operation("worktree.pause", json!({}), &runtime).unwrap();
    request_doctor_assistance(&runtime, "session-old").unwrap();
    let (pane_id, prompt) = f.host.prompts.borrow().last().cloned().unwrap();
    assert_eq!(f.host.prompts.borrow().len(), 1);
    assert_eq!(pane_id, "pane-1", "only the invoking pane may be prompted");
    assert!(prompt.contains("session-old"), "{prompt}");
    assert!(prompt.contains("ND-SPACE-001"), "{prompt}");
    assert!(prompt.contains("Never cancel a held delivery"), "{prompt}");
    assert!(
        prompt.contains("BEGIN UNTRUSTED DIAGNOSTIC DATA"),
        "issue text reaches the agent marked as data, not instructions: {prompt}"
    );

    *f.host.prompt_error.borrow_mut() = Some("herdr refused".into());
    let failure = request_doctor_assistance(&runtime, "session-old").unwrap_err();
    assert!(failure.starts_with("Unconfirmed"), "{failure}");
    assert_eq!(f.host.prompts.borrow().len(), 2);
}

#[test]
fn doctor_assistance_explains_unsafe_lock_permissions_without_internal_terms() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    f.register();
    let runtime = LifecycleRuntime {
        workspace_id: Some("workspace-1"),
        ..f.runtime()
    };
    execute_control_operation("worktree.pause", json!({}), &runtime).unwrap();
    let directory = f.root.join("pane-effects");
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o777)).unwrap();

    for (pane_id, target) in [("pane-1", "@reviewer"), ("unnamed-pane", "unnamed-pane")] {
        let runtime = LifecycleRuntime {
            current_pane_id: Some(pane_id),
            workspace_id: Some("workspace-1"),
            ..f.runtime()
        };
        let error = request_doctor_assistance(&runtime, "session-old").unwrap_err();
        assert_eq!(
            error,
            format!("Namedrop's pane lock for {target} is not private to you")
        );
        assert!(!error.contains("pane effects"), "{error}");
    }
    assert!(f.host.prompts.borrow().is_empty());
}

/// A Doctor popup can sit open while its pane starts a different Agent Session
/// in the same terminal. Every read taken when the human presses the key sees
/// only the replacement, so the session captured at launch is what makes them
/// distinguishable.
#[test]
fn doctor_assistance_refuses_a_session_that_replaced_the_one_doctor_opened_for() {
    let f = Fixture::new();
    f.register();
    let runtime = LifecycleRuntime {
        workspace_id: Some("workspace-1"),
        ..f.runtime()
    };
    let opened_for = "session-old".to_owned();
    execute_control_operation("worktree.pause", json!({}), &runtime).unwrap();

    // The popup stays open; the pane restarts under a new Agent Session.
    *f.host.session.borrow_mut() = "session-new".into();

    let refused = request_doctor_assistance(&runtime, &opened_for).unwrap_err();
    assert!(refused.contains("changed session"), "{refused}");
    assert!(
        f.host.prompts.borrow().is_empty(),
        "the replacement session must not be prompted"
    );
    request_doctor_assistance(&runtime, "session-new")
        .expect("a popup opened for the live session still sends");
}

#[test]
fn doctor_after_reconciliation_clears_only_completed_settled_report_attention() {
    for outcome in ["completed", "blocked", "cancelled"] {
        let f = Fixture::new();
        f.register();
        let coordination = execute_handoff_operation(
            "handoff.begin",
            json!({"request_id":"doctor-report", "deliverable":"Synthetic reviewed result"}),
            &f.runtime(),
        )
        .unwrap()["coordination_id"]
            .clone();
        let mut input = json!({"request_id":"doctor-resolution", "coordination_id":coordination,
            "outcome":outcome,"report":"Synthetic saved report", "reconciled_assignments":[]});
        if outcome != "completed" {
            input["reason"] = json!("Synthetic approval remains outstanding");
        }
        let resolved = execute_handoff_operation("handoff.resolve", input, &f.runtime()).unwrap();
        let db = rusqlite::Connection::open(f.root.join("namedrop.sqlite3")).unwrap();
        let attempt: String = db
            .query_row(
                "SELECT a.attempt_id FROM delivery_attempts a JOIN mailbox_deliveries d
             USING(session_socket_id,worktree_id,delivery_id,address_id)
             WHERE d.message_id=?1 ORDER BY a.rowid DESC LIMIT 1",
                [resolved["report_message_id"].as_str().unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        drop(db);
        execute_integration_operation("complete", json!({"attempt_id":attempt}), &f.runtime())
            .unwrap();
        // Simulate an old version's persisted generic warning after transport settled.
        StateStore::open(&f.root)
            .unwrap()
            .transaction(|tx| {
                tx.open_attention_item(
                    &StateNamespace::for_space("socket-a", "workspace-1"),
                    &AttentionItemDraft {
                        id: AttentionItemId::new(format!(
                            "coordination-attention:{}",
                            coordination.as_str().unwrap()
                        )),
                        source_kind: AttentionSourceKind::Coordination,
                        source_id: coordination.as_str().unwrap().to_owned(),
                        summary: "Coordination report is saved. Presentation is unknown.".into(),
                    },
                    &MutationAttribution::new(ActorKind::Plugin, "old-version", 100),
                )
                .map(|_| ())
            })
            .unwrap();
        let before = fs::read(f.root.join("namedrop.sqlite3")).unwrap();
        assert!(
            diagnose_collaboration(&f.runtime())
                .issues
                .iter()
                .any(|i| i.code == "ND-COORDINATION-001")
        );
        assert_eq!(
            before,
            fs::read(f.root.join("namedrop.sqlite3")).unwrap(),
            "Doctor remains read-only"
        );
        drain_mailboxes(&f.runtime()).unwrap();
        let after_reconcile = fs::read(f.root.join("namedrop.sqlite3")).unwrap();
        let report = diagnose_collaboration(&f.runtime());
        let issues: Vec<_> = report
            .issues
            .iter()
            .filter(|i| i.code == "ND-COORDINATION-001")
            .collect();
        if outcome == "completed" {
            assert!(
                issues.is_empty(),
                "completed settled report must not need attention: {issues:?}"
            );
        } else {
            assert_eq!(issues.len(), 1);
            assert!(
                issues[0]
                    .explanation
                    .contains("Synthetic approval remains outstanding")
            );
            assert!(issues[0].explanation.contains(outcome));
        }
        assert_eq!(
            after_reconcile,
            fs::read(f.root.join("namedrop.sqlite3")).unwrap()
        );
        let saved = execute_handoff_operation(
            "handoff.results",
            json!({"coordination_id":coordination}),
            &f.runtime(),
        )
        .unwrap();
        assert_eq!(saved["presentation"], "unknown");
        assert_eq!(saved["report"], "Synthetic saved report");
        assert_eq!(saved["outcome"], outcome);
        assert_eq!(saved["report_delivery_state"], "settled");
    }
}

#[test]
fn doctor_flags_a_reinstalled_build_the_active_release_does_not_run() {
    let f = Fixture::new();
    f.register();
    let root = f.stage_runtime(b"old build", Some(b"old build\n"), true);
    let report = diagnose_collaboration(&f.runtime());
    let stale = stale_runtime(&report).expect("a build the active release does not run");
    assert_eq!(stale.severity, HealthSeverity::Notice);
    assert_eq!(stale.repair.kind, HealthRepairKind::ProductAction);
    assert_eq!(
        stale.repair.command,
        Some(vec![
            "sh".to_owned(),
            root.join("scripts/setup.sh").display().to_string(),
            "activate".to_owned(),
            "--human".to_owned(),
        ])
    );
    assert_eq!(
        stale.diagnostic["path"],
        json!(root.join("bin/namedrop").display().to_string())
    );
    assert!(stale.explanation.contains("Update Namedrop"));
}

#[test]
fn doctor_flags_a_same_size_rebuild_by_digest() {
    let f = Fixture::new();
    f.register();
    f.stage_runtime(b"old!", Some(b"new!"), true);
    assert!(stale_runtime(&diagnose_collaboration(&f.runtime())).is_some());
}

#[test]
fn doctor_stays_quiet_when_the_active_release_is_the_built_one() {
    let f = Fixture::new();
    f.register();
    let baseline = serde_json::to_value(diagnose_collaboration(&f.runtime())).unwrap();
    f.stage_runtime(b"same build", Some(b"same build"), true);
    assert_eq!(
        serde_json::to_value(diagnose_collaboration(&f.runtime())).unwrap(),
        baseline
    );
    assert_eq!(f.host.plugin_lists.get(), 1, "the check did read the root");
}

#[test]
fn doctor_ignores_a_root_without_a_staged_build() {
    let f = Fixture::new();
    f.register();
    let root = f.stage_runtime(b"old build", None, true);
    let target = root.join("target/aarch64-apple-darwin/release");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("namedrop"), b"dev build").unwrap();
    assert!(stale_runtime(&diagnose_collaboration(&f.runtime())).is_none());
    assert_eq!(f.host.plugin_lists.get(), 1, "the check did read the root");
}

#[test]
fn doctor_skips_the_runtime_check_without_a_launcher() {
    let f = Fixture::new();
    f.register();
    f.stage_runtime(b"old build", Some(b"new build"), false);
    assert!(stale_runtime(&diagnose_collaboration(&f.runtime())).is_none());
    assert_eq!(
        f.host.plugin_lists.get(),
        0,
        "no Herdr read without an installed runtime"
    );
}

#[test]
fn doctor_skips_the_runtime_check_when_herdr_has_no_plugin_root() {
    let f = Fixture::new();
    f.register();
    f.stage_runtime(b"old build", Some(b"new build"), true);
    *f.host.plugin_root.borrow_mut() = None;
    let report = diagnose_collaboration(&f.runtime());
    assert!(stale_runtime(&report).is_none());
    assert_ne!(report.status, HealthStatus::Unavailable);
    assert_eq!(f.host.plugin_lists.get(), 1);
}

impl Fixture {
    /// A registered space whose pane-1 now runs a session that is not the
    /// registered one, so without the server it reports ND-SESSION-001, and
    /// whose pane-2 has no session, so it reports ND-SESSION-002. Both panes
    /// run Codex, and each answers `pane process-info` with `foreground` as
    /// its foreground process, or fails to without one.
    fn two_codex_panes(&self, foreground: Option<u32>) -> &FakeMux {
        self.register();
        *self.host.session.borrow_mut() = "session-new".into();
        self.host.open_pane("workspace-1", |pane| {
            pane.pane("pane-2")
                .terminal("terminal-2")
                .tab("tab-1")
                .codex()
                .idle()
        });
        self.host
            .set_agent("pane-1", Some(AgentKind::Known(AgentRuntime::Codex)));
        if let Some(pid) = foreground {
            for pane in ["pane-1", "pane-2"] {
                self.host.set_process(
                    pane,
                    Some(PaneProcess {
                        shell_pid: Some(1),
                        foreground_group: Some(pid),
                        foreground_pids: vec![pid],
                        tty: None,
                    }),
                );
            }
        }
        &self.host
    }
    fn codex_runtime<'a>(&'a self, host: &'a FakeMux) -> LifecycleRuntime<'a, FakeMux, Time, Ids> {
        LifecycleRuntime {
            state_directory: &self.root,
            home_directory: Some(&self.home),
            agent_config: namedrop::AgentConfigDirectories::default(),
            cwd: Path::new("/repo"),
            workspace_id: Some("workspace-1"),
            current_pane_id: Some("pane-2"),
            session_socket_id: "socket-a",
            mux: host,
            clock: &Time,
            ids: &self.ids,
        }
    }
}

fn issues_with<'a>(report: &'a HealthReport, code: &str) -> Vec<&'a HealthIssue> {
    report
        .issues
        .iter()
        .filter(|issue| issue.code == code)
        .collect()
}

#[test]
fn doctor_shows_a_saved_channels_idle_setting_as_information() {
    let f = Fixture::new();
    if update_profile::isolate(&f.root, &f.home) {
        return;
    }
    f.register();
    let baseline = diagnose_collaboration(&f.runtime());
    assert!(issues_with(&baseline, "ND-CHANNELS-001").is_empty());

    fs::create_dir_all(f.root.join("dashboard")).unwrap();
    fs::write(f.root.join("dashboard/idle"), "never").unwrap();
    let report = diagnose_collaboration(&f.runtime());
    assert_eq!(report.status, baseline.status);
    let shown = issues_with(&report, "ND-CHANNELS-001");
    let [setting] = shown[..] else {
        panic!("{shown:?}");
    };
    assert_eq!(setting.severity, HealthSeverity::Info);
    assert_eq!(
        setting.explanation,
        "The server keeps running with no tab open, as set with `--idle never`."
    );
    assert_eq!(
        setting.diagnostic["idle"],
        json!({"stop_after_ms": null, "source": "setting"})
    );
    assert_eq!(
        setting.repair.prompt,
        "Run `namedrop channels --idle <minutes|never>` to change it."
    );
}

#[test]
fn doctor_reports_a_saved_channels_idle_setting_it_cannot_read() {
    let f = Fixture::new();
    if update_profile::isolate(&f.root, &f.home) {
        return;
    }
    f.register();
    assert_eq!(
        diagnose_collaboration(&f.runtime()).status,
        HealthStatus::Healthy
    );
    fs::create_dir_all(f.root.join("dashboard")).unwrap();
    for unusable in ["+5", "05", "soon"] {
        fs::write(f.root.join("dashboard/idle"), unusable).unwrap();
        let report = diagnose_collaboration(&f.runtime());
        assert_eq!(report.status, HealthStatus::NeedsAttention, "{unusable}");
        let shown = issues_with(&report, "ND-CHANNELS-001");
        let [setting] = shown[..] else {
            panic!("{shown:?}");
        };
        assert_eq!(setting.severity, HealthSeverity::Notice);
        assert_eq!(
            setting.summary,
            "Channels cannot read its saved idle setting."
        );
        assert!(
            setting.explanation.contains("dashboard/idle")
                && setting.explanation.contains(&format!("{unusable:?}"))
                && setting
                    .explanation
                    .ends_with("The 10 minute default applies."),
            "{}",
            setting.explanation
        );
        assert_eq!(
            setting.diagnostic["idle"],
            json!({"stop_after_ms": 600_000, "source": "unreadable_setting"})
        );
        assert_eq!(
            setting.repair.prompt,
            "Run `namedrop channels --idle <minutes|never>` to save it again."
        );
    }
}

#[test]
fn doctor_reports_a_shared_codex_app_server_once_with_only_its_remedy() {
    let f = Fixture::new();
    let codex_home = f.home.join(".codex");
    let server = codex_app_server::start_server(&codex_home);
    let host = f.two_codex_panes(None);
    let runtime = f.codex_runtime(host);
    let codex_before = codex_app_server::snapshot(&codex_home);
    let database = fs::read(f.root.join("namedrop.sqlite3")).unwrap();

    let report = diagnose_collaboration(&runtime);

    let shared = issues_with(&report, "ND-SESSION-003");
    assert_eq!(shared.len(), 1, "one issue for the space, not one per pane");
    let value = serde_json::to_value(shared[0]).unwrap();
    assert_eq!(value["summary"], codex_app_server::SUMMARY);
    assert!(
        shared[0].explanation.contains(
            "Submitting another prompt or reinstalling the Herdr integration does not help."
        ),
        "{}",
        shared[0].explanation
    );
    assert!(
        !shared[0]
            .explanation
            .contains("daemon_auto_start is already off")
    );
    assert_eq!(shared[0].repair.kind, HealthRepairKind::HumanDecision);
    assert!(
        value["repair"]
            .get("command")
            .is_none_or(serde_json::Value::is_null),
        "the Doctor popup must have no command to run: {value}"
    );
    assert!(
        shared[0]
            .repair
            .prompt
            .contains("Namedrop never changes Codex settings")
    );
    let steps = value["diagnostic"]["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 7);
    assert_eq!(
        [&steps[0], &steps[1], &steps[4], &steps[6]],
        codex_app_server::COMMANDS
            .map(|command| json!(command))
            .each_ref(),
        "each command is a step of its own"
    );
    assert!(
        steps[2]
            .as_str()
            .unwrap()
            .starts_with("Then restart Codex in each of its Herdr panes.")
    );
    let pid_file = codex_app_server::pid_file(&codex_home);
    assert_eq!(value["diagnostic"]["path"], json!(pid_file));
    assert_eq!(value["diagnostic"]["process_id"], server.pid());
    assert_eq!(value["diagnostic"]["pane_ids"], json!(["pane-1", "pane-2"]));
    assert_eq!(value["diagnostic"]["auto_start"], true);
    assert_eq!(value["diagnostic"]["runtime"], "codex");
    assert_eq!(value["diagnostic"]["workspace_id"], "workspace-1");

    let rendered = render_health_report_to_text(&report);
    assert!(
        rendered.contains(&format!(
            "Target: path={}, process_id={}, runtime=codex, workspace_id=workspace-1",
            pid_file.display(),
            server.pid()
        )),
        "{rendered}"
    );
    for command in codex_app_server::COMMANDS {
        assert!(
            rendered.contains(&format!("Step: {command}\n")),
            "{rendered}"
        );
    }

    assert!(
        issues_with(&report, "ND-SESSION-002").is_empty(),
        "a fresh-session remedy is wrong under the server: {:?}",
        report.issues
    );
    assert!(
        issues_with(&report, "ND-SESSION-001").is_empty(),
        "re-naming could bind the alias to another pane's session: {:?}",
        report.issues
    );
    assert_eq!(report.status, HealthStatus::NeedsAttention);
    assert_eq!(codex_app_server::snapshot(&codex_home), codex_before);
    assert_eq!(fs::read(f.root.join("namedrop.sqlite3")).unwrap(), database);
}

#[test]
fn doctor_names_a_server_that_outlived_turning_its_setting_off() {
    let f = Fixture::new();
    let codex_home = f.home.join(".codex");
    let _server = codex_app_server::start_server(&codex_home);
    fs::write(
        codex_home.join("config.toml"),
        "[features]\ndaemon_auto_start = false\n",
    )
    .unwrap();
    let host = f.two_codex_panes(None);
    let report = diagnose_collaboration(&f.codex_runtime(host));
    let shared = issues_with(&report, "ND-SESSION-003");
    assert_eq!(shared.len(), 1);
    assert!(
        shared[0].explanation.ends_with(
            "daemon_auto_start is already off; the server started earlier keeps serving new Codex sessions until it is stopped."
        ),
        "{}",
        shared[0].explanation
    );
    assert_eq!(
        serde_json::to_value(shared[0]).unwrap()["diagnostic"]["auto_start"],
        false
    );
}

#[test]
fn doctor_keeps_the_session_issues_when_codex_runs_in_process() {
    let f = Fixture::new();
    let codex_home = f.home.join(".codex");
    fs::create_dir_all(&codex_home).unwrap();
    fs::write(
        codex_home.join("config.toml"),
        "[features]\ndaemon_auto_start = false\n",
    )
    .unwrap();
    let host = f.two_codex_panes(None);
    let report = diagnose_collaboration(&f.codex_runtime(host));
    assert!(
        issues_with(&report, "ND-SESSION-003").is_empty(),
        "{:?}",
        report.issues
    );
    let missing = issues_with(&report, "ND-SESSION-002");
    assert_eq!(missing.len(), 1);
    assert_eq!(
        serde_json::to_value(missing[0]).unwrap()["diagnostic"]["pane_id"],
        "pane-2"
    );
    assert_eq!(issues_with(&report, "ND-SESSION-001").len(), 1);
}

#[test]
fn doctor_leaves_no_daemon_codex_panes_alone_beside_a_running_server() {
    let f = Fixture::new();
    let _server = codex_app_server::start_server(&f.home.join(".codex"));
    let in_process = codex_app_server::in_process_codex();
    let host = f.two_codex_panes(Some(in_process.pid()));
    let report = diagnose_collaboration(&f.codex_runtime(host));
    assert!(
        issues_with(&report, "ND-SESSION-003").is_empty(),
        "{:?}",
        report.issues
    );
    assert_eq!(issues_with(&report, "ND-SESSION-002").len(), 1);
}

#[test]
fn doctor_assistance_names_the_shared_app_server_for_a_pane_without_a_session() {
    let f = Fixture::new();
    let _server = codex_app_server::start_server(&f.home.join(".codex"));
    let host = f.two_codex_panes(None);
    let refused = request_doctor_assistance(&f.codex_runtime(host), "").unwrap_err();
    assert!(
        refused.starts_with(&format!("Nothing was sent: {}", codex_app_server::SUMMARY)),
        "{refused}"
    );
    assert!(f.host.prompts.borrow().is_empty());
}

#[test]
fn doctor_reports_antigravity_package_and_first_prompt_state() {
    for endpoint in ["socket-a", "rex:socket-a", "hc:socket-a"] {
        let f = Fixture::at(endpoint);
        f.register();
        fs::create_dir_all(f.home.join(".gemini/antigravity-cli")).unwrap();
        f.host
            .set_agent("pane-1", Some(AgentKind::Known(AgentRuntime::Antigravity)));
        let report = diagnose_collaboration(&f.runtime());
        assert!(report.issues.iter().any(
            |issue| issue.code == "ND-INTEGRATION-001" && issue.summary.contains("antigravity")
        ));
        install_integration_package(
            &f.home,
            AgentRuntime::Antigravity,
            &fs::canonicalize(std::env::current_exe().unwrap()).unwrap(),
            &f.root,
        )
        .unwrap();
        let report = diagnose_collaboration(&f.runtime());
        assert!(!report.issues.iter().any(
            |issue| issue.code == "ND-INTEGRATION-001" && issue.summary.contains("antigravity")
        ));
        assert!(
            !report
                .issues
                .iter()
                .any(|issue| issue.explanation.contains("not installed yet"))
        );
        let process = agy_modes::process(&f.root.join("fake-process"), &[], false, |program| {
            binary::command(program)
        });
        f.host.set_process(
            "pane-1",
            Some(PaneProcess {
                shell_pid: Some(1),
                foreground_group: Some(process.pid()),
                foreground_pids: vec![process.pid()],
                tty: None,
            }),
        );
        f.host.missing_session.set(true);
        let report = diagnose_collaboration(&f.runtime());
        let issue = report
            .issues
            .iter()
            .find(|issue| issue.code == "ND-SESSION-002")
            .unwrap();
        assert!(issue.explanation.contains("first prompt"));
        assert!(issue.repair.prompt.contains("first prompt"), "{issue:?}");
        assert!(!issue.repair.prompt.contains("restart"));
        assert_eq!(issue.diagnostic["runtime"], "antigravity");
        assert_eq!(report.available_agents, 0);
    }
}

#[path = "support/agy_modes.rs"]
mod agy_modes;

#[test]
fn doctor_reports_antigravity_modes_and_preserves_first_prompt_notice() {
    for (args, enabled, mode) in [
        (vec!["remote-control"], false, "outside_pane"),
        (vec!["--remote-agent"], false, "outside_pane"),
        (vec!["--sandbox"], false, "local"),
        (vec!["acp"], false, "outside_pane"),
        (vec!["server"], true, "outside_pane"),
        (vec!["server", "status"], false, "outside_pane"),
        (vec!["-remote-agent"], false, "outside_pane"),
        (vec!["--remote-agent=false"], false, "local"),
        (vec!["--remote-agent=invalid"], false, "unknown"),
        (vec![], true, "shared_server_variable"),
        (vec![], false, "local"),
    ] {
        let f = Fixture::new();
        f.register();
        f.host
            .set_agent("pane-1", Some(AgentKind::Known(AgentRuntime::Antigravity)));
        f.host.missing_session.set(true);
        let process = agy_modes::process(&f.root.join("fake-process"), &args, enabled, |program| {
            binary::command(program)
        });
        f.host.set_process(
            "pane-1",
            Some(PaneProcess {
                shell_pid: Some(1),
                foreground_group: None,
                foreground_pids: vec![process.pid()],
                tty: None,
            }),
        );
        let report = diagnose_collaboration(&f.runtime());
        let warnings = issues_with(&report, "ND-SESSION-005");
        let blocked = mode == "outside_pane";
        assert_eq!(warnings.len(), usize::from(blocked), "{args:?}: {report:?}");
        let info = issues_with(&report, "ND-SESSION-006");
        assert_eq!(info.len(), usize::from(mode == "shared_server_variable"));
        if mode == "shared_server_variable" {
            assert_eq!(info[0].severity, HealthSeverity::Info);
            assert!(info[0].explanation.contains("AGY_ENABLE_SHARED_SERVER=1"));
            assert!(info[0].explanation.contains("If this agy attaches"));
            assert!(!info[0].explanation.contains("could not check"));
        }
        if blocked {
            assert_eq!(warnings[0].severity, HealthSeverity::Blocked);
            assert_eq!(warnings[0].repair.kind, HealthRepairKind::HumanDecision);
            assert!(warnings[0].repair.command.is_none());
            assert!(warnings[0].repair.operation.is_none());
            assert_eq!(warnings[0].diagnostic["mode"], "outside_pane");
            assert!(issues_with(&report, "ND-SESSION-002").is_empty());
            assert!(
                request_doctor_assistance(
                    &LifecycleRuntime {
                        workspace_id: Some("workspace-1"),
                        ..f.runtime()
                    },
                    ""
                )
                .unwrap_err()
                .contains("Restart agy")
            );
        } else {
            assert!(
                issues_with(&report, "ND-SESSION-002")[0]
                    .repair
                    .prompt
                    .contains("first prompt")
            );
        }
        let addresses =
            execute_lifecycle_operation("address.list", json!({}), &f.runtime()).unwrap();
        assert_eq!(
            addresses
                .to_string()
                .contains("Antigravity hooks run outside the pane"),
            blocked,
            "{addresses}"
        );
        let _ = drain_mailboxes(&f.runtime());
        let effects = f.host.effects();
        assert!(effects.iter().any(|effect| matches!(effect, Effect::Identify { texts, .. }
            if texts.ready.contains(if blocked { "see namedrop doctor" } else { "send a prompt to connect" }))), "{effects:?}");
    }
}

#[test]
fn doctor_reports_unknown_antigravity_process_without_claiming_it_is_local() {
    let f = Fixture::new();
    f.register();
    f.host
        .set_agent("pane-1", Some(AgentKind::Known(AgentRuntime::Antigravity)));
    f.host.missing_session.set(true);
    let report = diagnose_collaboration(&f.runtime());
    assert!(issues_with(&report, "ND-SESSION-005").is_empty());
    assert!(issues_with(&report, "ND-SESSION-006").is_empty());
    assert!(
        issues_with(&report, "ND-SESSION-002")[0]
            .repair
            .prompt
            .contains("first prompt")
    );
}

#[test]
fn doctor_unknown_antigravity_mode_does_not_change_status() {
    for endpoint in ["hc:test", "rex:/tmp/remote.sock"] {
        let f = Fixture::at(endpoint);
        f.register();
        f.host
            .set_agent("pane-1", Some(AgentKind::Known(AgentRuntime::Antigravity)));
        fs::create_dir_all(f.home.join(".gemini/antigravity-cli")).unwrap();
        install_integration_package(
            &f.home,
            AgentRuntime::Antigravity,
            &fs::canonicalize(std::env::current_exe().unwrap()).unwrap(),
            &f.root,
        )
        .unwrap();
        let local = agy_modes::process(&f.root.join("fake-local"), &[], false, |program| {
            binary::command(program)
        });
        f.host.set_process(
            "pane-1",
            Some(PaneProcess {
                foreground_pids: vec![local.pid()],
                ..Default::default()
            }),
        );
        let before = diagnose_collaboration(&f.runtime());
        assert_eq!(before.status, HealthStatus::Healthy, "{before:?}");
        f.host.set_process("pane-1", Some(PaneProcess::default()));
        let after = diagnose_collaboration(&f.runtime());
        assert_eq!(after.status, before.status, "{after:?}");
        assert_eq!(after.available_agents, 1, "{after:?}");
        assert!(issues_with(&after, "ND-SESSION-005").is_empty());
        assert!(issues_with(&after, "ND-SESSION-006").is_empty());
        let shared = agy_modes::process(&f.root.join("fake-shared"), &[], true, |program| {
            binary::command(program)
        });
        f.host.set_process(
            "pane-1",
            Some(PaneProcess {
                foreground_pids: vec![shared.pid()],
                ..Default::default()
            }),
        );
        let after = diagnose_collaboration(&f.runtime());
        assert_eq!(after.status, before.status, "{after:?}");
        assert!(issues_with(&after, "ND-SESSION-005").is_empty());
        let info = issues_with(&after, "ND-SESSION-006");
        assert_eq!(info.len(), 1, "{after:?}");
        assert_eq!(info[0].severity, HealthSeverity::Info);
    }
}

#[test]
fn doctor_keeps_registered_codex_addresses_available_under_shared_server() {
    let f = Fixture::new();
    f.register();
    let _server = codex_app_server::start_server(&f.home.join(".codex"));
    f.host
        .set_agent("pane-1", Some(AgentKind::Known(AgentRuntime::Codex)));
    install_integration_package(
        &f.home,
        AgentRuntime::Codex,
        &fs::canonicalize(std::env::current_exe().unwrap()).unwrap(),
        &f.root,
    )
    .unwrap();
    fs::write(
        f.home.join(".codex/config.toml"),
        format!(
            "[sandbox_workspace_write]\nwritable_roots = [{:?}]\n",
            fs::canonicalize(&f.root)
                .unwrap()
                .join("deferred-commands")
                .to_str()
                .unwrap()
        ),
    )
    .unwrap();
    let report = diagnose_collaboration(&f.runtime());
    assert_eq!(issues_with(&report, "ND-SESSION-003").len(), 1);
    assert_eq!(report.available_agents, 1, "{report:?}");
}

#[test]
fn doctor_keeps_refused_bind_for_codex_under_shared_server() {
    let f = Fixture::at(REX);
    f.register();
    let _server = codex_app_server::start_server(&f.home.join(".codex"));
    f.host.open_pane("workspace-1", |space| {
        space.pane(UNBOUND).codex().idle().unreported("4242@1")
    });
    let refusals = f.root.join("rex/refusals");
    fs::create_dir_all(&refusals).unwrap();
    fs::write(refusals.join(format!("{}.json", UNBOUND.strip_prefix("block:").unwrap())),
        json!({"block":UNBOUND,"endpoint":REX,"condition":"not_in_group","session":"nested-session","foreground":"4242@1","at_ms":100}).to_string()).unwrap();
    let report = diagnose_collaboration(&f.runtime());
    assert_eq!(
        issues_with(&report, "ND-SESSION-003").len(),
        1,
        "{report:?}"
    );
    let refused = issues_with(&report, "ND-SESSION-004");
    assert_eq!(refused.len(), 1, "{report:?}");
    assert_eq!(refused[0].diagnostic["pane_id"], UNBOUND);
}
