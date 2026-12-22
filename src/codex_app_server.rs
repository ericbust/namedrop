//! Whether Codex's shared app-server is in play for a Codex home, which Herdr
//! panes it serves, and the one message Namedrop gives about it. Everything
//! here only reads: config.toml, the server's pid file and the process table.

use crate::integration::pane_agent_runtime;
use crate::mux::MuxKind;
use crate::{AgentConfigDirectories, AgentRuntime, DiscoveredPane, LifecycleRuntime};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};
use toml_edit::{DocumentMut, Item};

pub(crate) const SUMMARY: &str = "Codex runs its sessions through its shared app-server, so Herdr cannot tell which pane each Codex session is in.";

pub(crate) const EXPLANATION: &str = "Since version 0.162, Codex starts one background app-server for each Codex home (CODEX_HOME) and runs every session's hooks inside it. That server keeps the environment of wherever it was first started, not of the pane you type in. Herdr then files a Codex session under the wrong pane or under none: mentions to that agent stay queued, a second Codex pane's session can be filed under the first, and Namedrop's own Codex hooks go silent. Submitting another prompt or reinstalling the Herdr integration does not help. The server also updates and restarts itself, which can close an open Codex window the next time it saves a setting.";

pub(crate) const LINGERING: &str = "daemon_auto_start is already off; the server started earlier keeps serving new Codex sessions until it is stopped.";

pub(crate) const FIX: &str = "The fix turns the shared app-server off, so each Codex runs inside its own pane, where Herdr can see it. While it is off, the `codex agents` session browser and Codex remote control are unavailable. Namedrop never changes Codex settings: run the steps yourself, or let the agent in the pane run them once you approve.";

pub(crate) const DISABLE: &str = "codex features disable daemon_auto_start";
pub(crate) const STOP: &str = "codex app-server daemon stop";
pub(crate) const PER_SESSION: &str = "codex --no-daemon";
pub(crate) const ENABLE: &str = "codex features enable daemon_auto_start";
#[cfg(test)]
pub(crate) const COMMANDS: [&str; 4] = [DISABLE, STOP, PER_SESSION, ENABLE];

/// Each line is exactly one of the commands or prose that does not start with
/// "codex ", so every renderer can print the commands raw and copyable.
pub(crate) const STEPS: [&str; 7] = [
    DISABLE,
    STOP,
    "Then restart Codex in each of its Herdr panes. The stop is needed because a running server keeps taking new sessions even with the setting off. It disconnects every open Codex window that uses it, including the one whose agent ran these steps for you; relaunch those windows.",
    "To fix one session only, leave the setting on and start that Codex with:",
    PER_SESSION,
    "To undo the fix and turn the shared app-server back on:",
    ENABLE,
];

/// The advice every structured consumer carries, in the words of the home
/// whose panes or blocks it is about.
pub(crate) fn advice(lingering: bool, kind: MuxKind) -> Value {
    json!({
        "status": "codex_shared_app_server",
        "summary": summary(kind),
        "explanation": explanation(lingering, kind),
        "fix": kind.text(FIX, REX_FIX, HC_FIX),
        "steps": match kind {
            MuxKind::Herdr => STEPS,
            MuxKind::Rex => REX_STEPS,
            MuxKind::Hc => HC_STEPS,
        },
    })
}

pub(crate) fn summary(kind: MuxKind) -> &'static str {
    kind.text(SUMMARY, REX_SUMMARY, HC_SUMMARY)
}

pub(crate) fn explanation(lingering: bool, kind: MuxKind) -> String {
    let explanation = kind.text(EXPLANATION, REX_EXPLANATION, HC_EXPLANATION);
    if lingering {
        format!("{explanation} {LINGERING}")
    } else {
        explanation.to_owned()
    }
}

pub(crate) fn advice_lines(lingering: bool) -> impl Iterator<Item = &'static str> {
    [SUMMARY, EXPLANATION]
        .into_iter()
        .chain(lingering.then_some(LINGERING))
        .chain([FIX])
        .chain(STEPS)
}

/// One line for Codex's warning row.
pub(crate) fn banner() -> String {
    format!(
        "Namedrop: Codex runs through its shared app-server, so Herdr cannot tell which pane this session is in; mentions to it stay queued or reach the wrong pane. Fix: {DISABLE}, then {STOP}, then restart Codex in its panes. One session only: {PER_SESSION}. Undo: {ENABLE}. Namedrop changes nothing itself; see namedrop doctor."
    )
}

/// Model-facing text that lets the agent in the pane relay the notice and
/// offer the fix with the person's approval.
pub(crate) fn agent_guidance() -> String {
    format!(
        "Namedrop shared app-server notice. Relay the notice below to the person once, in plain words, in your next reply. Run none of its commands without the person's approval. If they approve, run `{DISABLE}`, then tell them that `{STOP}` disconnects this session too before you run it, and remind them to restart Codex in each of its Herdr panes. To fix one session only, they can start it with `{PER_SESSION}`."
    )
}

/// The notice's words in a Rex pane. The shared server runs its hooks
/// outside every pane's program, so no Codex session there ever binds to
/// its pane.
pub(crate) const REX_SUMMARY: &str = "Codex runs its sessions through its shared app-server, so Namedrop cannot tell which Rex pane each Codex session is in.";

pub(crate) const REX_EXPLANATION: &str = "Since version 0.162, Codex starts one background app-server for each Codex home (CODEX_HOME) and runs every session's hooks inside it. That server keeps the environment of wherever it was first started, not of the pane you type in, and its hooks run outside the pane's program. Namedrop then cannot bind a Codex session to its pane: the agent cannot take a mention name, and mentions to it stay queued. Submitting another prompt does not help. The server also updates and restarts itself, which can close an open Codex window the next time it saves a setting.";

pub(crate) const REX_FIX: &str = "The fix turns the shared app-server off, so each Codex runs inside its own pane, where Namedrop can see it. While it is off, the `codex agents` session browser and Codex remote control are unavailable. Namedrop never changes Codex settings: run the steps yourself, or let the agent in the pane run them once you approve.";

pub(crate) const REX_STEPS: [&str; 7] = [
    DISABLE,
    STOP,
    "Then restart Codex in each of its Rex panes. The stop is needed because a running server keeps taking new sessions even with the setting off. It disconnects every open Codex window that uses it, including the one whose agent ran these steps for you; relaunch those windows.",
    "To fix one session only, leave the setting on and start that Codex with:",
    PER_SESSION,
    "To undo the fix and turn the shared app-server back on:",
    ENABLE,
];

/// `advice_lines`, `banner`, and `agent_guidance` for a Codex whose hooks
/// run in a Rex home.
pub(crate) fn rex_advice_lines() -> impl Iterator<Item = &'static str> {
    [REX_SUMMARY, REX_EXPLANATION, REX_FIX]
        .into_iter()
        .chain(REX_STEPS)
}

pub(crate) fn rex_banner() -> String {
    format!(
        "Namedrop: Codex runs through its shared app-server, so Namedrop cannot tell which Rex pane this session is in; mentions to it stay queued. Fix: {DISABLE}, then {STOP}, then restart Codex in its panes. One session only: {PER_SESSION}. Undo: {ENABLE}. Namedrop changes nothing itself; see namedrop doctor."
    )
}

pub(crate) fn rex_agent_guidance() -> String {
    format!(
        "Namedrop shared app-server notice. Relay the notice below to the person once, in plain words, in your next reply. Run none of its commands without the person's approval. If they approve, run `{DISABLE}`, then tell them that `{STOP}` disconnects this session too before you run it, and remind them to restart Codex in each of its Rex panes. To fix one session only, they can start it with `{PER_SESSION}`."
    )
}

pub(crate) const HC_SUMMARY: &str = "Codex runs its sessions through its shared app-server, so Namedrop cannot tell which Herdr app pane each Codex session is in.";

pub(crate) const HC_EXPLANATION: &str = "Since version 0.162, Codex starts one background app-server for each Codex home (CODEX_HOME) and runs every session's hooks inside it. That server keeps the environment of wherever it was first started, not of the pane you type in, and its hooks run outside the pane's program. Namedrop then cannot bind a Codex session to its pane: the agent cannot take a mention name, and mentions to it stay queued. Submitting another prompt does not help. The server also updates and restarts itself, which can close an open Codex window the next time it saves a setting.";

pub(crate) const HC_FIX: &str = "The fix turns the shared app-server off, so each Codex runs inside its own pane, where Namedrop can see it. While it is off, the `codex agents` session browser and Codex remote control are unavailable. Namedrop never changes Codex settings: run the steps yourself, or let the agent in the pane run them once you approve.";

pub(crate) const HC_STEPS: [&str; 7] = [
    DISABLE,
    STOP,
    "Then restart Codex in each of its Herdr app panes. The stop is needed because a running server keeps taking new sessions even with the setting off. It disconnects every open Codex window that uses it, including the one whose agent ran these steps for you; relaunch those windows.",
    "To fix one session only, leave the setting on and start that Codex with:",
    PER_SESSION,
    "To undo the fix and turn the shared app-server back on:",
    ENABLE,
];

/// `advice_lines`, `banner`, and `agent_guidance` for a Codex whose hooks
/// run in a Herdr app home.
pub(crate) fn hc_advice_lines() -> impl Iterator<Item = &'static str> {
    [HC_SUMMARY, HC_EXPLANATION, HC_FIX]
        .into_iter()
        .chain(HC_STEPS)
}

pub(crate) fn hc_banner() -> String {
    format!(
        "Namedrop: Codex runs through its shared app-server, so Namedrop cannot tell which Herdr app pane this session is in; mentions to it stay queued. Fix: {DISABLE}, then {STOP}, then restart Codex in its panes. One session only: {PER_SESSION}. Undo: {ENABLE}. Namedrop changes nothing itself; see namedrop doctor."
    )
}

pub(crate) fn hc_agent_guidance() -> String {
    format!(
        "Namedrop shared app-server notice. Relay the notice below to the person once, in plain words, in your next reply. Run none of its commands without the person's approval. If they approve, run `{DISABLE}`, then tell them that `{STOP}` disconnects this session too before you run it, and remind them to restart Codex in each of its Herdr app panes. To fix one session only, they can start it with `{PER_SESSION}`."
    )
}

/// What a plain `codex` started now under one Codex home does with its session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CodexAppServer {
    /// Sessions run in their own `codex` process. Also the answer for a Codex
    /// older than 0.162 and for an unusable Codex home.
    InProcess,
    /// No server runs now, but the next plain `codex` starts one: the setting
    /// is not off and this Codex home has used a server before.
    StartsOnNextSession,
    /// A server runs now. New plain `codex` sessions join it even when the
    /// setting is off.
    Running(RunningServer),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RunningServer {
    /// A live pid that passes `is_server_process`, so a stale pid file never
    /// produces this value.
    pub(crate) pid: u32,
    pub(crate) pid_file: PathBuf,
    /// The persisted `features.daemon_auto_start`; an absent key means true.
    pub(crate) auto_start: bool,
}

impl CodexAppServer {
    pub(crate) fn advice(&self, kind: MuxKind) -> Option<Value> {
        match self {
            Self::InProcess => None,
            Self::StartsOnNextSession => Some(advice(false, kind)),
            Self::Running(server) => Some(advice(!server.auto_start, kind)),
        }
    }
}

pub(crate) fn observe(home: Option<&Path>, config: AgentConfigDirectories<'_>) -> CodexAppServer {
    let Some(home) = home else {
        return CodexAppServer::InProcess;
    };
    let codex_home = config.codex(home);
    if !codex_home.is_absolute() {
        return CodexAppServer::InProcess;
    }
    let auto_start = fs::read_to_string(codex_home.join("config.toml"))
        .ok()
        .and_then(|text| text.parse::<DocumentMut>().ok())
        .and_then(|document| {
            document
                .get("features")
                .and_then(|features| features.get("daemon_auto_start"))
                .and_then(Item::as_bool)
        })
        .unwrap_or(true);
    let pid_file = codex_home.join("app-server-daemon/daemon.pid");
    let pid = fs::read_to_string(&pid_file)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|record| record.get("pid")?.as_u64())
        .and_then(|pid| u32::try_from(pid).ok());
    if let Some(pid) = pid
        && is_server_process(pid)
    {
        return CodexAppServer::Running(RunningServer {
            pid,
            pid_file,
            auto_start,
        });
    }
    let used_a_server = ["app-server-daemon", "packages/app-server-daemon"]
        .iter()
        .any(|directory| fs::metadata(codex_home.join(directory)).is_ok_and(|m| m.is_dir()));
    if auto_start && used_a_server {
        CodexAppServer::StartsOnNextSession
    } else {
        CodexAppServer::InProcess
    }
}

/// The Codex panes, from one list, whose sessions go through a running server.
/// Never empty: `served_codex_panes` returns `None` instead.
#[derive(Clone, Debug)]
pub(crate) struct ServedPanes {
    pub(crate) server: RunningServer,
    pane_ids: Vec<String>,
}

impl ServedPanes {
    pub(crate) fn serves(&self, pane_id: &str) -> bool {
        self.pane_ids.iter().any(|id| id == pane_id)
    }

    pub(crate) fn pane_ids(&self) -> &[String] {
        &self.pane_ids
    }

    pub(crate) fn advice(&self, kind: MuxKind) -> Value {
        advice(!self.server.auto_start, kind)
    }
}

/// A Codex pane counts as served unless its foreground processes prove it runs
/// in-process. When Herdr does not answer, it counts as served, because a
/// server is running.
pub(crate) fn served_codex_panes<M: crate::mux::MuxRead, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
    panes: &[DiscoveredPane],
) -> Option<ServedPanes> {
    let codex = panes
        .iter()
        .filter(|pane| pane_agent_runtime(pane) == Some(AgentRuntime::Codex))
        .collect::<Vec<_>>();
    if codex.is_empty() {
        return None;
    }
    let CodexAppServer::Running(server) = observe(runtime.home_directory, runtime.agent_config)
    else {
        return None;
    };
    let pane_ids = codex
        .into_iter()
        .filter(|pane| !pane_runs_in_process(runtime.mux, &pane.pane_id))
        .map(|pane| pane.pane_id.clone())
        .collect::<Vec<_>>();
    (!pane_ids.is_empty()).then_some(ServedPanes { server, pane_ids })
}

pub(crate) fn runs_inside_server() -> bool {
    crate::terminal::ancestor_pids(std::process::id()).any(is_server_process)
}

const IN_PROCESS_FLAGS: [&str; 2] = ["--no-daemon", "--dangerously-bypass-hook-trust"];

fn pane_runs_in_process(mux: &impl crate::mux::MuxRead, pane_id: &str) -> bool {
    // No answer from Herdr proves nothing, so the pane stays served.
    let Some(pids) = crate::terminal::foreground_process_ids(mux, pane_id) else {
        return false;
    };
    pids.into_iter()
        .filter_map(crate::terminal::process_arguments)
        .any(|argv| argv.iter().any(|a| IN_PROCESS_FLAGS.contains(&a.as_str())))
}

/// The server runs from `<CODEX_HOME>/packages/app-server-daemon/releases/<v>/`,
/// which also rejects a reused pid that a stale pid file still names.
fn is_server_process(pid: u32) -> bool {
    crate::terminal::process_arguments(pid)
        .and_then(|argv| argv.into_iter().next())
        .is_some_and(|program| is_server_binary(Path::new(&program)))
        || crate::terminal::process_executable(pid).is_some_and(|path| is_server_binary(&path))
}

fn is_server_binary(path: &Path) -> bool {
    let components = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect::<Vec<_>>();
    components
        .windows(3)
        .any(|window| window == ["packages", "app-server-daemon", "releases"])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::process::CommandExt;
    use std::{
        collections::BTreeMap,
        process::{Child, Command, Stdio},
        sync::atomic::{AtomicU64, Ordering},
        time::{Duration, Instant},
    };

    struct Root(PathBuf);
    impl Root {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "namedrop-app-server-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn codex_home(&self) -> PathBuf {
            self.0.join(".codex")
        }
        fn write(&self, relative: &str, contents: &str) {
            let path = self.codex_home().join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        fn observe(&self) -> CodexAppServer {
            observe(Some(&self.0), AgentConfigDirectories::default())
        }
    }
    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_server_fixture() {
        if std::env::var_os("NAMEDROP_TEST_SERVER_CHILD").is_some() {
            // The fixture owns the other end. An interrupted parent closes it too.
            std::io::copy(&mut std::io::stdin(), &mut std::io::sink()).unwrap();
        }
    }

    struct Process(Child);
    impl Process {
        fn spawn(command: &mut Command) -> Self {
            Self::spawn_with_arguments(command, crate::terminal::process_arguments)
        }
        fn spawn_with_arguments(
            command: &mut Command,
            mut arguments: impl FnMut(u32) -> Option<Vec<String>>,
        ) -> Self {
            let expected = command
                .get_args()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect::<Vec<_>>();
            #[cfg(windows)]
            let stdin = Stdio::piped();
            #[cfg(not(windows))]
            let stdin = Stdio::null();
            let child = Self(
                command
                    .process_group(0)
                    .stdin(stdin)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            while arguments(child.pid())
                .is_none_or(|argv| argv.get(1..) != Some(expected.as_slice()))
            {
                assert!(Instant::now() < deadline, "argv never appeared");
                std::thread::sleep(Duration::from_millis(2));
            }
            child
        }
        #[cfg(windows)]
        const WINDOWS_HELPER_PREFIX: [&'static str; 3] = [
            "--exact",
            "--",
            "codex_app_server::tests::windows_server_fixture",
        ];
        #[cfg(windows)]
        fn helper_at(executable: &Path, args: &[&str]) -> Command {
            let mut command = Command::new(executable);
            command
                .args(Self::WINDOWS_HELPER_PREFIX)
                .args(args)
                .env("NAMEDROP_TEST_SERVER_CHILD", "1");
            command
        }
        #[cfg(windows)]
        fn helper(args: &[&str]) -> Command {
            Self::helper_at(&std::env::current_exe().unwrap(), args)
        }
        #[cfg(not(windows))]
        fn pane(flag: &str) -> Self {
            Self::spawn(Command::new("sleep").arg0(flag).arg("30"))
        }
        #[cfg(windows)]
        fn pane(flag: &str) -> Self {
            Self::spawn(&mut Self::helper(&[flag]))
        }
        #[cfg(windows)]
        fn server(codex_home: &Path) -> Self {
            // Use the actual executable path, without needing a Codex installation.
            let path = codex_home.join("packages/app-server-daemon/releases/test/bin/codex.exe");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::copy(std::env::current_exe().unwrap(), &path).unwrap();
            Self(
                Command::new(path)
                    .args(["--exact", "codex_app_server::tests::windows_server_fixture"])
                    .env("NAMEDROP_TEST_SERVER_CHILD", "1")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
            )
        }
        #[cfg(not(windows))]
        fn server(codex_home: &Path) -> Self {
            let program =
                codex_home.join("packages/app-server-daemon/releases/0.162.1-x/bin/codex");
            Self::spawn(Command::new("sleep").arg0(&program).arg("30"))
        }
        fn pid(&self) -> u32 {
            self.0.id()
        }
    }

    #[test]
    fn spawn_waits_until_requested_arguments_are_visible() {
        let mut reads = 0;
        #[cfg(not(windows))]
        let mut command = {
            let mut command = Command::new("sleep");
            command.arg0("--no-daemon").arg("30");
            command
        };
        #[cfg(windows)]
        let mut command = Process::helper(&["--no-daemon", "30"]);
        let process = Process::spawn_with_arguments(&mut command, |pid| {
            reads += 1;
            match reads {
                1 => None,
                2 => Some(Vec::new()),
                3 => Some(vec!["--no-daemon".to_owned()]),
                _ => crate::terminal::process_arguments(pid),
            }
        });
        assert!(
            reads >= 4,
            "spawn accepted incomplete arguments after {reads} reads"
        );
        #[cfg(not(windows))]
        assert_eq!(
            crate::terminal::process_arguments(process.pid()).unwrap(),
            ["--no-daemon", "30"]
        );
        #[cfg(windows)]
        {
            let argv = crate::terminal::process_arguments(process.pid()).unwrap();
            let mut expected = Process::WINDOWS_HELPER_PREFIX.to_vec();
            expected.extend(["--no-daemon", "30"]);
            assert_eq!(argv[1..], expected);
        }
    }

    #[test]
    fn spawn_reaps_the_child_when_the_argument_probe_panics() {
        let mut pid = None;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(not(windows))]
            let mut command = {
                let mut command = Command::new("sleep");
                command.arg("30");
                command
            };
            #[cfg(windows)]
            let mut command = Process::helper(&["30"]);
            Process::spawn_with_arguments(&mut command, |child_pid| {
                pid = Some(child_pid);
                panic!("argument probe failed");
            });
        }));
        assert!(result.is_err());
        assert!(crate::terminal::process_arguments(pid.unwrap()).is_none());
    }

    impl Drop for Process {
        fn drop(&mut self) {
            crate::platform::kill_group(&self.0);
            let _ = self.0.wait();
        }
    }

    fn pid_record(pid: u32) -> String {
        json!({"pid": pid, "processStartTime": "Fri Oct 23 07:53:57 2026"}).to_string()
    }

    fn running(root: &Root, pid: u32, auto_start: bool) -> CodexAppServer {
        CodexAppServer::Running(RunningServer {
            pid,
            pid_file: root.codex_home().join("app-server-daemon/daemon.pid"),
            auto_start,
        })
    }

    fn snapshot(directory: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let mut entries = BTreeMap::new();
        let mut pending = vec![directory.to_path_buf()];
        while let Some(path) = pending.pop() {
            for entry in fs::read_dir(&path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    entries.insert(path.clone(), None);
                    pending.push(path);
                } else {
                    entries.insert(path.clone(), Some(fs::read(&path).unwrap()));
                }
            }
        }
        entries
    }

    #[test]
    fn no_home_or_codex_home_means_in_process() {
        assert_eq!(
            observe(None, AgentConfigDirectories::default()),
            CodexAppServer::InProcess
        );
        let root = Root::new();
        assert_eq!(root.observe(), CodexAppServer::InProcess);
    }

    #[test]
    fn a_codex_that_never_used_a_server_runs_in_process() {
        let root = Root::new();
        root.write("config.toml", "model = \"gpt-5\"\n");
        assert_eq!(root.observe(), CodexAppServer::InProcess);
    }

    #[test]
    fn a_codex_home_that_used_a_server_starts_one_on_the_next_session() {
        for directory in ["app-server-daemon", "packages/app-server-daemon"] {
            let root = Root::new();
            fs::create_dir_all(root.codex_home().join(directory)).unwrap();
            assert_eq!(root.observe(), CodexAppServer::StartsOnNextSession);
            root.write("config.toml", "[features]\ndaemon_auto_start = false\n");
            assert_eq!(root.observe(), CodexAppServer::InProcess, "{directory}");
        }
    }

    #[test]
    fn a_live_server_named_by_the_pid_file_is_running() {
        let root = Root::new();
        let server = Process::server(&root.codex_home());
        root.write("app-server-daemon/daemon.pid", &pid_record(server.pid()));
        assert_eq!(root.observe(), running(&root, server.pid(), true));
    }

    #[test]
    fn a_server_still_running_after_the_setting_was_turned_off_is_running() {
        let root = Root::new();
        let server = Process::server(&root.codex_home());
        root.write("config.toml", "[features]\ndaemon_auto_start = false\n");
        root.write("app-server-daemon/daemon.pid", &pid_record(server.pid()));
        let observed = root.observe();
        assert_eq!(observed, running(&root, server.pid(), false));
        let advice = observed.advice(MuxKind::Herdr).unwrap();
        assert_eq!(
            advice["explanation"],
            format!("{EXPLANATION} {LINGERING}"),
            "the lingering server is named"
        );
    }

    #[test]
    fn a_pid_file_naming_a_process_that_is_not_a_server_is_stale() {
        let root = Root::new();
        root.write(
            "app-server-daemon/daemon.pid",
            &pid_record(std::process::id()),
        );
        assert_eq!(root.observe(), CodexAppServer::StartsOnNextSession);
    }

    #[test]
    fn a_pid_file_naming_a_dead_server_is_stale() {
        let root = Root::new();
        let pid = Process::server(&root.codex_home()).pid();
        root.write("config.toml", "[features]\ndaemon_auto_start = false\n");
        root.write("app-server-daemon/daemon.pid", &pid_record(pid));
        assert_eq!(root.observe(), CodexAppServer::InProcess);
    }

    #[test]
    fn malformed_files_never_panic_and_leave_the_setting_on() {
        let root = Root::new();
        root.write("config.toml", "[features\ndaemon_auto_start = ");
        root.write("app-server-daemon/daemon.pid", "{\"pid\": \"many\"");
        assert_eq!(root.observe(), CodexAppServer::StartsOnNextSession);
        root.write("config.toml", "[features]\ndaemon_auto_start = \"no\"\n");
        root.write("app-server-daemon/daemon.pid", "{\"pid\": 99999999999}");
        assert_eq!(root.observe(), CodexAppServer::StartsOnNextSession);
    }

    #[test]
    fn a_relative_codex_home_is_never_read() {
        let root = Root::new();
        let relative = Path::new("relative-codex-home");
        let config = AgentConfigDirectories {
            claude: None,
            codex: Some(relative),
            config: None,
        };
        assert_eq!(observe(Some(&root.0), config), CodexAppServer::InProcess);
        let empty = AgentConfigDirectories {
            claude: None,
            codex: Some(Path::new("")),
            config: None,
        };
        assert_eq!(observe(Some(&root.0), empty), CodexAppServer::InProcess);
    }

    #[test]
    fn observing_changes_nothing_under_the_codex_home() {
        let root = Root::new();
        let server = Process::server(&root.codex_home());
        root.write("config.toml", "[features]\ndaemon_auto_start = true\n");
        root.write("app-server-daemon/daemon.pid", &pid_record(server.pid()));
        fs::create_dir_all(root.codex_home().join("app-server-control")).unwrap();
        let before = snapshot(&root.0);
        assert!(matches!(root.observe(), CodexAppServer::Running(_)));
        assert_eq!(snapshot(&root.0), before);
    }

    #[test]
    fn process_arguments_round_trip_spaces_non_ascii_and_long_argv() {
        let long = "x".repeat(5000);
        let arguments = ["two words", "naïve café", "", "--no-daemon", &long];
        #[cfg(not(windows))]
        {
            let child = Process::spawn(Command::new("sleep").arg0("my sleep").arg("30"));
            let probe = Process::spawn(
                Command::new("/bin/sh")
                    .arg0("probe")
                    .args(["-c", "sleep 30; :", "sh"])
                    .args(arguments),
            );
            let sleep = crate::terminal::process_arguments(child.pid());
            let shell = crate::terminal::process_arguments(probe.pid());
            assert_eq!(sleep.unwrap(), ["my sleep", "30"]);
            let mut expected = vec!["probe", "-c", "sleep 30; :", "sh"];
            expected.extend(arguments);
            assert_eq!(shell.unwrap(), expected);
        }
        #[cfg(windows)]
        {
            let root = Root::new();
            let spaced_exe = root.0.join("my helper.exe");
            fs::copy(std::env::current_exe().unwrap(), &spaced_exe).unwrap();
            let child = Process::spawn(&mut Process::helper_at(&spaced_exe, &["30"]));
            let probe = Process::spawn(&mut Process::helper(&arguments));
            let child_argv = crate::terminal::process_arguments(child.pid()).unwrap();
            let probe_argv = crate::terminal::process_arguments(probe.pid()).unwrap();
            assert_eq!(Path::new(&child_argv[0]), spaced_exe);
            let mut expected_child = Process::WINDOWS_HELPER_PREFIX.to_vec();
            expected_child.push("30");
            assert_eq!(child_argv[1..], expected_child);
            assert_eq!(Path::new(&probe_argv[0]), std::env::current_exe().unwrap());
            let mut expected_probe = Process::WINDOWS_HELPER_PREFIX.to_vec();
            expected_probe.extend(arguments);
            assert_eq!(probe_argv[1..], expected_probe);
        }
    }

    #[test]
    fn server_detection_checks_the_test_runners_ancestors() {
        #[cfg(unix)]
        assert!(!runs_inside_server());
        // A Windows test launched by Codex can really be inside the daemon.
        // Its release tree identifies it even when argv is unavailable.
        #[cfg(windows)]
        {
            assert!(!is_server_process(std::process::id()));
            let hosted = crate::terminal::ancestor_pids(std::process::id())
                .filter_map(crate::terminal::process_executable)
                .any(|exe| {
                    exe.ancestors()
                        .skip(1)
                        .any(|dir| dir.ends_with("packages/app-server-daemon/releases"))
                });
            assert_eq!(runs_inside_server(), hosted);
        }
        assert!(
            crate::terminal::ancestor_pids(std::process::id())
                .any(|pid| pid == crate::platform::process::parent_id())
        );
    }

    #[test]
    fn the_identity_rule_needs_the_release_directory_components() {
        assert!(is_server_binary(Path::new(
            "/h/.codex/packages/app-server-daemon/releases/0.162.1-x86_64/bin/codex"
        )));
        assert!(!is_server_binary(Path::new("/usr/bin/codex")));
        assert!(!is_server_binary(Path::new(
            "/h/.codex/packages/app-server-daemon/current/bin/codex"
        )));
        assert!(!is_server_binary(Path::new(
            "/h/packages-app-server-daemon-releases"
        )));
    }

    /// Answers `pane process-info` for each pane in `foreground`, with shell
    /// 1, unless the pane is in `no_shell`, foreground group 2, and those
    /// pids, and fails every other read, as the old fake did. Panes
    /// `w1:p1` to `w1:p4` exist, so a pane the test gave no process fails as
    /// unanswered rather than gone.
    fn herdr(
        foreground: BTreeMap<String, Vec<u32>>,
        no_shell: Vec<&'static str>,
    ) -> crate::mux::fake::StrictSpace {
        let mut world = crate::mux::fake::FakeMux::world()
            .endpoint("default")
            .space("w1");
        for pane in ["w1:p1", "w1:p2", "w1:p3", "w1:p4"] {
            world = world.pane(pane);
            if let Some(pids) = foreground.get(pane) {
                world = world.process(crate::mux::PaneProcess {
                    shell_pid: (!no_shell.contains(&pane)).then_some(1),
                    foreground_group: Some(2),
                    foreground_pids: pids.clone(),
                    tty: None,
                });
            }
        }
        crate::mux::fake::StrictSpace::new(world.build(), &[], crate::mux::fake::Takes::nothing())
    }

    fn pane(pane_id: &str, agent: crate::AgentRuntime) -> DiscoveredPane {
        DiscoveredPane {
            pane_id: pane_id.to_owned(),
            terminal_id: format!("t-{pane_id}"),
            tab_id: "w1:t1".to_owned(),
            workspace_id: "w1".to_owned(),
            cwd: None,
            pane_label: None,
            agent: Some(crate::mux::AgentIdentity {
                kind: crate::mux::AgentKind::Known(agent),
                label: None,
                session: crate::mux::SessionClaim::None,
            }),
            agent_status: None,
            idle_state_label: None,
        }
    }

    fn served(
        root: &Root,
        herdr: &crate::mux::fake::FakeMux,
        panes: &[DiscoveredPane],
    ) -> Option<ServedPanes> {
        let runtime = LifecycleRuntime {
            state_directory: &root.0,
            home_directory: Some(&root.0),
            agent_config: AgentConfigDirectories::default(),
            cwd: &root.0,
            workspace_id: Some("w1"),
            current_pane_id: None,
            session_socket_id: "default",
            mux: herdr,
            clock: &(),
            ids: &(),
        };
        served_codex_panes(&runtime, panes)
    }

    #[test]
    fn served_panes_are_the_codex_panes_not_proven_in_process() {
        let root = Root::new();
        let server = Process::server(&root.codex_home());
        root.write("app-server-daemon/daemon.pid", &pid_record(server.pid()));
        let in_process = Process::pane("--no-daemon");
        let plain = Process::pane("codex");
        #[cfg(not(windows))]
        let expected_exe = Some(std::ffi::OsStr::new("sleep").to_os_string());
        #[cfg(windows)]
        let expected_exe = std::env::current_exe()
            .unwrap()
            .file_name()
            .map(std::ffi::OsStr::to_os_string);
        for process in [&in_process, &plain] {
            assert_eq!(
                crate::terminal::process_executable(process.pid())
                    .unwrap()
                    .file_name()
                    .map(std::ffi::OsStr::to_os_string),
                expected_exe,
                "pane fixtures must run directly without a shell launcher"
            );
        }
        let herdr = herdr(
            BTreeMap::from([
                ("w1:p1".to_owned(), vec![in_process.pid()]),
                ("w1:p2".to_owned(), vec![plain.pid()]),
            ]),
            Vec::new(),
        );
        let only_in_process = served(&root, &herdr, &[pane("w1:p1", crate::AgentRuntime::Codex)]);
        let mixed = served(
            &root,
            &herdr,
            &[
                pane("w1:p1", crate::AgentRuntime::Codex),
                pane("w1:p2", crate::AgentRuntime::Codex),
                pane("w1:p3", crate::AgentRuntime::Codex),
                pane("w1:p4", crate::AgentRuntime::ClaudeCode),
            ],
        );
        assert!(
            only_in_process.is_none(),
            "a --no-daemon pane is not served"
        );
        let mixed = mixed.expect("a plain Codex pane beside a running server is served");
        assert_eq!(
            mixed.pane_ids(),
            ["w1:p2", "w1:p3"],
            "w1:p3 has no process info"
        );
        assert!(mixed.serves("w1:p2") && !mixed.serves("w1:p1") && !mixed.serves("w1:p4"));
        assert_eq!(mixed.server.pid, server.pid());
    }

    /// A Rex block can run Codex as its own program, so its process reply
    /// names no shell. Its foreground group still shows `--no-daemon`.
    #[test]
    fn an_in_process_pane_with_no_shell_is_not_served() {
        let root = Root::new();
        let server = Process::server(&root.codex_home());
        root.write("app-server-daemon/daemon.pid", &pid_record(server.pid()));
        let in_process = Process::pane("--no-daemon");
        let plain = Process::pane("codex");
        let host = herdr(
            BTreeMap::from([
                ("w1:p1".to_owned(), vec![in_process.pid()]),
                ("w1:p2".to_owned(), vec![plain.pid()]),
            ]),
            vec!["w1:p1", "w1:p2"],
        );
        let served = served(
            &root,
            &host,
            &[
                pane("w1:p1", crate::AgentRuntime::Codex),
                pane("w1:p2", crate::AgentRuntime::Codex),
            ],
        )
        .expect("a plain Codex with no shell is still served");
        assert_eq!(served.pane_ids(), ["w1:p2"]);
    }

    #[test]
    fn bypass_hook_trust_flag_is_in_process_and_exited_pid_stays_served() {
        let root = Root::new();
        let server = Process::server(&root.codex_home());
        root.write("app-server-daemon/daemon.pid", &pid_record(server.pid()));
        let bypass = Process::pane("--dangerously-bypass-hook-trust");
        let dead_pid = Process::pane("--no-daemon").pid();
        assert!(crate::terminal::process_arguments(dead_pid).is_none());
        let host = herdr(
            BTreeMap::from([
                ("w1:p1".to_owned(), vec![bypass.pid()]),
                ("w1:p2".to_owned(), vec![dead_pid]),
            ]),
            Vec::new(),
        );
        let served = served(
            &root,
            &host,
            &[
                pane("w1:p1", crate::AgentRuntime::Codex),
                pane("w1:p2", crate::AgentRuntime::Codex),
            ],
        )
        .expect("an unreadable dead pid fails closed and remains served");
        assert_eq!(served.pane_ids(), ["w1:p2"]);
    }

    #[test]
    fn panes_without_codex_read_nothing_and_ask_herdr_nothing() {
        let root = Root::new();
        let server = Process::server(&root.codex_home());
        root.write("app-server-daemon/daemon.pid", &pid_record(server.pid()));
        let herdr = herdr(BTreeMap::new(), Vec::new());
        assert!(
            served(
                &root,
                &herdr,
                &[pane("w1:p1", crate::AgentRuntime::ClaudeCode)]
            )
            .is_none()
        );
        assert!(herdr.reads().is_empty());
        assert!(served(&root, &herdr, &[pane("w1:p1", crate::AgentRuntime::Codex)]).is_some());
        assert_eq!(herdr.reads().len(), 1, "the fake can see a call");
    }

    #[test]
    fn without_a_running_server_no_pane_is_served() {
        let root = Root::new();
        fs::create_dir_all(root.codex_home().join("app-server-daemon")).unwrap();
        let herdr = herdr(BTreeMap::new(), Vec::new());
        assert!(served(&root, &herdr, &[pane("w1:p1", crate::AgentRuntime::Codex)]).is_none());
    }

    fn assert_commands_are_exact(text: &str) {
        assert!(
            !text.starts_with("codex ") || COMMANDS.contains(&text),
            "{text:?} starts like a command but is not one"
        );
    }

    #[test]
    fn every_command_in_the_advice_is_one_of_the_four() {
        for line in advice_lines(true).chain(rex_advice_lines()) {
            assert_commands_are_exact(line);
        }
        for prose in [
            SUMMARY,
            EXPLANATION,
            LINGERING,
            FIX,
            REX_SUMMARY,
            REX_EXPLANATION,
            REX_FIX,
        ] {
            assert!(!prose.starts_with("codex "), "{prose}");
        }
        for command in COMMANDS {
            assert!(STEPS.contains(&command), "{command} is a step of its own");
            assert!(
                REX_STEPS.contains(&command),
                "{command} is a Rex step of its own"
            );
        }
        assert!(rex_banner().contains(ENABLE) && !rex_banner().contains('\n'));
        for text in [
            agent_guidance(),
            banner(),
            rex_agent_guidance(),
            rex_banner(),
        ] {
            for quoted in text.split('`').skip(1).step_by(2) {
                assert_commands_are_exact(quoted);
            }
            for command in [DISABLE, STOP, PER_SESSION] {
                assert!(text.contains(command), "{command} in {text}");
            }
        }
        assert!(banner().contains(ENABLE) && !banner().contains('\n'));
    }

    #[test]
    fn the_advice_carries_exactly_the_shared_text() {
        let rex = advice(true, MuxKind::Rex);
        assert_eq!(rex["summary"], REX_SUMMARY);
        assert_eq!(rex["explanation"], format!("{REX_EXPLANATION} {LINGERING}"));
        assert_eq!(rex["fix"], REX_FIX);
        assert_eq!(rex["steps"], json!(REX_STEPS));
        let value = advice(false, MuxKind::Herdr);
        let keys = value.as_object().unwrap().keys().collect::<Vec<_>>();
        assert_eq!(keys, ["explanation", "fix", "status", "steps", "summary"]);
        assert_eq!(value["status"], "codex_shared_app_server");
        assert_eq!(value["summary"], SUMMARY);
        assert_eq!(value["explanation"], EXPLANATION);
        assert_eq!(value["fix"], FIX);
        assert_eq!(value["steps"], json!(STEPS));
        let lines = advice_lines(false).collect::<Vec<_>>();
        assert_eq!(lines[..3], [SUMMARY, EXPLANATION, FIX]);
        assert_eq!(lines[3..], STEPS);
        let lingering = advice_lines(true).collect::<Vec<_>>();
        assert_eq!(lingering[..4], [SUMMARY, EXPLANATION, LINGERING, FIX]);
    }

    #[test]
    fn activation_carries_the_advice_beside_its_steps_never_in_them() {
        let guidance = |root: &Root| {
            crate::user_hook_activation_guidance(
                Some(&root.0),
                AgentConfigDirectories::default(),
                MuxKind::Herdr,
            )
        };
        let in_process = Root::new();
        let starts = Root::new();
        fs::create_dir_all(starts.codex_home().join("app-server-daemon")).unwrap();
        let running = Root::new();
        let _server = Process::server(&running.codex_home());
        running.write("config.toml", "[features]\ndaemon_auto_start = false\n");
        running.write("app-server-daemon/daemon.pid", &pid_record(_server.pid()));

        let quiet = guidance(&in_process);
        assert!(quiet["codex"].get("app_server").is_none(), "{quiet}");
        assert_eq!(
            guidance(&starts)["codex"]["app_server"],
            advice(false, MuxKind::Herdr)
        );
        assert_eq!(
            guidance(&running)["codex"]["app_server"],
            advice(true, MuxKind::Herdr)
        );
        for root in [&in_process, &starts, &running] {
            let with_server_state = guidance(root);
            for directory in ["app-server-daemon", "packages"] {
                let _ = fs::remove_dir_all(root.codex_home().join(directory));
            }
            let without = guidance(root);
            assert!(without["codex"].get("app_server").is_none(), "{without}");
            assert_eq!(
                with_server_state["codex"]["steps"], without["codex"]["steps"],
                "the steps the activation runner executes do not depend on the server"
            );
            for step in with_server_state["codex"]["steps"].as_array().unwrap() {
                assert!(!COMMANDS.contains(&step.as_str().unwrap()), "{step}");
            }
        }
    }

    #[test]
    fn the_docs_give_the_same_advice() {
        let compatibility = include_str!("../docs/compatibility.md");
        let operations = include_str!("../docs/operations.md");
        for docs in [compatibility, operations] {
            for text in COMMANDS.into_iter().chain(["ND-SESSION-003"]) {
                assert!(docs.contains(text), "{text}");
            }
        }
        for text in [SUMMARY, EXPLANATION, FIX, STEPS[2]] {
            assert!(compatibility.contains(text), "{text}");
        }
    }

    #[test]
    fn advice_is_the_only_copy() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut pending = vec![root.join("src"), root.join("scripts")];
        let mut copies = Vec::new();
        while let Some(path) = pending.pop() {
            for entry in fs::read_dir(&path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if let Ok(text) = fs::read_to_string(&path)
                    && (text.contains("daemon_auto_start") || text.contains("app-server daemon"))
                {
                    copies.push(path.strip_prefix(root).unwrap().to_path_buf());
                }
            }
        }
        assert_eq!(copies, [PathBuf::from("src/codex_app_server.rs")]);
    }
}
