use super::{rpc, wire};
use crate::{
    AgentRuntime, AgentSessionId,
    mux::{
        Budget, Endpoint,
        home::{BindRefused, Place},
        processes::{LocalProc, LocalProcesses, LocalRead, is_shell},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    time::Duration,
};

const LABEL: &str = "namedrop.session";
const LABEL_LIMIT: usize = 4096;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Binding {
    pub endpoint: String,
    pub terminal: String,
    pub created_ms: u64,
    pub program: u32,
    pub foreground: String,
    pub agent: String,
    pub runtime: String,
    pub session: String,
}

pub(super) enum Session {
    Absent,
    Live(AgentSessionId),
    Stale,
}

fn label(terminal: &wire::Terminal) -> Option<Binding> {
    let text = terminal.labels.get(LABEL)?;
    if text.len() > LABEL_LIMIT {
        return None;
    }
    serde_json::from_str(text).ok()
}

pub(super) fn session(
    endpoint: &Endpoint,
    terminal: &wire::Terminal,
    local: &dyn LocalProcesses,
) -> Session {
    let Some(binding) = label(terminal) else {
        return if terminal.labels.contains_key(LABEL) {
            Session::Stale
        } else {
            Session::Absent
        };
    };
    if binding.endpoint != endpoint.key
        || binding.terminal != terminal.address
        || binding.created_ms != terminal.created_ms
        || binding.session.is_empty()
        || binding.session.len() > 512
        || terminal.state != "live"
        || terminal.pid != Some(binding.program)
    {
        return Session::Stale;
    }
    let Some(foreground) = terminal.foreground.as_ref() else {
        return Session::Stale;
    };
    let LocalRead::Alive(f) = local.read(foreground.pid) else {
        return Session::Stale;
    };
    if f.incarnation.0 != binding.foreground {
        return Session::Stale;
    }
    if binding.agent != binding.foreground {
        let Some(pid) = bound_pid(&binding.agent) else {
            return Session::Stale;
        };
        let LocalRead::Alive(agent) = local.read(pid) else {
            return Session::Stale;
        };
        if agent.incarnation.0 != binding.agent || agent.group != f.group {
            return Session::Stale;
        }
    }
    let Ok(runtime) = AgentRuntime::parse(&binding.runtime) else {
        return Session::Stale;
    };
    if terminal.reported
        && terminal.status.as_ref().is_none_or(|status| {
            status
                .app
                .as_deref()
                .and_then(|app| AgentRuntime::parse(app).ok())
                != Some(runtime)
        })
    {
        return Session::Stale;
    }
    Session::Live(AgentSessionId::new(binding.session))
}

pub(super) fn incarnation(
    terminal: &wire::Terminal,
    local: &dyn LocalProcesses,
) -> crate::mux::Incarnation {
    let foreground = terminal
        .foreground
        .as_ref()
        .map(|foreground| foreground.pid);
    let live = foreground.and_then(|pid| match local.read(pid) {
        LocalRead::Alive(process) => Some(process.incarnation.0),
        LocalRead::Gone | LocalRead::Unreadable => None,
    });
    crate::mux::Incarnation(format!(
        "{}:{}:{}:{}",
        terminal.address,
        terminal.created_ms,
        terminal.pid.unwrap_or(0),
        live.unwrap_or_else(|| foreground.unwrap_or(0).to_string())
    ))
}

fn bound_pid(incarnation: &str) -> Option<u32> {
    incarnation.split_once('@')?.0.parse().ok()
}

fn path(state: &Path, endpoint: &Endpoint, terminal: &str) -> PathBuf {
    let mut hash = Sha256::new();
    hash.update(endpoint.key.as_bytes());
    hash.update([0]);
    hash.update(terminal.as_bytes());
    let key = crate::lower_hex(&hash.finalize());
    state.join("hc/sessions").join(format!("{key}.json"))
}

fn lock(path: &Path) -> Result<File, BindRefused> {
    std::fs::create_dir_all(path.parent().expect("binding has parent")).map_err(io)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))
        .map_err(io)?;
    // SAFETY: the file owns this descriptor for the whole lock lifetime.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(io(std::io::Error::last_os_error()));
    }
    Ok(file)
}
fn io(error: impl std::fmt::Display) -> BindRefused {
    BindRefused::Io(error.to_string())
}

pub(crate) struct Caller {
    pub terminal: String,
    pub socket: PathBuf,
    pub ancestors: Vec<u32>,
    pub entrypoint: Option<std::ffi::OsString>,
}

pub(crate) fn bind(
    state: &Path,
    place: &Place,
    session: &AgentSessionId,
    runtime: AgentRuntime,
    caller: Caller,
    local: &dyn LocalProcesses,
) -> Result<(), BindRefused> {
    let pane = place.pane.as_ref().ok_or(BindRefused::NoCaller)?;
    let claimed = caller.terminal;
    if claimed != pane.as_str() {
        return Err(BindRefused::NoCaller);
    }
    wire::local_terminal(&claimed).map_err(io)?;
    let rpc = rpc::Socket::new(
        caller.socket,
        Budget {
            timeout: Duration::from_secs(5),
            max_output_bytes: 8 * 1024 * 1024,
        },
        Default::default(),
    );
    let server = rpc.server_status().map_err(io)?;
    if place.endpoint != Endpoint::parse(&format!("hc:{}", server.core.id)) {
        return Err(BindRefused::NoCaller);
    }
    let path = path(state, &place.endpoint, &claimed);
    let _lock = lock(&path)?;
    let terminal = rpc.terminal_get(&claimed).map_err(io)?;
    let existing = std::fs::read(&path)
        .ok()
        .and_then(|text| serde_json::from_slice::<Binding>(&text).ok());
    let (foreground, agent) = decide(
        &terminal,
        runtime,
        caller.entrypoint.as_deref(),
        &caller.ancestors,
        local,
        existing.as_ref(),
    )?;
    let binding = Binding {
        endpoint: place.endpoint.key.clone(),
        terminal: claimed.clone(),
        created_ms: terminal.created_ms,
        program: terminal.pid.ok_or(BindRefused::NotAlive)?,
        foreground: foreground.incarnation.0,
        agent: agent.incarnation.0,
        runtime: runtime.as_str().into(),
        session: session.as_str().into(),
    };
    let text = serde_json::to_string(&binding).map_err(io)?;
    if binding.session.is_empty() || binding.session.len() > 512 || text.len() > LABEL_LIMIT {
        return Err(BindRefused::NoCaller);
    }
    let current = rpc.terminal_get(&claimed).map_err(io)?;
    let mut checked = current.clone();
    checked.labels.insert(LABEL.into(), text.clone());
    if !matches!(
        self::session(&place.endpoint, &checked, local),
        Session::Live(_)
    ) {
        return Err(BindRefused::NotAlive);
    }
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&temporary, &text).map_err(io)?;
    std::fs::rename(&temporary, &path).map_err(io)?;
    rpc.call(
        "terminal.label",
        json!({"terminal":claimed,"labels":{LABEL:text}}),
        Budget::ADAPTER_DEFAULT,
        None,
    )
    .map_err(io)?;
    Ok(())
}

fn decide(
    terminal: &wire::Terminal,
    runtime: AgentRuntime,
    entrypoint: Option<&std::ffi::OsStr>,
    ancestors: &[u32],
    local: &dyn LocalProcesses,
    existing: Option<&Binding>,
) -> Result<(LocalProc, LocalProc), BindRefused> {
    if terminal.state != "live" {
        return Err(BindRefused::NotAlive);
    }
    let foreground = terminal
        .foreground
        .as_ref()
        .ok_or(BindRefused::NotAlive)?
        .pid;
    let LocalRead::Alive(f) = local.read(foreground) else {
        return Err(BindRefused::NotAlive);
    };
    let mut hook = None;
    for (at, pid) in ancestors.iter().copied().enumerate() {
        match local.executable(pid) {
            Some(path) if is_shell(&path) => (),
            Some(path) => {
                hook = Some((at, pid, Some(path)));
                break;
            }
            None if pid == foreground => {
                hook = Some((at, pid, None));
                break;
            }
            None => return Err(BindRefused::NotAlive),
        }
    }
    let (at, pid, executable) = hook.ok_or(BindRefused::NotAlive)?;
    let LocalRead::Alive(h) = local.read(pid) else {
        return Err(BindRefused::NotAlive);
    };
    if f.group != h.group {
        return Err(BindRefused::NotInGroup);
    }
    if pid != foreground {
        let Some(end) = ancestors[at + 1..]
            .iter()
            .position(|pid| *pid == foreground)
            .map(|offset| at + 1 + offset)
        else {
            return Err(BindRefused::Launcher);
        };
        if !ancestors[at + 1..end]
            .iter()
            .all(|pid| local.executable(*pid).is_some_and(|path| is_shell(&path)))
            || !executable.is_some_and(|own| {
                local
                    .executable(foreground)
                    .is_some_and(|parent| parent != own)
            })
        {
            return Err(BindRefused::Launcher);
        }
        if existing.is_some_and(|bound| bound.agent == f.incarnation.0) {
            return Err(BindRefused::AlreadyBound);
        }
        if runtime == AgentRuntime::ClaudeCode && entrypoint.is_some_and(|s| s == "sdk-cli") {
            return Err(BindRefused::NestedPrintMode);
        }
    }
    if terminal.reported
        && terminal.status.as_ref().is_none_or(|status| {
            status
                .app
                .as_deref()
                .and_then(|app| AgentRuntime::parse(app).ok())
                != Some(runtime)
        })
    {
        return Err(BindRefused::Runtime);
    }
    Ok((f, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::{
        Incarnation, PaneId,
        home::{Claimed, HcClaimed, HcIdentityFailure, Inherited, context_hook_on},
    };
    use std::{
        collections::BTreeMap,
        ffi::OsString,
        io::{BufRead, BufReader, Read, Write},
        os::unix::net::UnixListener,
    };

    #[derive(Default)]
    struct Local {
        processes: BTreeMap<u32, LocalProc>,
        executables: BTreeMap<u32, PathBuf>,
    }
    impl Local {
        fn agent() -> Self {
            Self {
                processes: BTreeMap::from([(
                    11,
                    LocalProc {
                        incarnation: Incarnation("11@100".into()),
                        group: 11,
                    },
                )]),
                executables: BTreeMap::from([(11, "/bin/claude".into()), (12, "/bin/sh".into())]),
            }
        }
    }
    impl LocalProcesses for Local {
        fn read(&self, pid: u32) -> LocalRead {
            self.processes
                .get(&pid)
                .cloned()
                .map(LocalRead::Alive)
                .unwrap_or(LocalRead::Gone)
        }
        fn executable(&self, pid: u32) -> Option<PathBuf> {
            self.executables.get(&pid).cloned()
        }
        fn parent(&self, _: u32) -> Option<u32> {
            None
        }
        fn list_group(&self, _: u32) -> Option<Vec<u32>> {
            None
        }
    }
    fn terminal() -> wire::Terminal {
        wire::decode(json!({"address":"t7", "state":"live", "labels":{"herdr.space":"sp1"}, "cwd":"/work", "created_ms":42, "pid":10, "foreground":{"pid":11}, "reported":true, "rows":24, "status":{"app":"claude-code", "state":"done"}})).unwrap()
    }
    fn binding() -> Binding {
        Binding {
            endpoint: "hc:core".into(),
            terminal: "t7".into(),
            created_ms: 42,
            program: 10,
            foreground: "11@100".into(),
            agent: "11@100".into(),
            runtime: "claude-code".into(),
            session: "session-a".into(),
        }
    }
    fn labelled() -> wire::Terminal {
        let mut t = terminal();
        t.labels
            .insert(LABEL.into(), serde_json::to_string(&binding()).unwrap());
        t
    }
    fn endpoint() -> Endpoint {
        Endpoint::parse("hc:core")
    }
    #[test]
    fn antigravity_binding_session_accepts_host_aliases() {
        for app in ["agy", "antigravity-cli"] {
            let mut terminal = labelled();
            let mut bound = binding();
            bound.runtime = "antigravity".into();
            terminal
                .labels
                .insert(LABEL.into(), serde_json::to_string(&bound).unwrap());
            terminal.status.as_mut().unwrap().app = Some(app.into());
            assert!(matches!(
                session(&endpoint(), &terminal, &Local::agent()),
                Session::Live(_)
            ));
        }
    }

    #[test]
    fn session_identity_expires_with_program_or_agent_incarnation() {
        let local = Local::agent();
        assert!(matches!(
            session(&endpoint(), &terminal(), &local),
            Session::Absent
        ));
        assert!(
            matches!(session(&endpoint(), &labelled(), &local), Session::Live(id) if id.as_str() == "session-a")
        );
        for mutation in 0..8 {
            let mut t = labelled();
            let mut local = Local::agent();
            match mutation {
                0 => t.state = "finished".into(),
                1 => t.pid = Some(20),
                2 => t.foreground.as_mut().unwrap().pid = 21,
                3 => t.created_ms += 1,
                4 => {
                    local.processes.clear();
                }
                5 => {
                    local.processes.get_mut(&11).unwrap().incarnation = Incarnation("11@200".into())
                }
                6 => t.status.as_mut().unwrap().app = Some("codex".into()),
                7 => t.status = None,
                _ => unreachable!(),
            }
            assert!(
                matches!(session(&endpoint(), &t, &local), Session::Stale),
                "mutation {mutation}"
            );
        }
        assert!(matches!(
            session(&Endpoint::parse("hc:other"), &labelled(), &local),
            Session::Stale
        ));
        let mut before_report = labelled();
        before_report.reported = false;
        before_report.status = None;
        assert!(matches!(
            session(&endpoint(), &before_report, &local),
            Session::Live(_)
        ));
    }
    #[test]
    fn unreported_identity_changes_with_the_foreground_program() {
        let mut local = Local::agent();
        let mut t = terminal();
        let first = incarnation(&t, &local);
        assert_eq!(first.0, "t7:42:10:11@100");
        local.processes.get_mut(&11).unwrap().incarnation =
            crate::mux::Incarnation("11@200".into());
        assert_ne!(incarnation(&t, &local), first);
        t.foreground.as_mut().unwrap().pid = 12;
        assert_ne!(incarnation(&t, &local), first);
        assert_eq!(incarnation(&t, &local).0, "t7:42:10:12");
    }

    #[test]
    fn antigravity_shell_chain_rebinds_the_same_foreground() {
        let mut local = Local::agent();
        local.executables.insert(11, "/opt/agy".into());
        local.executables.insert(13, "/bin/sh".into());
        let mut terminal = terminal();
        terminal.status.as_mut().unwrap().app = Some("antigravity".into());
        let (foreground, agent) = decide(
            &terminal,
            AgentRuntime::Antigravity,
            None,
            &[13, 12, 11],
            &local,
            Some(&binding()),
        )
        .unwrap();
        assert_eq!(foreground.incarnation.0, "11@100");
        assert_eq!(agent.incarnation.0, "11@100");
    }

    #[test]
    fn bind_rejects_foreign_nested_and_dead_agents() {
        let local = Local::agent();
        let decide_with = |t: &wire::Terminal, ancestors: &[u32], local: &Local| {
            decide(t, AgentRuntime::ClaudeCode, None, ancestors, local, None)
        };
        assert!(decide_with(&terminal(), &[12, 11], &local).is_ok());
        assert_eq!(
            decide_with(&terminal(), &[99], &local),
            Err(BindRefused::NotAlive)
        );
        let mut dead = terminal();
        dead.state = "lost".into();
        assert_eq!(
            decide_with(&dead, &[11], &local),
            Err(BindRefused::NotAlive)
        );
        let mut wrong = terminal();
        wrong.status.as_mut().unwrap().app = Some("codex".into());
        assert_eq!(
            decide_with(&wrong, &[11], &local),
            Err(BindRefused::Runtime)
        );
        let mut nested = Local::agent();
        nested.processes.insert(
            13,
            LocalProc {
                incarnation: Incarnation("13@200".into()),
                group: 11,
            },
        );
        nested.executables.insert(13, "/bin/claude".into());
        assert_eq!(
            decide_with(&terminal(), &[13, 12, 11], &nested),
            Err(BindRefused::Launcher)
        );
        nested.executables.insert(13, "/bin/codex".into());
        assert_eq!(
            decide(
                &terminal(),
                AgentRuntime::ClaudeCode,
                None,
                &[13, 12, 11],
                &nested,
                Some(&binding())
            ),
            Err(BindRefused::AlreadyBound)
        );
        assert_eq!(
            decide(
                &terminal(),
                AgentRuntime::ClaudeCode,
                Some(std::ffi::OsStr::new("sdk-cli")),
                &[13, 12, 11],
                &nested,
                None
            ),
            Err(BindRefused::NestedPrintMode)
        );
        nested.processes.get_mut(&13).unwrap().group = 99;
        assert_eq!(
            decide_with(&terminal(), &[13, 12, 11], &nested),
            Err(BindRefused::NotInGroup)
        );
    }
    struct Hook {
        vars: BTreeMap<String, OsString>,
    }
    impl Inherited for Hook {
        fn var(&self, name: &str) -> Option<OsString> {
            self.vars.get(name).cloned()
        }
        fn id(&self) -> u32 {
            14
        }
        fn ancestors(&self) -> Vec<u32> {
            vec![12, 11, 10]
        }
        fn peer(&self, _: &Path) -> std::io::Result<u32> {
            Ok(std::process::id())
        }
        fn claimed(&self, _: &Path, _: &str) -> Result<Claimed, String> {
            Err("unused".into())
        }
        fn incarnation(&self, _: u32) -> Option<String> {
            None
        }
        fn hc_claimed(&self, _: &Path, _: &str) -> Result<HcClaimed, HcIdentityFailure> {
            Ok(HcClaimed {
                endpoint: endpoint(),
                space: Some(crate::SpaceId::new("sp1")),
                pane: PaneId::new("t7"),
                server: std::process::id(),
                child: 10,
            })
        }
    }
    #[test]
    fn session_start_persists_and_mirrors_binding_without_caller() {
        for (runtime, app) in [
            (AgentRuntime::ClaudeCode, "claude-code"),
            (AgentRuntime::Antigravity, "agy"),
            (AgentRuntime::Antigravity, "antigravity-cli"),
        ] {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let base = PathBuf::from(format!(
                "/tmp/nd-hc-bind-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&base).unwrap();
            let socket = base.join("core.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let worker = std::thread::spawn(move || {
                let mut methods = Vec::new();
                for step in 0..8 {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut text = String::new();
                    BufReader::new(stream.try_clone().unwrap())
                        .read_line(&mut text)
                        .unwrap();
                    let request: serde_json::Value = serde_json::from_str(&text).unwrap();
                    assert!(request["params"].get("caller").is_none());
                    let method = request["method"].as_str().unwrap();
                    methods.push(method.to_owned());
                    let result = match method {
                        "server.status" => json!({"core":{"id":"core"}, "pid":std::process::id()}),
                        "terminal.get" => {
                            json!({"address":"t7", "state":"live", "labels":{"herdr.space":"sp1"}, "cwd":"/work", "created_ms":42, "pid":10, "foreground":{"pid":11}, "reported":true, "rows":24, "status":{"app":app, "state":"done"}})
                        }
                        "terminal.label" => {
                            let text = request["params"]["labels"][LABEL].as_str().unwrap();
                            let mut expected = binding();
                            expected.runtime = runtime.as_str().to_owned();
                            expected.session =
                                if step < 4 { "session-a" } else { "session-b" }.to_owned();
                            assert_eq!(serde_json::from_str::<Binding>(text).unwrap(), expected);
                            json!({"ok":true})
                        }
                        other => panic!("unexpected {other}"),
                    };
                    writeln!(
                        stream,
                        "{}",
                        json!({"jsonrpc":"2.0", "id":request["id"], "result":result})
                    )
                    .unwrap();
                    let _ = stream.read(&mut [0]);
                }
                methods
            });
            let hook = Hook {
                vars: BTreeMap::from([
                    ("HC_TERMINAL_ID".into(), "t7".into()),
                    ("HC_TERMINAL_SOCKET".into(), socket.into_os_string()),
                    ("NAMEDROP_HOOK_RUNTIME".into(), runtime.as_str().into()),
                ]),
            };
            let mut local = Local::agent();
            if runtime == AgentRuntime::Antigravity {
                local.executables.insert(11, "/opt/agy".into());
            }
            for session in ["session-a", "session-b"] {
                let home = context_hook_on(
                    &base,
                    &json!({"session_id":session}).to_string(),
                    &hook,
                    &local,
                    0,
                );
                match home.kind {
                    crate::mux::MuxKind::Hc => (),
                    crate::mux::MuxKind::Herdr | crate::mux::MuxKind::Rex => {
                        panic!("expected Herdr app home")
                    }
                }
                assert_eq!(
                    serde_json::from_slice::<Binding>(
                        &std::fs::read(path(&base, &endpoint(), "t7")).unwrap()
                    )
                    .unwrap(),
                    Binding {
                        runtime: runtime.as_str().to_owned(),
                        session: session.to_owned(),
                        ..binding()
                    }
                );
            }
            assert_eq!(
                worker.join().unwrap(),
                [
                    "server.status",
                    "terminal.get",
                    "terminal.get",
                    "terminal.label",
                    "server.status",
                    "terminal.get",
                    "terminal.get",
                    "terminal.label"
                ]
            );
            assert_ne!(
                path(&base, &endpoint(), "t7"),
                path(&base, &Endpoint::parse("hc:other"), "t7")
            );
            std::fs::remove_dir_all(base).unwrap();
        }
    }
}
