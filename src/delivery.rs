mod confirmation;

use crate::lifecycle::PaneLabel;
use crate::mux::{AgentState, Badge, Effect, Gone, InputOutcome, MuxError, PaneId, Retry};
use crate::store::LostSettle;
use crate::{
    ActorKind, Clock, DeliveryAttemptId, DeliveryState, DiscoveredPane, DispatchCandidate,
    IdGenerator, InflightDeliveryAttempt, IntegrationToolInvocation, LeaseDraft, LifecycleRuntime,
    MutationAttribution, StateNamespace, StateStore, StateTransaction, StoreError,
    collaboration_executable, discover_worktree, store::WakeReadiness, tool_environment,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const LEASE_DURATION_MS: u64 = 30_000;
const ACKNOWLEDGEMENT_GRACE_MS: u64 = 30_000;
const QUEUED_HOLD_AFTER_MS: u64 = 24 * 60 * 60 * 1_000;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DrainReport {
    pub terminal_waiting: Vec<crate::PaneAddressId>,
    pub terminal_running: Vec<DeliveryAttemptId>,
    #[serde(skip_deserializing)]
    pub delivery_notice: &'static str,
    pub submitted: Vec<DeliveryAttemptId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pane_lock_deferred: Vec<crate::PaneAddressId>,
    pub requeued: Vec<DeliveryAttemptId>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retry_without_event: bool,
    pub failed: Vec<DeliveryAttemptId>,
    pub settled: Vec<DeliveryAttemptId>,
    pub held: Vec<DeliveryAttemptId>,
    pub expired: Vec<crate::DeliveryId>,
    pub pending_grace: Vec<GraceDeadline>,
    /// The earliest time a coordination check-in held for a quiet worker
    /// becomes due. The drain runs again then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_in_due_ms: Option<u64>,
    /// Mailboxes whose next message waits on a draft the person hasn't sent in
    /// their agent's prompt box. The mailbox worker reads those boxes again
    /// until they empty, since Herdr sends no event when a box changes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub draft_held: Vec<DraftHold>,
}

/// A mailbox held by the draft in its pane's prompt box.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DraftHold {
    pub address_id: crate::PaneAddressId,
    pub pane_id: String,
    pub agent: crate::AgentRuntime,
    /// The agent session in the pane, whose sent mention Claude Code may put
    /// back into the box. `None` once the clear key left that text there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// An idle submitted or acknowledged attempt still inside the acknowledgement
/// grace, a settled one whose turn's Stop may still decide its answer, or one
/// whose address lost its pane less than `UNBOUND_GRACE_MS` ago. The drain
/// observes it again at `due_at_ms`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GraceDeadline {
    pub attempt_id: DeliveryAttemptId,
    pub due_at_ms: u64,
}

impl Default for DrainReport {
    fn default() -> Self {
        Self {
            terminal_waiting: Vec::new(),
            terminal_running: Vec::new(),
            delivery_notice: "Best-effort after a Settled Observation; agent prompt hooks confirm receipt and one terminal disposition is required.",
            submitted: Vec::new(),
            pane_lock_deferred: Vec::new(),
            requeued: Vec::new(),
            retry_without_event: false,
            failed: Vec::new(),
            settled: Vec::new(),
            held: Vec::new(),
            expired: Vec::new(),
            pending_grace: Vec::new(),
            check_in_due_ms: None,
            draft_held: Vec::new(),
        }
    }
}

impl DrainReport {
    pub fn awaits_retry(&self) -> bool {
        !self.pane_lock_deferred.is_empty() || !self.requeued.is_empty() || self.awaits_terminal()
    }

    pub fn needs_mailbox_worker(&self) -> bool {
        !self.pane_lock_deferred.is_empty()
            || self.retry_without_event
            || self.awaits_terminal()
            || self.next_due_ms().is_some()
            || !self.draft_held.is_empty()
    }

    pub fn awaits_terminal(&self) -> bool {
        !self.terminal_waiting.is_empty() || !self.terminal_running.is_empty()
    }

    /// When the drain must run again with no other event: the end of an
    /// acknowledgement grace or of a held check-in.
    pub fn next_due_ms(&self) -> Option<u64> {
        self.pending_grace
            .iter()
            .map(|deadline| deadline.due_at_ms)
            .chain(self.check_in_due_ms)
            .min()
    }

    /// Whether a queued message may be dispatched now. A held check-in keeps
    /// its deadline so the drain comes back for it.
    fn dispatchable(&mut self, readiness: WakeReadiness) -> bool {
        if let WakeReadiness::QuietUntil(due) = readiness {
            self.check_in_due_ms = Some(self.check_in_due_ms.map_or(due, |at| at.min(due)));
        }
        readiness == WakeReadiness::Ready
    }
}

/// Read drain reports from a bare report or an operation receipt. A report with
/// no workspace key belongs to the current space; forwarded reports retain the
/// workspace key used to find their saved copy.
pub fn drain_reports(result: &Value) -> impl Iterator<Item = (Option<&str>, DrainReport)> {
    std::iter::once((None, result))
        .chain(result.get("delivery").map(|value| (None, value)))
        .chain(
            result
                .get("drains")
                .and_then(Value::as_object)
                .into_iter()
                .flat_map(|drains| {
                    drains
                        .iter()
                        .map(|(workspace, value)| (Some(workspace.as_str()), value))
                }),
        )
        .filter_map(|(workspace, value)| {
            serde_json::from_value(value.get("drain").unwrap_or(value).clone())
                .ok()
                .map(|report| (workspace, report))
        })
}

/// The spaces one mailbox wake should drain: this one first, then every other
/// space of the Herdr session holding a queued forwarded copy, and every space
/// whose open coordination has an assignee here, so a worker going idle
/// reaches its lead's nudge. State that cannot be read still wakes this space.
pub fn spaces_to_wake(
    state_directory: &std::path::Path,
    session_socket_id: &str,
    here: &str,
) -> Vec<String> {
    let others = StateStore::open_read_only(state_directory)
        .ok()
        .flatten()
        .and_then(|mut store| {
            store
                .transaction(|transaction| {
                    let mut spaces = transaction.spaces_awaiting_dispatch(session_socket_id)?;
                    spaces.extend(transaction.reminder_spaces(session_socket_id)?);
                    spaces.extend(transaction.coordination_homes_seated_in(
                        session_socket_id,
                        &crate::SpaceId::new(here),
                    )?);
                    Ok(spaces)
                })
                .ok()
        })
        .unwrap_or_default();
    let mut spaces = vec![here.to_owned()];
    for space in others {
        if !spaces.iter().any(|known| known == space.as_str()) {
            spaces.push(space.as_str().to_owned());
        }
    }
    spaces
}

/// Whether mail queued in `space` waits for the Agent Session `session`.
pub fn mail_waits_for_session(
    state: &std::path::Path,
    socket: &str,
    space: &str,
    session: &str,
) -> bool {
    let namespace = StateNamespace::for_space(socket, space);
    StateStore::open_read_only(state)
        .ok()
        .flatten()
        .and_then(|mut store| {
            store
                .transaction(|transaction| {
                    let queued = transaction.queued_mailbox_addresses(&namespace)?;
                    Ok(transaction
                        .list_pane_addresses(&namespace)?
                        .into_iter()
                        .any(|address| {
                            queued.contains(&address.id)
                                && address
                                    .agent_session_id
                                    .is_some_and(|id| id.as_str() == session)
                        }))
                })
                .ok()
        })
        .unwrap_or(false)
}

pub fn drain_receipt<M, C, I>(runtime: &LifecycleRuntime<'_, M, C, I>) -> Value
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    match drain_mailboxes(runtime) {
        Ok(report) => serde_json::to_value(report)
            .expect("DrainReport contains only JSON-serializable values"),
        Err(error) => json!({
            "delivery_notice": DrainReport::default().delivery_notice,
            "error": error,
        }),
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DeliveryReconciliationReport {
    pub settled: Vec<DeliveryAttemptId>,
    pub held: Vec<DeliveryAttemptId>,
    pub pending_grace: Vec<GraceDeadline>,
}

pub(crate) fn reconcile_delivery_state(
    transaction: &mut StateTransaction<'_>,
    namespace: &StateNamespace,
    panes: &[DiscoveredPane],
    restart: bool,
    state_directory: &std::path::Path,
    attribution: &MutationAttribution,
) -> Result<DeliveryReconciliationReport, StoreError> {
    let mut report = DeliveryReconciliationReport::default();
    for attempt in transaction.inflight_delivery_attempts(namespace)? {
        let pane = panes.iter().find(|pane| pane.pane_id == attempt.pane_id);
        if let Some((terminal_id, started)) =
            transaction.terminal_execution(namespace, &attempt.attempt_id)?
        {
            if let Some((code, output)) =
                transaction.terminal_result(namespace, &attempt.attempt_id)?
            {
                transaction.finish_terminal_execution(
                    namespace,
                    &attempt.attempt_id,
                    code,
                    &output,
                    attribution,
                )?;
                report.settled.push(attempt.attempt_id);
                continue;
            }
            let same = attempt.binding_active
                && pane.is_some_and(|p| {
                    p.terminal_id == terminal_id
                        && p.agent.is_none()
                        && p.agent_session_id().is_none()
                });
            if !same
                || (started.is_none()
                    && attribution
                        .occurred_at_ms
                        .saturating_sub(attempt.created_at_ms)
                        >= ACKNOWLEDGEMENT_GRACE_MS)
            {
                transaction.transition_delivery_attempt(
                    namespace,
                    &attempt.attempt_id,
                    DeliveryState::Held,
                    attribution,
                )?;
                report.held.push(attempt.attempt_id);
            }
            // Shell status alone never means command completion. Only the
            // claimed runner can persist an exit status and settle this work.
            continue;
        }
        match observe_agent_attempt(&attempt, pane, restart, attribution.occurred_at_ms) {
            Observation::Hold => {
                if same_confirmation_session(&attempt, pane)
                    && attempt.state == DeliveryState::Submitted
                {
                    let reason = if crate::hook_runs::refused(
                        state_directory,
                        attempt.agent_session_id.as_str(),
                    ) {
                        crate::hook_runs::REFUSED_REASON
                    } else {
                        "The agent prompt hook has not confirmed this delivery pointer."
                    };
                    transaction.hold_unconfirmed_delivery(
                        namespace,
                        &attempt.attempt_id,
                        reason,
                        attribution,
                    )?;
                } else {
                    transaction.transition_delivery_attempt(
                        namespace,
                        &attempt.attempt_id,
                        DeliveryState::Held,
                        attribution,
                    )?;
                }
                report.held.push(attempt.attempt_id);
            }
            Observation::Settle => {
                transaction.settle_observed_attempt(namespace, &attempt.attempt_id, attribution)?;
                if pane.and_then(crate::integration::pane_agent_runtime)
                    == Some(crate::AgentRuntime::Codex)
                    && crate::hook_runs::refused(state_directory, attempt.agent_session_id.as_str())
                {
                    transaction.flag_failed_settle(
                        namespace,
                        &attempt.attempt_id,
                        LostSettle::FinalMessage,
                        crate::hook_runs::REFUSED_REASON,
                        attribution,
                    )?;
                }
                report.settled.push(attempt.attempt_id);
            }
            Observation::PendingGrace { due_at_ms } => report.pending_grace.push(GraceDeadline {
                attempt_id: attempt.attempt_id,
                due_at_ms,
            }),
            Observation::Unchanged => {}
        }
    }
    for session in panes.iter().filter_map(|pane| pane.agent_session_id()) {
        for attempt in crate::final_reply::open_claims(state_directory, namespace, session) {
            if let Some(due_at_ms) =
                transaction.judge_awaiting_stop(namespace, &attempt, attribution)?
            {
                report.pending_grace.push(GraceDeadline {
                    attempt_id: attempt,
                    due_at_ms,
                });
            }
        }
    }
    for (attempt_id, due_at_ms) in transaction.judge_unbound_attempts(namespace, attribution)? {
        report.pending_grace.push(GraceDeadline {
            attempt_id,
            due_at_ms,
        });
    }
    Ok(report)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Observation {
    Hold,
    Settle,
    PendingGrace { due_at_ms: u64 },
    Unchanged,
}

fn same_confirmation_session(
    attempt: &InflightDeliveryAttempt,
    pane: Option<&DiscoveredPane>,
) -> bool {
    attempt.binding_active
        && pane.and_then(|pane| pane.agent_session_id()) == Some(&attempt.agent_session_id)
}

fn observe_agent_attempt(
    attempt: &InflightDeliveryAttempt,
    pane: Option<&DiscoveredPane>,
    restart: bool,
    now_ms: u64,
) -> Observation {
    let same_session = same_confirmation_session(attempt, pane);
    let session_is_settled = pane.is_some_and(DiscoveredPane::accepts_prompt);
    let grace_due_at_ms = attempt
        .acknowledged_at_ms
        .unwrap_or(attempt.created_at_ms)
        .saturating_add(ACKNOWLEDGEMENT_GRACE_MS)
        .saturating_add(if attempt.state == DeliveryState::Submitted {
            confirmation::WINDOW_MS
        } else {
            0
        });
    let idle_past_grace = session_is_settled && now_ms >= grace_due_at_ms;
    let lease_expired = attempt
        .lease_expires_at_ms
        .is_none_or(|expires_at_ms| expires_at_ms <= now_ms);
    match attempt.state {
        _ if !same_session => Observation::Hold,
        DeliveryState::Dispatching if restart || lease_expired => Observation::Hold,
        DeliveryState::Submitted if now_ms >= grace_due_at_ms => Observation::Hold,
        DeliveryState::Acknowledged if idle_past_grace => Observation::Settle,
        DeliveryState::Submitted | DeliveryState::Acknowledged
            if now_ms < grace_due_at_ms
                && (session_is_settled || attempt.state == DeliveryState::Submitted) =>
        {
            Observation::PendingGrace {
                due_at_ms: grace_due_at_ms,
            }
        }
        _ => Observation::Unchanged,
    }
}

pub(crate) fn publish_status_metadata<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
    discovered: &crate::DiscoveredWorktree,
) -> Result<(), String>
where
    M: crate::mux::Mux,
{
    let served = crate::codex_app_server::served_codex_panes(runtime, &discovered.panes);
    publish_pane_status(runtime, discovered, served.as_ref())
}

fn publish_pane_status<M: crate::mux::Mux, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
    discovered: &crate::DiscoveredWorktree,
    served: Option<&crate::codex_app_server::ServedPanes>,
) -> Result<(), String> {
    let namespace = discovered.namespace(runtime.session_socket_id);
    let mut store = StateStore::open(runtime.state_directory).map_err(|error| error.to_string())?;
    let (waiting, attention, bindings, addresses) = store
        .transaction(|transaction| {
            let (waiting, _) = transaction.delivery_health(&namespace)?;
            Ok((
                waiting,
                transaction
                    .attention_items_needing_the_person(&namespace)?
                    .len() as u64,
                transaction.active_pane_bindings(&namespace)?,
                transaction.list_pane_addresses(&namespace)?,
            ))
        })
        .map_err(|error| error.to_string())?;
    let agy_modes = crate::agy_modes::modes(runtime.mux, &discovered.panes);
    for binding in bindings {
        if let Some(pane) = discovered
            .panes
            .iter()
            .find(|pane| pane.pane_id == binding.pane_id)
        {
            if let Some(address) = addresses
                .iter()
                .find(|address| !address.retired && address.id == binding.address_id)
            {
                let label = PaneLabel::for_pane(
                    pane,
                    served,
                    agy_modes
                        .get(pane.pane_id.as_str())
                        .copied()
                        .unwrap_or(crate::agy_modes::Mode::Local),
                );
                if label.replaces(&address.alias, pane.idle_state_label.as_deref()) {
                    crate::lifecycle::publish_pane_address_metadata(
                        runtime,
                        &binding.pane_id,
                        &address.alias,
                        label,
                    )?;
                }
            }
            runtime
                .mux
                .apply(&Effect::Badges {
                    pane: PaneId::new(&binding.pane_id),
                    badges: vec![Badge::Awaiting(waiting), Badge::Attention(attention)],
                })
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

/// Why a drain failed, in the words of what failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DrainError {
    /// The multiplexer says the space is gone: a closed Herdr workspace or
    /// Rex session. Draining it again cannot help.
    SpaceGone(String),
    Failed(String),
}

impl From<String> for DrainError {
    fn from(text: String) -> Self {
        Self::Failed(text)
    }
}

impl From<MuxError> for DrainError {
    fn from(error: MuxError) -> Self {
        match error {
            MuxError::Gone(Gone::Space, text) => Self::SpaceGone(text),
            error => Self::Failed(error.to_string()),
        }
    }
}

impl From<DrainError> for String {
    fn from(error: DrainError) -> Self {
        let (DrainError::SpaceGone(text) | DrainError::Failed(text)) = error;
        text
    }
}

pub fn drain_mailboxes<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Result<DrainReport, String>
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    drain_space_mailboxes(runtime).map_err(String::from)
}

/// `drain_mailboxes`, with an error that says when the space is gone.
pub fn drain_space_mailboxes<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Result<DrainReport, DrainError>
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    let drained = drain_mailboxes_here(runtime);
    crate::relay::capture_after_drain(runtime.state_directory, runtime.session_socket_id);
    drained
}

fn drain_mailboxes_here<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Result<DrainReport, DrainError>
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    #[cfg(test)]
    crate::work_counters::drain();
    let first_discovery = discover(runtime)?;
    let namespace = first_discovery.namespace(runtime.session_socket_id);
    let mut store = StateStore::open(runtime.state_directory).map_err(|error| error.to_string())?;
    let reconciliation_completed = store
        .transaction(|transaction| {
            let completed = transaction.reconciliation_completed(&namespace)?;
            if !completed {
                transaction.maintain_reminder_owners(&namespace, &first_discovery)?;
            }
            Ok(completed)
        })
        .map_err(|error| error.to_string())?;
    if !reconciliation_completed {
        return Ok(DrainReport::default());
    }
    let now = runtime.clock.now_unix_ms();
    // An interrupted helper has no exit result. Once its shell is available
    // again, retain the ambiguity instead of treating shell idleness as success.
    let inflight = store
        .transaction(|tx| tx.inflight_delivery_attempts(&namespace))
        .map_err(|e| e.to_string())?;
    for attempt in inflight {
        let terminal = store
            .transaction(|tx| tx.terminal_execution(&namespace, &attempt.attempt_id))
            .map_err(|e| e.to_string())?;
        if terminal.is_some_and(|(_, started)| started.is_some())
            && now.saturating_sub(attempt.created_at_ms) >= ACKNOWLEDGEMENT_GRACE_MS
            && store
                .transaction(|tx| tx.terminal_result(&namespace, &attempt.attempt_id))
                .map_err(|e| e.to_string())?
                .is_none()
            && crate::terminal::shell_is_available(runtime.mux, &attempt.pane_id)
        {
            store
                .transaction(|tx| {
                    tx.hold_delivery_attempt(
                        &namespace,
                        &attempt.attempt_id,
                        &MutationAttribution::new(ActorKind::Plugin, "namedrop-terminal", now),
                    )
                })
                .map_err(|e| e.to_string())?;
        }
    }
    let reconciled = store
        .transaction(|transaction| {
            let report = reconcile_delivery_state(
                transaction,
                &namespace,
                &first_discovery.panes,
                false,
                runtime.state_directory,
                &MutationAttribution::new(ActorKind::Plugin, "namedrop-dispatch", now),
            )?;
            transaction.maintain_reminder_owners(&namespace, &first_discovery)?;
            Ok(report)
        })
        .map_err(|error| error.to_string())?;
    let cutoff = now.saturating_sub(QUEUED_HOLD_AFTER_MS);
    let expired = store
        .transaction(|transaction| {
            transaction.hold_expired_queued_deliveries(
                &namespace,
                cutoff,
                &MutationAttribution::new(ActorKind::Plugin, "namedrop-dispatch", now),
            )
        })
        .map_err(|error| error.to_string())?;
    let remote_seats = store
        .transaction(|transaction| transaction.remote_seat_spaces(&namespace))
        .map_err(|error| error.to_string())?;
    let live = crate::spaces::LiveSpaces::load(runtime.mux, first_discovery.clone(), &remote_seats);
    let check_in_due_ms = store
        .transaction(|transaction| {
            transaction.complete_ready_result_sets(
                &namespace,
                &MutationAttribution::new(ActorKind::Plugin, "namedrop-dispatch", now),
            )?;
            transaction.reconcile_coordinations(
                &namespace,
                &live,
                &MutationAttribution::new(ActorKind::Plugin, "namedrop-coordination", now),
            )
        })
        .map_err(|error| error.to_string())?;
    // Start ready shells before an agent can spend a confirmation window
    // waiting for its hook. Keep address order within each group.
    let addresses = store
        .transaction(|tx| {
            let mut addresses = tx.queued_mailbox_addresses(&namespace)?;
            if addresses.len() > 1 {
                let terminals: std::collections::HashSet<_> = tx
                    .list_pane_addresses(&namespace)?
                    .into_iter()
                    .filter(|address| address.pane_type == crate::PaneType::Terminal)
                    .map(|address| address.id)
                    .collect();
                addresses.sort_by_key(|id| !terminals.contains(id));
            }
            Ok(addresses)
        })
        .map_err(|error| error.to_string())?;
    let mut report = DrainReport {
        settled: reconciled.settled,
        held: reconciled.held,
        expired,
        pending_grace: reconciled.pending_grace,
        check_in_due_ms,
        ..DrainReport::default()
    };

    // One process lookup per Codex pane serves both dispatch and metadata.
    // A terminal-only drain needs it only after dispatch.
    let served_codex = std::cell::LazyCell::new(|| {
        crate::codex_app_server::served_codex_panes(runtime, &first_discovery.panes)
    });
    for address_id in addresses {
        let first = store
            .transaction(|transaction| transaction.dispatch_candidate(&namespace, &address_id))
            .map_err(|error| error.to_string())?;
        let Some(first) = first else {
            continue;
        };
        let reach = candidate_reach(runtime, &first, &first_discovery);
        // A box that holds only a sent mention is cleared under the pane's
        // lock, once this candidate is confirmed.
        if !matches!(reach, Reach::Now | Reach::Waits(AgentWait::SentPrompt))
            || (first.pane_type == crate::PaneType::Terminal
                && !crate::terminal::shell_is_available(runtime.mux, &first.pane_id))
        {
            report.note_draft(&reach, &address_id, &first);
            continue;
        }

        let shared_server = first.pane_type == crate::PaneType::Agent
            && served_codex
                .as_ref()
                .is_some_and(|served| served.serves(&first.pane_id));
        runtime.clock.wait_ms(first.settled_delay_ms);
        let effects = match crate::pane_effects::PaneEffects::acquire(
            runtime.state_directory,
            runtime.session_socket_id,
            &first.pane_id,
        )
        .map_err(|error| error.with_alias(Some(&first.alias)))
        {
            Ok(effects) => Ok(effects),
            Err(crate::pane_effects::AcquireError::Fault(error)) => Err(error),
            Err(crate::pane_effects::AcquireError::Contended) => {
                report.pane_lock_deferred.push(address_id);
                continue;
            }
        };
        let second_discovery = discover(runtime)?;
        if second_discovery.workspace_id != namespace.space_id.as_str() {
            continue;
        }
        let second = store
            .transaction(|transaction| transaction.dispatch_candidate(&namespace, &address_id))
            .map_err(|error| error.to_string())?;
        let Some(second) = second else {
            continue;
        };
        if first != second {
            continue;
        }
        let reach = match (
            candidate_reach(runtime, &second, &second_discovery),
            &effects,
        ) {
            (Reach::Waits(AgentWait::SentPrompt), Ok(effects)) => clear_sent_prompt(
                runtime,
                effects,
                &second.pane_id,
                second.agent_session_id.as_str(),
            ),
            // The dispatch below reports why the pane's lock failed.
            (Reach::Waits(AgentWait::SentPrompt), Err(_)) => Reach::Now,
            (reach, _) => reach,
        };
        if reach != Reach::Now
            || (second.pane_type == crate::PaneType::Terminal
                && (first_discovery
                    .panes
                    .iter()
                    .find(|p| p.pane_id == first.pane_id)
                    .map(|p| &p.terminal_id)
                    != second_discovery
                        .panes
                        .iter()
                        .find(|p| p.pane_id == second.pane_id)
                        .map(|p| &p.terminal_id)
                    || !crate::terminal::shell_is_available(runtime.mux, &second.pane_id)))
        {
            report.note_draft(&reach, &address_id, &second);
            continue;
        }

        let now = runtime.clock.now_unix_ms();
        let attribution = MutationAttribution::new(ActorKind::Plugin, "namedrop-dispatch", now);
        let attempt_id = DeliveryAttemptId::new(runtime.ids.next_id("delivery-attempt"));
        let lease = LeaseDraft {
            attempt_id: attempt_id.clone(),
            binding_id: second.binding_id.clone(),
            agent_session_id: second.agent_session_id.clone(),
            retry_of_attempt_id: second.retry_of_attempt_id.clone(),
            owner: format!("dispatcher:{}", runtime.session_socket_id),
            acquired_at_ms: now,
            expires_at_ms: now.saturating_add(LEASE_DURATION_MS),
        };
        let effects = match effects {
            Ok(effects) => effects,
            Err(error) => {
                let summary = format!(
                    "Could not send to @{}. {error}. Check the state directory permissions and available file descriptors, then review the conversation and send it again, or ask the agent that sent it to send it again.",
                    second.alias,
                );
                let failed = store
                    .transaction(|transaction| {
                        if transaction
                            .dispatch_candidate(&namespace, &address_id)?
                            .as_ref()
                            != Some(&second)
                            || !report.dispatchable(
                                transaction.coordination_wake_message_readiness(
                                    &namespace,
                                    &second.message_id,
                                    &live.with_here(second_discovery.clone()),
                                    now,
                                )?,
                            )
                        {
                            return Ok(None);
                        }
                        let Some(leased) = transaction.lease_mailbox_head(
                            &namespace,
                            &address_id,
                            &lease,
                            &attribution,
                        )?
                        else {
                            return Ok(None);
                        };
                        transaction.transition_delivery_attempt(
                            &namespace,
                            &leased.attempt_id,
                            DeliveryState::Failed,
                            &attribution,
                        )?;
                        transaction.open_delivery_attempt_attention(
                            &namespace,
                            &leased.attempt_id,
                            &summary,
                            &attribution,
                        )?;
                        Ok(Some(leased.attempt_id))
                    })
                    .map_err(|error| error.to_string())?;
                report.failed.extend(failed);
                continue;
            }
        };
        let tool = IntegrationToolInvocation::new(
            collaboration_executable()?,
            tool_environment(
                runtime.state_directory,
                runtime.session_socket_id,
                &second_discovery.workspace_id,
                &second.pane_id,
            ),
        );
        let leased = store
            .transaction(|transaction| {
                if !report.dispatchable(transaction.coordination_wake_message_readiness(
                    &namespace,
                    &second.message_id,
                    &live.with_here(second_discovery.clone()),
                    now,
                )?) {
                    return Ok(None);
                }
                let leased = transaction.lease_mailbox_head(
                    &namespace,
                    &address_id,
                    &lease,
                    &attribution,
                )?;
                leased
                    .map(|leased| {
                        if second.pane_type == crate::PaneType::Terminal {
                            let pane = second_discovery
                                .panes
                                .iter()
                                .find(|p| p.pane_id == second.pane_id)
                                .expect("live candidate checked");
                            if transaction
                                .prepare_terminal_execution(
                                    &namespace,
                                    &leased.attempt_id,
                                    &pane.terminal_id,
                                    &attribution,
                                )?
                                .is_err()
                            {
                                return Ok((leased, None));
                            }
                            let command = crate::terminal::runner_command(
                                runtime,
                                &second_discovery.workspace_id,
                                &pane.pane_id,
                                &leased.attempt_id,
                            )
                            .map_err(StoreError::invalid_input)?;
                            return Ok((leased, Some(command)));
                        }
                        transaction
                            .delivery_envelope(&namespace, &leased.attempt_id, tool)
                            .and_then(|envelope| {
                                let pointer =
                                    transaction.delivery_pointer(&namespace, &leased.attempt_id)?;
                                crate::pointer::typed_prompt(&envelope, pointer.as_ref())
                                    .map(|prompt| (leased, Some(prompt)))
                                    .map_err(|error| {
                                        crate::StoreError::invalid_input(error.to_string())
                                    })
                            })
                    })
                    .transpose()
            })
            .map_err(|error| error.to_string())?;
        let Some((leased, prompt)) = leased else {
            continue;
        };
        let Some(prompt) = prompt else {
            report.failed.push(leased.attempt_id);
            continue;
        };
        let confirm_submission = second.pane_type == crate::PaneType::Agent
            && !crate::hook_runs::refused(
                runtime.state_directory,
                leased.agent_session_id.as_str(),
            )
            && !shared_server;
        let owner = crate::pane_effects::InputOwner::delivery(
            &namespace,
            &leased.attempt_id,
            &second.binding_id,
            &leased.agent_session_id,
        );
        let outcome = if second.pane_type == crate::PaneType::Terminal {
            effects.run_terminal(runtime.mux, &owner, &prompt)
        } else {
            let pane = second_discovery
                .panes
                .iter()
                .find(|p| p.pane_id == second.pane_id)
                .expect("live candidate checked");
            let expect = pane.agent.as_ref().expect("live candidate checked");
            let turn = EndedTurn::read(
                runtime.state_directory,
                runtime.session_socket_id,
                second.agent_session_id.as_str(),
            )
            .filter(|_| {
                crate::integration::pane_agent_runtime(pane)
                    == Some(crate::AgentRuntime::ClaudeCode)
            });
            effects.prompt(
                runtime.mux,
                &owner,
                crate::mux::PromptRequest {
                    expect,
                    text: &prompt,
                    between_turns: turn
                        .as_ref()
                        .map(|turn| turn as &dyn crate::mux::TurnRecord),
                },
            )
        };
        drop(effects);
        let attribution = MutationAttribution::new(
            ActorKind::Plugin,
            "namedrop-dispatch",
            runtime.clock.now_unix_ms(),
        );
        if second.pane_type == crate::PaneType::Terminal
            && outcome != InputOutcome::Delivered
            && !matches!(
                store
                    .transaction(|tx| tx.delivery_attempt_state(&namespace, &leased.attempt_id))
                    .map_err(|e| e.to_string())?,
                DeliveryState::Dispatching | DeliveryState::Submitted
            )
        {
            // A runner's durable claim/result outranks a late transport error.
            continue;
        }
        let outcome = if second.pane_type == crate::PaneType::Agent
            && outcome != InputOutcome::Delivered
            && store
                .transaction(|tx| tx.delivery_pointer(&namespace, &leased.attempt_id))
                .map_err(|error| error.to_string())?
                .is_some_and(|pointer| pointer.presented)
        {
            InputOutcome::Delivered
        } else {
            outcome
        };
        let transport_reason = match &outcome {
            InputOutcome::Ambiguous(reason) => Some(reason.clone()),
            _ => None,
        };
        let ambiguous = transport_reason.is_some();
        let outcome = if confirm_submission && ambiguous {
            InputOutcome::Delivered
        } else {
            outcome
        };
        match outcome {
            InputOutcome::Delivered => {
                store
                    .transaction(|transaction| {
                        if second.pane_type == crate::PaneType::Terminal {
                            if transaction.delivery_attempt_state(&namespace, &leased.attempt_id)?
                                == DeliveryState::Dispatching
                            {
                                transaction.transition_delivery_attempt(
                                    &namespace,
                                    &leased.attempt_id,
                                    DeliveryState::Submitted,
                                    &attribution,
                                )?;
                            }
                            return Ok(());
                        }
                        if !ambiguous
                            && transaction.delivery_attempt_state(&namespace, &leased.attempt_id)?
                                == DeliveryState::Dispatching
                        {
                            transaction.transition_delivery_attempt(
                                &namespace,
                                &leased.attempt_id,
                                DeliveryState::Submitted,
                                &attribution,
                            )?;
                        }
                        if !confirm_submission
                            || transaction
                                .delivery_pointer(&namespace, &leased.attempt_id)?
                                .is_some_and(|pointer| pointer.presented)
                        {
                            transaction.ensure_delivery_attempt_acknowledged(
                                &namespace,
                                &leased.attempt_id,
                                &leased.agent_session_id,
                                &attribution,
                            )?;
                        }
                        Ok(())
                    })
                    .map_err(|error| error.to_string())?;
                if confirm_submission {
                    confirmation::confirm(
                        runtime,
                        &namespace,
                        &second,
                        &leased.attempt_id,
                        &prompt,
                    );
                    if store
                        .transaction(|tx| tx.delivery_attempt_state(&namespace, &leased.attempt_id))
                        .ok()
                        .is_none_or(|state| state == DeliveryState::Submitted)
                    {
                        report.pending_grace.push(GraceDeadline {
                            attempt_id: leased.attempt_id.clone(),
                            due_at_ms: leased
                                .expires_at_ms
                                .saturating_sub(LEASE_DURATION_MS)
                                .saturating_add(confirmation::WINDOW_MS)
                                .saturating_add(ACKNOWLEDGEMENT_GRACE_MS),
                        });
                    }
                }
                if let Some(transport_reason) = transport_reason.filter(|_| confirm_submission) {
                    let reason = if crate::hook_runs::refused(
                        runtime.state_directory,
                        leased.agent_session_id.as_str(),
                    ) {
                        crate::hook_runs::REFUSED_REASON
                    } else {
                        "The agent prompt hook has not confirmed this delivery pointer."
                    };
                    let held = store
                        .transaction(|tx| {
                            tx.hold_unconfirmed_delivery(
                                &namespace,
                                &leased.attempt_id,
                                &format!("{reason} {transport_reason}"),
                                &attribution,
                            )
                        })
                        .map_err(|error| error.to_string())?;
                    if held {
                        report
                            .pending_grace
                            .retain(|deadline| deadline.attempt_id != leased.attempt_id);
                        report.held.push(leased.attempt_id);
                        continue;
                    }
                }
                report.submitted.push(leased.attempt_id);
            }
            InputOutcome::Declined(retry, _) => {
                store
                    .transaction(|transaction| {
                        transaction.return_delivery_attempt_to_queue(
                            &namespace,
                            &leased.attempt_id,
                            &attribution,
                        )
                    })
                    .map_err(|error| error.to_string())?;
                report.requeued.push(leased.attempt_id);
                report.retry_without_event |= retry == Retry::AfterDelay;
            }
            InputOutcome::Refused(_) => {
                store
                    .transaction(|transaction| {
                        transaction.transition_delivery_attempt(
                            &namespace,
                            &leased.attempt_id,
                            DeliveryState::Failed,
                            &attribution,
                        )?;
                        transaction.maintain_reminder_owners(&namespace, &second_discovery)
                    })
                    .map_err(|error| error.to_string())?;
                report.failed.push(leased.attempt_id);
            }
            InputOutcome::Ambiguous(why) => {
                store
                    .transaction(|transaction| {
                        transaction.transition_delivery_attempt(
                            &namespace,
                            &leased.attempt_id,
                            DeliveryState::Held,
                            &attribution,
                        )?;
                        // Doctor shows why the input held, and a live check
                        // reads it from the attempt's attention item.
                        transaction.open_delivery_attempt_attention(
                            &namespace,
                            &leased.attempt_id,
                            &format!(
                                "Delivery attempt requires attention after entering Held: {}.",
                                why.trim_end().trim_end_matches('.')
                            ),
                            &attribution,
                        )
                    })
                    .map_err(|error| error.to_string())?;
                report.held.push(leased.attempt_id);
            }
        }
    }

    (report.terminal_running, report.terminal_waiting) = store
        .transaction(|tx| {
            let running = tx
                .inflight_delivery_attempts(&namespace)?
                .into_iter()
                .filter_map(|attempt| {
                    match tx.terminal_execution(&namespace, &attempt.attempt_id) {
                        Ok(Some(_)) => Some(Ok(attempt.attempt_id)),
                        Ok(None) => None,
                        Err(e) => Some(Err(e)),
                    }
                })
                .collect::<Result<Vec<_>, StoreError>>()?;
            let mut waiting = Vec::new();
            for address in tx.queued_mailbox_addresses(&namespace)? {
                let Some(candidate) = tx.dispatch_candidate(&namespace, &address)? else {
                    continue;
                };
                if candidate.pane_type == crate::PaneType::Terminal
                    && candidate_reach(runtime, &candidate, &first_discovery) == Reach::Now
                    && tx.coordination_wake_message_readiness(
                        &namespace,
                        &candidate.message_id,
                        &live,
                        runtime.clock.now_unix_ms(),
                    )? == WakeReadiness::Ready
                {
                    waiting.push(address);
                }
            }
            Ok((running, waiting))
        })
        .map_err(|e| e.to_string())?;
    publish_pane_status(runtime, &first_discovery, served_codex.as_ref())?;
    Ok(report)
}

fn discover<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Result<crate::DiscoveredWorktree, DrainError>
where
    M: crate::mux::Mux,
{
    match runtime.workspace_id {
        Some(workspace_id) => crate::lifecycle::discover_drained_space(
            runtime.state_directory,
            &StateNamespace::for_space(runtime.session_socket_id, workspace_id),
            runtime.mux,
        ),
        None => Ok(discover_worktree(runtime.mux, runtime.cwd)?),
    }
}

/// Whether a typed prompt reaches the candidate's session now.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Reach {
    /// A terminal at its shell, or an agent session open for a prompt with
    /// nothing in its way.
    Now,
    /// The pane is gone, or holds another session or program.
    Gone,
    /// The candidate's agent session is in the pane, and the prompt waits.
    Waits(AgentWait),
}

fn candidate_reach<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
    candidate: &DispatchCandidate,
    discovered: &crate::DiscoveredWorktree,
) -> Reach
where
    M: crate::mux::Mux,
    C: Clock,
{
    let Some(pane) = discovered
        .panes
        .iter()
        .find(|pane| pane.pane_id == candidate.pane_id)
    else {
        return Reach::Gone;
    };
    let present = if candidate.pane_type == crate::PaneType::Terminal {
        pane.agent.is_none()
    } else {
        pane.agent_session_id() == Some(&candidate.agent_session_id)
    };
    if !present {
        return Reach::Gone;
    }
    if candidate.pane_type == crate::PaneType::Terminal {
        return Reach::Now;
    }
    agent_wait(runtime, pane).map_or(Reach::Now, Reach::Waits)
}

/// A mention these batches do not delete in full stays in the box.
const CLEAR_BATCHES: usize = 8;
/// Claude Code draws the box again a moment after the keys.
const CLEAR_REDRAW_MS: u64 = 150;

/// Clears a Claude Code prompt box that holds only the prompt Namedrop's hook
/// sent as a message. The mail goes in only once the box reads empty.
///
/// The box is read before each batch of keys. Keys are pressed only while its
/// first row is on screen and it holds the sent prompt or what the last batch
/// left of it, so text the person starts typing meanwhile is not deleted.
/// One press deletes a row of the box or joins a line to the one above, so a
/// batch of as many presses as the box has rows never presses a key in a box
/// it has already emptied. A box the keys leave as it was holds the mail: the
/// session may not take the keys as Claude Code 2.1.322 does, or has not
/// drawn the box again yet.
fn clear_sent_prompt<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
    effects: &crate::pane_effects::PaneEffects,
    pane_id: &str,
    session: &str,
) -> Reach
where
    M: crate::mux::Mux,
    C: Clock,
{
    let held = Reach::Waits(AgentWait::SentPrompt);
    let (state, socket) = (runtime.state_directory, runtime.session_socket_id);
    let Some(sent) = crate::turn_phase::restored(state, socket, session) else {
        return held;
    };
    // Once a batch changed the box, the kept prompt no longer describes it.
    let forget = || crate::turn_phase::forget_restored(state, socket, session);
    let mut left: Option<usize> = None;
    for batch in 0..=CLEAR_BATCHES {
        let Ok(screen) = read_screen(runtime, pane_id) else {
            break;
        };
        match prompt_box(&screen, crate::AgentRuntime::ClaudeCode) {
            PromptBox::Empty => {
                forget();
                return Reach::Now;
            }
            PromptBox::Draft => {}
            _ => break,
        }
        let Some((typed, rows)) = whole_box(&screen) else {
            break;
        };
        let still_sent = match left {
            None => typed == sent,
            Some(left) => typed.len() < left && sent.starts_with(&typed),
        };
        if !still_sent {
            // The keys left the box as it was, or it holds other text now.
            if left.is_some_and(|left| typed.len() != left) {
                forget();
            }
            return held;
        }
        if batch == CLEAR_BATCHES
            || effects.delete_claude_code_input(runtime.mux, rows) != InputOutcome::Delivered
        {
            break;
        }
        left = Some(typed.len());
        runtime.clock.wait_ms(CLEAR_REDRAW_MS);
    }
    if left.is_some() {
        forget();
    }
    held
}

impl DrainReport {
    fn note_draft(
        &mut self,
        reach: &Reach,
        address_id: &crate::PaneAddressId,
        candidate: &DispatchCandidate,
    ) {
        let (agent, session) = match reach {
            Reach::Waits(AgentWait::Draft(agent)) => {
                (*agent, Some(candidate.agent_session_id.as_str().to_owned()))
            }
            // The clear key left the text. Without the session the recheck
            // reads the box as a draft, so the key is not sent again until
            // the box changes.
            Reach::Waits(AgentWait::SentPrompt) => (crate::AgentRuntime::ClaudeCode, None),
            // A screen can change without another host event.
            Reach::Waits(AgentWait::ScreenUnread(agent, _) | AgentWait::ScreenBusy(agent, _)) => {
                (*agent, Some(candidate.agent_session_id.as_str().to_owned()))
            }
            Reach::Waits(AgentWait::PromptBoxUnseen(agent)) if box_policy(*agent).required => {
                (*agent, Some(candidate.agent_session_id.as_str().to_owned()))
            }
            _ => return,
        };
        {
            self.draft_held.push(DraftHold {
                address_id: address_id.clone(),
                pane_id: candidate.pane_id.clone(),
                agent,
                session,
            });
        }
    }
}

/// How an agent pane takes a prompt, from Herdr's status and, for Claude Code,
/// the turn edges its hooks recorded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Opening {
    /// Herdr reports the session idle or done.
    Settled,
    /// Herdr reports a Claude Code session working, but its last turn ended
    /// and no prompt came since: background agents it started run on. A prompt
    /// typed now starts the next turn.
    BetweenTurns,
    /// A turn runs, a question waits, or the status is unknown.
    Closed,
}

/// A Claude Code session's last turn, as its hooks recorded its end.
#[derive(Debug)]
struct EndedTurn<'a> {
    state: &'a std::path::Path,
    socket: &'a str,
    session: &'a str,
    stopped_at_ms: u64,
}

impl<'a> EndedTurn<'a> {
    /// `None` while a turn runs, or when no hook recorded one.
    fn read(state: &'a std::path::Path, socket: &'a str, session: &'a str) -> Option<Self> {
        match crate::turn_phase::read(state, socket, session)? {
            crate::turn_phase::TurnPhase::Stopped { at_ms } => Some(Self {
                state,
                socket,
                session,
                stopped_at_ms: at_ms,
            }),
            crate::turn_phase::TurnPhase::Prompted { .. } => None,
        }
    }
}

impl crate::mux::TurnRecord for EndedTurn<'_> {
    fn ended(&self) -> bool {
        Self::read(self.state, self.socket, self.session)
            .is_some_and(|turn| turn.stopped_at_ms == self.stopped_at_ms)
            && crate::turn_phase::quiet_since(
                self.state,
                self.socket,
                self.session,
                self.stopped_at_ms,
            )
    }

    /// A later Stop counts too: the turn the prompt started may already be over.
    fn started(&self) -> bool {
        match crate::turn_phase::read(self.state, self.socket, self.session) {
            Some(
                crate::turn_phase::TurnPhase::Prompted { at_ms }
                | crate::turn_phase::TurnPhase::Stopped { at_ms },
            ) => at_ms > self.stopped_at_ms,
            None => false,
        }
    }
}

fn opening(
    pane: &DiscoveredPane,
    phase: impl FnOnce() -> Option<crate::turn_phase::TurnPhase>,
) -> Opening {
    match &pane.agent_status {
        Some(status) if status.accepts_prompt() => Opening::Settled,
        Some(AgentState::Working)
            if crate::integration::pane_agent_runtime(pane)
                == Some(crate::AgentRuntime::ClaudeCode)
                && matches!(phase(), Some(crate::turn_phase::TurnPhase::Stopped { .. })) =>
        {
            Opening::BetweenTurns
        }
        _ => Opening::Closed,
    }
}

/// Why an agent pane's mail waits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AgentWait {
    /// Herdr's status for the pane, which is not idle or done.
    Status(Option<AgentState>),
    ScreenBusy(crate::AgentRuntime, AgentState),
    /// The agent's prompt box holds a draft the person hasn't sent. Herdr
    /// types at the cursor, so a prompt typed now would be sent inside it.
    Draft(crate::AgentRuntime),
    /// The prompt box is required for delivery, but none was found.
    PromptBoxUnseen(crate::AgentRuntime),
    /// A required screen read failed, or held an escape sequence Namedrop
    /// does not read. The mail waits for a read that works.
    ScreenUnread(crate::AgentRuntime, String),
    /// Claude Code's prompt box holds only the prompt Namedrop's hook sent as
    /// a message, which Claude Code put back after the hook blocked it. The
    /// drain clears it before it types.
    SentPrompt,
}

/// Why an agent pane's mail waits, or `None` when a prompt may be typed now.
pub(crate) fn agent_wait<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
    pane: &DiscoveredPane,
) -> Option<AgentWait>
where
    M: crate::mux::Mux,
    C: Clock,
{
    let phase = || {
        pane.agent_session_id().and_then(|session| {
            crate::turn_phase::read(
                runtime.state_directory,
                runtime.session_socket_id,
                session.as_str(),
            )
        })
    };
    let opening = opening(pane, phase);
    let agent = crate::integration::pane_agent_runtime(pane);
    if opening == Opening::Closed {
        return Some(AgentWait::Status(pane.agent_status.clone()));
    }
    let agent = agent?;
    let session = pane.agent_session_id().map(|session| session.as_str());
    if opening == Opening::BetweenTurns
        && !match runtime.mux.endpoint().kind {
            crate::mux::MuxKind::Herdr => true,
            // The session's own records must show that nothing started a turn.
            crate::mux::MuxKind::Rex => session
                .and_then(|session| {
                    EndedTurn::read(runtime.state_directory, runtime.session_socket_id, session)
                })
                .is_some_and(|turn| crate::mux::TurnRecord::ended(&turn)),
            // The Herdr app takes no prompt for a working agent.
            crate::mux::MuxKind::Hc => false,
        }
    {
        return Some(AgentWait::Status(pane.agent_status.clone()));
    }
    match read_prompt_box(runtime, &pane.pane_id, agent, session) {
        PromptBox::Empty => None,
        PromptBox::Running if opening == Opening::Settled => None,
        PromptBox::Running => Some(AgentWait::Status(pane.agent_status.clone())),
        PromptBox::Draft => Some(AgentWait::Draft(agent)),
        PromptBox::Busy(status) => Some(AgentWait::ScreenBusy(agent, status)),
        PromptBox::Restored => Some(AgentWait::SentPrompt),
        // Herdr's idle is the proof a prompt may go in, as it was before
        // Namedrop read the box, so a screen it doesn't recognize never
        // strands the mail. Between turns the empty box is the only proof.
        PromptBox::Unseen if opening == Opening::Settled && !box_policy(agent).required => None,
        PromptBox::Unseen => Some(AgentWait::PromptBoxUnseen(agent)),
        PromptBox::Unread(why) => Some(AgentWait::ScreenUnread(agent, why)),
    }
}

/// Reads the prompt boxes again whose drafts held mail, one pane read each,
/// and drains the space once one of them no longer holds a draft. Until then
/// it reports the holds whose mail still waits.
pub fn recheck_drafts<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
    held: Vec<DraftHold>,
) -> Result<DrainReport, DrainError>
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    let Some(space) = runtime.workspace_id else {
        return drain_space_mailboxes(runtime);
    };
    let namespace = StateNamespace::for_space(runtime.session_socket_id, space);
    let waiting = match StateStore::open_read_only(runtime.state_directory) {
        Ok(Some(mut store)) => store
            .transaction(|transaction| transaction.queued_mailbox_addresses(&namespace))
            .map_err(|error| error.to_string())?,
        Ok(None) => Vec::new(),
        Err(error) => return Err(error.to_string().into()),
    };
    let held: Vec<DraftHold> = held
        .into_iter()
        .filter(|hold| waiting.contains(&hold.address_id))
        .collect();
    if held.iter().all(|hold| {
        read_prompt_box(runtime, &hold.pane_id, hold.agent, hold.session.as_deref())
            .holds(hold.agent)
    }) {
        return Ok(DrainReport {
            draft_held: held,
            ..DrainReport::default()
        });
    }
    drain_space_mailboxes(runtime)
}

/// What an agent pane's prompt box holds.
#[derive(Clone, Debug, Eq, PartialEq)]
enum PromptBox {
    Empty,
    Busy(AgentState),
    /// The box is empty, and a Claude Code session in Rex offers to interrupt
    /// what runs above it. A prompt typed now would wait in Claude Code's own
    /// queue. This is the only sign of a running `!` shell command: no hook
    /// sees it, and the transcript gets it once it ends.
    Running,
    /// Text the person typed and has not sent, or a box they switched to shell
    /// mode.
    Draft,
    /// Only the prompt Namedrop's hook sent as a message and blocked, which
    /// Claude Code put back into the box. The person has sent it, so deleting
    /// it loses nothing of theirs.
    Restored,
    /// The screen shows no prompt box Namedrop recognizes.
    Unseen,
    /// A screen fault: the read failed, or the screen holds what the box
    /// reader would misread.
    Unread(String),
}

impl PromptBox {
    /// Whether a recheck keeps the mail waiting: the draft is still there,
    /// or the screen still cannot be read.
    fn holds(&self, agent: crate::AgentRuntime) -> bool {
        matches!(self, Self::Draft | Self::Busy(_) | Self::Unread(_))
            || (*self == Self::Unseen && box_policy(agent).required)
    }
}

/// Enough of the screen's end for the box and whatever the agent draws under it.
const PROMPT_BOX_LINES: usize = 60;

fn read_prompt_box<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
    pane_id: &str,
    agent: crate::AgentRuntime,
    session: Option<&str>,
) -> PromptBox
where
    M: crate::mux::MuxRead,
    C: Clock,
{
    let screen = match read_screen(runtime, pane_id) {
        Ok(screen) => screen,
        Err(error)
            if match runtime.mux.endpoint().kind {
                crate::mux::MuxKind::Herdr => box_policy(agent).required,
                crate::mux::MuxKind::Rex => true,
                crate::mux::MuxKind::Hc => true,
            } =>
        {
            return PromptBox::Unread(error.to_string());
        }
        Err(_) => return PromptBox::Unseen,
    };
    let held = prompt_box(&screen, agent);
    let (Some(session), crate::AgentRuntime::ClaudeCode) = (session, agent) else {
        return held;
    };
    let (state, socket) = (runtime.state_directory, runtime.session_socket_id);
    match held {
        // Whatever the box holds next is new text, also when it reads like
        // the sent prompt.
        PromptBox::Empty => {
            crate::turn_phase::box_seen_empty(state, socket, session, runtime.clock.now_unix_ms());
            match runtime.mux.endpoint().kind {
                crate::mux::MuxKind::Rex if offers_interrupt(&screen) => PromptBox::Running,
                crate::mux::MuxKind::Rex | crate::mux::MuxKind::Herdr | crate::mux::MuxKind::Hc => {
                    held
                }
            }
        }
        PromptBox::Draft
            if whole_box(&screen).is_some_and(|(typed, _)| {
                crate::turn_phase::restored(state, socket, session).as_deref()
                    == Some(typed.as_str())
            }) =>
        {
            PromptBox::Restored
        }
        held => held,
    }
}

/// Whether the lines Claude Code draws under its box offer Escape to interrupt.
/// They do while a turn or a `!` shell command runs, and not while only
/// background work does.
fn offers_interrupt(screen: &str) -> bool {
    let lines = cells(screen);
    let under = lines
        .iter()
        .rposition(|line| starts_with(line, '\u{2500}'))
        .map_or(0, |rule| rule + 1);
    lines[under..]
        .iter()
        .flatten()
        .map(|cell| cell.character)
        .filter(|character| !character.is_whitespace())
        .collect::<String>()
        .contains("esctointerrupt")
}

/// The end of the pane's screen as the multiplexer renders it.
fn read_screen<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
    pane_id: &str,
) -> Result<String, crate::mux::MuxError>
where
    M: crate::mux::MuxRead,
{
    let request = crate::mux::ScreenRequest {
        lines: PROMPT_BOX_LINES,
        wrap: crate::mux::Wrap::AsDrawn,
        style: crate::mux::Style::Ansi,
    };
    runtime
        .mux
        .screen(&crate::mux::PaneId::new(pane_id), request)
        .map(|screen| screen.text)
}

/// The person's text in a Claude Code box whose first row is on screen,
/// without whitespace, and the rows the box takes. `None` in shell mode, when
/// no box is on screen, and when the screen starts inside the box.
///
/// A box too tall for Claude Code to show in full scrolls to its last rows
/// and looks whole, so its text is only the end of what it holds.
fn whole_box(screen: &str) -> Option<(String, usize)> {
    let lines = cells(screen);
    match claude_code_box(&lines)? {
        Found::Box {
            held,
            rows: Some(rows),
        } => Some((typed(&held).collect(), rows)),
        _ => None,
    }
}

struct BoxPolicy {
    reader: for<'a> fn(&'a [Vec<Cell>]) -> Option<Found<'a>>,
    required: bool,
}

fn box_policy(agent: crate::AgentRuntime) -> BoxPolicy {
    let (reader, required) = match agent {
        crate::AgentRuntime::ClaudeCode => (claude_code_box as _, false),
        crate::AgentRuntime::Codex => (codex_box as _, false),
        crate::AgentRuntime::Antigravity => (antigravity_box as _, true),
    };
    BoxPolicy { reader, required }
}

fn find_box(lines: &[Vec<Cell>], agent: crate::AgentRuntime) -> Option<Found<'_>> {
    (box_policy(agent).reader)(lines)
}

/// The characters of the box that the person typed.
fn typed<'a>(held: &'a [&'a Cell]) -> impl Iterator<Item = char> + 'a {
    let hinted = held.iter().any(|cell| cell.faint);
    held.iter()
        .filter(move |cell| {
            !cell.character.is_whitespace() && !cell.faint && !(cell.cursor && hinted)
        })
        .map(|cell| cell.character)
}

/// Claude Code and Codex draw their placeholder, and Claude Code its suggested next
/// prompt, faint, so only text drawn at normal intensity is the person's.
/// Claude Code draws the cursor in reverse video, over the first letter of a
/// faint suggestion. Earlier prompts in the transcript start with the same
/// glyph as the box, so the box is the last one.
fn prompt_box(screen: &str, agent: crate::AgentRuntime) -> PromptBox {
    let lines = cells(screen);
    let held = match find_box(&lines, agent) {
        None => return PromptBox::Unseen,
        Some(Found::Draft) => return PromptBox::Draft,
        Some(Found::Busy(status)) => return PromptBox::Busy(status),
        Some(Found::Box { held, .. }) => held,
    };
    if typed(&held).next().is_some() {
        PromptBox::Draft
    } else {
        PromptBox::Empty
    }
}

/// The prompt box found on screen.
enum Found<'a> {
    Busy(AgentState),
    Draft,
    /// The box's cells after its prompt glyph, and for a Claude Code box
    /// whose first row is on screen, the rows it takes.
    Box {
        held: Vec<&'a Cell>,
        rows: Option<usize>,
    },
}

fn starts_with(line: &[Cell], character: char) -> bool {
    line.first().is_some_and(|cell| cell.character == character)
}

/// Claude Code draws its box as a `❯` line under a rule, with any further
/// lines of the draft, indented, down to the rule that closes it. In shell
/// mode the box starts with `!` instead.
fn claude_code_box(lines: &[Vec<Cell>]) -> Option<Found<'_>> {
    let rule = |line: &Vec<Cell>| starts_with(line, '\u{2500}');
    let shell_mode = |line: &[Cell]| {
        starts_with(line, '!') && line.get(1).is_some_and(|cell| cell.character == '\u{a0}')
    };
    let Some(open) = (1..lines.len()).rev().find(|&index| {
        (starts_with(&lines[index], '\u{276f}') || shell_mode(&lines[index]))
            && rule(&lines[index - 1])
    }) else {
        // A draft taller than the pane pushes the box's top off the screen,
        // which then starts inside the box: every line above the first rule
        // is a line of the draft.
        let close = lines.iter().position(rule)?;
        let blank = |line: &Vec<Cell>| line.iter().all(|cell| cell.character.is_whitespace());
        let drafted =
            |line: &Vec<Cell>| line.len() > 2 && line[..2].iter().all(|cell| cell.character == ' ');
        let inside = &lines[..close];
        return (inside.iter().any(drafted)
            && inside.iter().all(|line| drafted(line) || blank(line)))
        .then(|| Found::Box {
            held: inside.iter().flatten().collect(),
            rows: None,
        });
    };
    if shell_mode(&lines[open]) {
        return Some(Found::Draft);
    }
    let close = lines[open + 1..].iter().position(rule)?;
    Some(Found::Box {
        held: lines[open..=open + close]
            .iter()
            .flatten()
            .skip(1)
            .collect(),
        rows: Some(close + 1),
    })
}

/// Codex draws its box as a `›` line, with any further lines of the draft
/// down to a blank line. In shell mode the box is a lone `!`.
fn codex_box(lines: &[Vec<Cell>]) -> Option<Found<'_>> {
    let opens = |line: &[Cell], glyph: char| {
        starts_with(line, glyph) && line.get(1).is_none_or(|cell| cell.character == ' ')
    };
    let open = (0..lines.len())
        .rev()
        .find(|&index| opens(&lines[index], '\u{203a}') || opens(&lines[index], '!'))?;
    if starts_with(&lines[open], '!') {
        return Some(Found::Draft);
    }
    let blank = |line: &Vec<Cell>| line.iter().all(|cell| cell.character.is_whitespace());
    let close = lines[open + 1..].iter().position(blank)?;
    Some(Found::Box {
        held: lines[open..=open + close]
            .iter()
            .flatten()
            .skip(1)
            .collect(),
        rows: None,
    })
}

fn antigravity_box(lines: &[Vec<Cell>]) -> Option<Found<'_>> {
    let text: Vec<String> = lines
        .iter()
        .map(|line| line.iter().map(|cell| cell.character).collect())
        .collect();
    let rule = |line: &Vec<Cell>| {
        line.len() >= 3
            && line
                .iter()
                .all(|cell| cell.character == '─' || cell.character.is_whitespace())
            && starts_with(line, '─')
    };
    let open = (1..lines.len()).rev().find(|&index| {
        starts_with(&lines[index], '>')
            && lines[index].get(1).is_none_or(|cell| cell.character == ' ')
            && rule(&lines[index - 1])
    })?;
    let close = open + 1 + lines[open + 1..].iter().position(rule)?;
    let footer = &text[close + 1..];
    if lines[close + 1..]
        .iter()
        .any(|line| rule(line) || starts_with(line, '>'))
    {
        return None;
    }
    let live_start = text[..open - 1]
        .iter()
        .rposition(|line| line.trim().is_empty())
        .map_or(0, |index| index + 1);
    let mut live = text[live_start..open - 1].iter().chain(footer);
    if live.clone().any(|line| {
        line.trim_start().starts_with('▸') && line.contains("(alt+m to send immediately)")
            || line.contains("Press up to edit queued messages")
    }) {
        return Some(Found::Draft);
    }
    if live.clone().any(|line| {
        [
            "Run this command?",
            "Allow access to this URL?",
            "Allow calling this tool?",
        ]
        .iter()
        .any(|question| line.contains(question))
    }) {
        return Some(Found::Busy(AgentState::Blocked));
    }
    if live.any(|line| {
        line.trim_start()
            .chars()
            .next()
            .is_some_and(|ch| ('\u{2801}'..='\u{28ff}').contains(&ch))
    }) {
        return Some(Found::Busy(AgentState::Working));
    }
    if footer
        .iter()
        .any(|line| line.trim_start().starts_with("esc to cancel"))
    {
        return Some(Found::Busy(AgentState::Working));
    }
    let mut held: Vec<_> = lines[open..close].iter().flatten().skip(1).collect();
    let idle_footer = footer
        .iter()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| line.starts_with("? for shortcuts"));
    if !idle_footer {
        return typed(&held).next().map(|_| Found::Draft);
    }
    let border_color = lines[open - 1][0].foreground;
    // 1.5.28 uses the rule's color for its placeholder, also in RGB renders.
    if held.iter().all(|cell| {
        cell.character.is_whitespace()
            || cell.faint
            || (border_color != Foreground::Default && cell.foreground == border_color)
            || cell.cursor
    }) {
        held.clear();
    }
    Some(Found::Box { held, rows: None })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Foreground {
    Default,
    Indexed(u16),
    Rgb(u16, u16, u16),
}

/// One character on screen, with the attributes that tell the person's text
/// from what Claude Code draws around it.
#[derive(Clone, Copy, Debug)]
struct Cell {
    character: char,
    faint: bool,
    cursor: bool,
    foreground: Foreground,
}

/// The screen's lines from Herdr's ANSI rendering. Control sequences other
/// than the faint and reverse-video attributes are dropped.
fn cells(screen: &str) -> Vec<Vec<Cell>> {
    let mut lines = vec![Vec::new()];
    let (mut faint, mut cursor) = (false, false);
    let mut foreground = Foreground::Default;
    let mut characters = screen.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\n' => lines.push(Vec::new()),
            '\u{1b}' if characters.peek() == Some(&'[') => {
                characters.next();
                let mut parameters = String::new();
                for next in characters.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&next) {
                        if next == 'm' {
                            apply_sgr(&parameters, &mut faint, &mut cursor, &mut foreground);
                        }
                        break;
                    }
                    parameters.push(next);
                }
            }
            '\u{1b}' if characters.peek() == Some(&']') => {
                // An operating system command ends at BEL or at the string terminator.
                while let Some(next) = characters.next() {
                    if next == '\u{7}'
                        || (next == '\u{1b}' && characters.next_if_eq(&'\\').is_some())
                    {
                        break;
                    }
                }
            }
            '\u{1b}' => {
                characters.next();
            }
            control if control.is_control() => {}
            character => lines
                .last_mut()
                .expect("lines starts with one line")
                .push(Cell {
                    character,
                    faint,
                    cursor,
                    foreground,
                }),
        }
    }
    lines
}

fn apply_sgr(parameters: &str, faint: &mut bool, cursor: &mut bool, foreground: &mut Foreground) {
    let codes: Vec<u16> = parameters
        .split(';')
        .map(|code| code.parse().unwrap_or(0))
        .collect();
    let mut index = 0;
    while let Some(code) = codes.get(index) {
        match code {
            0 => (*faint, *cursor, *foreground) = (false, false, Foreground::Default),
            30..=37 => *foreground = Foreground::Indexed(code - 30),
            90..=97 => *foreground = Foreground::Indexed(code - 90 + 8),
            39 => *foreground = Foreground::Default,
            2 => *faint = true,
            22 => *faint = false,
            7 => *cursor = true,
            27 => *cursor = false,
            // An extended color's own numbers are not attributes.
            38 | 48 | 58 => {
                if *code == 38 {
                    *foreground = match codes.get(index + 1..) {
                        Some([5, color, ..]) => Foreground::Indexed(*color),
                        Some([2, red, green, blue, ..]) => Foreground::Rgb(*red, *green, *blue),
                        _ => Foreground::Default,
                    };
                }
                index += match codes.get(index + 1) {
                    Some(5) => 2,
                    Some(2) => 4,
                    _ => 0,
                };
            }
            _ => {}
        }
        index += 1;
    }
}

#[cfg(test)]
mod prompt_box_tests {
    use super::*;

    const CLAUDE: crate::AgentRuntime = crate::AgentRuntime::ClaudeCode;

    const WAITING_EMPTY: &str =
        include_str!("../tests/fixtures/between-turns/claude-2.1.322-waiting-empty.ansi");
    const DRAFT: &str =
        include_str!("../tests/fixtures/between-turns/claude-2.1.322-waiting-draft.ansi");
    const SHELL_MODE: &str =
        include_str!("../tests/fixtures/between-turns/claude-2.1.322-idle-shell-mode.ansi");
    const MODEL_PICKER: &str =
        include_str!("../tests/fixtures/between-turns/claude-2.1.322-idle-model-picker.ansi");
    const CODEX_EMPTY: &str =
        include_str!("../tests/fixtures/between-turns/codex-0.167.0-idle-empty.ansi");
    const CODEX_DRAFT: &str =
        include_str!("../tests/fixtures/between-turns/codex-0.167.0-idle-draft.ansi");
    /// Claude Code 2.1.322 and Codex 0.167.0 with a long bracketed paste
    /// folded into a placeholder.
    const PASTE: &str =
        include_str!("../tests/fixtures/between-turns/claude-2.1.322-paste-placeholder.ansi");
    const CODEX_PASTE: &str =
        include_str!("../tests/fixtures/between-turns/codex-0.167.0-paste-placeholder.ansi");
    /// Claude Code 2.1.322 with an 80-line draft: the box shows its last
    /// lines, the first of them on the `❯` line.
    const TALL_DRAFT: &str =
        include_str!("../tests/fixtures/between-turns/claude-2.1.322-tall-draft.ansi");

    #[test]
    fn antigravity_empty_requires_the_first_footer_to_be_idle() {
        let agy = crate::AgentRuntime::Antigravity;
        let working = include_str!("../tests/fixtures/between-turns/antigravity-1.5.28-working.vt");
        let without_spinner = working
            .lines()
            .filter(|line| !line.starts_with('⣯'))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            prompt_box(&without_spinner, agy),
            PromptBox::Busy(AgentState::Working)
        );
    }

    #[test]
    fn antigravity_unknown_footer_never_reads_empty() {
        let agy = crate::AgentRuntime::Antigravity;
        for footer in ["unknown dialog", "", "unknown dialog\n? for shortcuts"] {
            let screen = format!("────────\n> \n────────\n{footer}");
            assert_eq!(prompt_box(&screen, agy), PromptBox::Unseen, "{footer:?}");
        }
    }

    #[test]
    fn antigravity_truncated_queue_without_spinner_never_reads_empty() {
        let agy = crate::AgentRuntime::Antigravity;
        let queued =
            include_str!("../tests/fixtures/between-turns/antigravity-1.5.28-working-queued.vt");
        let truncated = queued
            .lines()
            .filter(|line| !line.starts_with('⣾'))
            .collect::<Vec<_>>()
            .join("\n")
            .replace(
                " (alt+m to send immediately)",
                "\n  (alt+m to send immediately)",
            )
            .replace(
                "Press up to edit queued messages",
                "Press up to edit queued mes",
            );
        assert_ne!(prompt_box(&truncated, agy), PromptBox::Empty);
    }

    #[test]
    fn antigravity_transcript_markers_do_not_hold_an_idle_box() {
        let agy = crate::AgentRuntime::Antigravity;
        for marker in [
            "Run this command?",
            "Allow access to this URL?",
            "Allow calling this tool?",
            "Press up to edit queued messages",
            "▸ old message (alt+m to send immediately)",
            "⠋ Installing deps",
        ] {
            let screen = format!(
                "File contents:\n{marker}\nEnd of file.\n\n────────\n> \n────────\n? for shortcuts"
            );
            assert_eq!(prompt_box(&screen, agy), PromptBox::Empty, "{marker}");
        }
        for (marker, expected) in [
            ("Run this command?", PromptBox::Busy(AgentState::Blocked)),
            (
                "Allow access to this URL?",
                PromptBox::Busy(AgentState::Blocked),
            ),
            (
                "Allow calling this tool?",
                PromptBox::Busy(AgentState::Blocked),
            ),
            ("⠋ Working", PromptBox::Busy(AgentState::Working)),
            ("Press up to edit queued messages", PromptBox::Draft),
            ("▸ next (alt+m to send immediately)", PromptBox::Draft),
        ] {
            for screen in [
                format!("Reply\n\n{marker}\n────────\n> \n────────\n? for shortcuts"),
                format!("Reply\n\n────────\n> \n────────\n{marker}"),
            ] {
                assert_eq!(prompt_box(&screen, agy), expected, "{screen}");
            }
        }
    }

    #[test]
    fn antigravity_pasted_boxes_never_read_empty() {
        let draft =
            include_str!("../tests/fixtures/between-turns/antigravity-1.5.28-idle-draft.vt");
        for pasted in [
            "────────\n> \n────────\n? for shortcuts",
            "────────\n> \n────────\n> continuation\n? for shortcuts",
        ] {
            let screen = draft.replace("still typing", &format!("still typing\n{pasted}"));
            assert_ne!(
                prompt_box(&screen, crate::AgentRuntime::Antigravity),
                PromptBox::Empty
            );
        }
    }

    #[test]
    fn antigravity_placeholder_styling_does_not_hide_a_persons_text() {
        let empty =
            include_str!("../tests/fixtures/between-turns/antigravity-1.5.28-idle-empty.vt");
        let agy = crate::AgentRuntime::Antigravity;
        assert_eq!(prompt_box(empty, agy), PromptBox::Empty);
        for color in [
            "\u{1b}[90m",
            "\u{1b}[38;2;136;136;136m",
            "\u{1b}[38;2;90;110;130m",
        ] {
            let rendered = empty.replace("\u{1b}[38;5;8m", color);
            assert_eq!(prompt_box(&rendered, agy), PromptBox::Empty);
        }
        let no_footer = empty.replace("? for shortcuts", "");
        assert_eq!(prompt_box(&no_footer, agy), PromptBox::Draft);
        let normal = empty.replace("\u{1b}[38;5;8mAuto mode", "Auto mode");
        assert_eq!(prompt_box(&normal, agy), PromptBox::Draft);
        let faint = empty.replace("\u{1b}[38;5;8mAuto mode", "\u{1b}[2mAuto mode");
        assert_eq!(prompt_box(&faint, agy), PromptBox::Empty);
        let wrapped = "────────────────────\n> first line\n  second line\n────────────────────\n";
        assert_eq!(prompt_box(wrapped, agy), PromptBox::Draft);
    }

    /// `screen` from the line after its box's `❯` line, as a pane too short for
    /// the box shows it.
    fn below_the_box_top(screen: &str) -> String {
        screen
            .lines()
            .skip_while(|line| !line.starts_with('\u{276f}'))
            .skip(1)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The box line of `WAITING_EMPTY` swapped for `line`, as Claude Code
    /// 2.1.322 drew it in the same box.
    fn with_box_line(line: &str) -> String {
        WAITING_EMPTY
            .lines()
            .map(|drawn| {
                if drawn.starts_with('\u{276f}') {
                    line
                } else {
                    drawn
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn only_the_lines_under_the_box_offer_an_interrupt() {
        assert!(!offers_interrupt(WAITING_EMPTY));
        // Claude Code 2.1.356 while a `!` shell command runs, whole and
        // wrapped in a narrow pane.
        for footer in [
            "auto mode on \u{b7} 1 shell \u{b7} esc to interrupt \u{b7} \u{2193} to manage",
            "auto mode on \u{b7} 1 shell \u{b7} esc to\r\n  interrupt",
        ] {
            let running = WAITING_EMPTY.replace("auto mode on", footer);
            assert_ne!(running, WAITING_EMPTY);
            assert!(offers_interrupt(&running), "{footer}");
        }
        assert!(!offers_interrupt(&format!(
            "press esc to interrupt\r\n{WAITING_EMPTY}"
        )));
    }

    #[test]
    fn only_text_the_person_typed_counts_as_a_draft() {
        assert_eq!(prompt_box(WAITING_EMPTY, CLAUDE), PromptBox::Empty);
        assert_eq!(prompt_box(DRAFT, CLAUDE), PromptBox::Draft);
        // The suggested next prompt and the first-run placeholder are faint,
        // with the cursor on their first letter.
        for hint in [
            "\u{276f}\u{a0}\u{1b}[0m\u{1b}[7mm\u{1b}[0m\u{1b}[2my unsent draft\u{1b}[0m\r",
            "\u{276f}\u{a0}\u{1b}[0m\u{1b}[7mT\u{1b}[0m\u{1b}[2mry \"write a test for <filepath>\"\u{1b}[0m\r",
        ] {
            assert_eq!(
                prompt_box(&with_box_line(hint), CLAUDE),
                PromptBox::Empty,
                "{hint:?}"
            );
        }
        for typed in [
            // The cursor moved back into the draft.
            "\u{276f}\u{a0}my unsent dr\u{1b}[0m\u{1b}[7ma\u{1b}[0mft\r",
            "\u{276f}\u{a0}\u{1b}[0m\u{1b}[7mx\u{1b}[0m\r",
            // A gray color's numbers are not the faint attribute.
            "\u{276f}\u{a0}\u{1b}[38;2;2;2;2mtyped\u{1b}[0m",
        ] {
            assert_eq!(
                prompt_box(&with_box_line(typed), CLAUDE),
                PromptBox::Draft,
                "{typed:?}"
            );
        }
        let second_line =
            WAITING_EMPTY.replacen("\u{276f}\u{a0}", "\u{276f}\u{a0}\n  and a second line", 1);
        assert_eq!(prompt_box(&second_line, CLAUDE), PromptBox::Draft);
    }

    #[test]
    fn a_pasted_text_placeholder_is_a_draft() {
        assert_eq!(prompt_box(PASTE, CLAUDE), PromptBox::Draft);
        assert_eq!(
            prompt_box(CODEX_PASTE, crate::AgentRuntime::Codex),
            PromptBox::Draft
        );
    }

    #[test]
    fn a_draft_taller_than_the_screen_is_a_draft() {
        assert_eq!(prompt_box(TALL_DRAFT, CLAUDE), PromptBox::Draft);
        // In a pane shorter than the box, its top is off the screen.
        let below_the_top = below_the_box_top(TALL_DRAFT);
        assert!(
            below_the_top.starts_with("  tall line 67"),
            "{below_the_top}"
        );
        assert_eq!(prompt_box(&below_the_top, CLAUDE), PromptBox::Draft);
        // Other screens that start above a rule are not a draft.
        for screen in [
            "\u{2500}\u{2500}\n  Select model\n",
            "\n\u{2500}\u{2500}\n",
            "\u{25cf} answer\n  more of it\n\u{2500}\u{2500}\n",
        ] {
            assert_eq!(prompt_box(screen, CLAUDE), PromptBox::Unseen, "{screen:?}");
        }
    }

    #[test]
    fn a_codex_box_holds_a_draft_only_when_the_person_typed_in_it() {
        let codex = crate::AgentRuntime::Codex;
        assert_eq!(prompt_box(CODEX_EMPTY, codex), PromptBox::Empty);
        assert_eq!(prompt_box(CODEX_DRAFT, codex), PromptBox::Draft);
        let second_line = CODEX_EMPTY.replacen(
            "\u{1b}[2mAsk Codex to do anything\u{1b}[0m\r",
            "first line\r\n  second line\r",
            1,
        );
        assert_eq!(prompt_box(&second_line, codex), PromptBox::Draft);
        // Codex shows shell mode as a lone `!` where the box was.
        let shell_mode = CODEX_EMPTY.replacen(
            "\u{1b}[1m\u{203a} \u{1b}[0m\u{1b}[2mAsk Codex to do anything",
            "\u{1b}[1m\u{1b}[38;5;9m!",
            1,
        );
        assert_ne!(shell_mode, CODEX_EMPTY);
        assert_eq!(prompt_box(&shell_mode, codex), PromptBox::Draft);
        // Each agent's box is found only in its own drawing.
        assert_eq!(prompt_box(WAITING_EMPTY, codex), PromptBox::Unseen);
        assert_eq!(prompt_box(CODEX_EMPTY, CLAUDE), PromptBox::Unseen);
    }

    /// Rex's `vt` format writes a run of blank cells as `ESC[nC`, which
    /// `cells` drops, so the adapter hands the port `port_ansi`'s shape.
    #[test]
    fn rex_screens_show_their_boxes_in_the_ports_shape() {
        let codex = crate::AgentRuntime::Codex;
        for (name, vt, agent, held) in [
            (
                "claude-empty",
                include_str!("mux/rex/fixtures/vt/claude-empty.vt"),
                CLAUDE,
                PromptBox::Empty,
            ),
            (
                "claude-placeholder",
                include_str!("mux/rex/fixtures/vt/claude-placeholder.vt"),
                CLAUDE,
                PromptBox::Empty,
            ),
            (
                "claude-draft",
                include_str!("mux/rex/fixtures/vt/claude-draft.vt"),
                CLAUDE,
                PromptBox::Draft,
            ),
            (
                "codex-empty",
                include_str!("mux/rex/fixtures/vt/codex-empty.vt"),
                codex,
                PromptBox::Empty,
            ),
            (
                "codex-draft",
                include_str!("mux/rex/fixtures/vt/codex-draft.vt"),
                codex,
                PromptBox::Draft,
            ),
            (
                "codex-draft-fresh",
                include_str!("mux/rex/fixtures/vt/codex-draft-fresh.vt"),
                codex,
                PromptBox::Draft,
            ),
            (
                "codex-empty-ech",
                include_str!("mux/rex/fixtures/vt/codex-empty-ech.vt"),
                codex,
                PromptBox::Empty,
            ),
            (
                "codex-draft-ech",
                include_str!("mux/rex/fixtures/vt/codex-draft-ech.vt"),
                codex,
                PromptBox::Draft,
            ),
        ] {
            let screen = crate::mux::rex::wire::port_ansi(vt).unwrap();
            assert_eq!(prompt_box(&screen, agent), held, "{name}");
        }
    }

    #[test]
    fn a_box_in_shell_mode_is_the_persons_even_when_empty() {
        assert_eq!(prompt_box(SHELL_MODE, CLAUDE), PromptBox::Draft);
        let command = SHELL_MODE.replacen("!\u{a0}", "!\u{a0}git status", 1);
        assert_eq!(prompt_box(&command, CLAUDE), PromptBox::Draft);
        // A shell command earlier in the transcript is not the box.
        let earlier = format!("\u{2500}\u{2500}\n!\u{a0}git status\n{WAITING_EMPTY}");
        assert_eq!(prompt_box(&earlier, CLAUDE), PromptBox::Empty);
    }

    #[test]
    fn a_screen_without_the_box_is_not_read_as_empty() {
        for screen in [
            "",
            "plain shell output\n$ ",
            "\u{276f} an earlier prompt\n\nanswer\n",
            MODEL_PICKER,
        ] {
            assert_eq!(prompt_box(screen, CLAUDE), PromptBox::Unseen, "{screen:?}");
        }
        let unclosed: String = WAITING_EMPTY
            .lines()
            .take_while(|line| !line.starts_with('\u{276f}'))
            .chain(["\u{276f}\u{a0}"])
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(prompt_box(&unclosed, CLAUDE), PromptBox::Unseen);
    }
}

#[cfg(test)]
mod observation_tests {
    use super::*;
    use crate::{AgentSessionId, PaneAddressId, PaneBindingId};

    const CREATED_AT_MS: u64 = 1_000;

    fn attempt(state: DeliveryState) -> InflightDeliveryAttempt {
        InflightDeliveryAttempt {
            attempt_id: DeliveryAttemptId::new("attempt-1"),
            address_id: PaneAddressId::new("address-1"),
            binding_id: PaneBindingId::new("binding-1"),
            state,
            binding_active: true,
            pane_id: "pane-1".to_owned(),
            agent_session_id: AgentSessionId::new("session-1"),
            created_at_ms: CREATED_AT_MS,
            acknowledged_at_ms: None,
            lease_expires_at_ms: None,
        }
    }

    fn pane(session: &str, status: &str) -> DiscoveredPane {
        DiscoveredPane {
            pane_id: "pane-1".to_owned(),
            terminal_id: "terminal-1".to_owned(),
            tab_id: "tab-1".to_owned(),
            workspace_id: "workspace-1".to_owned(),
            cwd: None,
            pane_label: None,
            agent: Some(crate::mux::AgentIdentity {
                kind: crate::mux::AgentKind::Unreported,
                label: None,
                session: crate::mux::SessionClaim::Reported(AgentSessionId::new(session)),
            }),
            agent_status: Some(AgentState::parse(status)),
            idle_state_label: None,
        }
    }

    #[test]
    fn reconcile_preserves_the_confirmation_window_and_grace() {
        let attempt = attempt(DeliveryState::Submitted);
        let pane = pane("session-1", "idle");
        let due = CREATED_AT_MS + confirmation::WINDOW_MS + ACKNOWLEDGEMENT_GRACE_MS;
        for restart in [false, true] {
            assert_eq!(
                observe_agent_attempt(&attempt, Some(&pane), restart, due - 1),
                Observation::PendingGrace { due_at_ms: due }
            );
            assert_eq!(
                observe_agent_attempt(&attempt, Some(&pane), restart, due),
                Observation::Hold
            );
        }
    }

    #[test]
    fn an_inflight_attempt_is_observed_against_its_session_and_the_grace() {
        let pending = Observation::PendingGrace {
            due_at_ms: CREATED_AT_MS + ACKNOWLEDGEMENT_GRACE_MS,
        };
        let cases = [
            (
                DeliveryState::Acknowledged,
                "session-1",
                "idle",
                29_000,
                pending,
            ),
            (
                DeliveryState::Acknowledged,
                "session-1",
                "idle",
                30_000,
                Observation::Settle,
            ),
            (
                DeliveryState::Submitted,
                "session-1",
                "idle",
                10_000,
                Observation::PendingGrace {
                    due_at_ms: CREATED_AT_MS + confirmation::WINDOW_MS + ACKNOWLEDGEMENT_GRACE_MS,
                },
            ),
            (
                DeliveryState::Submitted,
                "session-1",
                "idle",
                35_000,
                Observation::Hold,
            ),
            (
                DeliveryState::Acknowledged,
                "session-1",
                "working",
                29_000,
                Observation::Unchanged,
            ),
            (
                DeliveryState::Acknowledged,
                "session-2",
                "idle",
                29_000,
                Observation::Hold,
            ),
        ];
        for (state, session, status, elapsed_ms, expected) in cases {
            assert_eq!(
                observe_agent_attempt(
                    &attempt(state),
                    Some(&pane(session, status)),
                    false,
                    CREATED_AT_MS + elapsed_ms,
                ),
                expected,
                "{state:?} on {session} {status} after {elapsed_ms} ms"
            );
        }
    }
}

#[cfg(test)]
pub(crate) fn prompt_cells_for_test(screen: &str) -> Vec<Vec<(char, bool, bool)>> {
    let mut rows: Vec<Vec<_>> = cells(screen)
        .into_iter()
        .map(|mut row| {
            while row.last().is_some_and(|cell| cell.character == ' ') {
                row.pop();
            }
            row.into_iter()
                .map(|cell| (cell.character, cell.faint, cell.cursor))
                .collect()
        })
        .collect();
    while rows.last().is_some_and(Vec::is_empty) {
        rows.pop();
    }
    rows
}
