#![cfg(feature = "test-support")]

#[path = "support/binary.rs"]
mod binary;
#[path = "support/cleanup.rs"]
mod cleanup;

use namedrop::{
    AgentConfigDirectories, LifecycleRuntime, ProcessIds, StateNamespace, StateStore, SystemClock,
    activate_from_naming_screen, execute_lifecycle_operation,
    mux::{Effect, fake::FakeMux},
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "nd-hc-stubs-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("home")).unwrap();
        Self(root)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        cleanup::remove_fixture(&self.0).unwrap();
    }
}

#[test]
fn naming_activation_keeps_the_tour_unclaimed_and_naming_continues() {
    let f = Fixture::new();
    let home = f.0.join("home");
    let state = f.0.join("state");
    fs::create_dir_all(state.join("runtime")).unwrap();
    fs::write(state.join("runtime/owner"), "standalone\n").unwrap();
    fs::write(state.join("runtime/host"), "hc\n").unwrap();
    let mux = FakeMux::world()
        .endpoint("hc:fixture")
        .space("s1")
        .pane("p1")
        .terminal("t1")
        .tab("tab1")
        .claude()
        .session("agent-1")
        .idle()
        .build();
    let ids = ProcessIds::default();
    let runtime = LifecycleRuntime {
        state_directory: &state,
        home_directory: Some(&home),
        agent_config: AgentConfigDirectories::default(),
        cwd: &f.0,
        workspace_id: Some("s1"),
        current_pane_id: Some("p1"),
        session_socket_id: "hc:fixture",
        mux: &mux,
        clock: &SystemClock,
        ids: &ids,
    };
    let activated = activate_from_naming_screen(&runtime).unwrap();
    assert_eq!(activated["activated"], true);
    assert_eq!(activated["tour"]["shown"], false);
    assert!(!namedrop::tour::is_shown(&state, namedrop::tour::CURRENT_ID).unwrap());
    assert!(
        !mux.attempted_effects()
            .iter()
            .any(|e| matches!(e, Effect::OpenPopup(_)))
    );
    let namespace = StateNamespace::for_space(runtime.session_socket_id, "s1");
    let mut store = StateStore::open(&state).unwrap();
    assert!(
        store
            .transaction(|tx| tx.worktree_state(&namespace))
            .unwrap()
            .unwrap()
            .activated
    );
    let named = execute_lifecycle_operation(
        "name",
        serde_json::json!({"alias":"hc-agent", "pane_type":"agent"}),
        &runtime,
    )
    .unwrap();
    assert_eq!(named["alias"], "@hc-agent");
    assert!(!namedrop::tour::is_shown(&state, namedrop::tour::CURRENT_ID).unwrap());
}

#[test]
fn hc_tour_uses_app_actions_and_fits() {
    let presentations = namedrop::tour::all_for(namedrop::mux::MuxKind::Hc).unwrap();
    let mut text = String::new();
    for presentation in presentations {
        for page in presentation.pages {
            let lines = namedrop::tour::wrapped_body(&page, namedrop::tour::BODY_WIDTH);
            assert!(
                lines.len() <= namedrop::tour::MAX_BODY_LINES,
                "{}: {} lines",
                page.title,
                lines.len()
            );
            text.push_str(&page.body.join("\n"));
        }
    }
    assert!(text.contains("this Herdr app space"));
    for action in ["Agent status", "Doctor", "Manage", "Tour"] {
        assert!(text.contains(&format!("Namedrop: {action}")));
    }
    assert!(!text.contains("Prefix"));
    assert!(!text.contains("Rex"));
}

#[test]
fn hc_tour_skips_detached_agents_then_opens_once() {
    let f = Fixture::new();
    let state = f.0.join("state");
    let mux = FakeMux::world()
        .endpoint("hc:fixture")
        .space("s1")
        .pane("p1")
        .terminal("t1")
        .tab("tab1")
        .claude()
        .session("agent1")
        .idle()
        .build();
    let ids = ProcessIds::default();
    let runtime = LifecycleRuntime {
        state_directory: &state,
        home_directory: None,
        agent_config: AgentConfigDirectories::default(),
        cwd: &f.0,
        workspace_id: Some("s1"),
        current_pane_id: Some("p1"),
        session_socket_id: "hc:fixture",
        mux: &mux,
        clock: &SystemClock,
        ids: &ids,
    };
    let mut space = namedrop::discover_worktree_for_workspace(&mux, "s1").unwrap();
    space.panes[0].tab_id.clear();
    let skipped = namedrop::tour::show_for_first_agent(&runtime, &space, None);
    assert_eq!(skipped["reason"], "no_window");
    assert!(!namedrop::tour::is_shown(&state, namedrop::tour::CURRENT_ID).unwrap());
    assert!(mux.attempted_effects().is_empty());
    space.panes[0].tab_id = "tab1".into();
    assert_eq!(
        namedrop::tour::show_for_first_agent(&runtime, &space, None)["shown"],
        true
    );
    assert_eq!(
        namedrop::tour::show_for_first_agent(&runtime, &space, None)["reason"],
        "already_shown"
    );
    assert_eq!(
        mux.attempted_effects()
            .iter()
            .filter(|effect| matches!(effect, Effect::OpenPopup(_)))
            .count(),
        1
    );
}

#[test]
fn hc_legacy_shortcut_command_cannot_write_herdr_config() {
    let f = Fixture::new();
    let config = f.0.join("config.toml");
    let original = "# personal configuration\n";
    fs::write(&config, original).unwrap();
    let result = binary::command(binary::namedrop_path())
        .env("HOME", f.0.join("home"))
        .args([
            "--endpoint",
            "hc:fixture",
            "ui",
            "install-shortcuts",
            "--config",
        ])
        .arg(&config)
        .output()
        .unwrap();
    assert!(!result.status.success());
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(output.contains("namedrop hc install"), "{output}");
    assert_eq!(fs::read_to_string(config).unwrap(), original);
}

#[test]
fn hc_shortcut_repair_command_accepts_confirmation() {
    use clap::Parser;
    let cli = namedrop::cli::Cli::try_parse_from([
        "namedrop",
        "hc",
        "install",
        "--input-json",
        "{\"confirmed\":true}",
    ])
    .unwrap();
    assert_eq!(cli.hc_install_options(), Some(false));
}
