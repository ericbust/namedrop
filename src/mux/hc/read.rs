use super::{HcMux, wire};
use crate::{AgentRuntime, SpaceId, WorktreeId, mux::*};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
struct Reader<'a> {
    mux: &'a HcMux,
    allowance: Option<Allowance<'a>>,
    parent: Option<&'a Reader<'a>>,
}
impl Reader<'_> {
    fn limits(&self) -> Result<(Budget, Option<&AtomicBool>), MuxError> {
        let mut budget = Budget::ADAPTER_DEFAULT;
        let mut cancelled = None;
        let mut layer = Some(self);
        while let Some(reader) = layer {
            if let Some(allowance) = &reader.allowance {
                budget = budget.tighter(allowance.budget().map_err(MuxError::Unavailable)?);
                cancelled = narrowest(cancelled, allowance.cancelled())
                    .map_err(|_| MuxError::Unavailable("Herdr app RPC cancelled".into()))?;
            }
            layer = reader.parent;
        }
        Ok((budget, cancelled))
    }
    fn call(&self, method: &str, params: Value) -> Result<Value, MuxError> {
        let (budget, cancelled) = self.limits()?;
        self.mux.socket.call(method, params, budget, cancelled)
    }
    fn terminal(&self, pane: &PaneId) -> Result<wire::Terminal, MuxError> {
        wire::local_terminal(pane.as_str())?;
        let terminal: wire::Terminal =
            wire::decode(self.call("terminal.get", json!({"terminal":pane.as_str()}))?)?;
        if terminal.state != "live" {
            return Err(MuxError::Gone(
                Gone::Pane,
                "Herdr app terminal is no longer live".into(),
            ));
        }
        Ok(terminal)
    }
    fn document(&self) -> Result<Value, MuxError> {
        let doc: wire::DocResult =
            wire::decode(self.call("doc.get", json!({"name":"herdr-app"}))?)?;
        let _version = doc.version;
        Ok(doc.value)
    }
    fn survey_inner(&self, scope: Scope<'_>, depth: Depth) -> Result<Survey, MuxError> {
        let mut labels = BTreeMap::new();
        match scope {
            Scope::Space(id) | Scope::PanesOf(id) => {
                labels.insert("herdr.space", id.as_str());
            }
            Scope::All | Scope::CheckoutOf(_) => (),
        }
        let reply: wire::ListResult =
            wire::decode(self.call("terminal.list", json!({"all":false,"labels":labels}))?)?;
        let document = match (scope, depth) {
            (Scope::PanesOf(_), _) | (Scope::All, Depth::Panes) => Value::Null,
            _ => self.document()?,
        };
        let mut spaces: BTreeMap<String, SpaceView> = BTreeMap::new();
        for terminal in reply.terminals {
            if terminal.state != "live" || wire::local_terminal(&terminal.address).is_err() {
                continue;
            }
            let Some(space) = terminal.labels.get("herdr.space").filter(|s| !s.is_empty()) else {
                continue;
            };
            if !labels
                .iter()
                .all(|(k, v)| terminal.labels.get(*k).map(String::as_str) == Some(*v))
            {
                continue;
            }
            let space_id = space.clone();
            let entry = match spaces.entry(space_id.clone()) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(space_view(&space_id, &document, scope)?),
            };
            if depth == Depth::Panes || matches!(scope, Scope::PanesOf(_)) {
                entry
                    .panes
                    .push(pane_facts_bound(terminal, &self.mux.endpoint)?);
            }
        }
        if let Some(docs) = document["spaces"].as_array() {
            for doc in docs {
                if let Some(id) = doc["id"].as_str()
                    && labels.get("herdr.space").is_none_or(|wanted| *wanted == id)
                    && let Entry::Vacant(entry) = spaces.entry(id.to_owned())
                {
                    entry.insert(space_view(id, &document, scope)?);
                }
            }
        }
        let mut spaces: Vec<_> = spaces.into_values().collect();
        match scope {
            Scope::Space(id) | Scope::PanesOf(id) => {
                if spaces.is_empty() {
                    return Err(MuxError::Gone(
                        Gone::Space,
                        format!("Herdr app space {} is no longer live", id.as_str()),
                    ));
                }
            }
            Scope::CheckoutOf(path) => {
                spaces.retain(|s| {
                    s.checkout
                        .as_ref()
                        .is_some_and(|c| same_path(&c.path, path))
                });
                if spaces.len() != 1 {
                    return Err(MuxError::Unavailable(
                        "Expected exactly one Herdr app space for this checkout".into(),
                    ));
                }
            }
            Scope::All => (),
        }
        for space in &mut spaces {
            project_space(space, scope, depth);
        }
        Ok(Survey { spaces })
    }
}
fn same_path(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(),b.canonicalize()),(Ok(a),Ok(b)) if a==b)
}
fn checkout_root(folder: &Path) -> std::io::Result<Option<PathBuf>> {
    // Only the fixed space folder's own marker determines checkout identity.
    if !folder.is_absolute() {
        return Ok(None);
    }
    let marker = folder.join(".git");
    let metadata = match marker.metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.is_dir() {
        if !metadata.is_file() {
            return Ok(None);
        }
        let mut first = Vec::new();
        BufReader::new(std::fs::File::open(marker)?).read_until(b'\n', &mut first)?;
        if first
            .strip_prefix(b"gitdir: ")
            .is_none_or(|path| path.trim_ascii().is_empty())
        {
            return Ok(None);
        }
    }
    folder.canonicalize().map(Some)
}

fn space_view(id: &str, document: &Value, scope: Scope<'_>) -> Result<SpaceView, MuxError> {
    let doc = document["spaces"]
        .as_array()
        .and_then(|spaces| spaces.iter().find(|s| s["id"] == id));
    let folder = doc.and_then(|d| d["folder"].as_str());
    let identity = folder.map_or(Ok(None), |folder| checkout_root(Path::new(folder)));
    let (checkout, worktree) = match identity {
        Ok(Some(folder)) => {
            let worktree = WorktreeId::new(folder.to_string_lossy());
            (Some(folder), Some(worktree))
        }
        Ok(None) => (None, Some(WorktreeId::new(format!("hc-space:{id}")))),
        Err(error) => match scope {
            Scope::Space(_) => {
                return Err(MuxError::Unavailable(format!(
                    "Cannot inspect checkout for Herdr app space {id} at {}: {error}",
                    folder.unwrap_or_default()
                )));
            }
            Scope::All | Scope::CheckoutOf(_) | Scope::PanesOf(_) => (None, None),
        },
    };
    Ok(SpaceView {
        id: SpaceId::new(id),
        label: doc.and_then(|d| d["name"].as_str()).map(str::to_owned),
        number: None,
        checkout: checkout.map(|folder| Checkout {
            path: folder,
            label: None,
            branch: None,
            repo_key: None,
            repo_name: None,
        }),
        worktree,
        panes: vec![],
    })
}

fn project_space(space: &mut SpaceView, scope: Scope<'_>, depth: Depth) {
    match (scope, depth) {
        (Scope::PanesOf(_), _) | (Scope::All, Depth::Panes) => {
            space.label = None;
            space.number = None;
            space.checkout = None;
            space.worktree = None;
        }
        (Scope::Space(_), Depth::Spaces) | (Scope::All, Depth::Spaces) => space.worktree = None,
        (Scope::Space(_), Depth::Panes) | (Scope::CheckoutOf(_), _) => {
            space.label = None;
            space.number = None;
        }
    }
}
pub(super) fn pane_facts_bound(
    t: wire::Terminal,
    endpoint: &Endpoint,
) -> Result<PaneFacts, MuxError> {
    let session = super::binding::session(endpoint, &t, &crate::mux::processes::ThisMachine);
    let mut facts = pane_facts(t)?;
    match session {
        super::binding::Session::Absent => (),
        super::binding::Session::Stale => {
            facts.agent = None;
            facts.state = None;
            facts.idle_label = None;
        }
        super::binding::Session::Live(session) => {
            let identity = facts.agent.get_or_insert(AgentIdentity {
                kind: AgentKind::Unreported,
                label: None,
                session: SessionClaim::None,
            });
            identity.session = SessionClaim::Reported(session);
            facts.reports_session = true;
        }
    }
    Ok(facts)
}
fn pane_facts(t: wire::Terminal) -> Result<PaneFacts, MuxError> {
    let space = t
        .labels
        .get("herdr.space")
        .ok_or_else(|| MuxError::Protocol("Herdr app terminal has no space".into()))?;
    let tab = t.labels.get("herdr.tab").unwrap_or(&t.address);
    let (agent, state, idle_label) = match t.status.as_ref().filter(|_| t.reported) {
        None => (None, None, None),
        Some(status) => {
            let kind = match status.app.as_deref() {
                Some("claude-code") => AgentKind::Known(AgentRuntime::ClaudeCode),
                Some("codex") => AgentKind::Known(AgentRuntime::Codex),
                Some("antigravity" | "agy" | "antigravity-cli") => {
                    AgentKind::Known(AgentRuntime::Antigravity)
                }
                Some(other) => AgentKind::Other(other.into()),
                None => AgentKind::Unreported,
            };
            let state = match &status.state {
                wire::StatusState::Idle => AgentState::Idle,
                wire::StatusState::Working => AgentState::Working,
                wire::StatusState::Done => AgentState::Done,
                wire::StatusState::Blocked => AgentState::Blocked,
                wire::StatusState::Error => AgentState::Unknown("error".into()),
                wire::StatusState::Unknown(other) => AgentState::Unknown(other.clone()),
            };
            let reason = match &status.kind {
                Some(wire::StatusKind::Permission) => Some("permission"),
                Some(wire::StatusKind::Question) => Some("question"),
                Some(wire::StatusKind::Auth) => Some("auth"),
                Some(wire::StatusKind::Unknown(other)) => Some(other.as_str()),
                None => None,
            };
            let label = status.title.clone().or_else(|| reason.map(str::to_owned));
            (
                Some(AgentIdentity {
                    kind,
                    label: label.clone(),
                    session: SessionClaim::Unreported {
                        incarnation: super::binding::incarnation(
                            &t,
                            &crate::mux::processes::ThisMachine,
                        ),
                    },
                }),
                Some(state),
                label,
            )
        }
    };
    Ok(PaneFacts {
        id: PaneId::new(&t.address),
        terminal: TerminalId::new(&t.address),
        tab: TabId::new(tab),
        space: SpaceId::new(space),
        cwd: Some(t.cwd),
        title: Some(t.title),
        agent,
        state,
        idle_label,
        viewport_rows: Some(t.rows),
        reports_session: false,
    })
}
impl MuxRead for Reader<'_> {
    fn endpoint(&self) -> &Endpoint {
        &self.mux.endpoint
    }
    fn resolved_socket(&self) -> Option<&std::path::Path> {
        Some(&self.mux.socket.path)
    }
    fn survey(&self, scope: Scope<'_>, depth: Depth) -> Result<Survey, MuxError> {
        self.survey_inner(scope, depth)
    }
    fn screen(&self, pane: &PaneId, request: ScreenRequest) -> Result<Screen, MuxError> {
        wire::local_terminal(pane.as_str())?;
        let text = match request.style {
            // Plain reads omit the faint style that separates a placeholder from a draft.
            Style::Ansi => {
                let (budget, cancelled) = self.limits()?;
                self.mux
                    .socket
                    .observe_screen(pane.as_str(), budget, cancelled)?
            }
            Style::Plain => {
                let reply: wire::ReadResult = wire::decode(self.call(
                    "terminal.read",
                    json!({"terminal":pane.as_str(),"lines":request.lines}),
                )?)?;
                plain(&crate::mux::rex::wire::port_ansi(&reply.text).map_err(MuxError::Protocol)?)
            }
        };
        let lines: Vec<_> = text.split('\n').collect();
        let text = lines[lines.len().saturating_sub(request.lines)..].join("\n");
        Ok(Screen { text })
    }
    fn process(&self, pane: &PaneId) -> Result<PaneProcess, MuxError> {
        let t = self.terminal(pane)?;
        Ok(PaneProcess {
            shell_pid: t.pid,
            foreground_group: None,
            foreground_pids: t.foreground.map(|f| vec![f.pid]).unwrap_or_default(),
            tty: None,
        })
    }
    fn tab_label(&self, tab: &TabId) -> Result<Option<String>, MuxError> {
        let doc = self.document()?;
        let label = doc["spaces"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|space| space["tabs"].as_array().into_iter().flatten())
            .find(|t| t["id"] == tab.as_str())
            .and_then(|t| t["name"].as_str())
            .map(str::to_owned);
        if label.is_some() {
            return Ok(label);
        }
        let terminals: wire::ListResult =
            wire::decode(self.call("terminal.list", json!({"all":false,"labels":{}}))?)?;
        Ok(terminals
            .terminals
            .iter()
            .filter(|t| t.state == "live" && wire::local_terminal(&t.address).is_ok())
            .find(|t| {
                t.labels
                    .get("herdr.tab")
                    .is_some_and(|id| id == tab.as_str())
            })
            .and_then(|t| t.labels.get("where"))
            .and_then(|label| label.rsplit_once(" / ").map(|(_, tab)| tab.to_owned())))
    }
    fn integration_root(&self) -> Result<Option<PathBuf>, MuxError> {
        Ok(None)
    }
    fn within<'a>(&'a self, allowance: Allowance<'a>) -> Box<dyn MuxRead + 'a> {
        Box::new(Reader {
            mux: self.mux,
            allowance: Some(allowance),
            parent: Some(self),
        })
    }
}
fn plain(text: &str) -> String {
    let mut chars = text.chars().peekable();
    let mut output = String::new();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            output.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('\x40'..='\x7e').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\x1b' && chars.next() == Some('\\')) {
                        break;
                    }
                }
            }
            _ => (),
        }
    }
    output
}
impl MuxRead for HcMux {
    fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }
    fn resolved_socket(&self) -> Option<&std::path::Path> {
        Some(&self.socket.path)
    }
    fn survey(&self, s: Scope<'_>, d: Depth) -> Result<Survey, MuxError> {
        Reader {
            mux: self,
            allowance: None,
            parent: None,
        }
        .survey(s, d)
    }
    fn screen(&self, p: &PaneId, r: ScreenRequest) -> Result<Screen, MuxError> {
        Reader {
            mux: self,
            allowance: None,
            parent: None,
        }
        .screen(p, r)
    }
    fn process(&self, p: &PaneId) -> Result<PaneProcess, MuxError> {
        Reader {
            mux: self,
            allowance: None,
            parent: None,
        }
        .process(p)
    }
    fn tab_label(&self, t: &TabId) -> Result<Option<String>, MuxError> {
        Reader {
            mux: self,
            allowance: None,
            parent: None,
        }
        .tab_label(t)
    }
    fn integration_root(&self) -> Result<Option<PathBuf>, MuxError> {
        Ok(None)
    }
    fn within<'a>(&'a self, a: Allowance<'a>) -> Box<dyn MuxRead + 'a> {
        Box::new(Reader {
            mux: self,
            allowance: Some(a),
            parent: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::fake::FakeMux;
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        sync::Arc,
        time::Duration,
    };
    struct TestFolder(PathBuf);
    impl TestFolder {
        fn new(name: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "nd-hc-{name}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for TestFolder {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
    fn git(folder: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(folder)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fn init_git(folder: &Path) {
        std::fs::create_dir_all(folder).unwrap();
        git(folder, &["init", "-q"]);
    }
    #[test]
    fn checkout_identity_requires_the_top_level_and_accepts_linked_worktrees() {
        let fixture = TestFolder::new("identity");
        let repo = fixture.0.join("repo");
        init_git(&repo);
        let nested = repo.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let home = fixture.0.join("home");
        std::fs::create_dir(&home).unwrap();
        for folder in [&home, &nested] {
            let view = space_view(
                "sp1",
                &json!({"spaces":[{"id":"sp1","folder":folder}]}),
                Scope::All,
            )
            .unwrap();
            assert!(view.checkout.is_none());
            assert_eq!(view.worktree, Some(WorktreeId::new("hc-space:sp1")));
        }
        git(
            &repo,
            &[
                "-c",
                "user.name=Namedrop test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "initial",
            ],
        );
        let linked = fixture.0.join("linked");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                linked.to_str().unwrap(),
            ],
        );
        assert!(linked.join(".git").is_file());
        for folder in [&repo, &linked] {
            let view = space_view(
                "sp1",
                &json!({"spaces":[{"id":"sp1","folder":folder}]}),
                Scope::All,
            )
            .unwrap();
            let canonical = folder.canonicalize().unwrap();
            assert_eq!(view.checkout.unwrap().path, canonical);
            assert_eq!(
                view.worktree,
                Some(WorktreeId::new(canonical.to_string_lossy()))
            );
        }
    }
    #[test]
    fn checkout_identity_depends_only_on_the_folder_marker() {
        let fixture = TestFolder::new("markers");
        let repo = fixture.0.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let linked = fixture.0.join("linked");
        std::fs::create_dir(&linked).unwrap();
        std::fs::write(
            linked.join(".git"),
            "gitdir: ../missing-metadata\nignored second line\n",
        )
        .unwrap();
        for folder in [&repo, &linked] {
            let canonical = folder.canonicalize().unwrap();
            for _ in 0..2 {
                let view = space_view(
                    "sp1",
                    &json!({"spaces":[{"id":"sp1","folder":folder}]}),
                    Scope::All,
                )
                .unwrap();
                assert_eq!(
                    view.worktree,
                    Some(WorktreeId::new(canonical.to_string_lossy()))
                );
                assert_eq!(view.checkout.unwrap().path, canonical);
            }
        }
        let malformed = fixture.0.join("malformed");
        std::fs::create_dir(&malformed).unwrap();
        for text in [
            "",
            "gitdir: \n",
            "other: /repo\n",
            "ignored\ngitdir: /repo\n",
        ] {
            std::fs::write(malformed.join(".git"), text).unwrap();
            let view = space_view(
                "sp1",
                &json!({"spaces":[{"id":"sp1","folder":malformed}]}),
                Scope::All,
            )
            .unwrap();
            assert!(view.checkout.is_none());
            assert_eq!(view.worktree, Some(WorktreeId::new("hc-space:sp1")));
        }
    }
    #[test]
    fn space_activation_refuses_checkout_errors_without_blocking_other_spaces() {
        use std::sync::atomic::Ordering;
        for (checkout, git_works, broken) in [
            (false, false, false),
            (true, true, false),
            (true, false, false),
            (false, false, true),
        ] {
            let fixture = TestFolder::new("activate");
            let home = fixture.0.join("home");
            std::fs::create_dir(&home).unwrap();
            if git_works {
                init_git(&home);
            } else if checkout {
                std::fs::create_dir(home.join(".git")).unwrap();
            }
            if broken {
                std::os::unix::fs::symlink(".git", home.join(".git")).unwrap();
            }
            let healthy = fixture.0.join("healthy");
            init_git(&healthy);
            let healthy = healthy.canonicalize().unwrap();
            let healthy_folder = healthy.clone();
            let state = home.join("state");
            let path = fixture.0.join("core.sock");
            let listener = UnixListener::bind(&path).unwrap();
            listener.set_nonblocking(true).unwrap();
            let stopped = Arc::new(AtomicBool::new(false));
            let stop = stopped.clone();
            let folder = home.clone();
            let server = std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let (mut peer, _) = match listener.accept() {
                        Ok(peer) => peer,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        Err(error) => panic!("{error}"),
                    };
                    // On macOS an accepted socket inherits the listener's nonblocking flag.
                    peer.set_nonblocking(false).unwrap();
                    peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    let mut line = String::new();
                    BufReader::new(peer.try_clone().unwrap())
                        .read_line(&mut line)
                        .unwrap();
                    let request: Value = serde_json::from_str(&line).unwrap();
                    assert!(request["params"].get("caller").is_none());
                    let result = match request["method"].as_str().unwrap() {
                        "terminal.list" => json!({"terminals":[]}),
                        "doc.get" => {
                            json!({"value":{"spaces":[{"id":"sp1","name":"Home","folder":folder},{"id":"sp2","name":"Healthy","folder":healthy_folder}]},"version":1})
                        }
                        method => panic!("unexpected request {method}"),
                    };
                    writeln!(
                        peer,
                        "{}",
                        json!({"jsonrpc":"2.0","id":request["id"],"result":result})
                    )
                    .unwrap();
                }
            });
            let mux = HcMux {
                socket: super::super::rpc::Socket::new(
                    path,
                    Budget::ADAPTER_DEFAULT,
                    Arc::default(),
                ),
                endpoint: Endpoint::parse("hc:core"),
            };
            let ids = crate::ProcessIds::default();
            let runtime = crate::LifecycleRuntime {
                state_directory: &state,
                home_directory: Some(&home),
                agent_config: crate::AgentConfigDirectories::default(),
                cwd: &home,
                workspace_id: Some("sp1"),
                current_pane_id: None,
                session_socket_id: "hc:core",
                mux: &mux,
                clock: &crate::SystemClock,
                ids: &ids,
            };
            let discovered = crate::discover_worktree_for_workspace(&mux, "sp1");
            let broad = mux.survey(Scope::All, Depth::Spaces).unwrap();
            assert_eq!(broad.spaces.len(), 2);
            assert_eq!(broad.spaces[1].checkout.as_ref().unwrap().path, healthy);
            assert!(
                mux.survey(Scope::CheckoutOf(&healthy), Depth::Panes)
                    .is_ok()
            );
            assert!(
                mux.survey(Scope::All, Depth::Panes)
                    .unwrap()
                    .spaces
                    .is_empty()
            );
            let result = crate::lifecycle::activate_from_naming_screen(&runtime);
            stopped.store(true, Ordering::Relaxed);
            server.join().unwrap();
            if broken {
                let error = result.expect_err("checkout inspection failure must refuse activation");
                assert!(
                    error.contains("sp1") && error.contains("checkout"),
                    "{error}"
                );
                assert_eq!(discovered.unwrap_err(), error);
                assert!(error.contains(home.to_str().unwrap()), "{error}");
                assert!(broad.spaces[0].checkout.is_none());
                assert!(broad.spaces[0].worktree.is_none());
                assert!(!state.exists());
                continue;
            }
            let discovered = discovered.unwrap();
            if checkout {
                let error = result.unwrap_err();
                assert!(error.contains("trusted Namedrop state"), "{error}");
                assert!(!state.exists());
            } else {
                let result = result.unwrap();
                assert_eq!(result["worktree_id"], Value::Null);
                // The successful activation is stored under the endpoint and space, not the folder.
                let mut store = crate::StateStore::open(&state).unwrap();
                let active = store
                    .transaction(|tx| {
                        tx.worktree_state(&crate::StateNamespace::for_space("hc:core", "sp1"))
                    })
                    .unwrap()
                    .unwrap();
                assert!(active.activated);
            }
            assert_eq!(discovered.worktree_attached, checkout);
            if !checkout {
                assert_eq!(discovered.worktree_id, WorktreeId::new("hc-space:sp1"));
            }
        }
    }
    fn terminal(state: &str, app: Option<&str>, kind: Option<&str>) -> wire::Terminal {
        wire::decode(json!({"address":"t7","state":"live","labels":{"herdr.space":"sp1","herdr.tab":"tb1"},"cwd":"/work","created_ms":42,"pid":10,"reported":true,"rows":24,"status":{"state":state,"app":app,"kind":kind},"future":{}})).unwrap()
    }
    #[test]
    fn scope_projection_keeps_checkout_paths_and_unresolved_keys_coherent() {
        let document = json!({"spaces":[{"id":"sp1","name":"Work","folder":"/work"}]});
        let id = SpaceId::new("sp1");
        for depth in [Depth::Spaces, Depth::Panes] {
            let mut full = space_view("sp1", &document, Scope::All).unwrap();
            project_space(&mut full, Scope::Space(&id), depth);
            assert!(full.checkout.is_none());
            match depth {
                Depth::Spaces => assert!(full.worktree.is_none()),
                Depth::Panes => assert_eq!(full.worktree, Some(WorktreeId::new("hc-space:sp1"))),
            }
            let mut partial = space_view("sp1", &document, Scope::All).unwrap();
            project_space(&mut partial, Scope::PanesOf(&id), depth);
            assert!(partial.label.is_none());
            assert!(partial.checkout.is_none());
            assert!(partial.worktree.is_none());
        }
        let mut all = space_view("sp1", &document, Scope::All).unwrap();
        project_space(&mut all, Scope::All, Depth::Panes);
        assert!(all.label.is_none());
        assert!(all.checkout.is_none());
        assert!(all.worktree.is_none());
        let absent = space_view("sp1", &Value::Null, Scope::All).unwrap();
        assert!(absent.checkout.is_none());
        assert_eq!(absent.worktree, Some(WorktreeId::new("hc-space:sp1")));
    }
    #[test]
    fn every_status_kind_and_state_is_conservative() {
        for (state, expected) in [
            ("idle", AgentState::Idle),
            ("working", AgentState::Working),
            ("done", AgentState::Done),
            ("blocked", AgentState::Blocked),
            ("error", AgentState::Unknown("error".into())),
            ("future", AgentState::Unknown("future".into())),
        ] {
            for kind in [
                None,
                Some("permission"),
                Some("question"),
                Some("auth"),
                Some("future"),
            ] {
                let facts = pane_facts(terminal(state, Some("claude-code"), kind)).unwrap();
                assert_eq!(facts.state, Some(expected.clone()));
                assert_eq!(
                    facts.agent.unwrap().kind,
                    AgentKind::Known(AgentRuntime::ClaudeCode)
                );
            }
        }
        for (app, expected) in [
            (Some("codex"), AgentKind::Known(AgentRuntime::Codex)),
            (
                Some("antigravity"),
                AgentKind::Known(AgentRuntime::Antigravity),
            ),
            (Some("agy"), AgentKind::Known(AgentRuntime::Antigravity)),
            (
                Some("antigravity-cli"),
                AgentKind::Known(AgentRuntime::Antigravity),
            ),
            (Some("claude"), AgentKind::Other("claude".into())),
            (None, AgentKind::Unreported),
        ] {
            assert_eq!(
                pane_facts(terminal("idle", app, None))
                    .unwrap()
                    .agent
                    .unwrap()
                    .kind,
                expected
            );
        }
        let mut t = terminal("idle", Some("codex"), None);
        t.status = None;
        assert!(pane_facts(t).unwrap().agent.is_none());
        let mut t = terminal("idle", Some("codex"), None);
        t.reported = false;
        assert!(pane_facts(t).unwrap().agent.is_none());
    }
    #[test]
    fn fake_and_hc_share_read_contract_over_one_world() {
        let fixture = TestFolder::new("contract");
        let checkout = fixture.0.join("checkout");
        init_git(&checkout);
        let checkout = checkout.canonicalize().unwrap();
        let process = PaneProcess {
            shell_pid: Some(10),
            foreground_group: None,
            foreground_pids: vec![11],
            tty: None,
        };
        let fake = FakeMux::world()
            .endpoint("hc:core")
            .space("sp1")
            .label("Work")
            .checkout(&checkout)
            .pane("t7")
            .terminal("t7")
            .tab("tb1")
            .tab_label("tb1", "Main")
            .cwd("/work")
            .title("")
            .viewport_rows(24)
            .claude()
            .agent_label("Claude")
            .idle_label("Claude")
            .unreported("t7:42:10:11")
            .idle()
            .screen("one\ntwo\nthree")
            .process(process.clone())
            .build();
        let world = fake.lock().clone();
        let path = PathBuf::from(format!("/tmp/nd-hc-read-{}.sock", std::process::id()));
        let listener = UnixListener::bind(&path).unwrap();
        let thread = std::thread::spawn(move || {
            for _ in 0..7 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let r: Value = serde_json::from_str(&line).unwrap();
                assert!(r["params"].get("caller").is_none());
                let panes: Vec<_> = world.spaces.iter().flat_map(|s| &s.panes).collect();
                let records:Vec<_>=panes.iter().map(|p|{
     let f=&p.facts;json!({"address":f.id.as_str(),"state":"live","labels":{"herdr.space":f.space.as_str(),"herdr.tab":f.tab.as_str()},"cwd":f.cwd,"created_ms":42,"pid":10,"foreground":{"pid":11},"reported":true,"rows":f.viewport_rows,"title":f.title,"status":{"app":"claude-code","state":f.state.as_ref().unwrap().as_str(),"title":"Claude"}})
    }).collect();
                let result = match r["method"].as_str().unwrap() {
                    "terminal.list" => {
                        if let Some(space) = r["params"]["labels"]["herdr.space"].as_str() {
                            assert_eq!(space, "sp1");
                        }
                        let mut records = records;
                        let mut finished = records[0].clone();
                        finished["state"] = json!("finished");
                        finished["address"] = json!("t8");
                        records.push(finished);
                        json!({"terminals":records})
                    }
                    "terminal.get" => records[0].clone(),
                    "terminal.read" => {
                        json!({"text":panes[0].screen,"complete":true,"how":"screen"})
                    }
                    "doc.get" => {
                        json!({"value":{"spaces":world.spaces.iter().map(|s|json!({"id":s.id.as_str(),"name":s.label,"folder":s.checkout.as_ref().map(|c|c.path.to_string_lossy()),"tabs":[{"id":"tb1","name":world.tab_labels.get(&TabId::new("tb1"))}]})).collect::<Vec<_>>()},"version":1})
                    }
                    other => panic!("unexpected method {other}"),
                };
                writeln!(
                    stream,
                    "{}",
                    json!({"jsonrpc":"2.0","id":r["id"],"result":result})
                )
                .unwrap();
            }
        });
        let hc = HcMux {
            socket: super::super::rpc::Socket::new(
                path.clone(),
                Budget {
                    timeout: Duration::from_secs(2),
                    max_output_bytes: 8192,
                },
                Arc::default(),
            ),
            endpoint: Endpoint::parse("hc:core"),
        };
        fn check(mux: &dyn MuxRead, process: &PaneProcess, checkout: &Path) {
            let all = mux.survey(Scope::All, Depth::Panes).unwrap();
            assert_eq!(all.spaces.len(), 1);
            assert!(all.spaces[0].label.is_none());
            assert!(all.spaces[0].checkout.is_none());
            assert!(all.spaces[0].worktree.is_none());
            let full = mux
                .survey(Scope::Space(&SpaceId::new("sp1")), Depth::Panes)
                .unwrap();
            assert_eq!(full.spaces[0].checkout.as_ref().unwrap().path, checkout);
            assert_eq!(
                full.spaces[0].worktree,
                Some(WorktreeId::new(checkout.to_string_lossy()))
            );
            let partial = mux
                .survey(Scope::PanesOf(&SpaceId::new("sp1")), Depth::Spaces)
                .unwrap();
            assert!(partial.spaces[0].label.is_none());
            assert!(partial.spaces[0].checkout.is_none());
            assert!(partial.spaces[0].worktree.is_none());
            let p = &all.spaces[0].panes[0];
            assert_eq!(all.spaces[0].panes.len(), 1);
            assert_eq!(p.id, PaneId::new("t7"));
            assert_eq!(p.state, Some(AgentState::Idle));
            assert_eq!(
                p.agent.as_ref().unwrap().kind,
                AgentKind::Known(AgentRuntime::ClaudeCode)
            );
            assert_eq!(partial.spaces[0].panes.len(), 1);
            assert_eq!(
                mux.screen(
                    &PaneId::new("t7"),
                    ScreenRequest {
                        lines: 2,
                        wrap: Wrap::AsDrawn,
                        style: Style::Plain
                    }
                )
                .unwrap()
                .text,
                "two\nthree"
            );
            assert_eq!(&mux.process(&PaneId::new("t7")).unwrap(), process);
            assert_eq!(
                mux.tab_label(&TabId::new("tb1")).unwrap(),
                Some("Main".into())
            );
            assert_eq!(mux.integration_root().unwrap(), None);
        }
        check(&fake, &process, &checkout);
        check(&hc, &process, &checkout);
        thread.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn labelled_live_terminal_needs_no_layout_or_tab() {
        let path = PathBuf::from(format!("/tmp/nd-hc-headless-{}.sock", std::process::id()));
        let listener = UnixListener::bind(&path).unwrap();
        let thread = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let result = match request["method"].as_str().unwrap() {
                    "terminal.list" => {
                        assert_eq!(request["params"]["labels"], json!({"herdr.space":"sp1"}));
                        let local = json!({"address":"t7","state":"live","labels":{"herdr.space":"sp1"},"cwd":"/work","created_ms":42,"reported":false,"rows":24});
                        let mut wrong = local.clone();
                        wrong["address"] = json!("t9");
                        wrong["labels"]["herdr.space"] = json!("sp-other");
                        let mut remote = local.clone();
                        remote["address"] = json!("m/t7");
                        let mut finished = local.clone();
                        finished["address"] = json!("t8");
                        finished["state"] = json!("finished");
                        json!({"terminals":[local,wrong,remote,finished]})
                    }
                    "doc.get" => json!({"value":null,"version":0}),
                    other => panic!("unexpected method {other}"),
                };
                writeln!(
                    stream,
                    "{}",
                    json!({"jsonrpc":"2.0","id":request["id"],"result":result})
                )
                .unwrap();
            }
        });
        let hc = HcMux {
            socket: super::super::rpc::Socket::new(
                path.clone(),
                Budget {
                    timeout: Duration::from_secs(2),
                    max_output_bytes: 8192,
                },
                Arc::default(),
            ),
            endpoint: Endpoint::parse("hc:core"),
        };
        let survey = hc
            .survey(Scope::Space(&SpaceId::new("sp1")), Depth::Panes)
            .unwrap();
        assert_eq!(survey.spaces.len(), 1);
        assert_eq!(survey.spaces[0].panes.len(), 1);
        assert_eq!(survey.spaces[0].panes[0].tab, TabId::new("t7"));
        assert_eq!(
            survey.spaces[0].worktree,
            Some(WorktreeId::new("hc-space:sp1"))
        );
        thread.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn narrowing_preserves_outer_cancellation_without_dialing() {
        let hc = HcMux {
            socket: super::super::rpc::Socket::new(
                "/nonexistent".into(),
                Budget::ADAPTER_DEFAULT,
                Arc::default(),
            ),
            endpoint: Endpoint::parse("hc:core"),
        };
        let stopped = std::sync::atomic::AtomicBool::new(true);
        let outer = hc.within(Allowance::each(|| Ok(Budget::ADAPTER_DEFAULT), &stopped));
        let inner = outer.within(Allowance::fixed(Budget::ADAPTER_DEFAULT));
        assert!(
            matches!(inner.survey(Scope::All,Depth::Panes),Err(MuxError::Unavailable(text)) if text.contains("cancelled"))
        );
    }
}
