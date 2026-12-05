use crate::{
    ActorKind, AssignmentId, CoordinationId, CoordinationLink, CoordinationOutcome,
    LifecycleRuntime, MessageDraft, ReconciledAssignment, RoutingAddressSnapshot, StateNamespace,
    StateStore, StateTransaction, StoreError, WorkOutcome, store::CoordinationRole,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct TrackingInput {
    pub coordination_id: Option<CoordinationId>,
    pub assignment_id: Option<AssignmentId>,
    pub expected_revision: Option<u64>,
    pub work_outcome: Option<WorkOutcome>,
    pub blocked_reason: Option<String>,
    pub waiting_on_assignment_id: Option<AssignmentId>,
}
impl TrackingInput {
    pub(crate) fn fingerprint(&self) -> Value {
        serde_json::to_value(self).expect("tracking serializes")
    }
    pub(crate) fn present(&self) -> bool {
        self.fingerprint()
            .as_object()
            .unwrap()
            .values()
            .any(|v| !v.is_null())
    }
    pub(crate) fn validate(&self, reply: bool) -> Result<(), String> {
        if self
            .coordination_id
            .as_ref()
            .is_some_and(|v| v.as_str().trim().is_empty())
            || self
                .assignment_id
                .as_ref()
                .is_some_and(|v| v.as_str().trim().is_empty())
        {
            return Err("coordination and assignment ids must be nonempty".to_owned());
        }
        if self.assignment_id.is_some() != self.expected_revision.is_some()
            || self.expected_revision == Some(0)
        {
            return Err(
                "assignment continuation requires a positive expected_revision and assignment_id"
                    .to_owned(),
            );
        }
        if self.assignment_id.is_some() && self.coordination_id.is_none() {
            return Err("assignment_id requires coordination_id".to_owned());
        }
        if !reply
            && (self.work_outcome.is_some()
                || self.blocked_reason.is_some()
                || self.waiting_on_assignment_id.is_some())
        {
            return Err("work outcomes belong on tracked replies".to_owned());
        }
        if self.work_outcome == Some(WorkOutcome::Blocked) {
            if self
                .blocked_reason
                .as_ref()
                .is_none_or(|s| s.trim().is_empty())
            {
                return Err("blocked work requires blocked_reason".to_owned());
            }
        } else if self.blocked_reason.is_some() || self.waiting_on_assignment_id.is_some() {
            return Err("blocker fields require work_outcome blocked".to_owned());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BeginInput {
    request_id: String,
    deliverable: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResolveInput {
    pub request_id: String,
    pub coordination_id: CoordinationId,
    pub outcome: CoordinationOutcome,
    pub report: String,
    pub reason: Option<String>,
    #[serde(default)]
    pub reconciled_assignments: Vec<ReconciledAssignment>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdoptInput {
    pub request_id: String,
    pub coordination_id: CoordinationId,
}

pub(crate) fn execute<M: crate::mux::Mux, C: crate::Clock, I: crate::IdGenerator>(
    operation: &str,
    input: Value,
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Result<Value, String> {
    execute_inner(operation, input, runtime)
        .map_err(|error| runtime.mux.endpoint().kind.authored_error(error))
}

fn execute_inner<M: crate::mux::Mux, C: crate::Clock, I: crate::IdGenerator>(
    operation: &str,
    input: Value,
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Result<Value, String> {
    let discovered = match runtime.workspace_id {
        Some(id) => crate::discover_worktree_for_workspace(runtime.mux, id)?,
        None => crate::discover_worktree(runtime.mux, runtime.cwd)?,
    };
    let ns = discovered.namespace(runtime.session_socket_id);
    let pane = runtime
        .current_pane_id
        .ok_or(runtime.mux.endpoint().kind.text(
            "the current Herdr pane is required",
            "the current Rex pane is required",
            "the current Herdr app pane is required",
        ))?;
    let mut store = StateStore::open(runtime.state_directory).map_err(|e| e.to_string())?;
    let response = store
        .transaction(|tx| {
            if !tx
                .worktree_state(&ns)?
                .is_some_and(|s| s.activated && !s.deactivated)
            {
                return Err(StoreError::invalid_input(
                    "Namedrop is not activated for this space",
                ));
            }
            let owner = crate::context::registered_current_address(tx, &ns, pane, &discovered)?;
            match operation {
                "handoff.begin" => {
                    let input: BeginInput = serde_json::from_value(input)
                        .map_err(|e| StoreError::invalid_input(crate::input_schema_error(e)))?;
                    if input.request_id.trim().is_empty() || input.deliverable.trim().is_empty() {
                        return Err(StoreError::invalid_input(
                            "request_id and deliverable are required",
                        ));
                    }
                    let id = tx.begin_coordination(
                        &ns,
                        &owner,
                        &input.request_id,
                        &input.deliverable,
                        &CoordinationId::new(runtime.ids.next_id("coordination")),
                        runtime.clock.now_unix_ms(),
                    )?;
                    tx.coordination_report(&ns, &id, &owner)
                }
                "handoff.resolve" => {
                    let input: ResolveInput = serde_json::from_value(input)
                        .map_err(|e| StoreError::invalid_input(crate::input_schema_error(e)))?;
                    if input.request_id.trim().is_empty() || input.report.trim().is_empty() {
                        return Err(StoreError::invalid_input(
                            "request_id and a nonempty report are required",
                        ));
                    }
                    if input.outcome != CoordinationOutcome::Completed
                        && input.reason.as_ref().is_none_or(|s| s.trim().is_empty())
                    {
                        return Err(StoreError::invalid_input(
                            "blocked or cancelled resolution requires a reason",
                        ));
                    }
                    tx.resolve_coordination(&ns, &owner, &input, runtime.clock.now_unix_ms())
                }
                "handoff.adopt" => {
                    let input: AdoptInput = serde_json::from_value(input)
                        .map_err(|e| StoreError::invalid_input(crate::input_schema_error(e)))?;
                    if input.request_id.trim().is_empty()
                        || input.coordination_id.as_str().trim().is_empty()
                    {
                        return Err(StoreError::invalid_input(
                            "request_id and coordination_id are required",
                        ));
                    }
                    tx.adopt_coordination(&ns, &owner, &input, runtime.clock.now_unix_ms())
                }
                _ => Err(StoreError::invalid_input(
                    "unsupported coordination operation",
                )),
            }
        })
        .map_err(|e| e.to_string())?;
    if operation == "handoff.resolve" {
        let mut response = response;
        response["delivery"] = crate::delivery::drain_receipt(runtime);
        return Ok(response);
    }
    Ok(response)
}

/// Validate and persist alongside append_message, in the same transaction. No
/// transport acknowledgement changes work state; only these explicit actions do.
#[allow(clippy::too_many_arguments)]
pub(crate) fn track_message<M: crate::mux::Mux, C: crate::Clock, I: crate::IdGenerator>(
    tx: &mut StateTransaction<'_>,
    ns: &StateNamespace,
    draft: &MessageDraft,
    input: &TrackingInput,
    attempt: Option<&crate::DeliveryAttemptId>,
    live: &crate::spaces::LiveSpaces,
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Result<(), StoreError> {
    let tracked = draft
        .in_reply_to
        .as_ref()
        .map(|id| tx.tracked_message(ns, id))
        .transpose()?
        .flatten();
    if tracked.is_none() && !input.present() {
        return Ok(());
    }
    if draft.author_kind != ActorKind::AgentSession {
        return Err(StoreError::invalid_input(
            "tracked work requires an agent-authored message",
        ));
    }
    let author = crate::context::registered_current_address(
        tx,
        ns,
        runtime.current_pane_id.expect("message requires pane"),
        live.local(),
    )?;
    tx.require_coordination_capability(ns, &author)?;
    let now = runtime.clock.now_unix_ms();
    // A copy's links live in the lead's workspace, so its reply is a worker's:
    // the lead never receives a copy of its own request.
    if let Some(tracked) = tracked.as_ref().filter(|t| t.home != *ns) {
        if input.coordination_id.is_some() || input.assignment_id.is_some() {
            return Err(StoreError::invalid_input(
                "worker replies inherit their assignment from the bound message",
            ));
        }
        let reply = remote_worker_reply(tx, ns, draft, attempt, &author, tracked)?;
        return record_worker_reply(tx, &reply, input, now);
    }
    let parents = tracked.map(|t| t.links).unwrap_or_default();
    let inherited = parents
        .iter()
        .find(|link| {
            tx.coordination_assignment(ns, &link.assignment_id)
                .is_ok_and(|a| {
                    a["recipient_address_id"].as_str() == Some(author.address_id.as_str())
                })
        })
        .or_else(|| parents.first());
    let coordination = input
        .coordination_id
        .as_ref()
        .or_else(|| inherited.map(|l| &l.coordination_id))
        .ok_or_else(|| StoreError::invalid_input("work_outcome requires a tracked assignment"))?;
    if inherited.is_some_and(|l| &l.coordination_id != coordination) {
        return Err(StoreError::invalid_input(
            "reply cannot change its coordination",
        ));
    }
    let owner = tx.coordination_owner(ns, coordination)?;
    match CoordinationRole::of(&author, &owner.address_id, owner.agent_session_id.as_ref()) {
        CoordinationRole::Owner | CoordinationRole::OwnerAddressOtherSession => {
            tx.require_coordination_owner(ns, coordination, &author, true)?;
            if input.work_outcome.is_some() {
                return Err(StoreError::invalid_input(
                    "the lead continues assignments; worker outcomes belong to recipients",
                ));
            }
            let existing = input
                .assignment_id
                .as_ref()
                .or_else(|| inherited.map(|l| &l.assignment_id));
            if existing.is_some() && draft.recipients.len() != 1 {
                return Err(StoreError::invalid_input(
                    "an assignment continuation requires its one original recipient",
                ));
            }
            for recipient in &draft.recipients {
                let address = tx.routing_address_by_id(ns, &recipient.address_id)?;
                require_live_recipient(tx, ns, &address, live)?;
                if address.address_id == author.address_id {
                    return Err(StoreError::invalid_input(
                        "the lead cannot assign tracked work to itself",
                    ));
                }
                let session = tx.pinned_session(ns, &draft.message_id, recipient)?;
                let link = if let Some(id) = existing {
                    let a = tx.coordination_assignment(ns, id)?;
                    if a["coordination_id"].as_str() != Some(coordination.as_str())
                        || a["recipient_address_id"].as_str() != Some(recipient.address_id.as_str())
                        || a["recipient_session_id"].as_str()
                            != session.as_ref().map(|s| s.as_str())
                    {
                        return Err(StoreError::invalid_input(
                            "assignment continuation must retain its coordination and exact recipient session",
                        ));
                    }
                    let revision = a["revision"].as_u64().expect("stored revision");
                    if input.expected_revision.is_some_and(|r| r != revision)
                        || inherited.is_some_and(|l| l.revision != revision)
                    {
                        return Err(StoreError::invalid_input(
                            "cannot continue a stale assignment revision",
                        ));
                    }
                    CoordinationLink {
                        coordination_id: coordination.clone(),
                        assignment_id: id.clone(),
                        revision: revision + 1,
                    }
                } else {
                    CoordinationLink {
                        coordination_id: coordination.clone(),
                        assignment_id: AssignmentId::new(runtime.ids.next_id("assignment")),
                        revision: 1,
                    }
                };
                tx.dispatch_assignment(
                    ns,
                    &link,
                    draft,
                    recipient,
                    session.as_ref(),
                    &input.fingerprint(),
                )?;
            }
            tx.advance_coordination(ns, coordination, now)?;
        }
        CoordinationRole::Other => {
            if input.coordination_id.is_some() || input.assignment_id.is_some() {
                return Err(StoreError::invalid_input(
                    "worker replies inherit their assignment from the bound message",
                ));
            }
            let link = inherited.ok_or_else(|| {
                StoreError::invalid_input(
                    "only the exact coordination owner can dispatch assignments",
                )
            })?;
            let reply = WorkerReply {
                home: ns.clone(),
                link: link.clone(),
                worker: Some(author.address_id.clone()),
                session: author.agent_session_id.clone(),
                reply: draft.message_id.clone(),
                to: draft
                    .recipients
                    .iter()
                    .map(|r| HomeRecipient {
                        address_id: Some(r.address_id.clone()),
                        alias: r.alias_snapshot.clone(),
                        session: r.agent_session_snapshot.clone(),
                    })
                    .collect(),
                attempt: AttemptAt {
                    ns: ns.clone(),
                    attempt: attempt.cloned(),
                    request: draft.in_reply_to.clone().expect("inherited message"),
                    author: author.clone(),
                },
            };
            record_worker_reply(tx, &reply, input, now)?;
        }
    }
    Ok(())
}

/// A worker's tracked reply as the lead's workspace judges it. A reply in the
/// lead's workspace and one from another workspace are built differently and
/// judged by the one record_worker_reply, so the rules and their errors exist
/// once.
struct WorkerReply {
    home: StateNamespace,
    link: CoordinationLink,
    /// The worker as `home` knows it: its address, or its envoy there.
    worker: Option<crate::PaneAddressId>,
    session: Option<crate::AgentSessionId>,
    /// The reply in `home`: the reply itself, or its forwarded copy.
    reply: crate::MessageId,
    to: Vec<HomeRecipient>,
    attempt: AttemptAt,
}

/// One reply recipient as `home` knows it. No address means `home` has no
/// counterpart for it, such as a colleague in the worker's own workspace.
struct HomeRecipient {
    address_id: Option<crate::PaneAddressId>,
    alias: String,
    session: Option<crate::AgentSessionId>,
}

struct AttemptAt {
    ns: StateNamespace,
    attempt: Option<crate::DeliveryAttemptId>,
    request: crate::MessageId,
    author: RoutingAddressSnapshot,
}

fn remote_worker_reply(
    tx: &StateTransaction<'_>,
    ns: &StateNamespace,
    draft: &MessageDraft,
    attempt: Option<&crate::DeliveryAttemptId>,
    author: &RoutingAddressSnapshot,
    tracked: &crate::store::TrackedMessage,
) -> Result<WorkerReply, StoreError> {
    let home = &tracked.home;
    let worker = tx.counterpart_address(ns, &author.address_id, home)?;
    let link = tracked
        .links
        .iter()
        .find(|link| {
            tx.coordination_assignment(home, &link.assignment_id)
                .is_ok_and(|a| {
                    a["recipient_address_id"].as_str()
                        == worker.as_ref().map(crate::PaneAddressId::as_str)
                })
        })
        .or_else(|| tracked.links.first())
        .expect("a tracked message has links")
        .clone();
    let reply = tx.copy_in(home, &ns.space_id, &draft.message_id)?;
    let to = draft
        .recipients
        .iter()
        .map(|r| {
            let address_id = tx.counterpart_address(ns, &r.address_id, home)?;
            let session = match &address_id {
                Some(address) => tx
                    .recipient_session_snapshot(home, &reply, address)?
                    .flatten(),
                None => None,
            };
            Ok(HomeRecipient {
                address_id,
                alias: r.alias_snapshot.clone(),
                session,
            })
        })
        .collect::<Result<Vec<_>, StoreError>>()?;
    Ok(WorkerReply {
        home: home.clone(),
        link,
        worker,
        session: author.agent_session_id.clone(),
        reply,
        to,
        attempt: AttemptAt {
            ns: ns.clone(),
            attempt: attempt.cloned(),
            request: draft.in_reply_to.clone().expect("a tracked reply answers"),
            author: author.clone(),
        },
    })
}

fn record_worker_reply(
    tx: &mut StateTransaction<'_>,
    reply: &WorkerReply,
    input: &TrackingInput,
    now: u64,
) -> Result<(), StoreError> {
    let home = &reply.home;
    let owner = tx.coordination_owner(home, &reply.link.coordination_id)?;
    let assignment = tx.coordination_assignment(home, &reply.link.assignment_id)?;
    if assignment["recipient_address_id"].as_str()
        != reply.worker.as_ref().map(crate::PaneAddressId::as_str)
        || assignment["recipient_session_id"].as_str() != reply.session.as_ref().map(|s| s.as_str())
    {
        return Err(StoreError::invalid_input(
            "work outcome requires the assignment's exact recipient session",
        ));
    }
    let recipient = match reply.to.as_slice() {
        [recipient] if recipient.address_id.as_ref() == Some(&owner.address_id) => recipient,
        recipients => {
            let extra = recipients
                .iter()
                .filter(|r| r.address_id.as_ref() != Some(&owner.address_id))
                .map(|r| format!("@{}", r.alias))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(StoreError::invalid_input(format!(
                "a tracked reply goes only to @{lead}, but this one also addresses {extra}. \
                 Start the source with @{lead} alone and write any other name without the @",
                lead = owner.alias
            )));
        }
    };
    if recipient.session != owner.agent_session_id {
        return Err(StoreError::invalid_input(
            "the lead session restarted; it must run handoff adopt before tracked replies are accepted, so retry this reply after it does",
        ));
    }
    let at = &reply.attempt;
    let proof = tx.require_assignment_attempt(
        &at.ns,
        at.attempt.as_ref().ok_or_else(|| {
            StoreError::invalid_input("tracked replies require their bound attempt")
        })?,
        &at.request,
        &at.author,
    )?;
    tx.record_assignment_outcome(home, &proof, &reply.link, &reply.reply, input, now)
}

fn require_live_recipient(
    tx: &StateTransaction<'_>,
    ns: &StateNamespace,
    address: &RoutingAddressSnapshot,
    live: &crate::spaces::LiveSpaces,
) -> Result<(), StoreError> {
    let principal = tx.principal(ns, &address.address_id)?;
    let (ns, address_id) = (&principal.ns, &principal.address_id);
    if tx.pane_type(ns, address_id)? != crate::PaneType::Agent {
        return Err(StoreError::invalid_input(
            "tracked assignments require agent recipients",
        ));
    }
    let binding = tx
        .active_pane_bindings(ns)?
        .into_iter()
        .find(|b| &b.address_id == address_id)
        .ok_or_else(|| StoreError::invalid_input("tracked recipient has no current binding"))?;
    let discovered = live.of(&ns.space_id).ok_or_else(|| {
        StoreError::invalid_input(format!(
            "Namedrop could not read the panes of @{}'s {}; retry the send",
            address.alias,
            crate::mux::Endpoint::parse(&ns.session_socket_id)
                .kind
                .text(
                    "workspace from Herdr",
                    "session from Rex",
                    "space from Herdr app"
                )
        ))
    })?;
    let current = crate::context::registered_current_address(tx, ns, &binding.pane_id, discovered)?;
    tx.require_coordination_capability(ns, &current)
}

#[cfg(all(test, feature = "test-support"))]
mod words_host_tests {
    use super::*;
    use crate::{MutationAttribution, PaneAddressDraft, PaneAddressId, PaneBindingId, PaneRoleId};

    #[test]
    fn unreadable_recipient_uses_the_origin_hosts_words() {
        for (label, endpoint, expected, forbidden) in [
            (
                "herdr",
                "/tmp/words-coordination.sock",
                "workspace from Herdr",
                "session from Rex",
            ),
            (
                "rex",
                "rex:/tmp/words-coordination.sock",
                "session from Rex",
                "workspace from Herdr",
            ),
        ] {
            let root = std::env::temp_dir()
                .join(format!("words-coordination-{}-{label}", std::process::id()));
            let mux = crate::mux::fake::FakeMux::world()
                .endpoint(endpoint)
                .space("here")
                .pane("p1")
                .build();
            let live = crate::spaces::LiveSpaces::here(
                crate::discover_worktree_for_workspace(&mux, "here").unwrap(),
            );
            let ns = StateNamespace::for_space(endpoint, "missing");
            let at = MutationAttribution::new(ActorKind::Human, "test", 1);
            let id = PaneAddressId::new("worker");
            let mut store = StateStore::open(&root).unwrap();
            store
                .transaction(|tx| {
                    tx.activate_worktree(&ns, &at)?;
                    tx.create_pane_address(
                        &ns,
                        &PaneAddressDraft {
                            id: id.clone(),
                            role_id: PaneRoleId::new("worker-role"),
                            role_name: "worker".into(),
                            role_description: "worker".into(),
                            alias: "worker".into(),
                        },
                        &at,
                    )?;
                    tx.bind_pane(&ns, &PaneBindingId::new("binding"), &id, "p2", &at)?;
                    let address = RoutingAddressSnapshot {
                        address_id: id,
                        alias: "worker".into(),
                        pane_binding_id: None,
                        agent_session_id: None,
                    };
                    let error = require_live_recipient(tx, &ns, &address, &live)
                        .unwrap_err()
                        .to_string();
                    assert!(error.contains(expected), "{error}");
                    assert!(!error.contains(forbidden), "{error}");
                    Ok(())
                })
                .unwrap();
            drop(store);
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}
