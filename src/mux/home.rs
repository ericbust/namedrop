//! Which multiplexer this process runs in. An explicit endpoint decides by its
//! kind. A process that inherited a Rex claim (`REX_BLOCK`) is served by the
//! multiplexer whose server is its nearest ancestor, proved by the peer pid
//! of each claimed socket with no request sent. Any doubt
//! about Herdr is resolved as Herdr, so every Herdr process keeps today's
//! path. Everything else reads step 3's set of names.

use super::{
    Endpoint, MuxKind, PaneId,
    processes::{LocalProcesses, ThisMachine},
    rex::Caller,
};
use crate::{
    AgentRuntime, AgentSessionId, SpaceId,
    locator::{Locator, Name},
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Home {
    /// Today's path. The Herdr runtime builder runs unchanged, with step 3's
    /// Herdr set of names and `verify_inherited_pane`.
    Herdr,
    Rex(Place),
    Hc(Place),
    /// An agent's sandbox denied the Rex socket, and the block's binding
    /// proved the caller. Only `deferred_commands::try_defer` accepts it.
    RexDeferred(Deferral),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Place {
    /// Canonical when it came from a verified claim, as the server reports
    /// its primary listener.
    pub endpoint: Endpoint,
    pub space: Option<SpaceId>,
    pub pane: Option<PaneId>,
    /// What the verifying read showed about the caller's block. Present only
    /// when an inherited `REX_BLOCK` verified, so only then can a hook bind.
    pub(crate) caller: Option<Box<Caller>>,
}

/// Why a hook did not bind its session to its block: the conditions of
/// `Place::bind` in order, or a write that failed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BindRefused {
    /// The hook's agent is not in the foreground's process group.
    NotInGroup,
    /// Something other than shells lies between the foreground and the
    /// hook's agent, or the foreground runs the agent's own executable.
    Launcher,
    /// The foreground's status record names another runtime.
    Runtime,
    /// The foreground or the hook's agent is not a live process here.
    NotAlive,
    /// The block's binding already names the foreground as its agent.
    AlreadyBound,
    /// A Claude Code in print mode behind the foreground.
    NestedPrintMode,
    /// The place came from flags or names, not a verified block.
    NoCaller,
    Io(String),
}

impl Home {
    pub fn kind(&self) -> MuxKind {
        match self {
            Self::Herdr => MuxKind::Herdr,
            Self::Hc(_) => MuxKind::Hc,
            Self::Rex(_) | Self::RexDeferred(_) => MuxKind::Rex,
        }
    }

    /// Where this process records and reads its turn. Herdr: step 3's set of
    /// names, read as the hooks read them before the home existed. Rex: the
    /// place. `None` for `RexDeferred`, which only queues a command.
    pub fn location(&self, inherited: &dyn Inherited) -> Option<Location> {
        match self {
            Self::Herdr => {
                let lookup = |name: &str| inherited.var(name);
                let read = |locator: Locator| {
                    locator
                        .resolve(lookup)
                        .and_then(|(_, value)| value.into_string().ok())
                };
                Some(Location {
                    endpoint: read(Locator::Endpoint).map(|value| Endpoint::parse(&value)),
                    space: read(Locator::Space).map(SpaceId::new),
                    pane: read(Locator::Pane).map(PaneId::new),
                    names: crate::locator::home(lookup),
                })
            }
            Self::Rex(place) | Self::Hc(place) => Some(Location {
                endpoint: Some(place.endpoint.clone()),
                space: place.space.clone(),
                pane: place.pane.clone(),
                names: Name::Neutral,
            }),
            Self::RexDeferred(_) => None,
        }
    }
}

/// What a SessionStart or UserPromptSubmit hook takes from its home.
#[derive(Clone, Debug)]
pub struct HookHome {
    /// The multiplexer whose words the hook's notices use.
    pub kind: MuxKind,
    /// Where the hook records its turn, when its home has a place.
    pub location: Option<Location>,
}

impl PartialEq for HookHome {
    fn eq(&self, other: &Self) -> bool {
        self.kind.same_kind(other.kind) && self.location == other.location
    }
}

impl Eq for HookHome {}

/// The variable a context hook's wrapper sets on the hook's command line to
/// name its agent. A binary older than it ignores it, as it would not ignore
/// a flag it does not know.
pub const HOOK_RUNTIME: &str = "NAMEDROP_HOOK_RUNTIME";

/// The home of a context hook whose host sent `input`. In a Rex block the
/// hook first binds the input's session to the block, before the runtime's
/// first survey, so that survey already reports it. Only the wrapper's
/// `HOOK_RUNTIME` names the agent: the wrapper sets it for the hook alone,
/// while a nested agent inherits the outer agent's whole environment. Only
/// a Rex claim fails to resolve, so a hook whose claim failed, as under a
/// Codex app server that outlived the Codex that started it, still speaks
/// Rex's words, and records its turn nowhere.
pub fn context_hook(state: &Path, input: &str, inherited: &dyn Inherited) -> HookHome {
    context_hook_on(state, input, inherited, &ThisMachine, now_ms())
}

pub(crate) fn context_hook_on(
    state: &Path,
    input: &str,
    inherited: &dyn Inherited,
    local: &dyn LocalProcesses,
    now_ms: u64,
) -> HookHome {
    let home = resolve(&Flags::default(), inherited);
    let runtime =
        set(inherited, HOOK_RUNTIME).and_then(|runtime| AgentRuntime::parse(&runtime).ok());
    let session = serde_json::from_str::<serde_json::Value>(input)
        .ok()
        .and_then(|input| input["session_id"].as_str().map(AgentSessionId::new))
        .filter(|session| !session.as_str().is_empty());
    if let (Ok(Home::Rex(place)), Some(session), Some(runtime)) = (&home, &session, runtime) {
        let entrypoint = inherited.var("CLAUDE_CODE_ENTRYPOINT");
        let _ = place.bind(
            state,
            session,
            runtime,
            entrypoint.as_deref(),
            local,
            now_ms,
        );
    }
    if let (Ok(Home::Hc(place)), Some(session), Some(runtime)) = (&home, &session, runtime)
        && let Some((terminal, socket)) = set(inherited, "HC_TERMINAL_ID").zip(
            inherited
                .var("HC_TERMINAL_SOCKET")
                .filter(|socket| !socket.is_empty()),
        )
    {
        let caller = super::hc::binding::Caller {
            terminal,
            socket: socket.into(),
            ancestors: inherited.ancestors(),
            entrypoint: inherited.var("CLAUDE_CODE_ENTRYPOINT"),
        };
        let _ = super::hc::binding::bind(state, place, session, runtime, caller, local);
    }
    HookHome {
        kind: home.as_ref().map_or(MuxKind::Rex, Home::kind),
        location: home.ok().and_then(|home| home.location(inherited)),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Where a hook records its turn: endpoint, space, and pane, from either home.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Location {
    pub endpoint: Option<Endpoint>,
    pub space: Option<SpaceId>,
    pub pane: Option<PaneId>,
    /// The set of names the values came from, which a Herdr pane's
    /// verification names in its refusal.
    pub names: Name,
}

/// A place read from a binding file. It can queue a deferred command and
/// nothing else.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Deferral {
    pub endpoint: Endpoint,
    pub space: SpaceId,
    pub pane: PaneId,
}

/// The location flags a command was given.
#[derive(Clone, Copy, Debug, Default)]
pub struct Flags<'a> {
    pub endpoint: Option<&'a str>,
    pub space: Option<&'a str>,
    pub pane: Option<&'a str>,
    /// `--plugin-state`, where a sandboxed command finds its block's binding.
    pub plugin_state: Option<&'a Path>,
}

/// What a Rex server said about a claimed block over one connection that
/// proved it local.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Claimed {
    /// `rex:` and the server's primary Unix socket.
    pub endpoint: Endpoint,
    /// The session that holds the block, as the server resolves it.
    pub session: String,
    /// The server's pid, which its own status names and the connection's peer
    /// pid matches.
    pub server: u32,
    /// The block's child process.
    pub child: u32,
    /// The block's foreground and its status record, read on the same
    /// connection.
    pub(crate) caller: Caller,
}

/// What this process inherited: its environment, its ancestors, and what a
/// connection to a socket shows. `ThisProcess` reads the real ones, and tests
/// script them.
pub trait Inherited {
    fn var(&self, name: &str) -> Option<OsString>;
    /// This process's pid.
    fn id(&self) -> u32;
    /// This process's ancestors, its parent first.
    fn ancestors(&self) -> Vec<u32>;
    /// One non-blocking connect to `socket`, bounded at 20 ms, and the pid of
    /// the process at its other end. Nothing is sent.
    fn peer(&self, socket: &Path) -> io::Result<u32>;
    /// The process answering Rex, which can differ from its listener.
    fn rex_peer(&self, socket: &Path) -> io::Result<u32> {
        self.peer(socket)
    }
    /// One connection to the Rex server at `socket` that proves it local,
    /// resolves and attaches the session that holds `block`, and reads the
    /// block's process.
    fn claimed(&self, socket: &Path, block: &str) -> Result<Claimed, String>;
    /// `<pid>@<start>` of a live process, or `None` when it is gone or
    /// cannot be read.
    fn incarnation(&self, pid: u32) -> Option<String>;
    fn hc_peer(&self, socket: &Path) -> io::Result<u32> {
        self.peer(socket)
    }
    fn hc_claimed(&self, _socket: &Path, _terminal: &str) -> Result<HcClaimed, HcIdentityFailure> {
        Err("Herdr app identity is unavailable".into())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HcClaimed {
    pub endpoint: Endpoint,
    pub space: Option<SpaceId>,
    pub pane: PaneId,
    pub server: u32,
    pub child: u32,
}

/// Disproof permits inherited outer host names to decide. Doubt must not
/// redirect a command into a different pane.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HcIdentityFailure {
    Disproved(String),
    Doubt(String),
}

impl std::fmt::Display for HcIdentityFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disproved(message) | Self::Doubt(message) => formatter.write_str(message),
        }
    }
}

impl From<super::MuxError> for HcIdentityFailure {
    fn from(error: super::MuxError) -> Self {
        Self::Doubt(error.to_string())
    }
}

impl From<&str> for HcIdentityFailure {
    fn from(message: &str) -> Self {
        Self::Doubt(message.into())
    }
}

impl HcIdentityFailure {
    fn terminal(error: super::MuxError) -> Self {
        match error {
            super::MuxError::Gone(super::Gone::Pane, message) => Self::Disproved(message),
            error => error.into(),
        }
    }
}

/// This process, read from the system. Built only in `fn main`, so nothing
/// else reads the real environment or sockets to choose a home.
pub struct ThisProcess;

impl Inherited for ThisProcess {
    fn var(&self, name: &str) -> Option<OsString> {
        std::env::var_os(name)
    }

    fn id(&self) -> u32 {
        std::process::id()
    }

    fn ancestors(&self) -> Vec<u32> {
        super::processes::ancestors(&ThisMachine, std::process::id())
    }

    fn peer(&self, socket: &Path) -> io::Result<u32> {
        #[cfg(windows)]
        return crate::platform::net::LocalStream::connect_herdr(
            socket,
            std::time::Duration::from_millis(20),
        )?
        .server_pid();
        #[cfg(unix)]
        super::rex::peer_within(socket, std::time::Duration::from_millis(20))
    }

    #[cfg(windows)]
    fn rex_peer(&self, socket: &Path) -> io::Result<u32> {
        super::rex::peer_within(socket, std::time::Duration::from_millis(20))
    }

    #[cfg(target_os = "linux")]
    fn rex_peer(&self, socket: &Path) -> io::Result<u32> {
        super::rex::responder_within(socket, std::time::Duration::from_millis(20))
    }

    fn claimed(&self, socket: &Path, block: &str) -> Result<Claimed, String> {
        super::rex::claimed(socket, block)
    }

    fn hc_peer(&self, _socket: &Path) -> io::Result<u32> {
        super::hc::local::peer_within(_socket, std::time::Duration::from_millis(20))
    }

    fn hc_claimed(&self, socket: &Path, terminal: &str) -> Result<HcClaimed, HcIdentityFailure> {
        hc_identity(socket, terminal, self)
    }

    fn incarnation(&self, pid: u32) -> Option<String> {
        match ThisMachine.read(pid) {
            super::processes::LocalRead::Alive(process) => Some(process.incarnation.0),
            _ => None,
        }
    }
}

fn hc_identity(
    socket: &Path,
    terminal: &str,
    inherited: &dyn Inherited,
) -> Result<HcClaimed, HcIdentityFailure> {
    super::hc::wire::local_terminal(terminal)?;
    let budget = super::Budget {
        timeout: hc_identity_timeout(inherited),
        max_output_bytes: 8 * 1024 * 1024,
    };
    let deadline = std::time::Instant::now() + budget.timeout;
    let rpc = super::hc::rpc::Socket::new(socket.to_owned(), budget, std::sync::Arc::default());
    let status = rpc.server_status()?;
    let rpc = super::hc::rpc::Socket::new(
        socket.to_owned(),
        super::Budget {
            timeout: deadline.saturating_duration_since(std::time::Instant::now()),
            ..budget
        },
        std::sync::Arc::default(),
    );
    let terminal = rpc
        .terminal_get(terminal)
        .map_err(HcIdentityFailure::terminal)?;
    super::hc::wire::local_terminal(&terminal.address)?;
    if terminal.state != "live" {
        return Err(HcIdentityFailure::Disproved(
            "HC_TERMINAL_ID names a terminal that is not live".into(),
        ));
    }
    if status.core.id.is_empty() {
        return Err("the Herdr app server returned an empty core id".into());
    }
    Ok(HcClaimed {
        endpoint: Endpoint::parse(&format!("hc:{}", status.core.id)),
        space: terminal
            .labels
            .get("herdr.space")
            .filter(|space| !space.is_empty())
            .map(SpaceId::new),
        pane: PaneId::new(terminal.address),
        server: status.pid,
        child: terminal
            .pid
            .ok_or("the Herdr app terminal has no process")?,
    })
}

/// Identity shares one short deadline across both reads. Like Rex's timeout
/// override, positive values are capped at 60 seconds.
fn hc_identity_timeout(inherited: &dyn Inherited) -> std::time::Duration {
    std::time::Duration::from_millis(
        set(inherited, "NAMEDROP_HC_TIMEOUT_MS")
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|milliseconds| *milliseconds > 0)
            .unwrap_or(250)
            .min(60_000),
    )
}

/// What one peer probe showed about a claimed socket.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Probe {
    /// The server is this many parents up: 0 is the parent.
    Ancestor(usize),
    /// A live server that is not an ancestor, on a path a variable named.
    Stranger,
    /// `ENOENT` on a path a variable named.
    NoServer,
    /// Refused, would block, `ENOENT` or a stranger on a guessed default
    /// path, a path too long for a socket, no answer within 20 ms, or any
    /// other error. A full listener refuses at once, so a refusal proves
    /// nothing.
    Doubt,
    /// `EPERM` or `EACCES`, as an agent's sandbox answers.
    Denied,
}

/// A claimed socket and whether a variable named it or it is the default.
struct Claim {
    socket: PathBuf,
    named: bool,
}

fn probe(result: io::Result<u32>, claim: &Claim, ancestors: &[u32]) -> Probe {
    match result {
        Ok(peer) => match ancestors.iter().position(|pid| *pid == peer) {
            Some(depth) => Probe::Ancestor(depth),
            None if claim.named => Probe::Stranger,
            None => Probe::Doubt,
        },
        Err(error) => match crate::platform::errno(&error) {
            Some(libc::EPERM | libc::EACCES) => Probe::Denied,
            Some(libc::ENOENT) if claim.named => Probe::NoServer,
            _ => Probe::Doubt,
        },
    }
}

/// The answer of the home table for a Rex claim, before the block is verified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Choice {
    Rex,
    Herdr,
    /// No Rex server is an ancestor, and no Herdr name is set.
    Lost,
    /// The Rex socket is denied, and no Herdr name is set.
    Denied,
}

/// The home table. `herdr` is `None` when no Herdr location name is set, so
/// Herdr is never probed.
pub(crate) fn choose(rex: Probe, herdr: Option<Probe>) -> Choice {
    match (rex, herdr) {
        (Probe::Ancestor(_), None) => Choice::Rex,
        (Probe::Ancestor(r), Some(Probe::Ancestor(h))) if r < h => Choice::Rex,
        (Probe::Ancestor(_), Some(Probe::Ancestor(_))) => Choice::Herdr,
        (Probe::Ancestor(_), Some(Probe::Stranger | Probe::NoServer)) => Choice::Rex,
        (Probe::Ancestor(_), Some(Probe::Doubt | Probe::Denied)) => Choice::Herdr,
        (Probe::Stranger | Probe::NoServer | Probe::Doubt, Some(_)) => Choice::Herdr,
        (Probe::Stranger | Probe::NoServer | Probe::Doubt, None) => Choice::Lost,
        (Probe::Denied, Some(_)) => Choice::Herdr,
        (Probe::Denied, None) => Choice::Denied,
    }
}

/// A variable's value, with an empty one read as unset.
fn set(inherited: &dyn Inherited, name: &str) -> Option<String> {
    inherited
        .var(name)
        .and_then(|value| value.into_string().ok())
        .filter(|value| !value.is_empty())
}

/// A foreground connection uses the terminal's inherited socket before the
/// core configuration. Background connections have no terminal identity.
pub fn hc_socket(inherited: &dyn Inherited) -> Result<PathBuf, String> {
    match inherited
        .var("HC_TERMINAL_SOCKET")
        .filter(|socket| !socket.is_empty())
    {
        Some(socket) => Ok(PathBuf::from(socket)),
        None => super::hc::local::resolve_socket(|name| inherited.var(name)),
    }
}

/// Windows also accepts a local named pipe or the npipe URL Rex reports.
/// Rex's claimed socket: `REX_SERVER` when it names a Unix socket, as `rex`
/// reads it (a percent-encoded `unix://` URL or a bare absolute path, taken
/// as written), else Rex's default socket.
fn rex_claim(inherited: &dyn Inherited) -> Option<Claim> {
    if let Some(server) = set(inherited, "REX_SERVER") {
        #[cfg(windows)]
        if server.starts_with("npipe://") || server.starts_with(r"\\.\pipe\") {
            let socket = server
                .strip_prefix("npipe://")
                .map(|path| percent_decoded(path).replace('/', "\\"))
                .unwrap_or(server);
            return crate::platform::net::local_pipe(Path::new(&socket)).then(|| Claim {
                socket: socket.into(),
                named: true,
            });
        }
        let socket = match server.strip_prefix("unix://") {
            Some(path) => percent_decoded(path),
            None if server.starts_with('/') => server,
            None => return None,
        };
        return Some(Claim {
            socket: PathBuf::from(socket),
            named: true,
        });
    }
    #[cfg(target_os = "macos")]
    let default =
        set(inherited, "HOME").map(|home| Path::new(&home).join("Library/Application Support/rex"));
    #[cfg(not(target_os = "macos"))]
    let default = set(inherited, "XDG_RUNTIME_DIR").map(|runtime| Path::new(&runtime).join("rex"));
    default.map(|directory| Claim {
        socket: directory.join("server.sock"),
        named: false,
    })
}

/// The load-time guard uses only the socket claim, before resolving a home.
pub(crate) fn rex_socket(inherited: &dyn Inherited) -> Option<PathBuf> {
    rex_claim(inherited).map(|claim| claim.socket)
}

/// Herdr's claimed socket: `HERDR_SOCKET_PATH`, else Herdr's default.
fn herdr_claim(inherited: &dyn Inherited) -> Option<Claim> {
    if let Some(socket) = set(inherited, Locator::Endpoint.herdr_var()) {
        return Some(Claim {
            socket: PathBuf::from(socket),
            named: true,
        });
    }
    set(inherited, "XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| set(inherited, "HOME").map(|home| Path::new(&home).join(".config")))
        .map(|config| Claim {
            socket: config.join("herdr/herdr.sock"),
            named: false,
        })
}

fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |offset: usize| {
            bytes
                .get(at + offset)
                .and_then(|byte| (*byte as char).to_digit(16))
        };
        match (bytes[at], hex(1), hex(2)) {
            (b'%', Some(high), Some(low)) => {
                decoded.push((high * 16 + low) as u8);
                at += 3;
            }
            (byte, _, _) => {
                decoded.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Where this process runs.
///
/// 1. An explicit endpoint decides by `Endpoint::parse`, with no probe. A
///    Rex place then trusts `--space` and `--pane`, as `--herdr-pane` is
///    trusted today.
/// 2. With `REX_BLOCK` set, the nearest server ancestor decides, and a Rex
///    home reads its place from the verified claim and ignores every
///    `HERDR_*` and `NAMEDROP_*` location name. The server names the block's
///    session, so `REX_SESSION`, which Rex 0.1.0-preview.23 stopped setting,
///    is never read.
/// 3. Otherwise step 3's set of names: Herdr's when a Herdr location name is
///    set, else the neutral set, whose `NAMEDROP_ENDPOINT` is parsed for its
///    kind.
pub fn resolve(flags: &Flags<'_>, inherited: &dyn Inherited) -> Result<Home, String> {
    let place = |endpoint: Endpoint, space: Option<String>, pane: Option<String>| Place {
        endpoint,
        space: flags.space.map(SpaceId::new).or(space.map(SpaceId::new)),
        pane: flags.pane.map(PaneId::new).or(pane.map(PaneId::new)),
        caller: None,
    };
    if let Some(endpoint) = flags.endpoint {
        let endpoint = Endpoint::parse(endpoint);
        return Ok(match endpoint.kind {
            MuxKind::Herdr => Home::Herdr,
            MuxKind::Rex => Home::Rex(place(endpoint, None, None)),
            MuxKind::Hc => Home::Hc(place(endpoint, None, None)),
        });
    }
    let hc = set(inherited, "HC_TERMINAL_ID").zip(set(inherited, "HC_TERMINAL_SOCKET"));
    let block = set(inherited, "REX_BLOCK");
    if hc.is_some() || block.is_some() {
        let probes = HostProbes::read(inherited, block.is_some());
        if let Some((terminal, socket)) = hc
            && let Some(home) = hc_home(flags, inherited, &terminal, Path::new(&socket), &probes)?
        {
            return Ok(home);
        }
        if let Some(block) = block {
            return nearest(flags, inherited, &block, &probes).map(|nearest| match nearest {
                Nearest::Herdr => Home::Herdr,
                Nearest::Rex(claimed) => Home::Rex(Place {
                    caller: Some(Box::new(claimed.caller)),
                    ..place(claimed.endpoint, Some(claimed.session), Some(block))
                }),
                Nearest::Deferred(deferral) => Home::RexDeferred(deferral),
            });
        }
    }
    let lookup = |name: &str| inherited.var(name);
    match Locator::Endpoint.resolve(lookup) {
        Some((Name::Neutral, endpoint)) => {
            let endpoint = Endpoint::parse(&endpoint.to_string_lossy());
            match endpoint.kind {
                MuxKind::Herdr => return Ok(Home::Herdr),
                MuxKind::Hc => {
                    let read = |locator: Locator| {
                        locator
                            .resolve(lookup)
                            .and_then(|(_, value)| value.into_string().ok())
                    };
                    return Ok(Home::Hc(place(
                        endpoint,
                        read(Locator::Space),
                        read(Locator::Pane),
                    )));
                }
                MuxKind::Rex => {}
            }
            {
                let neutral = |locator: Locator| {
                    locator
                        .resolve(lookup)
                        .and_then(|(_, value)| value.into_string().ok())
                };
                Ok(Home::Rex(place(
                    endpoint,
                    neutral(Locator::Space),
                    neutral(Locator::Pane),
                )))
            }
        }
        _ => Ok(Home::Herdr),
    }
}

/// Resolve an app action's explicit terminal without inheriting its process.
pub fn hc_action_place(
    flags: &Flags<'_>,
    inherited: &dyn Inherited,
    terminal: &str,
) -> Result<Place, String> {
    super::hc::wire::local_terminal(terminal).map_err(|error| error.to_string())?;
    let endpoint = flags.endpoint.map(Endpoint::parse);
    if let Some(endpoint) = &endpoint {
        match endpoint.kind {
            MuxKind::Hc => (),
            MuxKind::Herdr | MuxKind::Rex => {
                return Err("This action requires an hc: endpoint".into());
            }
        }
    }
    let socket = endpoint
        .as_ref()
        .and_then(Endpoint::unix_socket)
        .map(Path::to_path_buf)
        .map(Ok)
        .unwrap_or_else(|| hc_socket(inherited))?;
    let claimed = inherited
        .hc_claimed(&socket, terminal)
        .map_err(|error| error.to_string())?;
    if let Some(endpoint) = endpoint
        && endpoint.unix_socket().is_none()
        && endpoint != claimed.endpoint
    {
        return Err("Herdr app core identity changed".into());
    }
    if let Some(space) = flags.space
        && claimed.space.as_ref().map(SpaceId::as_str) != Some(space)
    {
        return Err("Herdr app terminal is outside the requested space".into());
    }
    Ok(Place {
        endpoint: claimed.endpoint,
        space: claimed.space,
        pane: Some(claimed.pane),
        caller: None,
    })
}

struct HostProbes {
    ancestors: Vec<u32>,
    rex: Option<Claim>,
    rex_probe: Probe,
    herdr_probe: Option<Probe>,
}

impl HostProbes {
    fn read(inherited: &dyn Inherited, rex_named: bool) -> Self {
        let ancestors = inherited.ancestors();
        let rex = rex_named.then(|| rex_claim(inherited)).flatten();
        let rex_probe = rex.as_ref().map_or(Probe::Doubt, |claim| {
            probe(inherited.rex_peer(&claim.socket), claim, &ancestors)
        });
        let herdr_named = [Locator::Endpoint, Locator::Space, Locator::Pane]
            .iter()
            .any(|locator| inherited.var(locator.herdr_var()).is_some());
        let herdr_probe = herdr_named.then(|| {
            herdr_claim(inherited).map_or(Probe::Doubt, |claim| {
                probe(inherited.peer(&claim.socket), &claim, &ancestors)
            })
        });
        Self {
            ancestors,
            rex,
            rex_probe,
            herdr_probe,
        }
    }
}

fn hc_home(
    flags: &Flags<'_>,
    inherited: &dyn Inherited,
    terminal: &str,
    socket: &Path,
    probes: &HostProbes,
) -> Result<Option<Home>, String> {
    let ancestors = &probes.ancestors;
    let rex = set(inherited, "REX_BLOCK").map(|_| probes.rex_probe);
    let herdr = probes.herdr_probe;
    if [rex, herdr]
        .into_iter()
        .flatten()
        .any(|host| matches!(host, Probe::Doubt | Probe::Denied))
    {
        return Ok(None);
    }
    let candidate = || {
        let peer = inherited.hc_peer(socket).map_err(|error| {
            let message = format!(
                "HC_TERMINAL_SOCKET={} could not be reached: {error}",
                socket.display()
            );
            // A full accept queue refuses at once on macOS, so only a
            // missing socket file disproves the core.
            match error.kind() {
                io::ErrorKind::NotFound => HcIdentityFailure::Disproved(message),
                _ => HcIdentityFailure::Doubt(message),
            }
        })?;
        let claimed = inherited.hc_claimed(socket, terminal)?;
        if claimed.server != peer {
            return Err(HcIdentityFailure::Doubt(
                "the Herdr app server changed during identity verification".into(),
            ));
        }
        // The holder and program survive a core restart. The core need not
        // be an ancestor, so nesting is ranked by the terminal's program.
        let depth = if claimed.child == inherited.id() {
            0
        } else {
            ancestors
                .iter()
                .position(|pid| *pid == claimed.child)
                .map(|depth| depth + 1)
                .ok_or_else(|| {
                    HcIdentityFailure::Disproved("HC_TERMINAL_ID does not run this process".into())
                })?
        };
        Ok((claimed, depth))
    };
    let (claimed, depth) = match candidate() {
        Ok(candidate) => candidate,
        Err(HcIdentityFailure::Disproved(_)) if rex.is_some() || herdr.is_some() => {
            return Ok(None);
        }
        Err(error) => return Err(error.to_string()),
    };
    if rex.is_some_and(|rex| matches!(rex, Probe::Ancestor(other) if other < depth))
        || herdr.is_some_and(|herdr| matches!(herdr, Probe::Ancestor(other) if other < depth))
    {
        return Ok(None);
    }
    Ok(Some(Home::Hc(Place {
        endpoint: claimed.endpoint,
        space: flags.space.map(SpaceId::new).or(claimed.space),
        pane: Some(flags.pane.map(PaneId::new).unwrap_or(claimed.pane)),
        caller: None,
    })))
}

/// What the nearest server ancestor makes of a Rex claim.
enum Nearest {
    Herdr,
    /// The verified endpoint, the block's session, and what the server
    /// showed of the caller's block.
    Rex(Verified),
    /// The socket is denied, and the block's binding proved the caller.
    Deferred(Deferral),
}

struct Verified {
    endpoint: Endpoint,
    session: String,
    caller: Caller,
}

fn nearest(
    flags: &Flags<'_>,
    inherited: &dyn Inherited,
    block: &str,
    probes: &HostProbes,
) -> Result<Nearest, String> {
    let ancestors = &probes.ancestors;
    let rex = probes.rex.as_ref();
    let rex_probe = probes.rex_probe;
    let herdr_probe = probes.herdr_probe;
    let server = || set(inherited, "REX_SERVER").unwrap_or_else(|| "unset".to_owned());
    match choose(rex_probe, herdr_probe) {
        Choice::Herdr => Ok(Nearest::Herdr),
        Choice::Lost => Err(format!(
            "REX_BLOCK={block} is on a Rex server this process cannot find (REX_SERVER={}); start that server with REX_SERVER set",
            server()
        )),
        Choice::Denied => deferral(flags, inherited, block, ancestors)
            .map(Nearest::Deferred)
            .map_err(|why| {
                format!(
                    "the agent's sandbox denies the Rex socket that REX_SERVER={} names, and {why}",
                    server()
                )
            }),
        Choice::Rex => {
            let (Some(claim), Probe::Ancestor(depth)) = (rex, rex_probe) else {
                unreachable!("Rex is chosen only for a server that is an ancestor")
            };
            let claimed = inherited.claimed(&claim.socket, block)?;
            if claimed.server != ancestors[depth] {
                return Err(format!(
                    "the Rex server at {} is process {}, not this process's ancestor {}",
                    claim.socket.display(),
                    claimed.server,
                    ancestors[depth]
                ));
            }
            // A launcher that `exec`s Namedrop makes it the block's child.
            if claimed.child != inherited.id() && !ancestors.contains(&claimed.child) {
                return Err(format!(
                    "REX_BLOCK={block} does not run this process: its child {} is neither this process nor an ancestor",
                    claimed.child
                ));
            }
            Ok(Nearest::Rex(Verified {
                caller: claimed.caller.of(ancestors.clone()),
                endpoint: claimed.endpoint,
                session: claimed.session,
            }))
        }
    }
}

/// The place a sandboxed command defers to: the block's binding, when its
/// agent is an ancestor of this process with the bound start time, as a
/// tool's agent is. The binding is read from `--plugin-state`, else from
/// a Rex home's state directory.
fn deferral(
    flags: &Flags<'_>,
    inherited: &dyn Inherited,
    block: &str,
    ancestors: &[u32],
) -> Result<Deferral, String> {
    let state = flags.plugin_state.map(Path::to_path_buf).or_else(|| {
        crate::locator::state_directory(None, MuxKind::Rex, |name| inherited.var(name))
    });
    let (deferral, agent) = state
        .and_then(|state| super::rex::bound(&state, block))
        .ok_or_else(|| format!("no Namedrop hook has bound REX_BLOCK={block} yet"))?;
    let proves = agent
        .split_once('@')
        .and_then(|(pid, _)| pid.parse::<u32>().ok())
        .is_some_and(|pid| {
            ancestors.contains(&pid) && inherited.incarnation(pid).as_deref() == Some(&agent)
        });
    if !proves {
        return Err(format!(
            "the agent {agent} bound to REX_BLOCK={block} is not an ancestor of this process"
        ));
    }
    Ok(deferral)
}

#[cfg(test)]
mod tests;
