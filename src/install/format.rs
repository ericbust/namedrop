use super::*;
use crate::hook_adapter::HookAdapter;

type Files = Vec<(&'static str, String, Option<u32>)>;

impl HookAdapter {
    pub(super) fn components(runtime: AgentRuntime) -> &'static [&'static str] {
        match runtime {
            AgentRuntime::Antigravity => &[".gemini", "config", "skills", "namedrop"],
            AgentRuntime::Codex => &[".agents", "skills", "namedrop"],
            AgentRuntime::ClaudeCode => &[".claude", "skills", "namedrop"],
        }
    }

    pub(super) fn scripts(self) -> &'static [HookScript] {
        match self {
            Self::Native => &HOOK_SCRIPTS,
            Self::Antigravity => &[HookScript::Prompt, HookScript::Session, HookScript::Stop],
        }
    }

    pub(super) fn script(
        self,
        script: HookScript,
        runtime: AgentRuntime,
        executable: &Path,
        state: &Path,
        hosts: crate::installed_runtime::packages::Hosts,
    ) -> Result<String, String> {
        match self {
            Self::Antigravity => antigravity::script(script, executable, state),
            Self::Native => match script {
                HookScript::Prompt => hook_script(runtime, executable, state),
                HookScript::Session => session_start_script(runtime, executable, state, hosts.hc),
                HookScript::Subagent => subagent_script(runtime, executable, state),
                HookScript::Stop => stop_script(executable, state),
            },
        }
    }

    pub(super) fn hooks(self, directory: &Path) -> Result<String, String> {
        match self {
            Self::Native => hooks_manifest(directory),
            Self::Antigravity => Ok(format!("{}\n", antigravity::hooks(directory)?)),
        }
    }

    pub(super) fn metadata(
        self,
        files: &mut Files,
        executable: &Path,
        state: &Path,
    ) -> Result<(), String> {
        match self {
            Self::Antigravity => {
                files.push((
                    "permissions.json",
                    format!(
                        "{}\n",
                        json!({"allow":antigravity::rules(executable, state)?})
                    ),
                    None,
                ));
                files.push((
                    "version.json",
                    format!("{}\n", json!({"version":REVISION_SLOT})),
                    None,
                ));
            }
            Self::Native => {
                files.insert(
                    3,
                    (CODEX_MANIFEST_FILE, codex_manifest(REVISION_SLOT), None),
                );
                files.insert(
                    4,
                    (CLAUDE_MANIFEST_FILE, claude_manifest(REVISION_SLOT), None),
                );
                files.insert(6, (MARKETPLACE_FILE, marketplace_manifest(), None));
                let subagent = files
                    .iter()
                    .find(|(name, _, _)| *name == SUBAGENT_SCRIPT_FILE)
                    .expect("registered script");
                let digest = crate::lower_hex(&Sha256::digest(subagent.1.as_bytes()));
                files.push((
                    SUBAGENT_OWNERSHIP_FILE,
                    format!("{}\n", json!({"sha256":digest})),
                    Some(0o600),
                ));
            }
        }
        Ok(())
    }

    pub(super) fn configuration(
        self,
        home: &Path,
        directory: &Path,
        executable: &Path,
        state: &Path,
    ) -> Result<Option<antigravity::Prepared>, String> {
        match self {
            Self::Native => Ok(None),
            Self::Antigravity => antigravity::prepare(home, directory, executable, state).map(Some),
        }
    }

    pub(super) fn inspect_configuration(
        self,
        home: &Path,
        directory: &Path,
        executable: &Path,
        state: &Path,
    ) -> Result<(), String> {
        match self {
            Self::Native => Ok(()),
            Self::Antigravity => antigravity::inspect(home, directory, executable, state),
        }
    }

    pub(super) fn available_on(self, home: &Path) -> bool {
        match self {
            Self::Native => true,
            Self::Antigravity => antigravity::installed(home),
        }
    }

    pub(crate) fn reports_package(self, directory: Option<&Path>) -> bool {
        match self {
            Self::Native => true,
            Self::Antigravity => directory.is_some_and(super::package_present),
        }
    }

    pub(crate) fn skill_note(self) -> Option<&'static str> {
        match self {
            Self::Native => None,
            Self::Antigravity => Some(crate::hook_adapter::SANDBOX_NOTE),
        }
    }
}
