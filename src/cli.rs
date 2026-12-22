use clap::{Args, CommandFactory, Parser, Subcommand};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Parser)]
#[command(name = "namedrop", version, about)]
pub struct Cli {
    /// Print the complete JSON response, including when running in a terminal
    /// and for send, reply and complete, which otherwise print a compact result.
    #[arg(long, global = true, conflicts_with = "human")]
    pub json: bool,

    /// Print readable output, including when piping or saving it to a file.
    #[arg(long, global = true, conflicts_with = "json")]
    pub human: bool,

    /// Structured input for agent-facing operations. Run `describe
    /// <operation-token>` for the schema and examples.
    #[arg(long, global = true, value_name = "JSON", default_value = "{}")]
    input_json: String,

    /// Read structured input from a file without shell substitution.
    #[arg(
        long,
        global = true,
        conflicts_with = "input_json",
        value_name = "PATH"
    )]
    input_json_file: Option<PathBuf>,

    #[command(flatten)]
    pub runtime: RuntimeOptions,

    #[command(subcommand)]
    command: Command,
}

/// How a command result reaches stdout: readable text, the compact agent view
/// of `agent_result_view`, or the complete JSON `--json` asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResultFormat {
    Human,
    Agent,
    Full,
}

/// Explicit transport context for permission-matchable direct invocations.
/// Each flag has a neutral spelling and its Herdr one, and an omitted value
/// comes from the environment (`crate::locator`).
#[derive(Clone, Debug, Default, Args)]
pub struct RuntimeOptions {
    #[arg(long, value_name = "PATH")]
    pub plugin_state: Option<PathBuf>,
    #[arg(
        long,
        visible_alias = "herdr-socket",
        global = true,
        value_name = "ENDPOINT"
    )]
    pub endpoint: Option<String>,
    #[arg(
        long,
        visible_alias = "herdr-workspace",
        global = true,
        value_name = "SPACE"
    )]
    pub space: Option<String>,
    #[arg(long, visible_alias = "herdr-pane", global = true, value_name = "PANE")]
    pub pane: Option<String>,
}

impl RuntimeOptions {
    /// The location flags, for choosing the home.
    pub fn flags(&self) -> crate::mux::home::Flags<'_> {
        crate::mux::home::Flags {
            endpoint: self.endpoint.as_deref(),
            space: self.space.as_deref(),
            pane: self.pane.as_deref(),
            plugin_state: self.plugin_state.as_deref(),
        }
    }
}

/// Host wording for help that names Herdr, its popups or plugin. Clap drops
/// a doc comment's final period, so none of the three columns has one.
const HOST_HELP: [(&str, &str, &str); 14] = [
    (
        "Name and @mention AI agents and terminal panes to collaborate inside Herdr",
        "Name and @mention AI agents and terminal panes to collaborate inside Rex",
        "Name and @mention AI agents and terminal panes to collaborate inside Herdr app",
    ),
    (
        "Activate Namedrop for this Herdr space after confirmation",
        "Activate Namedrop for this Rex session after confirmation",
        "Activate Namedrop for this Herdr app space after confirmation",
    ),
    (
        "Deactivate Namedrop for this Herdr space while preserving its data",
        "Deactivate Namedrop for this Rex session while preserving its data",
        "Deactivate Namedrop for this Herdr app space while preserving its data",
    ),
    (
        "Create and manage agent names in this Herdr space",
        "Create and manage agent names in this Rex session",
        "Create and manage agent names in this Herdr app space",
    ),
    (
        "Pause or resume all collaboration in this Herdr space",
        "Pause or resume all collaboration in this Rex session",
        "Pause or resume all collaboration in this Herdr app space",
    ),
    (
        "Bind a name to a live Herdr pane",
        "Bind a name to a live Rex pane",
        "Bind a name to a live Herdr app pane",
    ),
    (
        "Open a naming, name-management, Doctor, agent status, or tour popup",
        "Open a naming, name-management, Doctor, agent status, or tour screen",
        "Open a naming, name-management, Doctor, agent status, or tour screen",
    ),
    (
        "Recover after a plugin restart; ambiguous in-flight delivery attempts are held",
        "Recover after a restart; ambiguous in-flight delivery attempts are held",
        "Recover after a restart; ambiguous in-flight delivery attempts are held",
    ),
    (
        "Plugin-owned state directory for this installed hook",
        "Namedrop's state directory for this installed hook",
        "Namedrop's state directory for this installed hook",
    ),
    (
        "Permanently purge this space's Namedrop data after confirmation",
        "Permanently purge this Rex session's Namedrop data after confirmation",
        "Permanently purge this Herdr app space's Namedrop data after confirmation",
    ),
    (
        "Open Channels for this workspace in your browser",
        "Open Channels for this Rex session in your browser",
        "Open Channels for this Herdr app space in your browser",
    ),
    (
        "List this space's names and live agents",
        "List this Rex session's names and live agents",
        "List this Herdr app space's names and live agents",
    ),
    (
        "Let agents in other workspaces run commands in a named terminal",
        "Let agents in other Rex sessions run commands in a named terminal",
        "Let agents in other Herdr app spaces run commands in a named terminal",
    ),
    (
        "Take back commands from other workspaces for a named terminal",
        "Take back commands from other Rex sessions for a named terminal",
        "Take back commands from other Herdr app spaces for a named terminal",
    ),
];

/// Plugin-only commands hidden outside Herdr, with help for each host.
const HOST_HIDDEN: [(&str, &str, &str); 2] = [
    (
        "Handle one Herdr lifecycle event",
        "Handle one lifecycle event; Rex sends none",
        "Handle one lifecycle event; Herdr app sends none",
    ),
    (
        "Add Namedrop's popup shortcuts without replacing any existing binding",
        "Unused on Rex, whose shortcuts come from namedrop.lua",
        "Herdr app shortcuts come from namedrop hc install",
    ),
];

impl Cli {
    pub fn command_for(kind: crate::mux::MuxKind) -> clap::Command {
        fn host_words(command: clap::Command, kind: crate::mux::MuxKind) -> clap::Command {
            let about = command.get_about().map(|text| text.to_string());
            let command = match HOST_HELP
                .iter()
                .find(|(herdr, _, _)| about.as_deref() == Some(*herdr))
            {
                Some((herdr, rex, hc)) => command.about(kind.text(herdr, rex, hc)),
                None => command,
            };
            let command = match HOST_HIDDEN
                .iter()
                .find(|(herdr, _, _)| about.as_deref() == Some(*herdr))
            {
                Some((herdr, rex, hc)) => command.about(kind.text(herdr, rex, hc)).hide(true),
                None => command,
            };
            command
                .mut_args(|arg| {
                    let help = arg.get_help().map(|text| text.to_string());
                    let arg = match HOST_HELP
                        .iter()
                        .find(|(herdr, _, _)| help.as_deref() == Some(*herdr))
                    {
                        Some((herdr, rex, hc)) => arg.help(kind.text(herdr, rex, hc)),
                        None => arg,
                    };
                    match arg.get_id().as_str() {
                        "endpoint" => arg.visible_alias(None).alias("herdr-socket"),
                        "space" => arg.visible_alias(None).alias("herdr-workspace"),
                        "pane" => arg.visible_alias(None).alias("herdr-pane"),
                        _ => arg,
                    }
                })
                .mut_subcommands(|command| host_words(command, kind))
        }
        let command = Self::command();
        match kind {
            crate::mux::MuxKind::Herdr => command,
            crate::mux::MuxKind::Rex | crate::mux::MuxKind::Hc => host_words(command, kind),
        }
    }

    pub fn try_parse_at(inherited: &dyn crate::mux::home::Inherited) -> Result<Self, clap::Error> {
        let parsed = Self::try_parse();
        if parsed.is_ok() {
            return parsed;
        }
        let args: Vec<_> = std::env::args_os().collect();
        let endpoint = args.iter().enumerate().find_map(|(i, arg)| {
            let text = arg.to_str()?;
            text.strip_prefix("--endpoint=")
                .or_else(|| text.strip_prefix("--herdr-socket="))
                .map(str::to_owned)
                .or_else(|| {
                    matches!(text, "--endpoint" | "--herdr-socket")
                        .then(|| args.get(i + 1)?.to_str().map(str::to_owned))
                        .flatten()
                })
        });
        let flags = crate::mux::home::Flags {
            endpoint: endpoint.as_deref(),
            ..Default::default()
        };
        let kind = flags
            .endpoint
            .map(|endpoint| crate::mux::Endpoint::parse(endpoint).kind)
            .or_else(|| {
                crate::mux::home::resolve(&flags, inherited)
                    .ok()
                    .map(|home| home.kind())
            })
            .or_else(|| {
                crate::locator::Locator::Endpoint
                    .resolve(|name| inherited.var(name))
                    .and_then(|(_, endpoint)| {
                        match crate::mux::Endpoint::parse(&endpoint.to_string_lossy()).kind {
                            crate::mux::MuxKind::Hc => Some(crate::mux::MuxKind::Hc),
                            crate::mux::MuxKind::Herdr | crate::mux::MuxKind::Rex => None,
                        }
                    })
            })
            .unwrap_or(crate::mux::MuxKind::Herdr);
        match kind {
            crate::mux::MuxKind::Herdr => parsed,
            crate::mux::MuxKind::Rex | crate::mux::MuxKind::Hc => {
                use clap::FromArgMatches;
                Self::command_for(kind)
                    .try_get_matches_from(args)
                    .and_then(|matches| Self::from_arg_matches(&matches))
            }
        }
    }

    pub fn install_options(&self) -> Option<(bool, bool)> {
        match self.command {
            Command::Install {
                print_config,
                remove,
            } => Some((print_config, remove)),
            _ => None,
        }
    }
    pub fn hc_install_options(&self) -> Option<bool> {
        match self.command {
            Command::Hc {
                command: HcCommand::Install { remove },
            } => Some(remove),
            _ => None,
        }
    }
    pub fn explicit_state(&self) -> Option<&Path> {
        self.subagent_hook()
            .map(|(s, _)| s)
            .or_else(|| self.stop_hook_state_directory())
            .or_else(|| self.stop_worker_state_directory())
            .or_else(|| self.user_prompt_submit_hook_state_directory())
            .or_else(|| self.mailbox_wake_hook_state_directory())
            .or_else(|| self.session_start_hook_state_directory())
            .or(self.runtime.plugin_state.as_deref())
    }
    pub fn quiet_retirement(&self) -> bool {
        matches!(
            self.command,
            Command::Hook { .. }
                | Command::Rex {
                    command: RexCommand::Bridge | RexCommand::Ensure { .. }
                }
                | Command::Hc {
                    command: HcCommand::Bridge | HcCommand::Ensure
                }
                | Command::Relay {
                    command: RelayCommand::Worker { .. }
                }
                | Command::DashboardServer { .. }
                | Command::DashboardObserverGuard { .. }
        )
    }
    pub fn subagent_hook(&self) -> Option<(&Path, crate::AgentRuntime)> {
        match &self.command {
            Command::Hook {
                command: HookCommand::Subagent(args),
            } => Some((&args.hook.state_directory, args.runtime.into())),
            _ => None,
        }
    }
    pub fn result_format(&self, terminal: bool) -> ResultFormat {
        if self.json {
            ResultFormat::Full
        } else if self.human || (terminal && !self.machine_operation()) {
            ResultFormat::Human
        } else {
            ResultFormat::Agent
        }
    }

    fn machine_operation(&self) -> bool {
        matches!(
            self.operation(),
            "describe"
                | "register"
                | "ack"
                | "complete"
                | "send"
                | "reply"
                | "delivery.inbox"
                | "reminder.set"
                | "reminder.list"
                | "reminder.cancel"
                | "handoff.begin"
                | "handoff.resolve"
                | "handoff.adopt"
                | "handoff.acknowledge-granted"
                | "handoff.status"
                | "handoff.results"
                | "handoff.preview"
        ) || matches!(
            self.command,
            Command::Hook { .. }
                | Command::Event { .. }
                | Command::Snapshot { .. }
                | Command::Context { .. }
        )
    }

    pub fn operation(&self) -> &'static str {
        self.command.operation()
    }

    pub fn input_is_file(&self) -> bool {
        self.input_json_file.is_some()
    }

    pub fn input(&self) -> Result<Value, String> {
        let text = match &self.input_json_file {
            Some(path) => {
                std::fs::read_to_string(path).map_err(|error| format!("input file: {error}"))?
            }
            None => self.input_json.clone(),
        };
        serde_json::from_str(&text).map_err(crate::input_schema_error)
    }

    pub fn described_operation(&self) -> Option<&str> {
        match &self.command {
            Command::Describe(args) => args.operation.as_deref(),
            _ => None,
        }
    }

    pub fn user_prompt_submit_hook_state_directory(&self) -> Option<&Path> {
        match &self.command {
            Command::Hook {
                command: HookCommand::UserPromptSubmit(args),
            } => Some(&args.state_directory),
            _ => None,
        }
    }

    pub fn stop_hook_state_directory(&self) -> Option<&Path> {
        match &self.command {
            Command::Hook {
                command: HookCommand::Stop(args),
            } => Some(&args.state_directory),
            _ => None,
        }
    }

    pub fn stop_worker_state_directory(&self) -> Option<&Path> {
        match &self.command {
            Command::Hook {
                command: HookCommand::StopWorker(args),
            } => Some(&args.state_directory),
            _ => None,
        }
    }

    pub fn mailbox_wake_hook_state_directory(&self) -> Option<&Path> {
        match &self.command {
            Command::Hook {
                command: HookCommand::MailboxWake(args),
            } => Some(&args.state_directory),
            _ => None,
        }
    }

    pub fn session_start_hook_state_directory(&self) -> Option<&Path> {
        match &self.command {
            Command::Hook {
                command: HookCommand::SessionStart(args),
            } => Some(&args.state_directory),
            _ => None,
        }
    }

    pub fn is_agent_status_changed_hook(&self) -> bool {
        matches!(
            self.command,
            Command::Hook {
                command: HookCommand::AgentStatusChanged
            }
        )
    }

    pub fn is_rex_bridge(&self) -> bool {
        matches!(
            self.command,
            Command::Rex {
                command: RexCommand::Bridge
            }
        )
    }

    pub fn is_rex_sessions(&self) -> bool {
        matches!(
            self.command,
            Command::Rex {
                command: RexCommand::Sessions
            }
        )
    }

    pub fn rex_action(&self) -> Option<&str> {
        match &self.command {
            Command::Rex {
                command: RexCommand::Action { name },
            } => Some(name),
            _ => None,
        }
    }

    pub fn hc_action(&self) -> Option<(&str, Option<&str>)> {
        match &self.command {
            Command::Hc {
                command: HcCommand::Action { name, terminal },
            } => Some((name, terminal.as_deref())),
            _ => None,
        }
    }

    pub fn hc_bridge(&self) -> Option<bool> {
        match self.command {
            Command::Hc {
                command: HcCommand::Bridge,
            } => Some(false),
            Command::Hc {
                command: HcCommand::Ensure,
            } => Some(true),
            _ => None,
        }
    }

    pub fn rex_ensure_from_server(&self) -> bool {
        matches!(
            self.command,
            Command::Rex {
                command: RexCommand::Ensure { from_server: true }
            }
        )
    }

    /// The `host_id` of `namedrop relay accept`, and the caller's host as
    /// its principal names it.
    pub fn relay_accept_host_id(&self) -> Option<(&str, Option<&str>)> {
        match &self.command {
            Command::Relay {
                command:
                    RelayCommand::Accept {
                        host_id,
                        caller_host,
                    },
            } => Some((host_id, caller_host.as_deref())),
            _ => None,
        }
    }

    /// The label of `namedrop relay worker`.
    pub fn relay_worker_host(&self) -> Option<&str> {
        match &self.command {
            Command::Relay {
                command: RelayCommand::Worker { host },
            } => Some(host),
            _ => None,
        }
    }

    pub fn is_agent_status_worker_hook(&self) -> bool {
        matches!(
            self.command,
            Command::Hook {
                command: HookCommand::AgentStatusWorker
            }
        )
    }

    /// The name supplied by the one-step setup command. Both `reviewer` and
    /// `@reviewer` are accepted; the stored name never includes the at-sign.
    pub fn agent_name(&self) -> Option<&str> {
        match &self.command {
            Command::Name(args) => Some(&args.alias),
            _ => None,
        }
    }

    pub fn name_pane_type(&self) -> Option<crate::PaneType> {
        match &self.command {
            Command::Name(args) => args.pane_type,
            _ => None,
        }
    }

    /// The persona to save while naming. `None` keeps the saved one; `--generic`
    /// is the empty description that clears it.
    pub fn name_persona(&self) -> Option<&str> {
        match &self.command {
            Command::Name(args) if args.generic => Some(""),
            Command::Name(args) => args.persona.as_deref(),
            _ => None,
        }
    }
    pub fn terminal_attempt(&self) -> Option<&str> {
        match &self.command {
            Command::TerminalExecute { attempt_id } => Some(attempt_id),
            _ => None,
        }
    }

    pub fn naming_ui(&self) -> Option<(bool, UiMode)> {
        match self.command {
            Command::Ui {
                command: UiCommand::Launch { mode },
            } => Some((true, mode)),
            Command::Ui {
                command: UiCommand::Run { mode },
            } => Some((false, mode)),
            _ => None,
        }
    }

    pub fn shortcuts_config(&self) -> Option<Option<&Path>> {
        match &self.command {
            Command::Ui {
                command: UiCommand::InstallShortcuts { config },
            } => Some(config.as_deref()),
            _ => None,
        }
    }

    pub fn dashboard_open_browser(&self) -> Option<bool> {
        match &self.command {
            Command::Dashboard(args) => Some(!args.no_open),
            _ => None,
        }
    }

    pub fn dashboard_tailscale(&self) -> Option<bool> {
        match &self.command {
            Command::Dashboard(args) => args.tailscale.as_deref().map(|mode| mode != "off"),
            _ => None,
        }
    }

    pub fn dashboard_idle(&self) -> Option<crate::dashboard::idle::Stop> {
        match &self.command {
            Command::Dashboard(args) => args.idle,
            _ => None,
        }
    }

    pub fn dashboard_ui(&self) -> Option<&Path> {
        match &self.command {
            Command::Dashboard(args) => args.ui.as_deref(),
            Command::DashboardServer { ui, .. } => ui.as_deref(),
            _ => None,
        }
    }

    pub fn dashboard_inherit_claim(&self) -> bool {
        matches!(
            self.command,
            Command::DashboardServer {
                inherit_claim: true,
                ..
            }
        )
    }

    pub fn is_dashboard_server(&self) -> bool {
        matches!(self.command, Command::DashboardServer { .. })
    }

    pub fn dashboard_observer(&self) -> Option<(&str, Option<u16>, Option<u16>)> {
        match &self.command {
            Command::DashboardObserverGuard {
                terminal,
                rows,
                cols,
            } => Some((terminal, *rows, *cols)),
            _ => None,
        }
    }

    pub fn is_reset_tour(&self) -> bool {
        matches!(
            self.command,
            Command::Ui {
                command: UiCommand::ResetTour
            }
        )
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Open a naming, name-management, Doctor, agent status, or tour popup.
    Ui {
        #[command(subcommand)]
        command: UiCommand,
    },
    #[command(hide = true)]
    TerminalExecute { attempt_id: String },
    /// Inspect handoff progress, partial results, or a proposed send.
    Handoff {
        #[command(subcommand)]
        command: HandoffCommand,
    },
    /// Schedule a wake for this exact Agent Session.
    Reminder {
        #[command(subcommand)]
        command: ReminderCommand,
    },
    /// Manage saved groups of agent mentions.
    Group {
        #[command(subcommand)]
        command: GroupCommand,
    },
    /// Name this pane; detect a terminal or agent, or choose --type explicitly.
    Name(NameArgs),
    /// Activate Namedrop for this Herdr space after confirmation.
    Activate,
    /// Install Namedrop's Rex module and shared agent packages.
    Install {
        #[arg(long, conflicts_with = "remove")]
        print_config: bool,
        #[arg(long)]
        remove: bool,
    },
    /// Deactivate Namedrop for this Herdr space while preserving its data.
    Deactivate,
    /// Inspect collaboration health without changing state.
    Doctor,
    /// Permanently purge this space's Namedrop data after confirmation.
    Purge,
    /// Describe agent-facing operations, input schemas, and examples.
    Describe(DescribeArgs),
    /// Create and manage agent names in this Herdr space.
    Address {
        #[command(subcommand)]
        command: AddressCommand,
    },
    /// Send a collaboration message; leading mentions are its recipients.
    Send,
    /// Reply to a collaboration message.
    Reply,
    /// Answer a registration challenge for the agent in this pane.
    Register,
    /// Acknowledge a delivered attempt before substantive work.
    Ack,
    /// Finish a delivery attempt with an explicit no-reply disposition.
    Complete(CompleteArgs),
    /// Recover delivery envelopes this agent session still owes.
    Delivery {
        #[command(subcommand)]
        command: DeliveryCommand,
    },
    /// Publish a bounded working-context snapshot for named collaborators.
    Snapshot {
        #[command(subcommand)]
        command: SnapshotCommand,
    },
    /// Grant, revoke, inspect, and read bounded collaboration context.
    Context {
        #[command(subcommand)]
        command: ContextCommand,
    },
    /// Pause, resume, stop, or continue one collaboration thread.
    Thread {
        #[command(subcommand)]
        command: ThreadCommand,
    },
    /// Pause or resume all collaboration in this Herdr space.
    Space {
        #[command(subcommand)]
        command: SpaceCommand,
    },
    /// Recover after a plugin restart; ambiguous in-flight delivery attempts are held.
    Reconcile,
    /// Handle one Herdr lifecycle event.
    Event {
        #[command(subcommand)]
        command: EventCommand,
    },
    /// Open Channels for this workspace in your browser.
    #[command(name = "channels", alias = "dashboard")]
    Dashboard(DashboardArgs),
    /// The singleton dashboard server; `namedrop channels` starts it.
    #[command(hide = true)]
    DashboardServer {
        #[arg(long, value_name = "DIR")]
        ui: Option<PathBuf>,
        #[arg(long, hide = true)]
        inherit_claim: bool,
    },
    #[command(hide = true)]
    DashboardObserverGuard {
        terminal: String,
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..=256))]
        rows: Option<u16>,
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..=512))]
        cols: Option<u16>,
    },
    /// Runtime hooks installed for supported agents.
    #[command(hide = true)]
    Hook {
        #[command(subcommand)]
        command: HookCommand,
    },
    /// Rex's long-lived bridge, which Namedrop starts itself.
    #[command(hide = true)]
    Rex {
        #[command(subcommand)]
        command: RexCommand,
    },
    /// Herdr app integration commands, currently in beta.
    #[command(hide = true)]
    Hc {
        #[command(subcommand)]
        command: HcCommand,
    },
    /// The relay between this machine's Namedrop and another's, which
    /// Namedrop runs itself.
    #[command(hide = true)]
    Relay {
        #[command(subcommand)]
        command: RelayCommand,
    },
}

#[derive(Debug, Subcommand)]
enum RelayCommand {
    /// Decide one `namedrop.relay` call, read from stdin, for the Rex server
    /// `--endpoint` names, whose `host_id` is `--host-id`.
    Accept {
        #[arg(long)]
        host_id: String,
        /// The caller's machine, as the server named it in the principal.
        #[arg(long)]
        caller_host: Option<String>,
    },
    /// Deliver the items queued for the `rex hosts` label `--host`, and
    /// collect its replies, for the Rex server `--endpoint` names.
    Worker {
        #[arg(long)]
        host: String,
    },
}

#[derive(Debug, Subcommand)]
enum HcCommand {
    /// Run a Namedrop palette action in this process.
    Action {
        name: String,
        #[arg(long, value_name = "TERMINAL")]
        terminal: Option<String>,
    },
    /// Turn core events into lifecycle work.
    Bridge,
    /// Ensure the Herdr app integration is running.
    Ensure,
    /// Install the Herdr app integration.
    Install {
        #[arg(long)]
        remove: bool,
    },
}

#[derive(Debug, Subcommand)]
enum RexCommand {
    /// Survey every block's agent and session without activating or changing state.
    Sessions,
    /// Turn one Rex server's events, named by `--endpoint`, into lifecycle work.
    Bridge,
    /// Run a Namedrop palette action in this process.
    Action { name: String },
    /// Start the bridge only when this process was started by its Rex server.
    Ensure {
        #[arg(long, required = true)]
        from_server: bool,
    },
}

impl Command {
    fn operation(&self) -> &'static str {
        match self {
            Self::Ui {
                command: UiCommand::Launch { .. },
            } => "ui.launch",
            Self::Ui {
                command: UiCommand::Run { .. },
            } => "ui.run",
            Self::Ui {
                command: UiCommand::InstallShortcuts { .. },
            } => "ui.install-shortcuts",
            Self::Ui {
                command: UiCommand::ResetTour,
            } => "ui.reset-tour",
            Self::TerminalExecute { .. } => "terminal.execute",
            Self::Handoff { command } => command.operation(),
            Self::Group { command } => command.operation(),
            Self::Reminder { command } => command.operation(),
            Self::Name(_) => "name",
            Self::Activate => "activate",
            Self::Install { remove: true, .. } => "install.remove",
            Self::Install { .. } => "install",
            Self::Deactivate => "deactivate",
            Self::Doctor => "doctor",
            Self::Purge => "purge",
            Self::Describe(_) => "describe",
            Self::Address { command } => command.operation(),
            Self::Send => "send",
            Self::Reply => "reply",
            Self::Register => "register",
            Self::Ack => "ack",
            Self::Complete(args) => {
                let _ = args.no_reply;
                "complete"
            }
            Self::Delivery { command } => command.operation(),
            Self::Snapshot { command } => command.operation(),
            Self::Context { command } => command.operation(),
            Self::Thread { command } => command.operation(),
            Self::Space { command } => command.operation(),
            Self::Reconcile => "reconcile",
            Self::Event { command } => command.operation(),
            Self::Dashboard(_) => "dashboard",
            Self::DashboardServer { .. } => "dashboard.server",
            Self::DashboardObserverGuard { .. } => "dashboard.observer-guard",
            Self::Hook { command } => command.operation(),
            Self::Rex {
                command: RexCommand::Bridge,
            } => "rex.bridge",
            Self::Rex {
                command: RexCommand::Sessions,
            } => "rex.sessions",
            Self::Rex {
                command: RexCommand::Action { .. },
            } => "rex.action",
            Self::Rex {
                command: RexCommand::Ensure { .. },
            } => "rex.ensure",
            Self::Hc { command } => match command {
                HcCommand::Action { .. } => "hc.action",
                HcCommand::Bridge => "hc.bridge",
                HcCommand::Ensure => "hc.ensure",
                HcCommand::Install { remove: true } => "hc.install.remove",
                HcCommand::Install { remove: false } => "hc.install",
            },
            Self::Relay {
                command: RelayCommand::Accept { .. },
            } => "relay.accept",
            Self::Relay {
                command: RelayCommand::Worker { .. },
            } => "relay.worker",
        }
    }
}

#[derive(Debug, Subcommand)]
enum UiCommand {
    /// Add Namedrop's popup shortcuts without replacing any existing binding.
    #[command(alias = "install-status-shortcut")]
    InstallShortcuts {
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,
    },
    Launch {
        #[arg(value_enum)]
        mode: UiMode,
    },
    Run {
        #[arg(value_enum, default_value = "name")]
        mode: UiMode,
    },
    /// Show the Namedrop tour again the next time an agent pane is detected.
    ResetTour,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum UiMode {
    Name,
    Manage,
    Doctor,
    Status,
    Tour,
}

#[derive(Debug, Subcommand)]
enum HandoffCommand {
    Begin,
    Resolve,
    Adopt,
    /// Acknowledge a resolved warning after human review; preserves the outcome and report.
    Acknowledge,
    /// Acknowledge a warning the person asked this agent to review; needs their review grant.
    AcknowledgeGranted,
    Status,
    Results,
    Preview,
}
impl HandoffCommand {
    fn operation(&self) -> &'static str {
        match self {
            Self::Begin => "handoff.begin",
            Self::Resolve => "handoff.resolve",
            Self::Adopt => "handoff.adopt",
            Self::Acknowledge => "handoff.acknowledge",
            Self::AcknowledgeGranted => "handoff.acknowledge-granted",
            Self::Status => "handoff.status",
            Self::Results => "handoff.results",
            Self::Preview => "handoff.preview",
        }
    }
}

#[derive(Debug, Subcommand)]
enum GroupCommand {
    List,
    Set,
    Remove,
}
impl GroupCommand {
    fn operation(&self) -> &'static str {
        match self {
            Self::List => "group.list",
            Self::Set => "group.set",
            Self::Remove => "group.remove",
        }
    }
}

#[derive(Debug, Args)]
struct DashboardArgs {
    /// Open Channels through Tailscale Serve, or remove its owned handler with off.
    #[arg(long, num_args = 0..=1, default_missing_value = "on", value_parser = ["on", "off"])]
    tailscale: Option<String>,
    /// Stop the server this long after the last tab closes, or never. Saved
    /// until you change it. With Tailscale access on, the server never stops.
    #[arg(long, value_name = "MINUTES|never")]
    idle: Option<crate::dashboard::idle::Stop>,
    /// Print the URL without opening a browser.
    #[arg(long = "no-open")]
    no_open: bool,
    /// Serve a custom Channels app from this directory instead of embedded assets.
    #[arg(long, value_name = "DIR")]
    ui: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct NameArgs {
    /// The name to use in prompts, with or without a leading @.
    #[arg(value_name = "@NAME")]
    alias: String,
    /// Recipient type, independent of its name. Omit to detect or retain it.
    #[arg(long = "type", value_enum)]
    pane_type: Option<crate::PaneType>,
    /// What this agent specializes in. Omit to keep the saved persona.
    #[arg(long, value_name = "TEXT")]
    persona: Option<String>,
    /// Clear any saved persona; a Generic agent still takes ordinary work.
    #[arg(long, conflicts_with = "persona")]
    generic: bool,
}

#[derive(Debug, Args)]
struct DescribeArgs {
    /// One operation token, such as `send`; omit it to describe all operations.
    #[arg(value_name = "OPERATION-TOKEN")]
    operation: Option<String>,
}

#[derive(Debug, Args)]
struct CompleteArgs {
    /// Record the explicit no-reply disposition.
    #[arg(long, required = true)]
    no_reply: bool,
}

#[derive(Debug, Subcommand)]
enum AddressCommand {
    /// Create an agent name.
    Create,
    /// List this space's names and live agents.
    List,
    /// Bind a name to a live Herdr pane.
    Bind,
    /// Unbind a name from its pane.
    Unbind,
    /// Rename an agent.
    Rename,
    /// Remove an agent name and release its aliases.
    Remove,
    /// Retire a name while retaining message history.
    Retire,
    /// Set or clear an agent's persona; blank or null text means Generic.
    Persona,
    /// Release a reserved alias for reuse.
    ReleaseAlias,
    /// Enable delivery to a named agent.
    Enable,
    /// Disable delivery to a named agent.
    Disable,
    /// Let agents in other workspaces run commands in a named terminal.
    AllowRemote,
    /// Take back commands from other workspaces for a named terminal.
    DenyRemote,
}

impl AddressCommand {
    fn operation(&self) -> &'static str {
        match self {
            Self::Create => "address.create",
            Self::List => "address.list",
            Self::Bind => "address.bind",
            Self::Unbind => "address.unbind",
            Self::Rename => "address.rename",
            Self::Remove => "address.remove",
            Self::Retire => "address.retire",
            Self::Persona => "address.persona",
            Self::ReleaseAlias => "address.release-alias",
            Self::Enable => "address.enable",
            Self::Disable => "address.disable",
            Self::AllowRemote => "address.allow-remote",
            Self::DenyRemote => "address.deny-remote",
        }
    }
}

#[derive(Debug, Subcommand)]
enum DeliveryCommand {
    /// List outstanding envelopes this agent session still owes.
    Inbox,
    /// Cancel one held delivery after human confirmation; never retry or stop its agent.
    CancelHeld,
    /// Acknowledge a settled attempt's missing disposition after human confirmation, once its recipient is retired or its session was replaced.
    Acknowledge,
}

impl DeliveryCommand {
    fn operation(&self) -> &'static str {
        match self {
            Self::Inbox => "delivery.inbox",
            Self::CancelHeld => "delivery.cancel-held",
            Self::Acknowledge => "delivery.acknowledge",
        }
    }
}

#[derive(Debug, Subcommand)]
enum SnapshotCommand {
    /// Publish a working-context snapshot to named grantees.
    Publish,
}

impl SnapshotCommand {
    fn operation(&self) -> &'static str {
        match self {
            Self::Publish => "snapshot.publish",
        }
    }
}

#[derive(Debug, Subcommand)]
enum ContextCommand {
    Grant,
    Revoke,
    Inspect,
    Read,
}

impl ContextCommand {
    fn operation(&self) -> &'static str {
        match self {
            Self::Grant => "context.grant",
            Self::Revoke => "context.revoke",
            Self::Inspect => "context.inspect",
            Self::Read => "context.read",
        }
    }
}

#[derive(Debug, Subcommand)]
enum ThreadCommand {
    Pause,
    Resume,
    Stop,
    Continue,
}

impl ThreadCommand {
    fn operation(&self) -> &'static str {
        match self {
            Self::Pause => "thread.pause",
            Self::Resume => "thread.resume",
            Self::Stop => "thread.stop",
            Self::Continue => "thread.continue",
        }
    }
}

#[derive(Debug, Subcommand)]
enum SpaceCommand {
    Pause,
    Resume,
}

impl SpaceCommand {
    fn operation(&self) -> &'static str {
        match self {
            Self::Pause => "worktree.pause",
            Self::Resume => "worktree.resume",
        }
    }
}

#[derive(Debug, Subcommand)]
enum EventCommand {
    PaneLifecycle,
    AgentStatusChanged,
}

impl EventCommand {
    fn operation(&self) -> &'static str {
        match self {
            Self::PaneLifecycle => "event.pane-lifecycle",
            Self::AgentStatusChanged => "event.agent-status-changed",
        }
    }
}

#[derive(Debug, Subcommand)]
enum HookCommand {
    AgentStatusChanged,
    AgentStatusWorker,
    MailboxWake(HookArgs),
    Stop(HookArgs),
    #[command(hide = true)]
    StopWorker(HookArgs),
    SessionStart(HookArgs),
    UserPromptSubmit(HookArgs),
    Subagent(SubagentHookArgs),
}

impl HookCommand {
    fn operation(&self) -> &'static str {
        match self {
            Self::AgentStatusChanged => "hook.agent-status-changed",
            Self::AgentStatusWorker => "hook.agent-status-worker",
            Self::MailboxWake(_) => "hook.mailbox-wake",
            Self::Stop(_) => "hook.stop",
            Self::StopWorker(_) => "hook.stop-worker",
            Self::SessionStart(_) => "hook.session-start",
            Self::UserPromptSubmit(_) => "hook.user-prompt-submit",
            Self::Subagent(_) => "hook.subagent",
        }
    }
}

#[derive(Debug, Args)]
struct HookArgs {
    /// Plugin-owned state directory for this installed hook.
    #[arg(long, value_name = "PATH")]
    state_directory: PathBuf,
}

#[derive(Debug, Args)]
struct SubagentHookArgs {
    #[command(flatten)]
    hook: HookArgs,
    #[arg(long, value_enum)]
    runtime: HookRuntime,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum HookRuntime {
    ClaudeCode,
    Codex,
}

impl From<HookRuntime> for crate::AgentRuntime {
    fn from(value: HookRuntime) -> Self {
        match value {
            HookRuntime::ClaudeCode => Self::ClaudeCode,
            HookRuntime::Codex => Self::Codex,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn removed_hc_panel_commands_stay_out_of_the_cli() {
        use clap::Parser;
        for command in ["dock", "roster"] {
            assert!(super::Cli::try_parse_from(["namedrop", "hc", command]).is_err());
        }
    }
    use super::Cli;
    use clap::Parser;
    use toml_edit::DocumentMut;

    #[test]
    fn removed_view_commands_stay_out_of_the_cli() {
        for command in ["timeline", "conversation"] {
            assert!(
                Cli::try_parse_from(["namedrop", command]).is_err(),
                "removed command {command} was accepted"
            );
        }
    }

    #[test]
    fn channels_tailscale_modes_parse() {
        assert_eq!(
            Cli::try_parse_from(["namedrop", "channels", "--tailscale"])
                .unwrap()
                .dashboard_tailscale(),
            Some(true)
        );
        assert_eq!(
            Cli::try_parse_from(["namedrop", "channels", "--tailscale", "off"])
                .unwrap()
                .dashboard_tailscale(),
            Some(false)
        );
        assert_eq!(
            Cli::try_parse_from(["namedrop", "channels"])
                .unwrap()
                .dashboard_tailscale(),
            None
        );
        assert!(Cli::try_parse_from(["namedrop", "channels", "--tailscale", "anything"]).is_err());
    }

    #[test]
    fn channels_idle_takes_minutes_or_never_and_nothing_else() {
        use crate::dashboard::idle::Stop;
        let idle = |args: &[&str]| {
            Cli::try_parse_from([&["namedrop", "channels"], args].concat())
                .map(|cli| cli.dashboard_idle())
        };
        assert_eq!(idle(&[]).unwrap(), None);
        assert_eq!(idle(&["--idle", "never"]).unwrap(), Some(Stop::Never));
        assert_eq!(
            idle(&["--tailscale", "off", "--idle", "30"]).unwrap(),
            Some(Stop::AfterMinutes(30.try_into().unwrap()))
        );
        for refused in ["0", "soon", "1.5"] {
            let error = idle(&["--idle", refused]).unwrap_err().to_string();
            assert!(
                error.contains("`never` or a whole number of minutes"),
                "{error}"
            );
        }
    }

    #[test]
    fn channels_and_hidden_dashboard_alias_parse_identically() {
        let commands = ["channels", "dashboard"].map(|name| {
            Cli::try_parse_from(["namedrop", name, "--no-open", "--ui", "custom-app"]).unwrap()
        });
        for command in commands {
            assert_eq!(command.operation(), "dashboard");
            assert_eq!(command.dashboard_open_browser(), Some(false));
            assert_eq!(
                command.dashboard_ui(),
                Some(std::path::Path::new("custom-app"))
            );
        }
        let help = Cli::try_parse_from(["namedrop", "--help"])
            .unwrap_err()
            .to_string();
        assert!(help.contains("channels"), "{help}");
        assert!(!help.contains("dashboard"), "{help}");
    }

    #[test]
    fn plugin_manifest_declares_setup_update_and_maintenance_popups() {
        let source = include_str!("../herdr-plugin.toml");
        let manifest = source.parse::<DocumentMut>().unwrap();
        let panes = manifest["panes"].as_array_of_tables().unwrap();
        assert_eq!(
            panes
                .iter()
                .filter(|pane| entry_platforms(pane) == ["macos", "linux"])
                .map(|pane| (pane["id"].as_str(), pane["placement"].as_str()))
                .collect::<Vec<_>>(),
            [
                (Some("setup"), Some("tab")),
                (Some("update"), Some("tab")),
                (Some("naming"), Some("popup")),
                (Some("management"), Some("popup")),
                (Some("doctor"), Some("popup")),
                (Some("agent-status"), Some("popup")),
                (Some("tour"), Some("popup"))
            ]
        );
        assert!(Cli::try_parse_from(["namedrop", "ui", "launch", "name"]).is_ok());
        assert!(Cli::try_parse_from(["namedrop", "ui", "launch", "manage"]).is_ok());
        assert!(Cli::try_parse_from(["namedrop", "ui", "launch", "doctor"]).is_ok());
        assert!(Cli::try_parse_from(["namedrop", "ui", "launch", "status"]).is_ok());
        assert!(Cli::try_parse_from(["namedrop", "ui", "launch", "tour"]).is_ok());
        assert!(Cli::try_parse_from(["namedrop", "ui", "run", "tour"]).is_ok());
        let reset = Cli::try_parse_from(["namedrop", "ui", "reset-tour"]).unwrap();
        assert!(reset.is_reset_tour());
        assert!(Cli::try_parse_from(["namedrop", "ui", "install-shortcuts"]).is_ok());
        assert!(Cli::try_parse_from(["namedrop", "ui", "install-status-shortcut"]).is_ok());
    }

    fn entry_platforms(entry: &toml_edit::Table) -> Vec<&str> {
        entry["platforms"]
            .as_array()
            .expect("every manifest entry names its platforms")
            .iter()
            .map(|platform| platform.as_str().unwrap())
            .collect()
    }

    /// An entry's keys and their string values, whatever the layout.
    fn entry_values(entry: &toml_edit::Table) -> std::collections::BTreeMap<String, Vec<String>> {
        entry
            .iter()
            .map(|(key, item)| {
                let values = match item.as_array() {
                    Some(array) => array
                        .iter()
                        .map(|value| value.as_str().unwrap().to_owned())
                        .collect(),
                    None => vec![item.as_str().unwrap().to_owned()],
                };
                (key.to_owned(), values)
            })
            .collect()
    }

    /// Windows actions and events use Python. Herdr panes start the
    /// executable directly, including the two maintenance tabs.
    #[test]
    fn plugin_manifest_gives_each_launcher_entry_a_windows_twin() {
        let manifest = include_str!("../herdr-plugin.toml")
            .parse::<DocumentMut>()
            .unwrap();
        let platforms = |values: &[&str]| {
            values
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            manifest["platforms"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().unwrap())
                .collect::<Vec<_>>(),
            ["macos", "linux", "windows"]
        );
        let builds = manifest["build"].as_array_of_tables().unwrap();
        assert_eq!(
            builds.iter().map(entry_values).collect::<Vec<_>>(),
            [
                [
                    (
                        "command".to_owned(),
                        platforms(&["sh", "./scripts/build.sh"])
                    ),
                    ("platforms".to_owned(), platforms(&["macos", "linux"])),
                ]
                .into_iter()
                .collect(),
                [
                    (
                        "command".to_owned(),
                        platforms(&["python", "./scripts/build.py"])
                    ),
                    ("platforms".to_owned(), platforms(&["windows"])),
                ]
                .into_iter()
                .collect(),
            ]
        );
        for section in ["startup", "actions", "panes", "events"] {
            let entries = manifest[section].as_array_of_tables().unwrap();
            let (windows, unix): (Vec<_>, Vec<_>) = entries
                .iter()
                .map(entry_values)
                .partition(|entry| entry["platforms"] == ["windows"]);
            let (tabs, windows): (Vec<_>, Vec<_>) = windows.into_iter().partition(|entry| {
                entry.get("id").is_some_and(|ids| {
                    matches!(ids[0].as_str(), "setup-windows" | "update-windows")
                })
            });
            if matches!(section, "actions" | "panes") {
                assert_eq!(tabs.len(), 2);
                for (tab, mode) in tabs.iter().zip(["setup", "update"]) {
                    assert_eq!(tab["id"], [format!("{mode}-windows")]);
                    if section == "panes" {
                        assert_eq!(tab["placement"], ["tab"]);
                        assert_eq!(
                            tab["command"],
                            ["./bin/namedrop.exe", "--windows-tab", mode]
                        );
                    } else {
                        assert_eq!(
                            tab["command"],
                            ["python", "./scripts/run.py", "open-tab", mode]
                        );
                    }
                }
            } else {
                assert!(tabs.is_empty());
            }
            let twins = unix
                .into_iter()
                .filter_map(|mut entry| {
                    assert_eq!(entry["platforms"], ["macos", "linux"], "{section}");
                    let command = entry.get_mut("command").unwrap();
                    if command[..2] != ["sh", "./scripts/run.sh"] {
                        return None;
                    }
                    let launcher = if section == "panes" {
                        platforms(&["./bin/namedrop.exe"])
                    } else {
                        platforms(&["python", "./scripts/run.py"])
                    };
                    command.splice(..2, launcher);
                    entry.insert("platforms".to_owned(), platforms(&["windows"]));
                    if let Some(id) = entry.get_mut("id") {
                        id[0].push_str("-windows");
                    }
                    Some(entry)
                })
                .collect::<Vec<_>>();
            assert_eq!(windows, twins, "{section}");
        }
    }
}

#[derive(Debug, Subcommand)]
enum ReminderCommand {
    Set,
    List,
    Cancel,
}
impl ReminderCommand {
    fn operation(&self) -> &'static str {
        match self {
            Self::Set => "reminder.set",
            Self::List => "reminder.list",
            Self::Cancel => "reminder.cancel",
        }
    }
}
