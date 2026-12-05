//! Shared palette actions for terminal hosts.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Activate,
    Popup(crate::cli::UiMode),
    Channels,
    Pause,
    Resume,
    Deactivate,
}

pub struct ActionDefinition {
    pub name: &'static str,
    pub title: &'static str,
    pub key: Option<&'static str>,
    pub action: Action,
}

pub const ACTIONS: &[ActionDefinition] = &[
    ActionDefinition {
        name: "activate",
        title: "Activate Namedrop",
        key: None,
        action: Action::Activate,
    },
    ActionDefinition {
        name: "name",
        title: "Name this pane",
        key: Some("alt+shift+cmd+i"),
        action: Action::Popup(crate::cli::UiMode::Name),
    },
    ActionDefinition {
        name: "manage",
        title: "Manage Namedrop names and agents",
        key: Some("alt+shift+cmd+m"),
        action: Action::Popup(crate::cli::UiMode::Manage),
    },
    ActionDefinition {
        name: "doctor",
        title: "Namedrop Doctor",
        key: Some("alt+shift+cmd+h"),
        action: Action::Popup(crate::cli::UiMode::Doctor),
    },
    ActionDefinition {
        name: "status",
        title: "Agent status",
        key: Some("alt+shift+cmd+s"),
        action: Action::Popup(crate::cli::UiMode::Status),
    },
    ActionDefinition {
        name: "tour",
        title: "Namedrop tour",
        key: Some("alt+shift+cmd+o"),
        action: Action::Popup(crate::cli::UiMode::Tour),
    },
    ActionDefinition {
        name: "channels",
        title: "Open Namedrop Channels",
        key: None,
        action: Action::Channels,
    },
    ActionDefinition {
        name: "pause",
        title: "Pause Namedrop",
        key: None,
        action: Action::Pause,
    },
    ActionDefinition {
        name: "resume",
        title: "Resume Namedrop",
        key: None,
        action: Action::Resume,
    },
    ActionDefinition {
        name: "deactivate",
        title: "Deactivate Namedrop",
        key: None,
        action: Action::Deactivate,
    },
];

pub fn action(name: &str) -> Result<Action, String> {
    ACTIONS
        .iter()
        .find(|a| a.name == name)
        .map(|a| a.action)
        .ok_or_else(|| {
            format!("This Namedrop has no action {name}. Run sh scripts/install.sh again.")
        })
}

pub fn run<M, C, I>(
    runtime: &crate::LifecycleRuntime<'_, M, C, I>,
    action: Action,
    popup: impl FnOnce(
        &crate::LifecycleRuntime<'_, M, C, I>,
        crate::cli::UiMode,
    ) -> Result<serde_json::Value, String>,
    activate: impl FnOnce(&crate::LifecycleRuntime<'_, M, C, I>) -> Result<serde_json::Value, String>,
) -> Result<serde_json::Value, String>
where
    M: crate::mux::Mux,
    C: crate::Clock,
    I: crate::IdGenerator,
{
    let empty = serde_json::json!({});
    match action {
        Action::Popup(mode) => match runtime.mux.endpoint().kind {
            crate::mux::MuxKind::Herdr | crate::mux::MuxKind::Rex => popup(runtime, mode),
            crate::mux::MuxKind::Hc => Err(crate::mux::MuxError::Unavailable(
                "Herdr app popups are not built yet".into(),
            )
            .to_string()),
        },
        Action::Activate => {
            let report = activate(runtime);
            let _ = crate::deferred_commands::ensure_worker(
                runtime.state_directory,
                runtime.session_socket_id,
            );
            report
        }
        Action::Channels => crate::dashboard::open(runtime, true, None, None, None),
        Action::Pause => crate::execute_control_operation("worktree.pause", empty, runtime),
        Action::Resume => crate::execute_control_operation("worktree.resume", empty, runtime),
        Action::Deactivate => crate::execute_lifecycle_operation("deactivate", empty, runtime),
    }
}
