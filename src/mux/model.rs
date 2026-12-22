use crate::{AgentRuntime, AgentSessionId, SpaceId, WorktreeId, domain::string_id};
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

string_id!(PaneId);
string_id!(TabId);
string_id!(TerminalId);

/// The multiplexer server a port talks to. For Herdr, `key` is the socket a
/// connection gives each command, byte for byte: the stored
/// `session_socket_id` for a connection made from one. A connection with no
/// socket of its own, such as the CLI's without `--herdr-socket`, has an
/// empty key.
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub kind: MuxKind,
    pub key: String,
}

/// Host dispatch must enumerate every host; equality and membership would hide new hosts.
#[derive(Clone, Copy, Debug)]
pub enum MuxKind {
    Herdr,
    Rex,
    Hc,
}

impl PartialEq for Endpoint {
    fn eq(&self, other: &Self) -> bool {
        self.kind.same_kind(other.kind) && self.key == other.key
    }
}

impl Eq for Endpoint {}

impl std::hash::Hash for Endpoint {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&std::mem::discriminant(&self.kind), state);
        std::hash::Hash::hash(&self.key, state);
    }
}

/// What starts a Rex endpoint's key: `rex:` and the absolute path of the
/// server's primary Unix socket, as the server reports it. No Herdr value
/// starts so, because Herdr values are absolute paths, `default`, or empty.
pub const REX_SCHEME: &str = "rex:";
/// Herdr app endpoint prefix; core IDs need not name a Unix socket.
pub const HC_SCHEME: &str = "hc:";

impl MuxKind {
    pub(crate) fn same_kind(self, other: Self) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }

    pub fn text<'a>(self, herdr: &'a str, rex: &'a str, hc: &'a str) -> &'a str {
        match self {
            Self::Herdr => herdr,
            Self::Rex => rex,
            Self::Hc => hc,
        }
    }

    /// Translate only complete authored errors, preserving user data and protocol keys.
    pub fn authored_error(self, error: String) -> String {
        match self {
            Self::Herdr => return error,
            Self::Rex | Self::Hc => {}
        }
        match error.as_str() {
            "Namedrop is not activated for this space" => self.text("Namedrop is not activated for this space", "Namedrop is not activated for this Rex session", "Namedrop is not activated for this Herdr app space").to_owned(),
            "the current pane is not live in this space" => self.text("the current pane is not live in this space", "the current pane is not live in this Rex session", "the current pane is not live in this Herdr app space").to_owned(),
            "delivery attempt does not exist in this workspace" => self.text("delivery attempt does not exist in this workspace", "delivery attempt does not exist in this Rex session", "delivery attempt does not exist in this Herdr app space").to_owned(),
            "coordination does not exist in this workspace" => self.text("coordination does not exist in this workspace", "coordination does not exist in this Rex session", "coordination does not exist in this Herdr app space").to_owned(),
            "coordination requires its original workspace, address, and exact owner session" => self.text("coordination requires its original workspace, address, and exact owner session", "coordination requires its original Rex session, address, and exact owner session", "coordination requires its original Herdr app space, address, and exact owner session").to_owned(),
            "allow-remote cannot run from a named terminal; run it from another pane in this workspace" => self.text("allow-remote cannot run from a named terminal; run it from another pane in this workspace", "allow-remote cannot run from a named terminal; run it from another pane in this Rex session", "allow-remote cannot run from a named terminal; run it from another pane in this Herdr app space").to_owned(),
            _ => error,
        }
    }

    pub fn title(self) -> &'static str {
        self.text("Herdr", "Rex", "Herdr app")
    }

    /// The multiplexer's name, as Namedrop records it for the changes its
    /// events make.
    pub fn word(self) -> &'static str {
        match self {
            Self::Herdr => "herdr",
            Self::Rex => "rex",
            Self::Hc => "hc",
        }
    }
}

impl Endpoint {
    /// The one reader of an endpoint value: a `session_socket_id`, an
    /// envelope's `NAMEDROP_ENDPOINT` or `HERDR_SOCKET_PATH`, or the
    /// `--endpoint` field, which `--herdr-socket` also fills. The name that
    /// carried the value never decides its kind.
    pub fn parse(value: &str) -> Self {
        let kind = if value.starts_with(REX_SCHEME) {
            MuxKind::Rex
        } else if value.starts_with(HC_SCHEME) {
            MuxKind::Hc
        } else {
            MuxKind::Herdr
        };
        Self {
            kind,
            key: value.to_owned(),
        }
    }

    /// The socket a liveness probe connects to: a Herdr key as it is, or an
    /// absolute path after `rex:` or `hc:`. Non-path IDs have no socket.
    pub fn unix_socket(&self) -> Option<&Path> {
        match self.kind {
            MuxKind::Herdr => Some(Path::new(&self.key)),
            MuxKind::Hc => self
                .key
                .strip_prefix(HC_SCHEME)
                .map(Path::new)
                .filter(|path| path.is_absolute()),
            MuxKind::Rex => self
                .key
                .strip_prefix(REX_SCHEME)
                .map(Path::new)
                .filter(|path| path.is_absolute()),
        }
    }
}

/// Limits fixed when a connection is made, so no port method takes one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Budget {
    pub timeout: Duration,
    pub max_output_bytes: usize,
}

impl Budget {
    /// No limit but the adapter's own: a Herdr command still stops after
    /// `NAMEDROP_HERDR_TIMEOUT_MS`.
    pub const ADAPTER_DEFAULT: Self = Self {
        timeout: Duration::MAX,
        max_output_bytes: usize::MAX,
    };

    pub fn tighter(self, other: Self) -> Self {
        Self {
            timeout: self.timeout.min(other.timeout),
            max_output_bytes: self.max_output_bytes.min(other.max_output_bytes),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct AlreadyCancelled;

/// The flag a command watches while it runs: the narrower connection's, or
/// the wider one's when the narrower names none. A command watches one flag,
/// so a wider flag that is already set refuses it here, before it starts.
pub fn narrowest<'f>(
    narrower: Option<&'f AtomicBool>,
    wider: Option<&'f AtomicBool>,
) -> Result<Option<&'f AtomicBool>, AlreadyCancelled> {
    match (narrower, wider) {
        (Some(_), Some(wider)) if wider.load(Ordering::Relaxed) => Err(AlreadyCancelled),
        (Some(narrower), _) => Ok(Some(narrower)),
        (None, wider) => Ok(wider),
    }
}

/// What a narrowed connection holds each of its commands to, on top of the
/// connection's own budget. See `MuxRead::within`.
pub struct Allowance<'a> {
    budget: Box<dyn Fn() -> Result<Budget, String> + Send + Sync + 'a>,
    cancelled: Option<&'a AtomicBool>,
}

impl<'a> Allowance<'a> {
    /// Every command held to `budget`. The connection's own flag still
    /// cancels it.
    pub fn fixed(budget: Budget) -> Self {
        Self {
            budget: Box::new(move || Ok(budget)),
            cancelled: None,
        }
    }

    /// Each command held to the budget `budget` returns just before the
    /// command starts, so reads that share one deadline each get what is
    /// left. An error from `budget` is the read's error, word for word, and no
    /// command runs. Setting `cancelled` stops a command before it starts and
    /// while it runs.
    pub fn each(
        budget: impl Fn() -> Result<Budget, String> + Send + Sync + 'a,
        cancelled: &'a AtomicBool,
    ) -> Self {
        Self {
            budget: Box::new(budget),
            cancelled: Some(cancelled),
        }
    }

    /// The budget for the command about to start.
    pub fn budget(&self) -> Result<Budget, String> {
        (self.budget)()
    }

    /// The flag that cancels this connection's commands, or `None` for the
    /// connection's own.
    pub fn cancelled(&self) -> Option<&'a AtomicBool> {
        self.cancelled
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgentState {
    Idle,
    Working,
    Done,
    Blocked,
    /// Keeps the multiplexer's word, so status output prints what it printed before.
    Unknown(String),
}

impl AgentState {
    pub fn parse(status: &str) -> Self {
        match status {
            "idle" => Self::Idle,
            "working" => Self::Working,
            "done" => Self::Done,
            "blocked" => Self::Blocked,
            other => Self::Unknown(other.to_owned()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Unknown(status) => status,
        }
    }

    pub fn accepts_prompt(&self) -> bool {
        matches!(self, Self::Idle | Self::Done)
    }
}

/// Serializes as the multiplexer's word, so JSON output is unchanged.
impl Serialize for AgentState {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgentKind {
    Known(AgentRuntime),
    Other(String),
    /// The multiplexer reports a session but no agent kind.
    Unreported,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentIdentity {
    pub kind: AgentKind,
    pub label: Option<String>,
    pub session: SessionClaim,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionClaim {
    Reported(AgentSessionId),
    /// The multiplexer names no session. `incarnation` changes whenever a new
    /// program starts in the pane, so a binding to an older program is lost.
    Unreported {
        incarnation: Incarnation,
    },
    None,
}

/// The session a claim binds to. Only a reported session resolves until a
/// multiplexer that reports none records its own binding.
pub fn resolve_session(claim: &SessionClaim) -> Option<&AgentSessionId> {
    match claim {
        SessionClaim::Reported(session) => Some(session),
        SessionClaim::Unreported { .. } | SessionClaim::None => None,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Incarnation(pub String);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaneFacts {
    pub id: PaneId,
    pub terminal: TerminalId,
    pub tab: TabId,
    pub space: SpaceId,
    pub cwd: Option<String>,
    pub title: Option<String>,
    /// `None` exactly when the multiplexer reports neither an agent kind nor a
    /// session: a free terminal pane.
    pub agent: Option<AgentIdentity>,
    pub state: Option<AgentState>,
    /// The text the multiplexer shows for this pane while its agent is idle.
    pub idle_label: Option<String>,
    /// The rows of the pane's visible screen, when the multiplexer reports them.
    pub viewport_rows: Option<u64>,
    /// Whether the multiplexer said anything about this pane's agent session.
    /// When it did, a missing session means none runs. When it did not, a
    /// missing session means nothing is known.
    pub reports_session: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Checkout {
    pub path: std::path::PathBuf,
    pub label: Option<String>,
    pub branch: Option<String>,
    pub repo_key: Option<String>,
    pub repo_name: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpaceView {
    pub id: SpaceId,
    pub label: Option<String>,
    pub number: Option<u32>,
    /// `None` when the space is not a Git checkout, or when the survey did
    /// not read the checkout (see `Scope`).
    pub checkout: Option<Checkout>,
    /// The key Namedrop stores the space's checkout state under: the checkout
    /// path, or a multiplexer-chosen key for a space that is not a checkout.
    /// `None` when the survey did not resolve it.
    pub worktree: Option<WorktreeId>,
    /// Empty for a `Depth::Spaces` survey.
    pub panes: Vec<PaneFacts>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Survey {
    pub spaces: Vec<SpaceView>,
}

/// Which spaces a survey reads. Each scope reads only what the multiplexer
/// reports in as few requests as today's code makes, so some facts stay unread.
#[derive(Clone, Copy, Debug)]
pub enum Scope<'a> {
    /// One space, with its checkout and `worktree` key resolved. A
    /// `Depth::Spaces` survey reads only the space's label and stamped checkout.
    Space(&'a SpaceId),
    /// One space's panes alone, as `All` with `Depth::Panes` reads them: no
    /// label, checkout, or `worktree` key. Either depth reads the panes.
    PanesOf(&'a SpaceId),
    /// The one space that holds this checkout. More than one, or none, is an
    /// error.
    CheckoutOf(&'a Path),
    /// Every space. `Depth::Spaces` reads labels, numbers, and stamped
    /// checkouts. `Depth::Panes` reads only panes, grouped by space.
    All,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Depth {
    Spaces,
    Panes,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Wrap {
    AsDrawn,
    Joined,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Style {
    Plain,
    Ansi,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScreenRequest {
    pub lines: usize,
    pub wrap: Wrap,
    pub style: Style,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Screen {
    pub text: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PaneProcess {
    pub shell_pid: Option<u32>,
    pub foreground_group: Option<u32>,
    pub foreground_pids: Vec<u32>,
    pub tty: Option<std::path::PathBuf>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    Enter,
    Escape,
    CtrlC,
    CtrlU,
    Up,
    Down,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_identity_compares_every_host_and_its_key() {
        let kinds = [MuxKind::Herdr, MuxKind::Rex, MuxKind::Hc];
        for (left_index, left) in kinds.iter().enumerate() {
            for (right_index, right) in kinds.iter().enumerate() {
                let endpoint = |kind, key: &str| Endpoint {
                    kind,
                    key: key.into(),
                };
                assert_eq!(
                    endpoint(*left, "same") == endpoint(*right, "same"),
                    left_index == right_index
                );
                assert_ne!(endpoint(*left, "first"), endpoint(*right, "second"));
            }
        }
    }

    #[test]
    fn agent_state_reads_the_multiplexer_status_and_prints_it_back() {
        for (status, state) in [
            ("idle", AgentState::Idle),
            ("working", AgentState::Working),
            ("done", AgentState::Done),
            ("blocked", AgentState::Blocked),
            ("busy", AgentState::Unknown("busy".into())),
            ("Idle", AgentState::Unknown("Idle".into())),
            ("", AgentState::Unknown(String::new())),
        ] {
            let parsed = AgentState::parse(status);
            assert_eq!(parsed, state, "{status:?}");
            assert_eq!(parsed.as_str(), status);
        }
    }

    #[test]
    fn only_a_reported_session_resolves() {
        let session = AgentSessionId::new("session-1");
        assert_eq!(
            resolve_session(&SessionClaim::Reported(session.clone())),
            Some(&session)
        );
        let unreported = SessionClaim::Unreported {
            incarnation: Incarnation("pid-1".into()),
        };
        assert_eq!(resolve_session(&unreported), None);
        assert_eq!(resolve_session(&SessionClaim::None), None);
    }

    #[test]
    fn agent_state_serializes_as_the_multiplexer_word() {
        assert_eq!(
            serde_json::to_value([AgentState::Done, AgentState::Unknown("unknown".into())])
                .unwrap(),
            serde_json::json!(["done", "unknown"])
        );
    }

    #[test]
    fn only_idle_and_done_accept_a_prompt() {
        let accepting: Vec<_> = ["idle", "working", "done", "blocked", "ready"]
            .into_iter()
            .filter(|status| AgentState::parse(status).accepts_prompt())
            .collect();
        assert_eq!(accepting, ["idle", "done"]);
    }

    #[test]
    fn endpoint_identity_includes_host_and_key() {
        use std::collections::HashSet;

        let endpoints: HashSet<_> = [MuxKind::Herdr, MuxKind::Rex, MuxKind::Hc]
            .into_iter()
            .flat_map(|kind| {
                ["same", "other"].map(|key| Endpoint {
                    kind,
                    key: key.into(),
                })
            })
            .collect();
        assert_eq!(endpoints.len(), 6);
        for endpoint in &endpoints {
            assert!(endpoints.contains(&endpoint.clone()));
        }
    }

    #[test]
    #[cfg_attr(windows, ignore = "its fixtures are Unix absolute paths")]
    fn endpoint_prefixes_select_the_host_and_preserve_herdr_keys() {
        for (value, kind, socket) in [
            ("", MuxKind::Herdr, Some("")),
            ("default", MuxKind::Herdr, Some("default")),
            ("/tmp/h.sock", MuxKind::Herdr, Some("/tmp/h.sock")),
            ("/tmp/rex:h.sock", MuxKind::Herdr, Some("/tmp/rex:h.sock")),
            ("rex:/tmp/r.sock", MuxKind::Rex, Some("/tmp/r.sock")),
            ("rex:tmp/r.sock", MuxKind::Rex, None),
            ("rex:", MuxKind::Rex, None),
            ("hc:/tmp/core.sock", MuxKind::Hc, Some("/tmp/core.sock")),
            ("hc:core-id", MuxKind::Hc, None),
            ("hc:", MuxKind::Hc, None),
            (
                "/tmp/hc:herdr.sock",
                MuxKind::Herdr,
                Some("/tmp/hc:herdr.sock"),
            ),
        ] {
            let endpoint = Endpoint::parse(value);
            assert_eq!(
                endpoint,
                Endpoint {
                    kind,
                    key: value.to_owned()
                }
            );
            assert_eq!(endpoint.unix_socket(), socket.map(Path::new), "{value:?}");
        }
    }
}
