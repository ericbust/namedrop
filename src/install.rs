use crate::installed_runtime::PackageLease;
use crate::mux::MuxKind;
use crate::{
    AgentRuntime, AttentionItemDraft, AttentionItemId, AttentionSourceKind, DiscoveredWorktree,
    LifecycleRuntime, MutationAttribution, StateStore, integration_package,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{ErrorKind, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use toml_edit::{DocumentMut, Item};

mod antigravity;
mod format;
mod object;
use crate::hook_adapter::HookAdapter;
mod claude_permissions;
pub(crate) mod codex_sandbox;
mod command;
pub(crate) mod transaction;
pub(crate) use claude_permissions::remove_claude_permissions;
pub(crate) use command::install_shell_command;

/// The marker that records this plugin's ownership and installed version of one
/// package directory. A pre-existing target without it belongs to somebody else.
const OWNERSHIP_MARKER_FILE: &str = ".namedrop-package.json";
const PACKAGE_OWNER: &str = "namedrop";
const INSTRUCTIONS_FILE: &str = "SKILL.md";
const DESCRIPTOR_FILE: &str = "tool.json";
const CODEX_MANIFEST_FILE: &str = ".codex-plugin/plugin.json";
const CLAUDE_MANIFEST_FILE: &str = ".claude-plugin/plugin.json";
const HOOKS_FILE: &str = "hooks/hooks.json";
const REVISION_SLOT: &str = "<namedrop-package-revision>";
const HOOK_SCRIPT_FILE: &str = "scripts/user-prompt-submit";
const STOP_SCRIPT_FILE: &str = "scripts/stop";
const SESSION_START_SCRIPT_FILE: &str = "scripts/session-start";
const PRE_TOOL_SCRIPT_FILE: &str = "scripts/pre-tool-use";
const SUBAGENT_SCRIPT_FILE: &str = "scripts/subagent";
const SUBAGENT_OWNERSHIP_FILE: &str = ".namedrop-subagent-hook.json";

#[derive(Clone, Copy)]
enum HookScript {
    Prompt,
    Session,
    Subagent,
    Stop,
    PreTool,
}
impl HookScript {
    fn file(self) -> &'static str {
        match self {
            Self::Prompt => HOOK_SCRIPT_FILE,
            Self::Session => SESSION_START_SCRIPT_FILE,
            Self::Subagent => SUBAGENT_SCRIPT_FILE,
            Self::Stop => STOP_SCRIPT_FILE,
            Self::PreTool => PRE_TOOL_SCRIPT_FILE,
        }
    }
    fn render(
        self,
        runtime: AgentRuntime,
        executable: &Path,
        state: &Path,
        hosts: crate::installed_runtime::packages::Hosts,
    ) -> Result<String, String> {
        HookAdapter::for_runtime(runtime).script(self, runtime, executable, state, hosts)
    }
}
const HOOK_SCRIPTS: [HookScript; 4] = [
    HookScript::Prompt,
    HookScript::Session,
    HookScript::Subagent,
    HookScript::Stop,
];
const HOOK_EVENTS: [(&str, HookScript, bool); 9] = [
    ("SessionStart", HookScript::Session, false),
    ("UserPromptSubmit", HookScript::Prompt, false),
    ("SubagentStart", HookScript::Subagent, true),
    ("SubagentStop", HookScript::Subagent, true),
    ("Stop", HookScript::Stop, false),
    ("Stop", HookScript::Subagent, true),
    ("SessionEnd", HookScript::Subagent, true),
    ("SessionStart", HookScript::Subagent, true),
    ("UserPromptSubmit", HookScript::Subagent, true),
];
const MARKETPLACE_FILE: &str = ".agents/plugins/marketplace.json";
const CODEX_RULES_MARKER: &str = "# Managed by Namedrop: collaboration command permissions.\n";
const INSTALLED_COMMAND_MARKER: &str = "<!-- namedrop-installed-command -->";
const PACKAGE_DIRECTORIES: [&str; 6] = [
    ".agents",
    ".agents/plugins",
    ".claude-plugin",
    ".codex-plugin",
    "hooks",
    "scripts",
];
const CODEX_SNAPSHOT_FILES: [&str; 4] = [
    CODEX_MANIFEST_FILE,
    INSTRUCTIONS_FILE,
    DESCRIPTOR_FILE,
    HOOKS_FILE,
];

/// Runtime configuration resolved at the CLI boundary. Library callers default
/// to directories under their explicit home, independent of process settings.
#[derive(Clone, Copy, Default)]
pub struct AgentConfigDirectories<'a> {
    pub claude: Option<&'a Path>,
    pub codex: Option<&'a Path>,
    /// `XDG_CONFIG_HOME`, which holds the install record.
    pub config: Option<&'a Path>,
}
impl AgentConfigDirectories<'_> {
    pub(crate) fn claude(self, home: &Path) -> PathBuf {
        self.claude
            .map(Path::to_owned)
            .unwrap_or_else(|| home.join(".claude"))
    }
    pub(crate) fn codex(self, home: &Path) -> PathBuf {
        self.codex
            .map(Path::to_owned)
            .unwrap_or_else(|| home.join(".codex"))
    }
    /// Where the installer records the state directory it bakes into the
    /// hook wrappers.
    pub(crate) fn install_record(self, home: &Path) -> PathBuf {
        crate::locator::install_record(home)
    }
}

/// The home and agent config directories a process inherited. The CLI and
/// the deferred worker read them the same way.
#[derive(Default)]
pub struct InheritedDirectories {
    home: Option<PathBuf>,
    claude: Option<PathBuf>,
    codex: Option<PathBuf>,
    config: Option<PathBuf>,
}
impl InheritedDirectories {
    pub fn from_environment() -> Self {
        Self {
            home: std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute()),
            claude: std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from),
            codex: std::env::var_os("CODEX_HOME").map(PathBuf::from),
            config: std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute()),
        }
    }
    pub fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }
    pub fn agent_config(&self) -> AgentConfigDirectories<'_> {
        AgentConfigDirectories {
            claude: self.claude.as_deref(),
            codex: self.codex.as_deref(),
            config: self.config.as_deref(),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CodexMarketplaceConfiguration {
    Missing,
    Matching,
    Conflicting,
}

/// The path components each supported runtime already discovers skills under,
/// relative to an installation root: the user's home directory in production and
/// an isolated root in tests.
fn package_components(runtime: AgentRuntime) -> &'static [&'static str] {
    HookAdapter::components(runtime)
}

/// The dedicated package directory for a packaged runtime under an installation root.
pub fn package_directory(root: &Path, runtime: AgentRuntime) -> PathBuf {
    package_components(runtime)
        .iter()
        .fold(root.to_path_buf(), |path, component| path.join(component))
}

pub(crate) fn package_present(directory: &Path) -> bool {
    verify_ownership(directory).is_ok() && directory.join(INSTRUCTIONS_FILE).is_file()
}

/// The shared user-level package directories, in the order the activation
/// confirmation discloses them.
fn user_package_directories(home_directory: &Path) -> Vec<(AgentRuntime, PathBuf)> {
    AgentRuntime::PACKAGED
        .iter()
        .copied()
        .filter(|runtime| HookAdapter::for_runtime(*runtime).available_on(home_directory))
        .map(|runtime| (runtime, package_directory(home_directory, runtime)))
        .collect()
}

/// The disclosure the first Worktree activation must show before anything is
/// written, naming both shared user-level targets.
pub fn disclosed_user_package_targets(
    home_directory: Option<&Path>,
    config: AgentConfigDirectories<'_>,
) -> String {
    let Some(home_directory) = home_directory else {
        return "unavailable: no user home directory resolved".to_owned();
    };
    let packages = user_package_directories(home_directory)
        .iter()
        .map(|(runtime, directory)| format!("{}: {}", runtime.as_str(), directory.display()))
        .collect::<Vec<_>>()
        .join(", ");
    let codex_home = config.codex(home_directory);
    let claude_settings = claude_permissions::settings_path(&config.claude(home_directory))
        .unwrap_or_else(|_| home_directory.join(".claude/settings.json"));
    let antigravity = if HookAdapter::Antigravity.available_on(home_directory) {
        format!(
            ", Antigravity hooks and settings (legacy Namedrop rule cleanup) under {}",
            home_directory.join(".gemini").display()
        )
    } else {
        String::new()
    };
    format!(
        "{packages}, Claude collaboration permissions: {}, Codex collaboration permissions: {}, Codex deferred-command writable root in {}, shell command: {}, PATH entries in zsh/bash startup files{antigravity}",
        claude_settings.display(),
        codex_home.join("rules/namedrop.rules").display(),
        codex_home.join("config.toml").display(),
        home_directory.join(".local/bin/namedrop").display()
    )
}

/// What a package install writes outside its state directory, as
/// (what, where) pairs, from the paths its writers use. `namedrop install`
/// lists these before it writes and reports them after.
pub(crate) fn package_targets(
    home: &Path,
    config: AgentConfigDirectories<'_>,
) -> Vec<(&'static str, PathBuf)> {
    let mut targets = vec![("Shell command", home.join(".local/bin/namedrop"))];
    for file in command::shell_startup_files(home) {
        targets.push(("PATH lines", file));
    }
    for (runtime, directory) in user_package_directories(home) {
        targets.push((
            match runtime {
                AgentRuntime::Codex => "Codex package",
                AgentRuntime::ClaudeCode => "Claude Code package",
                AgentRuntime::Antigravity => "Antigravity CLI package",
            },
            directory,
        ));
    }
    if let Ok(settings) = claude_permissions::settings_path(&config.claude(home)) {
        targets.push(("Claude Code permissions", settings));
    }
    targets.push(("Codex rules, sandbox root and plugin", config.codex(home)));
    if HookAdapter::Antigravity.available_on(home) {
        targets.push(("Antigravity hooks", home.join(".gemini/config/hooks.json")));
        targets.push((
            "Antigravity settings (legacy Namedrop rule cleanup)",
            home.join(".gemini/antigravity-cli/settings.json"),
        ));
    }
    targets.push((
        "Install records",
        crate::locator::install_record(home)
            .parent()
            .expect("the install record has a directory")
            .to_owned(),
    ));
    targets
}

/// Read-only repair guidance. The Herdr activation runner applies supported
/// Codex install steps automatically; hook trust remains a human action.
pub(crate) fn user_hook_activation_guidance(
    home_directory: Option<&Path>,
    config: AgentConfigDirectories<'_>,
    kind: crate::mux::MuxKind,
) -> Value {
    let mut codex_cache_current = false;
    let mut codex_migration_ready = false;
    let codex_steps = match home_directory {
        Some(home_directory) => {
            let package = package_directory(home_directory, AgentRuntime::Codex);
            if let Some(package_text) = package.to_str() {
                let (marketplace, plugin_current, plugin_enabled) =
                    codex_plugin_configuration(home_directory, &package, config);
                codex_cache_current =
                    marketplace == CodexMarketplaceConfiguration::Matching && plugin_current;
                codex_migration_ready = codex_cache_current || plugin_enabled == Some(false);
                let mut steps = Vec::new();
                if marketplace == CodexMarketplaceConfiguration::Conflicting {
                    steps.push("codex plugin marketplace remove namedrop --json".to_owned());
                }
                if marketplace != CodexMarketplaceConfiguration::Matching {
                    steps.push(format!(
                        "codex plugin marketplace add {} --json",
                        shell_single_quote(package_text)
                    ));
                }
                if marketplace != CodexMarketplaceConfiguration::Matching || !plugin_current {
                    steps.push("codex plugin add namedrop@namedrop --json".to_owned());
                }
                steps.push("Start a new Codex session and approve Namedrop in /hooks if prompted, including changed SubagentStart, SubagentStop, Stop and SessionEnd hooks. Verify a request and reply; doctor alone cannot verify hooks.".to_owned());
                json!(steps)
            } else {
                json!(["resolve an absolute UTF-8 HOME before activating the Codex plugin"])
            }
        }
        None => json!(["resolve an absolute HOME before activating the Codex plugin"]),
    };
    let mut guidance = json!({
        "codex": {
            "status": "human_action_required",
            "cache_current": codex_cache_current,
            "migration_ready": codex_migration_ready,
            "steps": codex_steps
        },
        "claude-code": {
            "status": "loads_next_session",
            "steps": ["Start a new Claude Code session or run /reload-plugins. Verify a request and reply; doctor alone cannot verify hooks."]
        }
    });
    guidance["antigravity"] = json!({
        "status": "loads_next_session",
        "steps": match kind {
            MuxKind::Herdr => vec!["Install the Herdr native integration with herdr integration install antigravity-cli.", "Start a new Antigravity session, then type a first prompt so the session binds."],
            MuxKind::Rex | MuxKind::Hc => vec!["Start a new Antigravity session, then type a first prompt so the session binds."]
        }
    });
    if let Some(advice) = crate::codex_app_server::observe(home_directory, config).advice(kind) {
        guidance["codex"]["app_server"] = advice;
    }
    guidance
}

pub(crate) fn native_session_setup(runtime: AgentRuntime, kind: crate::mux::MuxKind) -> Value {
    match kind {
        MuxKind::Herdr => {}
        MuxKind::Rex | MuxKind::Hc => {
            return json!({
                "status": "session_identity_missing",
                "explanation": kind.text("", "Namedrop has no session identity for this Rex pane. Submit the first prompt, then check registration. If identity is still missing after a turn, run Activate Namedrop again and restart the agent so it loads the Namedrop hooks.", "Namedrop has no session identity for this Herdr app pane. Submit the first prompt, then check registration. If identity is still missing after a turn, run Activate Namedrop again and restart the agent so it loads the Namedrop hooks.")
            });
        }
    }
    let host_runtime = match runtime {
        AgentRuntime::Codex => "codex",
        AgentRuntime::ClaudeCode => "claude",
        AgentRuntime::Antigravity => "antigravity-cli",
    };
    let explanation = match runtime {
        AgentRuntime::Codex => {
            "Herdr has not reported a native agent session identity. A fresh Codex can show its composer before running SessionStart; submit your first prompt in that pane, then check registration. Mentions stay queued until the real session is registered. If identity is still missing after a turn, install/update the Herdr native integration, restart Codex and approve its native hooks if requested."
        }
        AgentRuntime::Antigravity => {
            "Antigravity binds its session when the first prompt is typed. Install the Herdr native integration with herdr integration install antigravity-cli, start a new session, then type a first prompt so the session binds."
        }
        AgentRuntime::ClaudeCode => {
            "Herdr has not reported a native agent session identity. For a new setup, install the Herdr native integration, then restart the agent and approve its native hooks if requested."
        }
    };
    json!({
        "status":"session_identity_missing",
        "command":["herdr","integration","install",host_runtime],
        "explanation": explanation,
    })
}

/// Reads Codex's persisted configuration and versioned plugin snapshot without
/// invoking Codex or mutating its shared state. Missing, unreadable, malformed,
/// stale, or mismatched state is treated conservatively as setup still being
/// required.
fn codex_plugin_configuration(
    home_directory: &Path,
    package: &Path,
    config: AgentConfigDirectories<'_>,
) -> (CodexMarketplaceConfiguration, bool, Option<bool>) {
    let codex_home = config.codex(home_directory);
    if !codex_home.is_absolute() {
        return (CodexMarketplaceConfiguration::Missing, false, None);
    }
    let config = match fs::read_to_string(codex_home.join("config.toml")) {
        Ok(config) => config,
        Err(error) => {
            return (
                CodexMarketplaceConfiguration::Missing,
                false,
                (error.kind() == ErrorKind::NotFound).then_some(false),
            );
        }
    };
    let Ok(document) = config.parse::<DocumentMut>() else {
        return (CodexMarketplaceConfiguration::Missing, false, None);
    };
    let marketplace = document
        .get("marketplaces")
        .and_then(|marketplaces| marketplaces.get(PACKAGE_OWNER));
    let marketplace = match marketplace {
        None => CodexMarketplaceConfiguration::Missing,
        Some(marketplace)
            if marketplace.get("source_type").and_then(Item::as_str) == Some("local")
                && marketplace
                    .get("source")
                    .and_then(Item::as_str)
                    .is_some_and(|source| {
                        paths_resolve_to_same_target(Path::new(source), package)
                    }) =>
        {
            CodexMarketplaceConfiguration::Matching
        }
        Some(_) => CodexMarketplaceConfiguration::Conflicting,
    };
    let plugin_enabled = match document.get("plugins") {
        None => Some(false),
        Some(plugins) if plugins.as_table_like().is_some() => plugins
            .get("namedrop@namedrop")
            .map_or(Some(false), |plugin| {
                plugin.get("enabled").and_then(Item::as_bool)
            }),
        Some(_) => None,
    };
    let current_snapshot = fs::read(package.join(CODEX_MANIFEST_FILE))
        .ok()
        .and_then(|manifest| {
            let version = serde_json::from_slice::<Value>(&manifest)
                .ok()?
                .get("version")?
                .as_str()?
                .to_owned();
            let cached_package = codex_home
                .join("plugins/cache")
                .join(PACKAGE_OWNER)
                .join(PACKAGE_OWNER)
                .join(version);
            codex_snapshot_matches(package, &cached_package).then_some(())
        })
        .is_some();
    (
        marketplace,
        plugin_enabled == Some(true) && current_snapshot,
        plugin_enabled,
    )
}

fn codex_snapshot_matches(installed: &Path, cached: &Path) -> bool {
    CODEX_SNAPSHOT_FILES
        .into_iter()
        .chain(HOOK_SCRIPTS.map(HookScript::file))
        .all(|relative| {
            fs::read(installed.join(relative))
                .ok()
                .zip(fs::read(cached.join(relative)).ok())
                .is_some_and(|(installed, cached)| installed == cached)
        })
        && HOOK_SCRIPTS
            .into_iter()
            .map(HookScript::file)
            .all(|script| {
                fs::metadata(cached.join(script)).is_ok_and(|metadata| {
                    metadata.is_file() && metadata.permissions().mode() & 0o100 != 0
                })
            })
}

fn paths_resolve_to_same_target(configured: &Path, installed: &Path) -> bool {
    configured == installed
        || fs::canonicalize(configured)
            .ok()
            .zip(fs::canonicalize(installed).ok())
            .is_some_and(|(configured, installed)| configured == installed)
}

/// Installs one runtime's Agent Integration package under `root`, writing only
/// the Agent Integration and its owned dual-runtime plugin, and only where the
/// installed content differs from the packaged content.
///
/// A pre-existing target this plugin does not own is a conflict: a non-directory
/// target, a symbolic link anywhere along the owned path, or a directory without
/// the ownership marker is refused without being followed or modified. `root`
/// itself is a trusted base rather than part of the owned path: a user whose home
/// directory is a symbolic link must have the package installed where their
/// runtime resolves `~/.agents` and `~/.claude`, which is through that link, and
/// an attacker who could substitute `root` already controls this process's whole
/// environment. Everything the plugin claims to own below `root` is checked.
///
/// Atomicity is per file, which is the unit the specification names: each owned
/// file is replaced by an atomic rename, so no reader sees a half-written file.
/// The files are published in independent renames rather than one transaction,
/// so a crash mid-refresh can leave a mixed-version package. That state is
/// inert — only the marker's `owner` is ever read for a decision, and staleness
/// is detected by comparing content — and the marker is published first so the
/// package stays one this plugin owns and the next lifecycle event completes it.
pub fn install_integration_package(
    root: &Path,
    runtime: AgentRuntime,
    executable: &Path,
    state_directory: &Path,
) -> Result<PathBuf, String> {
    let lease = crate::installed_runtime::package_guard(
        Some(root),
        state_directory,
        crate::installed_runtime::Writer::Activation,
    )?;
    install_integration_package_with_config(
        &lease,
        root,
        runtime,
        executable,
        state_directory,
        AgentConfigDirectories::default(),
    )
}

pub(crate) fn install_integration_package_with_config(
    lease: &PackageLease,
    root: &Path,
    runtime: AgentRuntime,
    executable: &Path,
    state_directory: &Path,
    config: AgentConfigDirectories<'_>,
) -> Result<PathBuf, String> {
    if runtime == AgentRuntime::Antigravity {
        let directory = package_directory(root, runtime);
        if !antigravity::installed(root) {
            return Ok(directory);
        }
        return match install_package(lease, root, runtime, executable, state_directory, config) {
            Ok(path) => Ok(path),
            Err(error) => {
                eprintln!(
                    "Namedrop skipped Antigravity integration: {error}; activate Namedrop again, then check Doctor."
                );
                Ok(directory)
            }
        };
    }
    install_package(lease, root, runtime, executable, state_directory, config)
}

fn install_package(
    lease: &PackageLease,
    root: &Path,
    runtime: AgentRuntime,
    executable: &Path,
    state_directory: &Path,
    config: AgentConfigDirectories<'_>,
) -> Result<PathBuf, String> {
    lease.require_write()?;
    let PreparedPackage {
        directory,
        files,
        codex_policy,
        antigravity_config,
    } = prepare_integration_package(root, runtime, executable, state_directory, config)?;
    fs::create_dir_all(&directory)
        .map_err(|error| conflict(&directory, &format!("cannot be created: {error}")))?;
    for relative in PACKAGE_DIRECTORIES {
        let path = directory.join(relative);
        fs::create_dir(&path)
            .or_else(|error| {
                if error.kind() == ErrorKind::AlreadyExists {
                    Ok(())
                } else {
                    Err(error)
                }
            })
            .map_err(|error| conflict(&path, &format!("cannot be created: {error}")))?;
    }
    // Publish ownership first so an interrupted refresh can be completed later.
    for (name, contents, mode) in files {
        replace_if_changed(lease, &directory.join(name), &contents, mode)?;
    }
    if let Some((path, contents)) = codex_policy {
        fs::create_dir_all(path.parent().expect("policy has a parent"))
            .map_err(|error| conflict(&path, &format!("cannot create rules directory: {error}")))?;
        replace_if_changed(lease, &path, &contents, Some(0o600))?;
    }
    if let Some(prepared) = antigravity_config {
        prepared.install(lease, &directory)?;
    }
    if runtime == AgentRuntime::ClaudeCode
        && let Err(error) = claude_permissions::refresh(
            lease,
            root,
            &config.claude(root),
            executable,
            state_directory,
        )
    {
        eprintln!(
            "Namedrop skipped Claude Code permissions: {error}; {}",
            claude_permissions::REPAIR_GUIDANCE
        );
    }
    // Only a Rex block's CLI reads the record, so Herdr's install never
    // fails for it.
    let record = config.install_record(root);
    if let Err(error) = crate::locator::write_install_record(lease, &record, state_directory) {
        eprintln!(
            "Namedrop could not record its state directory in {}: {error}",
            record.display()
        );
    }
    Ok(directory)
}

struct PreparedPackage {
    directory: PathBuf,
    files: Vec<(&'static str, String, Option<u32>)>,
    codex_policy: Option<(PathBuf, String)>,
    antigravity_config: Option<antigravity::Prepared>,
}

/// The same ownership, content and permission contract feeds installation and
/// read-only diagnosis. Preparing it never creates directories or files.
fn prepare_integration_package(
    root: &Path,
    runtime: AgentRuntime,
    executable: &Path,
    state_directory: &Path,
    config: AgentConfigDirectories<'_>,
) -> Result<PreparedPackage, String> {
    if !executable.is_absolute() {
        return Err(format!(
            "the {} Agent Integration hook requires an absolute executable path, not {}",
            runtime.as_str(),
            executable.display()
        ));
    }
    if !state_directory.is_absolute() {
        return Err(format!(
            "the {} Agent Integration hook requires an absolute state directory, not {}",
            runtime.as_str(),
            state_directory.display()
        ));
    }
    if runtime == AgentRuntime::ClaudeCode {
        validate_claude_permission_paths(executable, state_directory)?;
    }
    let directory = verified_package_directory(root, runtime)?;
    let package = integration_package(runtime);
    let kind = crate::installed_runtime::packages::prose_kind(root, state_directory)
        .unwrap_or(MuxKind::Herdr);
    let hosts = crate::installed_runtime::packages::hosts(root, state_directory);
    let instructions = installed_instructions(
        package.instructions,
        runtime,
        executable,
        state_directory,
        kind,
        hosts,
    )?;
    let descriptor = crate::integration::catalog_prose_for(kind, package.tool_descriptor);
    let adapter = HookAdapter::for_runtime(runtime);
    let hooks = adapter.hooks(&directory)?;
    let scripts = adapter
        .scripts()
        .iter()
        .copied()
        .map(|script| {
            Ok((
                script.file(),
                script.render(runtime, executable, state_directory, hosts)?,
                Some(0o700),
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let mut files = vec![
        (OWNERSHIP_MARKER_FILE, ownership_marker(), None),
        (INSTRUCTIONS_FILE, instructions, None),
        (DESCRIPTOR_FILE, descriptor, None),
        (HOOKS_FILE, hooks, None),
    ];
    files.extend(scripts);
    adapter.metadata(&mut files);
    let revision = package_revision(
        &files
            .iter()
            .map(|(name, content, _)| (*name, content.as_str()))
            .collect::<Vec<_>>(),
    );
    for (_, content, _) in &mut files {
        *content = content.replace(REVISION_SLOT, &revision);
    }
    verify_owned_plugin_targets(&directory, &files)?;
    let codex_policy = if runtime == AgentRuntime::Codex {
        Some(prepare_codex_policy(
            &config.codex(root),
            executable,
            state_directory,
        )?)
    } else {
        None
    };
    let antigravity_config =
        adapter.configuration(root, &directory, executable, state_directory)?;
    Ok(PreparedPackage {
        directory,
        files,
        codex_policy,
        antigravity_config,
    })
}

pub(crate) fn inspect_integration_package(
    home: Option<&Path>,
    runtime: AgentRuntime,
    state: &Path,
    config: AgentConfigDirectories<'_>,
    worktree: Option<&Path>,
) -> Result<(), String> {
    if runtime == AgentRuntime::Codex
        && let Some(worktree) = worktree
    {
        codex_sandbox::check_worktree(state, worktree)?;
    }
    let home = home.ok_or("no absolute user home directory is available")?;
    if runtime == AgentRuntime::Antigravity && !antigravity::installed(home) {
        return Ok(());
    }
    let executable = PathBuf::from(crate::collaboration_executable()?);
    let prepared = prepare_integration_package(home, runtime, &executable, state, config)?;
    for (name, contents, mode) in prepared.files {
        inspect_installed_file(&prepared.directory.join(name), &contents, mode)?;
    }
    if let Some((path, contents)) = prepared.codex_policy {
        inspect_installed_file(&path, &contents, Some(0o600))?;
    }
    if runtime == AgentRuntime::Codex {
        codex_sandbox::inspect(&config.codex(home), state)?;
    }
    HookAdapter::for_runtime(runtime).inspect_configuration(
        home,
        &prepared.directory,
        &executable,
        state,
    )?;
    if runtime == AgentRuntime::ClaudeCode {
        claude_permissions::inspect(home, &config.claude(home), &executable, state)?;
    }
    Ok(())
}

/// The state directory the install record names, when an installed
/// SessionStart wrapper bakes another one. Doctor reports it, because a Rex
/// block's CLI would then open a directory its hooks never write.
pub(crate) fn install_record_mismatch(
    home: &Path,
    config: AgentConfigDirectories<'_>,
) -> Option<(PathBuf, PathBuf)> {
    let record = config.install_record(home);
    let recorded = crate::locator::read_install_record(&record)?;
    packages_bake_another_state(home, &recorded).then_some((record, recorded))
}

/// Whether an installed SessionStart wrapper bakes another state directory
/// than `state`.
pub(crate) fn packages_bake_another_state(home: &Path, state: &Path) -> bool {
    let Some(baked) = state
        .to_str()
        .map(|state| format!("--state-directory {}", shell_single_quote(state)))
    else {
        return false;
    };
    AgentRuntime::PACKAGED
        .iter()
        .copied()
        .filter_map(|runtime| {
            fs::read_to_string(package_directory(home, runtime).join(SESSION_START_SCRIPT_FILE))
                .ok()
        })
        .any(|wrapper| !wrapper.contains(&baked))
}

/// Each installed SessionStart or UserPromptSubmit wrapper that sets no
/// `NAMEDROP_HOOK_RUNTIME`, as one installed before it existed. Its hooks
/// never bind a session in a Rex block, so Doctor names them there.
pub(crate) fn wrappers_without_runtime(home: &Path) -> Vec<PathBuf> {
    AgentRuntime::PACKAGED
        .iter()
        .copied()
        .flat_map(|runtime| {
            [SESSION_START_SCRIPT_FILE, HOOK_SCRIPT_FILE]
                .map(|file| package_directory(home, runtime).join(file))
        })
        .filter(|path| {
            fs::read_to_string(path).is_ok_and(|wrapper| {
                !wrapper.contains(&format!("{}=", crate::mux::home::HOOK_RUNTIME))
            })
        })
        .collect()
}

fn inspect_installed_file(path: &Path, expected: &str, mode: Option<u32>) -> Result<(), String> {
    let actual =
        fs::read(path).map_err(|error| conflict(path, &format!("cannot be read: {error}")))?;
    if actual != expected.as_bytes() {
        return Err(conflict(
            path,
            "does not match the current Namedrop executable and state; activate again to refresh it",
        ));
    }
    if let Some(mode) = mode {
        let metadata = fs::metadata(path).map_err(|error| conflict(path, &error.to_string()))?;
        if metadata.permissions().mode() & 0o777 != mode {
            return Err(conflict(
                path,
                "has incorrect permissions; activate again to repair them",
            ));
        }
    }
    Ok(())
}

pub(crate) fn codex_configuration_current(home: &Path, config: AgentConfigDirectories<'_>) -> bool {
    let (marketplace, current, _) =
        codex_plugin_configuration(home, &package_directory(home, AgentRuntime::Codex), config);
    marketplace == CodexMarketplaceConfiguration::Matching && current
}

fn collaboration_permission_operations() -> impl Iterator<Item = Vec<String>> {
    let catalog = crate::operation_catalog();
    catalog
        .operations
        .iter()
        .chain(
            catalog
                .management_operations
                .iter()
                .filter(|operation| operation.automatic_permission),
        )
        .map(|operation| operation.argv.clone())
}

/// Complete argv prefixes are the shared data shape for host permission rules.
pub(crate) fn collaboration_permission_patterns(
    executable: &Path,
    state: &Path,
) -> Vec<Vec<String>> {
    collaboration_permission_operations()
        .map(|argv| {
            let mut pattern = vec![
                executable.to_string_lossy().into_owned(),
                "--plugin-state".to_owned(),
                state.to_string_lossy().into_owned(),
            ];
            pattern.extend(argv);
            pattern
        })
        .collect()
}

fn validate_claude_permission_paths(executable: &Path, state: &Path) -> Result<(), String> {
    if executable.to_string_lossy().contains('*') || state.to_string_lossy().contains('*') {
        return Err("Claude Code permission paths must not contain a wildcard (*)".to_owned());
    }
    Ok(())
}

fn claude_allow_rules(executable: &Path, state: &Path) -> Result<Vec<String>, String> {
    validate_claude_permission_paths(executable, state)?;
    let mut rules: Vec<String> = collaboration_permission_patterns(executable, state)
        .into_iter()
        .map(|pattern| {
            format!(
                "Bash({} --plugin-state {} {} *)",
                shell_single_quote(&pattern[0]),
                shell_single_quote(&pattern[2]),
                pattern[3..].join(" ")
            )
        })
        .collect();
    // Claude Code asks before it reads a file outside its working directory,
    // and a message from Channels names its images by path in this directory.
    // A path with a pattern character would widen the rule or cut it short,
    // so such a state gets no rule and Claude Code asks.
    if !state
        .to_string_lossy()
        .contains(['?', '[', ']', '{', '}', '(', ')'])
    {
        rules.push(format!(
            "Read(/{}/**)",
            state
                .join(crate::dashboard::CHANNEL_IMAGES_DIRECTORY)
                .display()
        ));
    }
    Ok(rules)
}

fn prepare_codex_policy(
    codex_home: &Path,
    executable: &Path,
    state: &Path,
) -> Result<(PathBuf, String), String> {
    if !codex_home.is_absolute() {
        return Err("CODEX_HOME must be absolute to install Namedrop rules".to_owned());
    }
    for directory in [codex_home, &codex_home.join("rules")] {
        match fs::symlink_metadata(directory) {
            Ok(metadata) if !metadata.is_dir() || metadata.is_symlink() => {
                return Err(conflict(directory, "is not a regular directory"));
            }
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(conflict(directory, &error.to_string()));
            }
            _ => {}
        }
    }
    let path = codex_home.join("rules/namedrop.rules");
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if !metadata.is_file()
                || metadata.is_symlink()
                || !fs::read_to_string(&path)
                    .is_ok_and(|text| text.is_empty() || text.starts_with(CODEX_RULES_MARKER))
            {
                return Err(conflict(&path, "is not owned by Namedrop"));
            }
        }
        Err(error) if error.kind() != ErrorKind::NotFound => {
            return Err(conflict(&path, &error.to_string()));
        }
        _ => {}
    }
    let mut contents = CODEX_RULES_MARKER.to_owned();
    for pattern in collaboration_permission_patterns(executable, state) {
        contents.push_str(&format!("prefix_rule(pattern={}, decision=\"allow\", justification=\"Namedrop local collaboration\")\n", serde_json::to_string(&pattern).map_err(|error| error.to_string())?));
    }
    Ok((path, contents))
}

fn installed_instructions(
    instructions: &str,
    runtime: AgentRuntime,
    executable: &Path,
    state_directory: &Path,
    kind: MuxKind,
    hosts: crate::installed_runtime::packages::Hosts,
) -> Result<String, String> {
    let herdr_owned = match kind {
        MuxKind::Herdr => true,
        MuxKind::Rex | MuxKind::Hc => false,
    };
    let instructions = if herdr_owned && hosts.hc {
        let description = if hosts.rex {
            "agents or terminals in Herdr, Rex or the Herdr app"
        } else {
            "agents or terminals in Herdr or the Herdr app"
        };
        format!("{}{}", instructions, crate::integration::hc_skill_notes())
            .replace("agents or terminals in Herdr", description)
    } else if hosts.rex && hosts.hc {
        let description = "agents or terminals in Rex or the Herdr app";
        format!("{}{}", instructions, crate::integration::hc_skill_notes())
            .replace("agents or terminals in Herdr", description)
    } else {
        match kind {
            MuxKind::Herdr | MuxKind::Rex => {
                if hosts.hc {
                    format!("{}{}", instructions, crate::integration::hc_skill_notes())
                } else {
                    instructions.to_owned()
                }
            }
            MuxKind::Hc => format!("{}{}", instructions, crate::integration::hc_skill_notes()),
        }
    };
    let instructions = match kind {
        MuxKind::Herdr => instructions.to_owned(),
        MuxKind::Rex | MuxKind::Hc => instructions
            .replace(
                "agents or terminals in Herdr",
                kind.text(
                    "agents or terminals in Herdr",
                    "agents or terminals in Rex",
                    "agents or panes in the Herdr app",
                ),
            )
            .replace(
                "Registration uses that prefix with Herdr flags.",
                "Registration uses that prefix with the location flags shown in the request.",
            ),
    };
    let (frontmatter, body) = instructions.split_once("\n---\n").ok_or_else(|| {
        format!(
            "the {} instructions have no frontmatter boundary",
            runtime.as_str()
        )
    })?;
    if !body.contains(INSTALLED_COMMAND_MARKER) {
        return Err(format!(
            "the {} instructions have no installed command marker",
            runtime.as_str()
        ));
    }
    let command_prefix = format!(
        "{} --plugin-state {}",
        shell_single_quote(&executable.to_string_lossy()),
        shell_single_quote(&state_directory.to_string_lossy())
    );
    let body = body.replace(
        INSTALLED_COMMAND_MARKER,
        &format!(
            "Use this exact installed command prefix whenever these instructions name `namedrop`: `{command_prefix}`."
        ),
    );
    let invocation = match kind {
        MuxKind::Rex | MuxKind::Hc => {
            "Use the installed executable directly with `--plugin-state` and `NAMEDROP_STATE_DIR` before the bound operation. Append `--endpoint`, `--space`, and `--pane` with the exact `NAMEDROP_ENDPOINT`, `NAMEDROP_SPACE_ID`, and `NAMEDROP_PANE_ID` values the delivery's lines or `control.tool.environment` show."
        }
        MuxKind::Herdr => {
            "Use the installed executable directly with `--plugin-state` and the state directory (`HERDR_PLUGIN_STATE_DIR` or `NAMEDROP_STATE_DIR`) before the bound operation. Append the location flags with the exact values the delivery's lines or `control.tool.environment` show: `--herdr-socket`, `--herdr-workspace`, and `--herdr-pane` for `HERDR_SOCKET_PATH`, `HERDR_WORKSPACE_ID`, and `HERDR_PANE_ID`, or `--endpoint`, `--space`, and `--pane` for `NAMEDROP_ENDPOINT`, `NAMEDROP_SPACE_ID`, and `NAMEDROP_PANE_ID`."
        }
    };
    let body = format!(
        "{body}\n## Invocation\n\n{invocation} Keep operation tokens and flags as shown; single-quote literal values. For long JSON, write and verify a file in a separate tool call, then use `--input-json-file <absolute-path>` instead of `--input-json`; retain all bound fields. Use no environment prefix, shell substitution, pipes or wrappers. An OS sandbox access error is not an approval decision: request normal host approval for this exact invocation. If approval policy rejects it, report the blocker and keep the reply pending; do not broaden permissions or relay around the denial.\n"
    );
    let transport = if herdr_owned && hosts.hc {
        if hosts.rex {
            "Herdr, Rex or the Herdr app"
        } else {
            "Herdr or the Herdr app"
        }
    } else if hosts.rex && hosts.hc {
        "Rex or the Herdr app"
    } else {
        kind.text("Herdr", "Rex", "the Herdr app")
    };
    if let Some(note) = HookAdapter::for_runtime(runtime).skill_note() {
        return Ok(format!("{frontmatter}\n---\n{body}\n{note}\n"));
    }
    if runtime == AgentRuntime::Codex {
        return Ok(format!(
            "{frontmatter}\n---\n{body}\nCodex: Activation adds only Namedrop's deferred-commands directory to the writable roots; its runtime and database remain outside that grant. Use normal sandbox execution for send, reply, ack, complete, and the current-workspace address list. If the sandbox blocks {transport}, Namedrop queues these commands for its outside worker. A pending result has unknown commit status. Retry the exact command to recover its result. Start a new Codex session after activation to load the grant.\n"
        ));
    }
    Ok(format!(
        "{frontmatter}\n---\n{body}\nClaude Code: Activation installs scoped collaboration permissions in settings.json. Loading this skill grants no permissions.\n"
    ))
}

/// The outcome of refreshing both shared user-level packages for one lifecycle
/// event. A runtime whose package failed must not be challenged.
pub(crate) struct IntegrationPackageInstallation {
    outcomes: Vec<(AgentRuntime, Result<PathBuf, String>)>,
    /// Why the registered Rex module could not be rewritten. The module is no
    /// agent package, so its failure leaves both outcomes as they are.
    module: Option<String>,
}

impl IntegrationPackageInstallation {
    pub(crate) fn module_error(&self) -> Option<&str> {
        self.module.as_deref()
    }

    pub(crate) fn failed(&self, runtime: AgentRuntime) -> bool {
        self.outcomes
            .iter()
            .any(|(candidate, outcome)| *candidate == runtime && outcome.is_err())
    }

    pub(crate) fn report(
        &self,
        home_directory: Option<&Path>,
        state: &Path,
        config: AgentConfigDirectories<'_>,
    ) -> Value {
        let mut report = serde_json::Map::new();
        for (runtime, outcome) in &self.outcomes {
            if !HookAdapter::for_runtime(*runtime)
                .reports_package(outcome.as_ref().ok().map(PathBuf::as_path))
            {
                continue;
            }
            let permissions = if *runtime == AgentRuntime::ClaudeCode {
                let inspection = home_directory
                    .ok_or_else(|| "no user home directory is available".to_owned())
                    .and_then(|home| {
                        let executable = PathBuf::from(crate::collaboration_executable()?);
                        claude_permissions::inspect(home, &config.claude(home), &executable, state)
                    });
                Some(
                    json!({"current": inspection.is_ok(), "repair": if inspection.is_ok() { "Re-run activation." } else { claude_permissions::REPAIR_GUIDANCE }, "error": inspection.err()}),
                )
            } else {
                None
            };
            report.insert(runtime.as_str().to_owned(), json!({
                "permissions": permissions,
                "installed": outcome.is_ok(),
                "path": home_directory.map(|home| package_directory(home, *runtime)),
                "error": outcome.as_ref().err(),
                "hook_verification": "unverified",
                "configuration": if outcome.is_err() { "installation_failed" } else if *runtime == AgentRuntime::Codex {
                    if outcome.is_ok() && home_directory.is_some_and(|home| codex_configuration_current(home, config)) { "current" } else { "setup_required" }
                } else { "loads_next_session" },
            }));
        }
        Value::Object(report)
    }

    pub(crate) fn hook_activation(
        &self,
        home_directory: Option<&Path>,
        config: AgentConfigDirectories<'_>,
        kind: crate::mux::MuxKind,
    ) -> Value {
        let mut guidance = user_hook_activation_guidance(home_directory, config, kind);
        for (runtime, outcome) in &self.outcomes {
            if let Err(error) = outcome {
                guidance[runtime.as_str()] = json!({
                    "status": "installation_failed",
                    "error": error,
                    "steps": ["Resolve the reported installation conflict, then activate Namedrop again."],
                });
            }
        }
        guidance
    }
}

/// Refreshes both shared user-level Agent Integration packages before any
/// registration challenge is issued. A failed package does not fail the
/// lifecycle event: it blocks challenge issuance for that runtime and leaves one
/// durable Integration Registration Attention Item naming the failed target. A
/// later successful refresh resolves that item.
pub(crate) fn refresh_user_integration_packages<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
    discovered: &DiscoveredWorktree,
    writer: crate::installed_runtime::Writer,
) -> Result<IntegrationPackageInstallation, String>
where
    M: crate::mux::Mux,
    C: crate::Clock,
    I: crate::IdGenerator,
{
    let lease = crate::installed_runtime::package_guard(
        runtime.home_directory,
        runtime.state_directory,
        writer,
    )?;
    // A refusal is this refresh's report, so the event that ran it still
    // does its own work instead of failing.
    let current = lease.writable();
    if let Err(refusal) = &current {
        eprintln!("{refusal}");
    }
    let executable = crate::collaboration_executable().map(PathBuf::from);
    let outcomes = AgentRuntime::PACKAGED
        .iter()
        .copied()
        .map(|agent_runtime| {
            let outcome = match (runtime.home_directory, &executable, &current) {
                (_, _, Err(refusal)) => Err(refusal.clone()),
                (Some(home_directory), _, Ok(false)) => {
                    verified_package_directory(home_directory, agent_runtime)
                }
                (Some(home_directory), Ok(executable), Ok(true)) => {
                    install_integration_package_with_config(
                        &lease,
                        home_directory,
                        agent_runtime,
                        executable,
                        runtime.state_directory,
                        runtime.agent_config,
                    )
                }
                (None, _, _) => Err(
                    "no user home directory is available for the shared Agent Integration package"
                        .to_owned(),
                ),
                (_, Err(error), _) => Err(error.clone()),
            };
            (agent_runtime, outcome)
        })
        .collect::<Vec<_>>();
    let module = match (&current, runtime.home_directory, &executable) {
        (Ok(true), Some(home), Ok(executable)) => {
            crate::rex_ui::refresh(&lease, home, executable, runtime.state_directory).err()
        }
        _ => None,
    };
    drop(lease);
    let namespace = discovered.namespace(runtime.session_socket_id);
    let attribution = MutationAttribution::new(
        crate::ActorKind::Plugin,
        "namedrop-integration-install",
        runtime.clock.now_unix_ms(),
    );
    StateStore::open(runtime.state_directory)
        .map_err(|error| error.to_string())?
        .transaction(|transaction| {
            for (agent_runtime, outcome) in &outcomes {
                let source_id = integration_package_attention_source(*agent_runtime);
                match outcome {
                    Ok(_) => {
                        transaction.resolve_attention_source(
                            &namespace,
                            AttentionSourceKind::IntegrationRegistration,
                            &source_id,
                            &attribution,
                        )?;
                    }
                    Err(error) => {
                        transaction.open_attention_item(
                            &namespace,
                            &AttentionItemDraft {
                                id: AttentionItemId::new(format!("attention-{source_id}")),
                                source_kind: AttentionSourceKind::IntegrationRegistration,
                                source_id: source_id.clone(),
                                summary: format!(
                                    "The {} Agent Integration package could not be installed, so this runtime cannot be challenged to register and its queued work stays queued: {error}",
                                    agent_runtime.as_str()
                                ),
                            },
                            &attribution,
                        )?;
                    }
                }
            }
            Ok(())
        })
        .map_err(|error| error.to_string())?;
    Ok(IntegrationPackageInstallation { outcomes, module })
}

/// The durable per-runtime readiness record a failed refresh opens and a
/// successful refresh resolves. Delivery dispatch reads the same source, so
/// package readiness gates both challenge issuance and delivery.
pub(crate) fn integration_package_attention_source(runtime: AgentRuntime) -> String {
    format!(
        "{}{}",
        crate::INTEGRATION_PACKAGE_ATTENTION_SOURCE_PREFIX,
        runtime.as_str()
    )
}

fn ownership_marker() -> String {
    format!(
        "{}\n",
        json!({
            "owner": PACKAGE_OWNER,
            "protocol_version": crate::INTEGRATION_PROTOCOL_VERSION,
        })
    )
}

fn codex_manifest(version: &str) -> String {
    format!(
        "{}\n",
        json!({
            "name": PACKAGE_OWNER,
            "version": version,
            "description": "Route @mention prompts through Namedrop.",
            "author": {"name": "Namedrop"},
            "interface": {
                "displayName": "Namedrop",
                "shortDescription": "Route @mentions to named agents.",
                "longDescription": "Namedrop routes column-zero @mentions directly and lets agents delegate through embedded @mentions.",
                "developerName": "Namedrop",
                "category": "Productivity",
                "capabilities": ["Hooks"],
                "defaultPrompt": "Ask @reviewer to inspect this change."
            }
        })
    )
}

/// Codex snapshots installed plugins by manifest version, and refuses a running
/// session's hooks once any byte of the plugin differs from what it approved. So
/// the version comes from every generated file and from nothing else: any change
/// gets a new cache key, and a release that changes none of them changes no byte.
fn package_revision(files: &[(&str, &str)]) -> String {
    let mut digest = Sha256::new();
    digest.update(b"namedrop-codex-plugin-v1");
    for (name, content) in files {
        for part in [*name, *content] {
            digest.update((part.len() as u64).to_le_bytes());
            digest.update(part.as_bytes());
        }
    }
    let digest = crate::lower_hex(&digest.finalize());
    format!("1.0.0+codex.{}", &digest[..16])
}

fn claude_manifest(version: &str) -> String {
    format!(
        "{}\n",
        json!({
            "$schema": "https://anthropic.com/claude-code/plugin.schema.json",
            "name": PACKAGE_OWNER,
            "version": version,
            "description": "Route @mention prompts through Namedrop.",
            "author": {"name": "Namedrop"},
            "skills": ["./"]
        })
    )
}

fn hooks_manifest(package_directory: &Path) -> Result<String, String> {
    let launch = |script: &str| -> Result<String, String> {
        let fallback = package_directory.join(script);
        let fallback = fallback.to_str().ok_or_else(|| {
            format!(
                "the Agent Integration hook path is not valid UTF-8: {}",
                fallback.display()
            )
        })?;
        Ok(format!(
            "if [ -n \"${{PLUGIN_ROOT:-}}\" ]; then \"${{PLUGIN_ROOT}}/{script}\"; elif [ -n \"${{CLAUDE_PLUGIN_ROOT:-}}\" ]; then \"${{CLAUDE_PLUGIN_ROOT}}/{script}\"; else {}; fi",
            shell_single_quote(fallback)
        ))
    };
    let mut hooks = serde_json::Map::new();
    for (event, script, silent) in HOOK_EVENTS {
        let mut command = json!({ "type": "command", "command": launch(script.file())?, "timeout": if matches!(script, HookScript::Stop) { 1 } else if silent { 5 } else { 10 } });
        if silent {
            command["async"] = json!(true);
        }
        hooks
            .entry(event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .expect("hook array")
            .push(json!({"hooks": [command]}));
    }
    Ok(format!("{}\n", json!({ "hooks": hooks })))
}

fn marketplace_manifest() -> String {
    format!(
        "{}\n",
        json!({
            "name": PACKAGE_OWNER,
            "interface": {"displayName": "Namedrop"},
            "plugins": [{
                "name": PACKAGE_OWNER,
                "source": {"source": "local", "path": "."},
                "policy": {
                    "installation": "AVAILABLE",
                    "authentication": "ON_INSTALL"
                },
                "category": "Productivity"
            }]
        })
    )
}

fn subagent_script(
    runtime: AgentRuntime,
    executable: &Path,
    state: &Path,
) -> Result<String, String> {
    let executable = executable
        .to_str()
        .ok_or("subagent hook executable path is not valid UTF-8")?;
    let state = state
        .to_str()
        .ok_or("subagent hook state path is not valid UTF-8")?;
    Ok(format!(
        "#!/bin/sh\n{} hook subagent --runtime {} --state-directory {} >/dev/null 2>&1\nexit 0\n",
        shell_single_quote(executable),
        runtime.as_str(),
        shell_single_quote(state)
    ))
}

pub(crate) fn remove_all(
    lease: &PackageLease,
    home: &Path,
    state: &Path,
    config: AgentConfigDirectories<'_>,
) -> Result<(), String> {
    lease.require_write()?;
    let antigravity_removal = antigravity::remove(
        lease,
        home,
        &package_directory(home, AgentRuntime::Antigravity),
    );
    if let Err(error) = &antigravity_removal {
        eprintln!(
            "Namedrop skipped Antigravity removal: {error}; check Doctor before retrying removal."
        );
    }
    remove_claude_permissions(lease, Some(home), state)?;
    codex_sandbox::remove(lease, state)?;
    let codex = config.codex(home);
    let policy = codex.join("rules/namedrop.rules");
    if fs::symlink_metadata(&policy).is_ok_and(|m| m.is_file())
        && fs::read_to_string(&policy).is_ok_and(|s| s.starts_with(CODEX_RULES_MARKER))
    {
        fs::remove_file(policy).map_err(|e| e.to_string())?;
    }
    let path = codex.join("config.toml");
    if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        let before = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let mut doc = before.parse::<DocumentMut>().map_err(|e| e.to_string())?;
        if codex_plugin_configuration(home, &package_directory(home, AgentRuntime::Codex), config).0
            == CodexMarketplaceConfiguration::Matching
        {
            if let Some(table) = doc
                .get_mut("marketplaces")
                .and_then(Item::as_table_like_mut)
            {
                table.remove("namedrop");
            }
            if let Some(table) = doc.get_mut("plugins").and_then(Item::as_table_like_mut) {
                table.remove("namedrop@namedrop");
            }
            replace_if_changed(lease, &path, &doc.to_string(), None)?;
        }
    }
    for agent in AgentRuntime::PACKAGED.iter().copied() {
        if agent == AgentRuntime::Antigravity && antigravity_removal.is_err() {
            continue;
        }
        let result: Result<(), String> = (|| {
            let directory = if agent == AgentRuntime::Antigravity {
                antigravity::resolved(home, &package_directory(home, agent))?
            } else {
                package_directory(home, agent)
            };
            if directory.exists() {
                if fs::read_dir(&directory)
                    .map_err(|e| e.to_string())?
                    .next()
                    .is_some()
                {
                    verified_package_directory(home, agent)?;
                    for entry in fs::read_dir(&directory).map_err(|e| e.to_string())? {
                        let entry = entry.map_err(|e| e.to_string())?;
                        if entry.file_name() == OWNERSHIP_MARKER_FILE {
                            continue;
                        }
                        let kind = entry.file_type().map_err(|e| e.to_string())?;
                        if kind.is_dir() {
                            fs::remove_dir_all(entry.path())
                        } else {
                            fs::remove_file(entry.path())
                        }
                        .map_err(|e| e.to_string())?;
                    }
                    fs::remove_file(directory.join(OWNERSHIP_MARKER_FILE))
                        .map_err(|e| e.to_string())?;
                }
                fs::remove_dir(directory).map_err(|e| e.to_string())?;
            }
            Ok(())
        })();
        if agent == AgentRuntime::Antigravity {
            if let Err(error) = result {
                eprintln!("Namedrop skipped Antigravity package removal: {error}");
            }
        } else {
            result?;
        }
    }
    command::remove_shell_command(lease, home, state)?;
    let record = crate::locator::install_record(home);
    if crate::locator::read_install_record(&record).as_deref() == Some(state) {
        fs::remove_file(record).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) fn remove_subagent_hooks(
    lease: &PackageLease,
    state: &Path,
    home: Option<&Path>,
) -> Result<usize, String> {
    if !lease.writable()? {
        return Ok(0);
    }
    if !matches!(
        crate::installed_runtime::retirement(state)?,
        Some(crate::installed_runtime::Retirement::Removed { .. })
    ) && StateStore::open(state)
        .map_err(|e| e.to_string())?
        .transaction(|tx| tx.any_activated_worktrees())
        .map_err(|e| e.to_string())?
    {
        return Ok(0);
    }
    let Some(home) = home else { return Ok(0) };
    let mut removed = 0;
    for runtime in AgentRuntime::PACKAGED.iter().copied().filter(|runtime| {
        HookAdapter::for_runtime(*runtime)
            .scripts()
            .iter()
            .any(|script| matches!(script, HookScript::Subagent))
    }) {
        let directory = verified_package_directory(home, runtime)?;
        let path = directory.join(HOOKS_FILE);
        if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        let mut manifest: Value =
            serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        let expected: Value =
            serde_json::from_str(&hooks_manifest(&directory)?).map_err(|e| e.to_string())?;
        let Some(events) = manifest.get_mut("hooks").and_then(Value::as_object_mut) else {
            continue;
        };
        let mut changed = false;
        for (event, _, silent) in HOOK_EVENTS {
            if !silent {
                continue;
            }
            let Some(groups) = events.get_mut(event).and_then(Value::as_array_mut) else {
                continue;
            };
            let owned = expected["hooks"][event]
                .as_array()
                .expect("registered hooks")
                .iter()
                .flat_map(|group| group["hooks"].as_array().expect("registered commands"))
                .filter(|command| command["async"] == true)
                .collect::<Vec<_>>();
            groups.retain_mut(|group| {
                let Some(commands) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                    return true;
                };
                let before = commands.len();
                commands.retain(|command| !owned.contains(&command));
                let count = before - commands.len();
                removed += count;
                changed |= count > 0;
                count == 0 || !commands.is_empty()
            });
            if groups.is_empty() {
                events.remove(event);
            }
        }
        if changed {
            replace_if_changed(lease, &path, &format!("{manifest}\n"), None)?;
        }
        let ledger = directory.join(SUBAGENT_OWNERSHIP_FILE);
        let script = directory.join(SUBAGENT_SCRIPT_FILE);
        if fs::symlink_metadata(&ledger).is_ok_and(|meta| meta.is_file())
            && fs::symlink_metadata(&script).is_ok_and(|meta| meta.is_file())
            && let Ok(record) = fs::read(&ledger)
                .map_err(|e| e.to_string())
                .and_then(|bytes| {
                    serde_json::from_slice::<Value>(&bytes).map_err(|e| e.to_string())
                })
            && fs::read(&script).is_ok_and(|bytes| {
                record["sha256"].as_str()
                    == Some(crate::lower_hex(&Sha256::digest(&bytes)).as_str())
            })
        {
            fs::remove_file(script).map_err(|e| e.to_string())?;
            fs::remove_file(ledger).map_err(|e| e.to_string())?;
        }
    }
    Ok(removed)
}

fn stop_script(executable: &Path, state_directory: &Path) -> Result<String, String> {
    let executable = shell_single_quote(
        executable
            .to_str()
            .ok_or("hook executable path is not UTF-8")?,
    );
    let state = shell_single_quote(
        state_directory
            .to_str()
            .ok_or("hook state path is not UTF-8")?,
    );
    Ok(format!(
        "#!/bin/sh\nexec >/dev/null 2>&1\nNAMEDROP_HERDR_TIMEOUT_MS=250 NAMEDROP_REX_TIMEOUT_MS=250 {executable} hook stop --state-directory {state} <&0 >/dev/null 2>&1\nexit 0\n"
    ))
}

fn hook_script(
    runtime: AgentRuntime,
    executable: &Path,
    state_directory: &Path,
) -> Result<String, String> {
    let executable = executable.to_str().ok_or_else(|| {
        format!(
            "collaboration executable path is not valid UTF-8: {}",
            executable.display()
        )
    })?;
    let state_directory = state_directory.to_str().ok_or_else(|| {
        format!(
            "collaboration state directory path is not valid UTF-8: {}",
            state_directory.display()
        )
    })?;
    let mut safe_context = crate::hook::failed_handoff_hook_outputs()
        .iter()
        .map(|output| {
            format!(
                "if [ \"$output\" = {} ]; then\n  printf '%s' \"$output\"\nfi\n",
                shell_single_quote(&output.to_string())
            )
        })
        .collect::<String>();
    // The workspace persona roster is plugin-authored but changes every turn, so
    // it cannot be an exact literal. The wrapper recognizes it by the serialized
    // text either side of its fixed marker, which no other output carries. The
    // delivery attestation stays Claude-only under the same rule.
    let mut markers = vec![crate::persona::ROSTER_MARKER];
    if runtime == AgentRuntime::ClaudeCode {
        markers.push(crate::hook::DELIVERY_MARKER);
    }
    for marker in markers {
        safe_context.push_str(&forward_marked_context("UserPromptSubmit", marker));
    }
    Ok(format!(
        "#!/bin/sh\noutput=$({}={} {} hook user-prompt-submit --state-directory {} 2>/dev/null) || exit 0\nif [ \"$output\" = '{{\"decision\":\"block\",\"reason\":\"Collaboration message sent.\"}}' ]; then\n  printf '%s' \"$output\"\n  exit 0\nfi\n{}exit 0\n",
        crate::mux::home::HOOK_RUNTIME,
        runtime.as_str(),
        shell_single_quote(executable),
        shell_single_quote(state_directory),
        safe_context,
    ))
}

/// The shell that forwards one dynamic context, recognized by the serialized
/// text either side of its fixed marker, which no other output carries.
fn forward_marked_context(event: &str, marker: &str) -> String {
    let (opening, closing) = crate::hook::context_bounds(event, marker);
    format!(
        "case \"$output\" in\n  {}*{}) printf '%s' \"$output\" ;;\nesac\n",
        shell_single_quote(&opening),
        shell_single_quote(&closing),
    )
}

/// The session-start wrapper. It forwards only what the plugin produced: the
/// selection policy, a numeric update notice, and Codex's shared-server advice.
fn session_start_script(
    runtime: AgentRuntime,
    executable: &Path,
    state_directory: &Path,
    hc: bool,
) -> Result<String, String> {
    let executable = executable.to_str().ok_or_else(|| {
        format!(
            "collaboration executable path is not valid UTF-8: {}",
            executable.display()
        )
    })?;
    let state_directory = state_directory.to_str().ok_or_else(|| {
        format!(
            "collaboration state directory path is not valid UTF-8: {}",
            state_directory.display()
        )
    })?;
    // Herdr's notice first, as it always was, then Rex's.
    let app_server_notice = match runtime {
        AgentRuntime::Codex => [MuxKind::Herdr, MuxKind::Rex]
            .map(|kind| {
                format!(
                    "if [ \"$output\" = {} ]; then\n  printf '%s' \"$output\"\n  exit 0\nfi\n",
                    shell_single_quote(
                        &crate::hook::codex_app_server_hook_output(kind).to_string()
                    )
                )
            })
            .concat(),
        AgentRuntime::ClaudeCode | AgentRuntime::Antigravity => String::new(),
    };
    let app_server_notice = if hc && runtime == AgentRuntime::Codex {
        format!(
            "{}if [ \"$output\" = {} ]; then\n  printf '%s' \"$output\"\n  exit 0\nfi\n",
            app_server_notice,
            shell_single_quote(&crate::hook::codex_app_server_hook_output(MuxKind::Hc).to_string())
        )
    } else {
        app_server_notice
    };
    let update_notice = if hc {
        forward_update_notice_for(runtime, &[MuxKind::Herdr, MuxKind::Rex, MuxKind::Hc])
    } else {
        forward_update_notice(runtime)
    };
    Ok(format!(
        "#!/bin/sh\noutput=$({}={} {} hook session-start --state-directory {} 2>/dev/null) || exit 0\n{app_server_notice}{}{update_notice}exit 0\n",
        crate::mux::home::HOOK_RUNTIME,
        runtime.as_str(),
        shell_single_quote(executable),
        shell_single_quote(state_directory),
        forward_marked_context("SessionStart", crate::persona::POLICY_MARKER),
    ))
}

fn forward_update_notice(runtime: AgentRuntime) -> String {
    forward_update_notice_for(runtime, &[MuxKind::Herdr, MuxKind::Rex])
}

fn forward_update_notice_for(runtime: AgentRuntime, kinds: &[MuxKind]) -> String {
    let (policy_start, policy_end) =
        crate::hook::context_bounds("SessionStart", crate::persona::POLICY_MARKER);
    let policy_end = policy_end
        .strip_suffix('}')
        .expect("hook output is an object");
    let message_start = "\"systemMessage\":\"Namedrop ";
    let message_middle = " is available (you have ";
    let mut cases = Vec::new();
    for standalone in [false, true] {
        let message_end = if standalone {
            format!(
                "{}*{}",
                shell_single_quote("). Update: download Namedrop "),
                shell_single_quote(" and run sh scripts/install.sh\"}")
            )
        } else {
            shell_single_quote(&format!(
                "). Update: {}\"}}",
                crate::update_check::UPDATE_COMMAND
            ))
        };
        let mut patterns = vec![
            format!(
                "{}*{}*{message_end}",
                shell_single_quote(&format!("{{{message_start}")),
                shell_single_quote(message_middle),
            ),
            format!(
                "{}*{}*{}*{message_end}",
                shell_single_quote(&policy_start),
                shell_single_quote(&format!("{policy_end},{message_start}")),
                shell_single_quote(message_middle),
            ),
        ];
        if runtime == AgentRuntime::Codex {
            for &kind in kinds {
                let notice = crate::hook::codex_app_server_hook_output(kind).to_string();
                let start = notice
                    .strip_suffix("\"}")
                    .expect("notice ends with systemMessage");
                patterns.push(format!(
                    "{}*{}*{message_end}",
                    shell_single_quote(&format!("{start}\\nNamedrop ")),
                    shell_single_quote(message_middle),
                ));
            }
        }
        let parse = if standalone {
            // Split at the first marker, so that no text before the version
            // in the download segment, such as a second notice, can pass.
            "download=${output#*'). Update: download Namedrop '}\n    download=${download%' and run sh scripts/install.sh\"}'}\n    versions=${output%%'). Update: download Namedrop '*}\n    versions=${versions##*'Namedrop '}".to_owned()
        } else {
            format!(
                "versions=${{output##*'Namedrop '}}\n    versions=${{versions%{message_end}}}\n    download=${{versions%%' is available (you have '*}}"
            )
        };
        cases.push(format!("  {})\n    {parse}\n    ;;", patterns.join("|")));
    }
    format!(
        "case \"$output\" in\n{}\n  *) exit 0 ;;\nesac\n    available=${{versions%%' is available (you have '*}}\n    installed=${{versions#*' is available (you have '}}\n    valid_version() {{\n      [ \"${{#1}}\" -le 32 ] || return 1\n      value=$1\n      serial=\n      case \"$value\" in\n        *-exp.*) serial=${{value#*-exp.}}; value=${{value%%-exp.*}}; [ -n \"$serial\" ] || return 1 ;;\n      esac\n      case \"$value\" in ''|*[!0-9.]*) return 1 ;; esac\n      IFS=.\n      set -- $value\n      [ \"$#\" -eq 3 ] || return 1\n      [ \"$value\" = \"$1.$2.$3\" ] || return 1\n      if [ -n \"$serial\" ]; then set -- \"$@\" \"$serial\"; fi\n      for part do\n        case \"$part\" in ''|*[!0-9]*|0[0-9]*) return 1 ;; esac\n        [ \"${{#part}}\" -le 20 ] || return 1\n        if [ \"${{#part}}\" -eq 20 ]; then\n          high=${{part%??????????}}\n          low=${{part#??????????}}\n          [ \"$high\" -lt 1844674407 ] || {{\n            [ \"$high\" -eq 1844674407 ] && [ \"$low\" -le 3709551615 ]\n          }} || return 1\n        fi\n      done\n    }}\n    valid_version \"$available\" && valid_version \"$installed\" || exit 0\n    [ \"$download\" = \"$available\" ] || exit 0\n    printf '%s' \"$output\"\n",
        cases.join("\n"),
    )
}

pub(crate) fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r#"'"'"'"#))
}

fn verify_owned_plugin_targets(
    directory: &Path,
    files: &[(&str, String, Option<u32>)],
) -> Result<(), String> {
    for relative in PACKAGE_DIRECTORIES {
        let path = directory.join(relative);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_symlink() => {
                return Err(conflict(&path, "is a symbolic link"));
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Err(conflict(&path, "is not a directory"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(conflict(&path, &format!("cannot be inspected: {error}"))),
        }
    }
    for (relative, _, _) in files {
        let path = directory.join(relative);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_symlink() => {
                return Err(conflict(&path, "is a symbolic link"));
            }
            Ok(metadata) if !metadata.is_file() => {
                return Err(conflict(&path, "is not a regular file"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(conflict(&path, &format!("cannot be inspected: {error}"))),
        }
    }
    Ok(())
}

/// Refuses every unowned target before anything is written, so a conflict never
/// follows or modifies what it found.
fn verified_package_directory(root: &Path, runtime: AgentRuntime) -> Result<PathBuf, String> {
    if !root.is_absolute() {
        return Err(format!(
            "the {} Agent Integration package requires an absolute installation root, not {}",
            runtime.as_str(),
            root.display()
        ));
    }
    let mut path = root.to_path_buf();
    let components = package_components(runtime);
    for component in components {
        path.push(component);
        if runtime == AgentRuntime::Antigravity {
            path = antigravity::resolved(root, &path)?;
        }
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_symlink() => {
                return Err(conflict(&path, "is a symbolic link"));
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Err(conflict(&path, "is not a directory"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => break,
            Err(error) => return Err(conflict(&path, &format!("cannot be inspected: {error}"))),
        }
    }
    let directory = if runtime == AgentRuntime::Antigravity {
        antigravity::resolved(root, &package_directory(root, runtime))?
    } else {
        package_directory(root, runtime)
    };
    if fs::symlink_metadata(&directory).is_ok() {
        verify_ownership(&directory)?;
    }
    Ok(directory)
}

/// A pre-existing package directory is only refreshed when it carries this
/// plugin's ownership marker as a regular file naming this plugin as owner.
fn verify_ownership(directory: &Path) -> Result<(), String> {
    let marker = directory.join(OWNERSHIP_MARKER_FILE);
    let owned = fs::symlink_metadata(&marker).is_ok_and(|metadata| metadata.is_file())
        && fs::read_to_string(&marker)
            .ok()
            .and_then(|contents| serde_json::from_str::<Value>(&contents).ok())
            .and_then(|marker| {
                marker
                    .get("owner")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .is_some_and(|owner| owner == PACKAGE_OWNER);
    if !owned {
        return Err(conflict(
            directory,
            &format!("already exists without the {PACKAGE_OWNER} ownership marker"),
        ));
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    static FAIL_DIRECTORY_SYNC: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[derive(Debug)]
struct ReplacementError {
    message: String,
    applied: bool,
}
impl From<String> for ReplacementError {
    fn from(message: String) -> Self {
        Self {
            message,
            applied: false,
        }
    }
}
impl std::fmt::Display for ReplacementError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}
/// Replaces one owned file by staging it and renaming it over the target, and
/// only when its content differs, so a reader of the package never observes a
/// half-written file and repeated lifecycle events rewrite nothing.
pub(crate) fn replace_if_changed(
    lease: &PackageLease,
    target: &Path,
    contents: &str,
    mode: Option<u32>,
) -> Result<(), String> {
    lease.require_write()?;
    replace_with_status(lease, target, contents, mode).map_err(|error| error.message)
}

fn replace_with_status(
    lease: &PackageLease,
    target: &Path,
    contents: &str,
    mode: Option<u32>,
) -> Result<(), ReplacementError> {
    lease.require_write().map_err(ReplacementError::from)?;
    match fs::symlink_metadata(target) {
        Ok(metadata) if metadata.is_symlink() => {
            return Err(conflict(target, "is a symbolic link").into());
        }
        Ok(metadata) if !metadata.is_file() => {
            return Err(conflict(target, "is not a regular file").into());
        }
        _ => {}
    }
    if fs::read(target).is_ok_and(|installed| installed == contents.as_bytes()) {
        if let Some(mode) = mode {
            let permissions = fs::metadata(target)
                .map_err(|error| conflict(target, &format!("cannot be inspected: {error}")))?
                .permissions();
            if permissions.mode() & 0o7777 != mode {
                fs::set_permissions(target, fs::Permissions::from_mode(mode)).map_err(|error| {
                    conflict(target, &format!("permissions cannot be updated: {error}"))
                })?;
            }
        }
        return Ok(());
    }
    let staged = staging_path(target)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    if let Some(mode) = mode {
        options.mode(mode);
    }
    let staged_result = options
        .open(&staged)
        .and_then(|mut file| {
            file.write_all(contents.as_bytes())?;
            if let Some(mode) = mode {
                file.set_permissions(fs::Permissions::from_mode(mode))?;
            }
            file.sync_all()
        })
        .and_then(|()| fs::rename(&staged, target));
    if let Err(error) = staged_result {
        let _ = fs::remove_file(&staged);
        return Err(conflict(target, &format!("cannot be replaced: {error}")).into());
    }
    let sync_result = (|| {
        #[cfg(test)]
        if FAIL_DIRECTORY_SYNC.with(|path| path.borrow().as_deref() == Some(target)) {
            return Err(std::io::Error::other("injected directory sync failure"));
        }
        fs::File::open(target.parent().expect("target parent"))?.sync_all()
    })();
    sync_result.map_err(|error| ReplacementError {
        message: conflict(
            target,
            &format!("was replaced but directory sync failed: {error}"),
        ),
        applied: true,
    })
}

/// A staging name inside the package directory, so the replacement rename is
/// atomic and two concurrent installers cannot stage over each other.
fn staging_path(target: &Path) -> Result<PathBuf, String> {
    static NEXT_STAGED: AtomicU64 = AtomicU64::new(1);
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| conflict(target, "has no file name"))?;
    Ok(target.with_file_name(format!(
        ".{name}.{}-{}.staged",
        std::process::id(),
        NEXT_STAGED.fetch_add(1, Ordering::Relaxed)
    )))
}

fn conflict(path: &Path, reason: &str) -> String {
    format!("{} {reason}", path.display())
}

#[cfg(test)]
mod permission_tests {
    use super::*;
    use crate::StateNamespace;

    #[test]
    fn antigravity_gate_accepts_skill_prefix_registration_and_rendered_bound_lines() {
        let exe = Path::new("/Users/A B/name'drop");
        let state = Path::new("/state path");
        let check = |command: &str| {
            let input = json!({"hookEventName":"PreToolUse","toolCall":{"name":"run_command","args":{"CommandLine":command}}});
            assert_eq!(
                crate::antigravity_gate::decision(
                    input.to_string().as_bytes(),
                    exe.to_str().unwrap(),
                    state.to_str().unwrap()
                ),
                r#"{"decision":"allow"}"#,
                "{command}"
            );
        };
        let instructions = installed_instructions(
            integration_package(AgentRuntime::Antigravity).instructions,
            AgentRuntime::Antigravity,
            exe,
            state,
            MuxKind::Herdr,
            Default::default(),
        )
        .unwrap();
        let prefix = instructions
            .split("Use this exact installed command prefix")
            .nth(1)
            .unwrap()
            .split('`')
            .nth(3)
            .unwrap();
        let descriptor = crate::integration::catalog_prose_for(
            MuxKind::Herdr,
            integration_package(AgentRuntime::Antigravity).tool_descriptor,
        );
        let catalog: crate::integration::OperationCatalog =
            serde_json::from_str(&descriptor).unwrap();
        let describe = instructions
            .split('`')
            .find(|text| *text == "namedrop describe <operation-token>")
            .unwrap();
        for operation in catalog
            .operations
            .iter()
            .chain(&catalog.management_operations)
        {
            check(
                &describe
                    .replace("namedrop", prefix)
                    .replace("<operation-token>", &operation.token),
            );
            let command = format!("{prefix} {}", operation.argv.join(" "));
            if catalog.operations.contains(operation) || operation.automatic_permission {
                check(&command);
                check(&format!(
                    "{command} --input-json-file '/tmp/input file.json'"
                ));
                let control = json!({"tool":{"executable":exe,"environment":{"HERDR_PLUGIN_STATE_DIR":state},"input_flag":catalog.input_transport.flag,"operations":[{"token":operation.token,"argv":operation.argv,"input":operation.examples[0].input}]}});
                if let Some(line) = crate::integration::rendered_line(&control, &operation.token) {
                    check(
                        line.strip_prefix(&format!("{}: ", operation.token))
                            .unwrap(),
                    );
                }
            } else {
                for suffix in ["", " --input-json '{}'"] {
                    let input = json!({"hookEventName":"PreToolUse","toolCall":{"name":"run_command","args":{"CommandLine":format!("{command}{suffix}")}}});
                    assert_eq!(
                        crate::antigravity_gate::decision(
                            input.to_string().as_bytes(),
                            exe.to_str().unwrap(),
                            state.to_str().unwrap()
                        ),
                        r#"{"decision":"ask"}"#,
                        "{command}{suffix}"
                    );
                }
            }
        }
        assert!(instructions.contains("run `doctor` with the installed prefix above and no input"));
        check(&format!("{prefix} doctor"));
        for endpoint in ["/tmp/herdr.sock", "rex:/tmp/rex.sock", "hc:/tmp/hc.sock"] {
            check(
                &crate::integration::registration_command(
                    state,
                    endpoint,
                    "space",
                    "pane",
                    exe,
                    AgentRuntime::Antigravity,
                    "nonce",
                )
                .unwrap(),
            );
        }
        for environment in [
            json!({"HERDR_PLUGIN_STATE_DIR":state,"HERDR_SOCKET_PATH":"/tmp/s","HERDR_WORKSPACE_ID":"w","HERDR_PANE_ID":"p"}),
            json!({"NAMEDROP_STATE_DIR":state,"NAMEDROP_ENDPOINT":"rex:/tmp/s","NAMEDROP_SPACE_ID":"w","NAMEDROP_PANE_ID":"p"}),
        ] {
            let control = json!({"tool":{"executable":exe,"environment":environment,"input_flag":"--input-json","operations":[{"token":"send","argv":["send"],"input":{"body":"; | > $( ) ` ' \""}}]}});
            let line = crate::integration::rendered_line(&control, "send").unwrap();
            check(line.strip_prefix("send: ").unwrap());
        }
    }

    #[test]
    fn antigravity_package_merges_preserves_inspects_refreshes_and_removes() {
        let root =
            std::env::temp_dir().join(format!("namedrop-agy-package-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        let agy = home.join(".gemini/config");
        fs::create_dir_all(&agy).unwrap();
        let herdr = r#"{ "enabled": true, "SessionStart": [{"type": "command", "command": "herdr-hook"}] }"#;
        fs::write(agy.join("hooks.json"), format!(r#"{{"herdr":{herdr}}}"#)).unwrap();
        let settings = home.join(".gemini/antigravity-cli/settings.json");
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        let original = json!({"model":"keep", "trustedWorkspaces":["/work"], "permissions":{"allow":["command(/other)"],"deny":["command(rm)"]}});
        fs::write(&settings, original.to_string()).unwrap();
        let executable = Path::new("/test/namedrop");
        let package =
            install_integration_package(&home, AgentRuntime::Antigravity, executable, &root)
                .unwrap();
        let installed_hooks = fs::read_to_string(agy.join("hooks.json")).unwrap();
        let herdr_pretty = "\"herdr\": {\n    \"enabled\": true,\n    \"SessionStart\": [\n      {\n        \"type\": \"command\",\n        \"command\": \"herdr-hook\"\n      }\n    ]\n  }";
        assert!(installed_hooks.contains(herdr_pretty), "{installed_hooks}");
        let hooks: Value = serde_json::from_str(&installed_hooks).unwrap();
        assert_eq!(
            hooks["namedrop"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [
                "PreInvocation",
                "PreToolUse",
                "SessionStart",
                "Stop",
                "enabled"
            ]
        );
        assert_eq!(hooks["namedrop"]["PreToolUse"][0]["matcher"], "run_command");
        assert_eq!(
            hooks["namedrop"]["PreToolUse"][0]["hooks"][0]["timeout"],
            30
        );
        assert!(package.join(PRE_TOOL_SCRIPT_FILE).is_file());
        assert!(!package.join(SUBAGENT_SCRIPT_FILE).exists());
        assert!(!package.join(SUBAGENT_OWNERSHIP_FILE).exists());
        let instructions = fs::read_to_string(package.join(INSTRUCTIONS_FILE)).unwrap();
        assert!(instructions.contains(crate::hook_adapter::SANDBOX_NOTE));
        assert!(!instructions.contains("Codex: Activation"));
        assert!(
            fs::read_to_string(package.join(STOP_SCRIPT_FILE))
                .unwrap()
                .contains("NAMEDROP_HOOK_RUNTIME=antigravity")
        );
        let installed: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        assert_eq!(installed["model"], original["model"]);
        assert_eq!(
            installed["trustedWorkspaces"],
            original["trustedWorkspaces"]
        );
        assert_eq!(
            installed["permissions"]["deny"],
            original["permissions"]["deny"]
        );
        assert_eq!(installed, original);
        antigravity::inspect(&home, &package, executable, &root).unwrap();
        let version = fs::read(package.join("version.json")).unwrap();
        let hook_modified = fs::metadata(agy.join("hooks.json"))
            .unwrap()
            .modified()
            .unwrap();
        let permission_modified = fs::metadata(&settings).unwrap().modified().unwrap();
        install_integration_package(&home, AgentRuntime::Antigravity, executable, &root).unwrap();
        assert_eq!(fs::read(package.join("version.json")).unwrap(), version);
        assert_eq!(
            fs::metadata(agy.join("hooks.json"))
                .unwrap()
                .modified()
                .unwrap(),
            hook_modified
        );
        assert_eq!(
            fs::metadata(&settings).unwrap().modified().unwrap(),
            permission_modified
        );
        let prepared = prepare_integration_package(
            &home,
            AgentRuntime::Antigravity,
            executable,
            &root,
            AgentConfigDirectories::default(),
        )
        .unwrap();
        for (name, contents, mode) in &prepared.files {
            inspect_installed_file(&package.join(name), contents, *mode).unwrap();
        }
        let mut missing_gate = hooks.clone();
        missing_gate["namedrop"]
            .as_object_mut()
            .unwrap()
            .remove("PreToolUse");
        fs::write(agy.join("hooks.json"), missing_gate.to_string()).unwrap();
        assert!(antigravity::inspect(&home, &package, executable, &root).is_err());
        fs::write(agy.join("hooks.json"), format!(r#"{{"herdr":{herdr}}}"#)).unwrap();
        assert!(antigravity::inspect(&home, &package, executable, &root).is_err());
        install_integration_package(
            &home,
            AgentRuntime::Antigravity,
            Path::new("/new/namedrop"),
            &root,
        )
        .unwrap();
        assert_ne!(fs::read(package.join("version.json")).unwrap(), version);
        let installed: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        assert_eq!(installed, original);
        remove_all(
            &crate::installed_runtime::test_package_lease(),
            &home,
            &root,
            AgentConfigDirectories::default(),
        )
        .unwrap();
        assert!(!package.exists());
        assert_eq!(
            fs::read_to_string(agy.join("hooks.json")).unwrap(),
            format!("{{\n  {herdr_pretty}\n}}\n")
        );
        let restored: Value = serde_json::from_slice(&fs::read(settings).unwrap()).unwrap();
        assert_eq!(restored, original);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn installed_packages_use_recorded_hosts_independently_of_owner() {
        let root =
            std::env::temp_dir().join(format!("namedrop-host-package-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let state = root.join("state");
        let home = root.join("home");
        fs::create_dir_all(state.join("runtime/host")).unwrap();
        fs::create_dir_all(home.join(".config/namedrop")).unwrap();
        for runtime in AgentRuntime::PACKAGED.iter().copied() {
            let mut legacy = None;
            let mut herdr = None;
            for (owner, rex, hc, expected) in [
                ("herdr", false, false, "agents or terminals in Herdr;"),
                ("herdr", true, false, "agents or terminals in Herdr;"),
                (
                    "herdr",
                    false,
                    true,
                    "agents or terminals in Herdr or the Herdr app;",
                ),
                (
                    "herdr",
                    true,
                    true,
                    "agents or terminals in Herdr, Rex or the Herdr app;",
                ),
                ("standalone", false, false, "agents or terminals in Rex;"),
                ("standalone", true, false, "agents or terminals in Rex;"),
                (
                    "standalone",
                    false,
                    true,
                    "agents or panes in the Herdr app;",
                ),
                (
                    "standalone",
                    true,
                    true,
                    "agents or terminals in Rex or the Herdr app;",
                ),
                ("corrupt", false, false, "agents or terminals in Herdr;"),
                ("rex", false, false, "agents or terminals in Herdr;"),
                ("hc", false, false, "agents or terminals in Herdr;"),
            ] {
                fs::write(state.join("runtime/owner"), owner).unwrap();
                for (file, installed) in [("rex.json", rex), ("hc.json", hc)] {
                    let path = home.join(".config/namedrop").join(file);
                    if installed {
                        fs::write(path, json!({"state":state}).to_string()).unwrap();
                    } else if path.exists() {
                        fs::remove_file(path).unwrap();
                    }
                }
                let package = prepare_integration_package(
                    &home,
                    runtime,
                    Path::new("/test/namedrop"),
                    &state,
                    AgentConfigDirectories::default(),
                )
                .unwrap();
                let instructions = &package
                    .files
                    .iter()
                    .find(|(name, _, _)| *name == INSTRUCTIONS_FILE)
                    .unwrap()
                    .1;
                assert!(
                    instructions.contains(expected),
                    "{owner}/{rex}/{hc}: expected {expected:?}; got {:?}",
                    instructions.lines().find(|line| line.contains("agents or"))
                );
                if owner == "herdr" && hc && runtime == AgentRuntime::Codex {
                    let transport = if rex {
                        "Herdr, Rex or the Herdr app"
                    } else {
                        "Herdr or the Herdr app"
                    };
                    assert!(instructions.contains(&format!("If the sandbox blocks {transport},")));
                }
                assert_eq!(
                    instructions.contains(crate::integration::hc_skill_notes().trim()),
                    hc,
                    "{owner}/{rex}/{hc} app instructions"
                );
                let session_start = &package
                    .files
                    .iter()
                    .find(|(name, _, _)| *name == SESSION_START_SCRIPT_FILE)
                    .unwrap()
                    .1;
                assert_eq!(
                    session_start.contains("Herdr app pane"),
                    hc && runtime == AgentRuntime::Codex,
                    "{owner}/{rex}/{hc} app-server notice"
                );
                match (owner, rex, hc) {
                    ("standalone", false, false) => legacy = Some(package.files),
                    ("standalone", true, false) => {
                        assert_eq!(legacy.as_ref().unwrap(), &package.files)
                    }
                    ("standalone", false, true) => assert!(!instructions.contains("Rex")),
                    ("standalone", true, true) => {
                        assert!(instructions.contains(crate::integration::hc_skill_notes().trim()))
                    }
                    ("herdr", false, false) => herdr = Some(package.files),
                    ("herdr", _, true) => {}
                    _ => assert_eq!(herdr.as_ref().unwrap(), &package.files),
                }
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hc_session_wrapper_forwards_app_notice_and_update() {
        let root = std::env::temp_dir().join(format!("nd-hc-hook-{}", std::process::id()));
        fs::create_dir_all(root.join("runtime")).unwrap();
        fs::write(root.join("runtime/owner"), "standalone\n").unwrap();
        let executable = root.join("fake-hook");
        crate::executable::write_executable(
            &executable,
            "#!/bin/sh\nprintf '%s' \"$HC_TEST_OUTPUT\"\n",
        );
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let wrapper = root.join("session-start");
        fs::write(
            &wrapper,
            session_start_script(AgentRuntime::Codex, &executable, &root, true).unwrap(),
        )
        .unwrap();
        let mut notice = crate::hook::codex_app_server_hook_output(MuxKind::Hc);
        for updated in [false, true] {
            if updated {
                notice["systemMessage"] = serde_json::json!(format!(
                    "{}\nNamedrop 2.0.0 is available (you have 1.13.0). Update: download Namedrop 2.0.0 and run sh scripts/install.sh",
                    notice["systemMessage"].as_str().unwrap()
                ));
            }
            let output = std::process::Command::new("/bin/sh")
                .arg(&wrapper)
                .env("HC_TEST_OUTPUT", notice.to_string())
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, notice.to_string().as_bytes());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn codex_hook_bytes_match_1_13_for_herdr_and_rex() {
        let files: Vec<_> = HOOK_SCRIPTS
            .into_iter()
            .map(|script| {
                (
                    script.file(),
                    script
                        .render(
                            AgentRuntime::Codex,
                            Path::new("/test/namedrop"),
                            Path::new("/test/state"),
                            Default::default(),
                        )
                        .unwrap(),
                )
            })
            .collect();
        let files: Vec<_> = files
            .iter()
            .map(|(name, content)| (*name, content.as_str()))
            .collect();
        assert_eq!(package_revision(&files), "1.0.0+codex.0d5fac4beb1c7595");
    }

    /// The app-server notice names the multiplexer of the hook's home, and
    /// the Codex SessionStart wrapper forwards each wording exactly, alone
    /// or followed by an update notice, and nothing that differs from it.
    #[test]
    fn the_codex_wrapper_forwards_the_app_server_notice_in_either_multiplexers_words() {
        let herdr = crate::hook::codex_app_server_hook_output(MuxKind::Herdr).to_string();
        let rex = crate::hook::codex_app_server_hook_output(MuxKind::Rex).to_string();
        assert!(
            herdr.contains("so Herdr cannot tell which pane this session is in")
                && !herdr.contains("Rex"),
            "{herdr}"
        );
        assert!(
            rex.contains("so Namedrop cannot tell which Rex pane this session is in")
                && rex.contains("restart Codex in each of its Rex panes")
                && !rex.contains("Herdr")
                && !rex.contains("block"),
            "{rex}"
        );
        let root = std::env::temp_dir().join(format!("namedrop-notice-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let executable = root.join("hook-result");
        let wrapper = root.join("session-start");
        fs::write(
            &wrapper,
            HookScript::Session
                .render(
                    AgentRuntime::Codex,
                    &executable,
                    Path::new("/s"),
                    Default::default(),
                )
                .unwrap(),
        )
        .unwrap();
        let updated = |notice: &str, standalone: bool| {
            let mut composed: Value = serde_json::from_str(notice).unwrap();
            composed["systemMessage"] = format!(
                "{}\nNamedrop 9.0.0 is available (you have {}). Update: {}",
                composed["systemMessage"].as_str().unwrap(),
                env!("CARGO_PKG_VERSION"),
                if standalone {
                    "download Namedrop 9.0.0 and run sh scripts/install.sh"
                } else {
                    crate::update_check::UPDATE_COMMAND
                }
            )
            .into();
            composed.to_string()
        };
        for (output, forward) in [
            (herdr.clone(), true),
            (rex.clone(), true),
            (updated(&herdr, false), true),
            (updated(&rex, false), true),
            (updated(&herdr, true), true),
            (updated(&rex, true), true),
            (format!("{rex} "), false),
            (rex.replacen("Namedrop", "Nomedrop", 1), false),
        ] {
            crate::executable::write_executable(
                &executable,
                format!(
                    "#!/bin/sh\nprintf '%s' '{}'\n",
                    output.replace('\'', "'\"'\"'")
                ),
            );
            let result = std::process::Command::new("/bin/sh")
                .arg(&wrapper)
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8(result.stdout).unwrap(),
                if forward { output } else { String::new() }
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    /// The UserPromptSubmit wrapper is the one before commit 16 without the
    /// line that backgrounded `hook mailbox-wake`: the hook starts the wake.
    /// It and the SessionStart wrapper name their runtime in a variable, which
    /// only a Rex block's bind reads and an older binary ignores.
    #[test]
    fn the_context_wrappers_name_their_runtime_and_start_no_wake() {
        for runtime in [AgentRuntime::Codex, AgentRuntime::ClaudeCode] {
            let wrapper = HookScript::Prompt
                .render(
                    runtime,
                    Path::new("/x/namedrop"),
                    Path::new("/s"),
                    Default::default(),
                )
                .unwrap();
            let prompt = format!(
                concat!(
                    "#!/bin/sh\n",
                    "output=$(NAMEDROP_HOOK_RUNTIME={} '/x/namedrop' hook user-prompt-submit --state-directory '/s' 2>/dev/null) || exit 0\n",
                    "if [ \"$output\" = '{{\"decision\":\"block\",\"reason\":\"Collaboration message sent.\"}}' ]; then\n",
                    "  printf '%s' \"$output\"\n",
                    "  exit 0\n",
                    "fi\n",
                ),
                runtime.as_str()
            );
            assert!(wrapper.starts_with(&prompt), "{wrapper}");
            assert!(!wrapper.contains("mailbox-wake"), "{wrapper}");
            let session = HookScript::Session
                .render(
                    runtime,
                    Path::new("/x/namedrop"),
                    Path::new("/s"),
                    Default::default(),
                )
                .unwrap();
            let start = format!(
                "#!/bin/sh\noutput=$(NAMEDROP_HOOK_RUNTIME={} '/x/namedrop' hook session-start --state-directory '/s' 2>/dev/null) || exit 0\n",
                runtime.as_str()
            );
            assert!(session.starts_with(&start), "{session}");
        }
    }

    /// The Stop wrapper holds the hook to its 250 ms under either multiplexer,
    /// and installing a package records the directory its wrappers bake.
    #[test]
    fn the_stop_wrapper_caps_both_multiplexers_and_the_install_is_recorded() {
        let root =
            std::env::temp_dir().join(format!("namedrop-stop-wrapper-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (home, state) = (root.join("home"), root.join("state"));
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&state).unwrap();
        let recorder = root.join("namedrop");
        crate::executable::write_executable(
            &recorder,
            "#!/bin/sh\nenv | grep _TIMEOUT_MS= | sort > \"$0.env\"\n",
        );
        let package =
            install_integration_package(&home, AgentRuntime::ClaudeCode, &recorder, &state)
                .unwrap();
        let status = std::process::Command::new("/bin/sh")
            .arg(package.join(STOP_SCRIPT_FILE))
            .env_remove("NAMEDROP_HERDR_TIMEOUT_MS")
            .env_remove("NAMEDROP_REX_TIMEOUT_MS")
            .stdin(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            fs::read_to_string(root.join("namedrop.env")).unwrap(),
            "NAMEDROP_HERDR_TIMEOUT_MS=250\nNAMEDROP_REX_TIMEOUT_MS=250\n"
        );
        assert_eq!(
            crate::locator::read_install_record(&home.join(".config/namedrop/state-directory")),
            Some(state.clone())
        );
        assert_eq!(
            install_record_mismatch(&home, AgentConfigDirectories::default()),
            None
        );
        crate::locator::write_install_record(
            &crate::installed_runtime::test_package_lease(),
            &home.join(".config/namedrop/state-directory"),
            Path::new("/elsewhere"),
        )
        .unwrap();
        assert_eq!(
            install_record_mismatch(&home, AgentConfigDirectories::default()),
            Some((
                home.join(".config/namedrop/state-directory"),
                PathBuf::from("/elsewhere")
            ))
        );
        fs::remove_dir_all(&root).unwrap();
    }

    /// Codex hashes every byte of the plugin, so a byte outside the revision could
    /// strand a running session with no new version to show for it.
    #[test]
    fn the_package_revision_covers_every_byte_of_the_package() {
        let root =
            std::env::temp_dir().join(format!("namedrop-package-revision-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (home, state) = (root.join("home"), root.join("state"));
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&state).unwrap();
        let config = AgentConfigDirectories::default();
        let package = prepare_integration_package(
            &home,
            AgentRuntime::Codex,
            Path::new("/test/namedrop"),
            &state,
            config,
        )
        .unwrap();
        let (_, manifest, _) = package
            .files
            .iter()
            .find(|(name, _, _)| *name == CODEX_MANIFEST_FILE)
            .unwrap();
        let manifest: Value = serde_json::from_str(manifest).unwrap();
        let revision = manifest["version"].as_str().unwrap();
        let unstamped: Vec<(&str, String)> = package
            .files
            .iter()
            .map(|(name, content, _)| (*name, content.replace(revision, REVISION_SLOT)))
            .collect();
        let files = |changed: Option<usize>| -> Vec<(String, String)> {
            unstamped
                .iter()
                .enumerate()
                .map(|(index, (name, content))| {
                    let mut content = content.clone();
                    if changed == Some(index) {
                        content.push('.');
                    }
                    ((*name).to_owned(), content)
                })
                .collect()
        };
        let digest = |files: &[(String, String)]| {
            let files: Vec<(&str, &str)> = files
                .iter()
                .map(|(name, content)| (name.as_str(), content.as_str()))
                .collect();
            package_revision(&files)
        };
        assert_eq!(digest(&files(None)), revision);
        for (index, (name, _)) in unstamped.iter().enumerate() {
            assert_ne!(
                digest(&files(Some(index))),
                revision,
                "{name} is outside the revision"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn subagent_hook_removal_waits_for_last_space_and_preserves_user_changes() {
        let root = std::env::temp_dir().join(format!(
            "namedrop-subagent-uninstall-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let executable = Path::new("/test/namedrop");
        for runtime in AgentRuntime::PACKAGED.iter().copied() {
            install_integration_package(&home, runtime, executable, &root).unwrap();
        }
        let claude = package_directory(&home, AgentRuntime::ClaudeCode);
        let codex = package_directory(&home, AgentRuntime::Codex);
        fs::write(claude.join("scripts/subagent"), "user edited script\n").unwrap();
        fs::write(codex.join("user-file"), "keep me").unwrap();
        let path = codex.join(HOOKS_FILE);
        let mut manifest: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let custom = json!({"hooks":[{"type":"command","command":"user-hook","timeout":20}]});
        manifest["hooks"]["SubagentStart"]
            .as_array_mut()
            .unwrap()
            .push(custom.clone());
        manifest["hooks"]["SubagentStart"]
            .as_array_mut()
            .unwrap()
            .push(json!(7));
        fs::write(&path, manifest.to_string()).unwrap();
        let ns_a = StateNamespace::for_space("test-socket", "test-a");
        let ns_b = StateNamespace::for_space("test-socket", "test-b");
        let attribution = MutationAttribution::new(crate::ActorKind::Human, "test", 10);
        let mut store = StateStore::open(&root).unwrap();
        store
            .transaction(|tx| {
                tx.activate_worktree(&ns_a, &attribution)?;
                tx.activate_worktree(&ns_b, &attribution)
            })
            .unwrap();
        store
            .transaction(|tx| tx.deactivate_worktree(&ns_a, &attribution))
            .unwrap();
        assert_eq!(
            remove_subagent_hooks(
                &crate::installed_runtime::test_package_lease(),
                &root,
                Some(&home)
            )
            .unwrap(),
            0
        );
        assert!(codex.join(SUBAGENT_SCRIPT_FILE).exists());
        store
            .transaction(|tx| tx.deactivate_worktree(&ns_b, &attribution))
            .unwrap();
        assert_eq!(
            remove_subagent_hooks(
                &crate::installed_runtime::test_package_lease(),
                &root,
                Some(&home)
            )
            .unwrap(),
            12
        );
        assert!(!codex.join(SUBAGENT_SCRIPT_FILE).exists());
        assert_eq!(
            fs::read_to_string(claude.join(SUBAGENT_SCRIPT_FILE)).unwrap(),
            "user edited script\n"
        );
        assert_eq!(
            fs::read_to_string(codex.join("user-file")).unwrap(),
            "keep me"
        );
        let actual: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(actual["hooks"]["SubagentStart"], json!([custom, 7]));
        for event in ["SessionStart", "UserPromptSubmit"] {
            assert_eq!(actual["hooks"][event].as_array().unwrap().len(), 1);
        }
        assert!(codex.join(SESSION_START_SCRIPT_FILE).exists());
        assert!(codex.join(HOOK_SCRIPT_FILE).exists());
        assert_eq!(
            remove_subagent_hooks(
                &crate::installed_runtime::test_package_lease(),
                &root,
                Some(&home)
            )
            .unwrap(),
            0
        );
        drop(store);
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn collaboration_allow_rules_have_the_exact_installed_prefix() {
        let actual =
            claude_allow_rules(Path::new("/opt/namedrop"), Path::new("/opt/state")).unwrap();
        let expected = [
            "Bash('/opt/namedrop' --plugin-state '/opt/state' describe *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' register *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' ack *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' send *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' reply *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' complete --no-reply *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' delivery inbox *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' snapshot publish *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' context inspect *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' context read *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' handoff status *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' handoff results *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' handoff preview *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' group list *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' handoff begin *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' handoff resolve *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' handoff adopt *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' reminder set *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' reminder list *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' reminder cancel *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' address list *)",
            "Bash('/opt/namedrop' --plugin-state '/opt/state' handoff acknowledge-granted *)",
            "Read(//opt/state/channel-images/**)",
        ];
        assert_eq!(actual, expected);
        for state in [
            "/opt/sta?e",
            "/opt/[state]",
            "/opt/state]",
            "/opt/{a,b}",
            "/opt/state}",
            "/opt/state (old)",
            "/opt/state)",
        ] {
            let rules = claude_allow_rules(Path::new("/opt/namedrop"), Path::new(state)).unwrap();
            assert_eq!(rules.len(), 22, "{state}");
            assert!(
                rules.iter().all(|rule| rule.starts_with("Bash(")),
                "{state}"
            );
        }
        assert!(claude_allow_rules(Path::new("/opt/namedrop"), Path::new("/opt/st*te")).is_err());
        for operation in crate::operation_catalog()
            .management_operations
            .iter()
            .filter(|operation| !operation.automatic_permission)
        {
            assert!(!actual.contains(&format!(
                "Bash('/opt/namedrop' --plugin-state '/opt/state' {} *)",
                operation.argv.join(" ")
            )));
        }
    }
}
