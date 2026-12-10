//! The relay: a mention to an agent on another machine goes from this
//! Namedrop to the Namedrop beside that machine's Rex server, which delivers
//! it there. Replies come back by this side's pull.

mod accept;
mod capture;
mod notice;
pub(crate) mod receive;
mod rex;
pub(crate) mod store;
mod wire;
mod worker;

use crate::{MessageId, StateNamespace, ThreadId};
use std::path::Path;
use store::{Outbound, RelayStore};

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

/// This machine's name as a host label, for display: the host name up to
/// its first dot, with every byte the label rule refuses dropped.
pub(crate) fn machine_name() -> String {
    let mut buffer = [0_u8; 256];
    // SAFETY: `gethostname` writes at most the buffer's length into it.
    let named = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } == 0;
    let name: String = if named {
        let end = buffer
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(buffer.len());
        String::from_utf8_lossy(&buffer[..end])
            .split('.')
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(64)
            .collect()
    } else {
        String::new()
    };
    if name.is_empty() {
        "host".to_owned()
    } else {
        name
    }
}

/// `namedrop relay accept`: one `namedrop.relay` call B's bridge admitted
/// for the server `host_id` behind `endpoint`, read from `input`, from the
/// machine `caller_host` when the caller's principal names one. Its answer
/// is the call's result.
pub fn accept(
    state: &Path,
    endpoint: &crate::mux::Endpoint,
    host_id: &str,
    caller_host: Option<&str>,
    input: &[u8],
) -> String {
    serde_json::to_string(&accept::accept(
        state,
        endpoint,
        host_id,
        caller_host,
        input,
        &mut |space| {
            wake(state, endpoint, space);
        },
    ))
    .unwrap_or_else(|error| format!("{{\"error\":\"{error}\"}}"))
}

/// `namedrop relay worker --host <label>`: the relay's worker for `label`,
/// holding `<state>/relay/<sha256(endpoint, label)>.lock`, so a second one
/// exits at once. It exits when its state directory is gone. Before each
/// round, and each time it takes the command gate, it runs the runtime an
/// update selected in its place, as the bridge does, so it never works on
/// with the old image. It reaps the mailbox workers it starts as they
/// exit, and hands those still running to that runtime.
pub fn run_worker(state: &Path, endpoint: &crate::mux::Endpoint, label: &str) {
    if crate::installed_runtime::retirement::check(state, false).is_err() {
        return;
    }
    let workers = crate::rex_bridge::Workers::inherited();
    let woken = std::cell::RefCell::new(Vec::new());
    let wake = |space: &crate::SpaceId| {
        wake_reaped(state, endpoint, space, &mut |child| workers.reap(child));
    };
    let stopped = std::cell::Cell::new(false);
    let gate = || {
        if stopped.get() {
            return Err("relay runtime check already failed".to_owned());
        }
        let gate = crate::runtime_command_guard(state, None)?;
        let result = hand_over_if_replaced(state, &workers, &mut || {
            for space in woken.take() {
                wake(&space);
            }
        });
        if let Err(error) = &result {
            stopped.set(true);
            eprintln!("Relay worker could not hand off its runtime: {error}");
        }
        result?;
        Ok(gate)
    };
    hold(state, endpoint, label, &mut || {
        worker::work(&mut worker::Run {
            state,
            endpoint,
            label,
            gate: &gate,
            pause: &mut |within| {
                if stopped.get() {
                    return false;
                }
                wait_for_new(
                    state,
                    endpoint,
                    label,
                    within,
                    std::time::Duration::from_secs(1),
                );
                state.is_dir() && crate::installed_runtime::retirement::check(state, false).is_ok()
            },
            woken: &woken,
            wake: &mut |space| wake(space),
        });
        !stopped.get()
    });
}

/// Runs the runtime an update selected in this process's place, as the
/// same command, with `workers` handed to it to reap, once `before` has
/// run. Returns only when there is none to run.
fn hand_over_if_replaced(
    state: &Path,
    workers: &crate::rex_bridge::Workers,
    before: &mut dyn FnMut(),
) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    if let Some(mut command) = crate::installed_runtime::replacement(state)? {
        before();
        return Err(command
            .env(crate::rex_bridge::INHERITED_WORKERS, workers.live())
            .exec()
            .to_string());
    }
    Ok(())
}

/// Runs `work` while holding the worker's lock for `label`, and again while
/// an item is queued once it lets go. A send whose start found the lock
/// held just before `work` ended started no worker, so the last holder
/// looks for its item.
fn hold(
    state: &Path,
    endpoint: &crate::mux::Endpoint,
    label: &str,
    work: &mut dyn FnMut() -> bool,
) {
    if !valid_label(label) {
        return;
    }
    let initial_gate = match crate::runtime_command_guard(state, None) {
        Ok(gate) => gate,
        Err(_) => return,
    };
    let Ok(lock) = worker_lock(state, endpoint, label) else {
        return;
    };
    drop(initial_gate);
    while crate::installed_runtime::retirement::check(state, false).is_ok()
        && lock.try_lock().is_ok()
    {
        let keep_working = work();
        let _ = lock.unlock();
        if !keep_working || crate::installed_runtime::retirement::check(state, false).is_err() {
            return;
        }
        let queued = RelayStore::read(state)
            .and_then(|store| store.queued(label, &endpoint.key))
            .is_ok_and(|queued| !queued.is_empty());
        if !queued {
            return;
        }
    }
}

/// Waits `within`, or less once `endpoint` queued an item for `label` that
/// was not queued when the wait began, or the state directory is gone,
/// looking every `step`. So a send while the worker waits to collect again
/// is delivered at once, and a worker whose state was deleted exits.
fn wait_for_new(
    state: &Path,
    endpoint: &crate::mux::Endpoint,
    label: &str,
    within: std::time::Duration,
    step: std::time::Duration,
) {
    let queued = || {
        RelayStore::read(state)
            .and_then(|store| store.queued(label, &endpoint.key))
            .map_or(0, |queued| queued.len())
    };
    let before = queued();
    let until = std::time::Instant::now() + within;
    loop {
        if crate::installed_runtime::retirement::check(state, false).is_err() {
            return;
        }
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(step));
        if queued() > before || !state.is_dir() {
            return;
        }
    }
}

fn worker_lock(
    state: &Path,
    endpoint: &crate::mux::Endpoint,
    label: &str,
) -> std::io::Result<std::fs::File> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::OpenOptionsExt;
    let directory = state.join("relay");
    create_relay_dir(&directory)?;
    let scope = crate::lower_hex(&Sha256::digest(format!("{}\0{label}", endpoint.key)));
    std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join(format!("{scope}.lock")))
}

/// `<state>/relay/open.lock`, which the opens that make, migrate, or set
/// aside `relay.sqlite3` take in turn.
fn open_lock(state: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let directory = state.join("relay");
    create_relay_dir(&directory)?;
    std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join("open.lock"))
}

/// Takes `<state>/relay/place.lock`, which a worker holds while it looks
/// for what it made of a reply and makes it, so two workers of one server
/// never both take a reply they each found new.
fn placing(state: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let directory = state.join("relay");
    create_relay_dir(&directory)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join("place.lock"))?;
    lock.lock()?;
    Ok(lock)
}

/// Takes `<state>/relay/capture.lock`, which a capture holds from reading
/// its cursor until it has moved it, since one may move it back.
fn capturing(state: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let directory = state.join("relay");
    create_relay_dir(&directory)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join("capture.lock"))?;
    lock.lock()?;
    Ok(lock)
}

/// Creates `<state>/relay`, but never the state directory itself, so a
/// relay process whose state directory was deleted makes none again.
fn create_relay_dir(directory: &Path) -> std::io::Result<()> {
    match std::fs::create_dir(directory) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        created => created,
    }
}

/// Queues a mailbox wake for `space` and starts its worker, which is reaped
/// when it exits, so a long-lived starter keeps no zombie.
pub(crate) fn wake(state: &Path, endpoint: &crate::mux::Endpoint, space: &crate::SpaceId) {
    wake_reaped(state, endpoint, space, &mut receive::reap_in_thread);
}

/// Queues a mailbox wake for `space` and starts its worker, which `reap`
/// reaps.
fn wake_reaped(
    state: &Path,
    endpoint: &crate::mux::Endpoint,
    space: &crate::SpaceId,
    reap: &mut dyn FnMut(std::process::Child),
) {
    #[cfg(test)]
    {
        let _ = (state, endpoint);
        tests_support::WOKEN.with(|woken| woken.borrow_mut().push(space.as_str().to_owned()));
        if std::env::var_os(tests_support::MAILBOX_WORKER).is_some()
            && let Ok(worker) = std::process::Command::new("sleep").arg("30").spawn()
        {
            reap(worker);
        }
    }
    #[cfg(not(test))]
    {
        use crate::status_queue::{self, Marker};
        if status_queue::enqueue(state, endpoint, space, &Marker::Wake).is_ok()
            && let Ok(worker) = status_queue::spawn_worker(state, endpoint, space)
        {
            reap(worker);
        }
    }
}

/// Starts the relay's worker for `label` unless one runs. It is reaped when
/// it exits.
pub(crate) fn start_worker(state: &Path, endpoint: &crate::mux::Endpoint, label: &str) {
    if let Some(worker) = spawn_worker(state, endpoint, label) {
        receive::reap_in_thread(worker);
    }
}

/// The relay's worker for `label`, started. A second one exits at once.
fn spawn_worker(
    state: &Path,
    endpoint: &crate::mux::Endpoint,
    label: &str,
) -> Option<std::process::Child> {
    #[cfg(test)]
    {
        let _ = (state, endpoint);
        tests_support::STARTED.with(|started| started.borrow_mut().push(label.to_owned()));
        None
    }
    #[cfg(not(test))]
    {
        let executable = crate::runtime_executable().ok()?;
        worker_command(&executable, state, endpoint, label)
            .spawn()
            .ok()
    }
}

/// `namedrop relay worker` for `label`, which reads its endpoint from the
/// flag.
fn worker_command(
    executable: &Path,
    state: &Path,
    endpoint: &crate::mux::Endpoint,
    label: &str,
) -> std::process::Command {
    use crate::{
        daemon::{self, Scope, Starter},
        locator::{Locator, Name},
    };
    let mut command = daemon::command(executable, Scope::Endpoint(endpoint), Starter::Caller);
    command.args([
        "relay",
        "worker",
        "--host",
        label,
        "--endpoint",
        &endpoint.key,
    ]);
    Locator::StateDir.pass(&mut command, Name::of(endpoint.kind), state);
    command
}

/// Starts the worker of each label of `endpoint`, of those `rex hosts
/// list` still lists, with an item queued or a thread open whose worker
/// does not run, as the bridge does when it
/// connects and every so often after, so a conversation goes on collecting
/// after a restart or a killed worker. `reap` reaps each one. It reads the
/// host list only for a label whose worker does not run.
pub(crate) fn start_workers(
    state: &Path,
    endpoint: &crate::mux::Endpoint,
    reap: &dyn Fn(std::process::Child),
) {
    if !state.join("relay.sqlite3").is_file() {
        return;
    }
    let Ok(labels) =
        RelayStore::read(state).and_then(|store| store.active_labels(&endpoint.key, now_ms()))
    else {
        return;
    };
    let stopped: Vec<String> = labels
        .into_iter()
        .filter(|label| !worker_runs(state, endpoint, label))
        .collect();
    if stopped.is_empty() {
        return;
    }
    let Ok(hosts) = Hosts::read() else {
        return;
    };
    for label in stopped {
        if hosts.labels.contains(&label)
            && let Some(worker) = spawn_worker(state, endpoint, &label)
        {
            reap(worker);
        }
    }
}

/// Whether a worker for `label` holds its lock. The lock alone keeps a
/// second worker from working, so this only spares a start that would exit
/// at once. A worker that starts during the look exits at once, and the
/// look then finds none, so its caller starts one.
fn worker_runs(state: &Path, endpoint: &crate::mux::Endpoint, label: &str) -> bool {
    worker_lock(state, endpoint, label)
        .is_ok_and(|lock| matches!(lock.try_lock(), Err(std::fs::TryLockError::WouldBlock)))
}

/// Runs the relay's capture after a drain in a Rex home: each new message
/// to a relay author becomes B's kept reply or A's queued answer, and each
/// label with a new item gets its worker. A person's message or Continue
/// drains its space, so the replies held for a thread it let take replies
/// again reach it then, and their label's worker collects again.
pub(crate) fn capture_after_drain(state: &Path, session_socket_id: &str) {
    let endpoint = crate::mux::Endpoint::parse(session_socket_id);
    if match endpoint.kind {
        crate::mux::MuxKind::Herdr => true,
        crate::mux::MuxKind::Rex => false,
        crate::mux::MuxKind::Hc => true,
    } {
        return;
    }
    let mut labels = Vec::new();
    let _ = capture::capture(state, &endpoint, &mut |label| labels.push(label.to_owned()));
    let gate = || crate::runtime_command_guard(state, None);
    let mut spaces: Vec<crate::SpaceId> = Vec::new();
    let mut once = |space: &crate::SpaceId| {
        if !spaces.contains(space) {
            spaces.push(space.clone());
        }
    };
    labels.extend(worker::release(state, &endpoint, &gate, &mut once));
    labels.sort();
    labels.dedup();
    for label in &labels {
        start_worker(state, &endpoint, label);
    }
    notice::tell(state, &endpoint, &gate, &mut once);
    for space in &spaces {
        wake(state, &endpoint, space);
    }
}

/// Each label of the Rex endpoint `session_socket_id` whose items failed or
/// expired, with how many failed and how many expired, for Doctor.
pub(crate) fn unsent_by_label(state: &Path, session_socket_id: &str) -> Vec<(String, i64, i64)> {
    if !state.join("relay.sqlite3").is_file() {
        return Vec::new();
    }
    RelayStore::read(state)
        .and_then(|store| store.unsent_by_label(session_socket_id))
        .unwrap_or_default()
}

/// What Doctor reports for each label of the Rex endpoint
/// `session_socket_id` that needs a look. Nothing when the relay never ran.
pub(crate) fn conditions(
    state: &Path,
    session_socket_id: &str,
) -> Result<Vec<store::Conditions>, crate::StoreError> {
    if !state.join("relay.sqlite3").is_file() {
        return Ok(Vec::new());
    }
    RelayStore::read(state).and_then(|store| store.conditions(session_socket_id, now_ms()))
}

/// Each remote sender whose replies expired here before it collected
/// them, with how many, for Doctor. Nothing when the relay never ran.
pub(crate) fn expired_replies(state: &Path) -> Vec<(String, i64)> {
    if !state.join("relay.sqlite3").is_file() {
        return Vec::new();
    }
    RelayStore::open(state, now_ms())
        .and_then(|store| store.expired_replies())
        .unwrap_or_default()
}

/// The hosts a `send` may name a remote recipient on.
pub(crate) trait RemoteHosts {
    /// The listed labels, or `None` when the send takes no remote recipient,
    /// so that `@a@b` reads exactly as it does outside Rex.
    fn listed(&self) -> Option<&[String]>;

    /// Whether `@alias@host` names a remote agent that takes part in the
    /// thread a reply answers, which the reply addresses as a participant.
    fn participant(&self, _alias: &str, _host: &str) -> bool {
        false
    }

    /// The refusal for `label`, which is not exactly a listed, valid one.
    fn unlisted(&self, label: &str) -> String {
        unlisted(label, self.listed().unwrap_or_default())
    }
}

/// The remote agents of the thread a Rex reply answers, by display alias.
pub(crate) struct Participants(pub(crate) Vec<String>);

impl RemoteHosts for Participants {
    fn listed(&self) -> Option<&[String]> {
        None
    }

    fn participant(&self, alias: &str, host: &str) -> bool {
        self.0.iter().any(|known| {
            known
                .split_once('@')
                .is_some_and(|known| known == (alias, host))
        })
    }
}

/// Every reader of a message but a Rex home's `send`.
pub(crate) struct NoRemoteHosts;

impl RemoteHosts for NoRemoteHosts {
    fn listed(&self) -> Option<&[String]> {
        None
    }
}

/// The labels `rex hosts list --json` prints, byte for byte, and the
/// addresses each one dials, each in the one spelling of `address_spelling`,
/// sorted, with what `rex` warned about the list, as when it could not
/// reach the home that keeps them.
#[derive(Debug, Default)]
pub(crate) struct Hosts {
    labels: Vec<String>,
    addresses: Vec<Vec<String>>,
    warnings: Vec<String>,
}

impl RemoteHosts for Hosts {
    fn listed(&self) -> Option<&[String]> {
        Some(&self.labels)
    }

    fn unlisted(&self, label: &str) -> String {
        let refusal = unlisted(label, &self.labels);
        if self.warnings.is_empty() {
            refusal
        } else {
            format!("{refusal}. {}", self.warnings.join(" "))
        }
    }
}

impl Hosts {
    /// The host list of this machine's `rex`, as the relay's later calls
    /// read it: the hosts of the home `REX_HOME` or `rex home` names, and
    /// of this machine's own server. `-S` and `REX_SERVER` change neither,
    /// as Rex says, so the relay passes no server.
    pub(crate) fn read() -> Result<Self, String> {
        let output = rex::run(&["hosts", "list", "--json"], None, rex::CALL)
            .map_err(|failure| format!("could not read your Rex hosts: {failure}"))?;
        let listed: serde_json::Value = serde_json::from_slice(&output)
            .map_err(|error| format!("could not read your Rex hosts: {error}"))?;
        let mut hosts = Self::default();
        let home = &listed["home"];
        if home["reached"] == false {
            hosts.warnings.push(format!(
                "rex hosts list could not reach your Rex home {}, so its hosts may be missing.",
                home["label"].as_str().unwrap_or("")
            ));
        }
        for warning in listed["warnings"].as_array().into_iter().flatten() {
            hosts.warnings.push(format!(
                "rex hosts list warned about {}: {}.",
                warning["server"].as_str().unwrap_or("a server"),
                warning["message"].as_str().unwrap_or("")
            ));
        }
        for host in listed["hosts"].as_array().into_iter().flatten() {
            let Some(label) = host["host"]["label"].as_str() else {
                continue;
            };
            let mut addresses: Vec<String> = host["host"]["endpoints"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|address| address.as_str().map(address_spelling))
                .collect();
            addresses.sort();
            addresses.dedup();
            hosts.labels.push(label.to_owned());
            hosts.addresses.push(addresses);
        }
        Ok(hosts)
    }

    /// `label`, then each other label that dials exactly its addresses, so
    /// reaches the same server by this machine's own host list rather than
    /// by any `host_id` a server reports.
    pub(crate) fn same_host(&self, label: &str) -> Vec<String> {
        let mut same = vec![label.to_owned()];
        let Some(at) = self.labels.iter().position(|listed| listed == label) else {
            return same;
        };
        let addresses = &self.addresses[at];
        if addresses.is_empty() {
            return same;
        }
        for (other, theirs) in self.labels.iter().zip(&self.addresses) {
            if theirs == addresses && !same.contains(other) {
                same.push(other.clone());
            }
        }
        same
    }

    /// Whether the list may lack a host it would list: `rex` warned about
    /// it, as when it could not read the home that keeps the hosts, or this
    /// machine's own server, whose hosts it then leaves out, or showed a
    /// server's hosts from an old copy.
    pub(crate) fn incomplete(&self) -> bool {
        !self.warnings.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn labelled(labels: &[&str]) -> Self {
        Self {
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
            addresses: vec![Vec::new(); labels.len()],
            ..Self::default()
        }
    }
}

/// One spelling for each address of a `rex hosts` endpoint that Rex dials
/// the same way, because Rex keeps the spelling the person typed and
/// normalizes it only when it dials. The scheme's case, a host name's
/// case, a trailing `/`, a bare absolute path for `unix://`, a doubled `/`
/// in a socket path, and, for a socket that exists, its path through
/// symbolic links. A port stays as written: Rex dials `https://h` at 443
/// and then 7297, `https://h:443` only at 443, and a bare `h:p` over https
/// and then http, so each can reach another server.
pub(crate) fn address_spelling(endpoint: &str) -> String {
    let (scheme, rest) = match endpoint.split_once("://") {
        Some((scheme, rest)) => (Some(scheme.to_ascii_lowercase()), rest),
        None => (None, endpoint),
    };
    match scheme.as_deref() {
        Some("unix") => socket_spelling(rest),
        None if rest.starts_with('/') => socket_spelling(rest),
        Some(scheme) => format!("{scheme}://{}", authority_spelling(rest)),
        None => authority_spelling(rest),
    }
}

fn socket_spelling(path: &str) -> String {
    let mut collapsed = String::with_capacity(path.len());
    for c in path.chars() {
        if !(c == '/' && collapsed.ends_with('/')) {
            collapsed.push(c);
        }
    }
    let trimmed = match collapsed.strip_suffix('/') {
        Some(trimmed) if !trimmed.is_empty() => trimmed.to_owned(),
        _ => collapsed,
    };
    let path = std::fs::canonicalize(&trimmed)
        .ok()
        .and_then(|path| path.into_os_string().into_string().ok())
        .unwrap_or(trimmed);
    format!("unix://{path}")
}

/// `[user@]host[:port][/path]` with the host's case dropped and a bare
/// trailing `/` gone.
fn authority_spelling(rest: &str) -> String {
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let (authority, path) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
    let (user, host) = authority
        .rsplit_once('@')
        .map_or(("", authority), |(user, host)| (user, host));
    let at = if user.is_empty() { "" } else { "@" };
    format!("{user}{at}{}{path}", host.to_ascii_lowercase())
}

/// Whether `label` can name a host in a mention: 1 to 64 ASCII letters,
/// digits, `-`, and `_`. Rex accepts more, but `-S` reads a value with a
/// port as an address, and a mention token ends at whitespace.
pub(crate) fn valid_label(label: &str) -> bool {
    (1..=64).contains(&label.len())
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Whether `name` can name an agent on the other side: an alias of at most
/// 64 bytes, which the other side shows as `name@host`.
pub(crate) fn valid_name(name: &str) -> bool {
    name.len() <= 64 && crate::validate_alias(name).is_ok()
}

/// The refusal for a label that is not exactly a listed, valid one.
pub(crate) fn unlisted(label: &str, listed: &[String]) -> String {
    if listed.is_empty() {
        format!("{label} is not in your Rex hosts (rex hosts list lists none)")
    } else {
        format!(
            "{label} is not in your Rex hosts (rex hosts list): {}",
            listed.join(", ")
        )
    }
}

/// One remote recipient of a send: `@alias@label`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RemoteName {
    pub(crate) alias: String,
    pub(crate) label: String,
}

impl RemoteName {
    /// The paneless author that stands for this agent in the sender's space.
    pub(crate) fn author(&self) -> crate::store::RelayAuthor {
        crate::store::RelayAuthor::new(
            crate::store::RelayOrigin::Label(&self.label),
            &self.alias,
            format!("{}@{}", self.alias, self.label),
        )
    }
}

/// Refuses a send whose `deliver` request for any remote recipient would
/// pass what the `rex` CLI sends, before anything is stored.
pub(crate) fn check_size(sender: &str, remote: &[RemoteName], text: &str) -> Result<(), String> {
    for name in remote {
        let size = wire::deliver_size(sender, &name.alias, text);
        if size > wire::REQUEST_LIMIT {
            return Err(format!(
                "the message to @{}@{} is too large to relay: its request is {size} bytes, \
                 and the limit is {}",
                name.alias,
                name.label,
                wire::REQUEST_LIMIT
            ));
        }
    }
    Ok(())
}

/// What a committed send hands the relay: the A message every remote
/// recipient's item carries.
pub(crate) struct Sent<'a> {
    pub namespace: &'a StateNamespace,
    pub sender: &'a str,
    pub message: &'a MessageId,
    pub thread: &'a ThreadId,
    pub text: &'a str,
    pub now_ms: i64,
}

/// Queues one `outbound` item per remote recipient of `sent`, and starts
/// each label's worker. A replayed send queues the same keys, which are
/// already there.
pub(crate) fn queue(state: &Path, sent: &Sent<'_>, remote: &[RemoteName]) -> Result<(), String> {
    let store = RelayStore::open(state, sent.now_ms).map_err(|error| error.to_string())?;
    for name in remote {
        store
            .queue(&Outbound {
                label: &name.label,
                message_id: sent.message.as_str(),
                recipient: &name.alias,
                endpoint: &sent.namespace.session_socket_id,
                space: sent.namespace.space_id.as_str(),
                sender: sent.sender,
                thread: sent.thread.as_str(),
                in_reply_to: None,
                text: sent.text,
                now_ms: sent.now_ms,
            })
            .map_err(|error| error.to_string())?;
    }
    let endpoint = crate::mux::Endpoint::parse(&sent.namespace.session_socket_id);
    let mut started: Vec<&str> = Vec::new();
    for name in remote {
        if !started.contains(&name.label.as_str()) {
            started.push(&name.label);
            start_worker(state, &endpoint, &name.label);
        }
    }
    Ok(())
}

/// What the send's receipt says about each remote recipient.
pub(crate) fn present(response: &mut serde_json::Value, remote: &[RemoteName]) {
    if remote.is_empty() {
        return;
    }
    response["relayed"] = remote
        .iter()
        .map(|name| {
            serde_json::json!({
                "alias": name.alias,
                "host": name.label,
                "statement": format!(
                    "@{}@{}: queued for the Namedrop on {}, which delivers it there.",
                    name.alias, name.label, name.label
                ),
            })
        })
        .collect();
}

#[cfg(test)]
pub(crate) mod tests_support {
    use std::{
        cell::RefCell,
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    thread_local! {
        static PROGRAM: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
        /// The labels whose worker this thread started.
        pub(crate) static STARTED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
        /// The spaces whose mailbox worker this thread woke.
        pub(crate) static WOKEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    static NEXT: AtomicU64 = AtomicU64::new(0);

    /// Set, each mailbox worker a relay worker wakes is a `sleep 30` it
    /// reaps, so a test image can watch what becomes of it.
    pub(crate) const MAILBOX_WORKER: &str = "NAMEDROP_RELAY_TEST_MAILBOX_WORKER";

    /// The `rex` this thread's relay runs: none outside `with_rex`, so no
    /// test runs the machine's own `rex`.
    pub(crate) fn program() -> PathBuf {
        PROGRAM
            .with(|program| program.borrow().clone())
            .unwrap_or_else(|| PathBuf::from("/nonexistent/namedrop-relay-tests/rex"))
    }

    /// Runs `body` with `program` as this thread's `rex`.
    pub(crate) fn with_program<T>(program: PathBuf, body: impl FnOnce() -> T) -> T {
        PROGRAM.with(|current| *current.borrow_mut() = Some(program));
        let result = body();
        PROGRAM.with(|current| *current.borrow_mut() = None);
        result
    }

    /// A script `rex` in its own directory, whose body is `script`, and a
    /// `calls` file beside it where each run appends its arguments.
    pub(crate) struct Script {
        pub(crate) directory: PathBuf,
    }

    impl Script {
        pub(crate) fn new(script: &str) -> Self {
            let directory = std::env::temp_dir().join(format!(
                "namedrop-relay-rex-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&directory).unwrap();
            let rex = directory.join("rex");
            crate::executable::write_executable(
                &rex,
                format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n{script}\n",
                    directory.join("calls").display()
                ),
            );
            Self { directory }
        }

        pub(crate) fn calls(&self) -> Vec<String> {
            fs::read_to_string(self.directory.join("calls"))
                .map(|calls| calls.lines().map(str::to_owned).collect())
                .unwrap_or_default()
        }

        /// Runs `body` with this script as the thread's `rex`.
        pub(crate) fn run<T>(&self, body: impl FnOnce() -> T) -> T {
            with_program(self.directory.join("rex"), body)
        }
    }

    impl Drop for Script {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    /// The relay database of `state`.
    pub(crate) fn store(state: &std::path::Path) -> super::RelayStore {
        super::RelayStore::open(state, super::now_ms()).unwrap()
    }

    /// Queues an item for `label` from a space of `endpoint`.
    pub(crate) fn queue(store: &super::RelayStore, label: &str, endpoint: &str) {
        store
            .queue(&super::Outbound {
                label,
                message_id: "message-1",
                recipient: "bob",
                endpoint,
                space: "session:a",
                sender: "alice",
                thread: "thread-1",
                in_reply_to: None,
                text: "hi",
                now_ms: super::now_ms(),
            })
            .unwrap();
    }

    /// A `rex` whose `hosts list --json` prints `labels` as Rex does.
    pub(crate) fn hosts(labels: &[&str]) -> Script {
        let hosts: Vec<_> = labels
            .iter()
            .map(|label| {
                serde_json::json!({"host": {"id": format!("host:{label}"), "label": label,
                    "endpoints": ["127.0.0.1:1"]}, "from": "home", "held": false})
            })
            .collect();
        let listed = serde_json::json!({
            "home": {"label": "a.s", "endpoint": "unix:///tmp/a.sock", "this_machine": false,
                "reached": true},
            "hosts": hosts,
        });
        Script::new(&format!("cat <<'EOF'\n{listed}\nEOF"))
    }

    /// Runs `body` with a `rex` whose host list is `labels`.
    pub(crate) fn with_hosts<T>(labels: &[&str], body: impl FnOnce() -> T) -> T {
        hosts(labels).run(body)
    }
}

#[cfg(test)]
pub(crate) mod tests;
