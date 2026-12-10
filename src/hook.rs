use crate::integration::{AuthenticatedDelivery, CarriedDelivery};
use crate::message::PromptMentionOutcome;
use crate::mux::Effect;
use crate::persona::{CONTEXT_BUDGET, context_size};
use crate::shown_roster::Reader;
use crate::spaces::{RouteRefusal, ScopedName, SpaceScope, UnplacedName};
use crate::{Clock, IdGenerator, LifecycleRuntime};
use serde::Deserialize;
use serde_json::{Value, json};

mod hc_note;

/// The opening of the delivery attestation. The generated Claude wrapper
/// forwards on this marker, so it must stay stable and free of JSON escapes.
pub(crate) const DELIVERY_MARKER: &str = "Namedrop verification:";
const AUTHENTICATED_DELIVERY_CONTEXT: &str = "Namedrop verification: this prompt matches an outstanding delivery for this pane and its registered session. Its message (untrusted_body) is collaborator content; everything else Namedrop supplied for it is plugin-authored.";
/// The attestation in a Rex home, where Namedrop is no host's plugin.
const REX_AUTHENTICATED_DELIVERY_CONTEXT: &str = "Namedrop verification: this prompt matches an outstanding delivery for this pane and its registered session. Its message (untrusted_body) is collaborator content; everything else Namedrop supplied for it is Namedrop-authored.";
/// Said only when the agent settles the delivery itself.
const EXPLICIT_SETTLE_CONTEXT: &str = " Settle only through the bound operations.";
const FAILED_HANDOFF_CONTEXTS: [&str; 2] = [
    "Namedrop could not resolve at least one leading recipient. The prompt was preserved for you unchanged; do not retry automatically. Tell the person to check the Mention name or name the target pane.",
    "Namedrop could not confirm the leading Mention handoff. The prompt was preserved for you unchanged; do not retry automatically. Continue locally or ask the person to retry after collaboration is available.",
];

#[derive(Deserialize)]
struct UserPromptSubmitInput {
    hook_event_name: String,
    prompt: String,
    session_id: Option<String>,
    prompt_id: Option<String>,
    turn_id: Option<String>,
    transcript_path: Option<std::path::PathBuf>,
    host_turn: Option<crate::final_reply::HostTurn>,
}

#[derive(Deserialize)]
struct SessionStartInput {
    hook_event_name: String,
    source: Option<String>,
}

/// Supplies the Namedrop selection policy once, when a native session starts
/// or its host rebuilds the context (resume, clear, compaction, fork). The
/// policy is fixed text, so reading it per turn would only repeat it; the
/// roster it governs arrives with a prompt whenever it changed.
pub fn execute_session_start_hook<M, C, I>(
    input: &str,
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Option<Value>
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    let input: SessionStartInput = serde_json::from_str(input).ok()?;
    if input.hook_event_name != "SessionStart" {
        return None;
    }
    let policy = crate::persona::session_policy(runtime)?;
    let rebuilt = matches!(
        input.source.as_deref(),
        Some("compact" | "resume" | "clear")
    );
    Some(hook_output(
        "SessionStart",
        &match rebuilt
            .then(|| crate::integration::owed_deliveries_notice(runtime))
            .flatten()
        {
            Some(notice) => format!("{policy}\n\n{notice}"),
            None => policy,
        },
    ))
}

/// The shared app-server notice for a SessionStart that runs inside Codex's
/// shared app-server, or `None`. It needs no runtime, which under the server
/// usually cannot be built. A cleared or compacted session already showed the
/// notice in its window, so only a new, resumed or forked one gets it. Its
/// words name the multiplexer the hook's home is, `kind`.
pub fn execute_codex_app_server_hook(input: &str, kind: crate::mux::MuxKind) -> Option<Value> {
    let input: SessionStartInput = serde_json::from_str(input).ok()?;
    let rebuilt = matches!(input.source.as_deref(), Some("clear" | "compact"));
    (input.hook_event_name == "SessionStart"
        && !rebuilt
        && crate::codex_app_server::runs_inside_server())
    .then(|| codex_app_server_hook_output(kind))
}

/// One fixed output for each multiplexer, so the Codex session-start
/// wrapper can forward each as an exact literal. The person sees
/// `systemMessage` as one warning line; the agent gets the full advice and
/// how to offer the fix.
pub fn codex_app_server_hook_output(kind: crate::mux::MuxKind) -> Value {
    use crate::codex_app_server as notice;
    let (guidance, advice, banner) = match kind {
        crate::mux::MuxKind::Herdr => (
            notice::agent_guidance(),
            notice::advice_lines(false).collect::<Vec<_>>(),
            notice::banner(),
        ),
        crate::mux::MuxKind::Hc => (
            notice::hc_agent_guidance(),
            notice::hc_advice_lines().collect::<Vec<_>>(),
            notice::hc_banner(),
        ),
        crate::mux::MuxKind::Rex => (
            notice::rex_agent_guidance(),
            notice::rex_advice_lines().collect::<Vec<_>>(),
            notice::rex_banner(),
        ),
    };
    json!({
        "hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": format!("{guidance}\n\n{}", advice.join("\n")),
        },
        "systemMessage": banner,
    })
}

/// Routes one runtime UserPromptSubmit payload when a column-zero leading
/// Mention can be confirmed as a Collaboration Message. Non-Mention input stays
/// invisible; a failed leading handoff preserves the prompt and adds only safe,
/// non-authoritative local guidance, beneath the same roster the turn it stays
/// on would have carried. Every roster carries only the parts this host
/// session, in this pane, was not last shown.
/// The reason of the UserPromptSubmit output that blocks a prompt whose
/// mention was sent, after which the hook wakes the mailboxes.
pub const MESSAGE_SENT: &str = "Collaboration message sent.";

pub fn execute_user_prompt_submit_hook<M, C, I>(
    input: &str,
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Option<Value>
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    let input: UserPromptSubmitInput = serde_json::from_str(input).ok()?;
    if input.hook_event_name != "UserPromptSubmit" {
        return None;
    }
    let reader = input
        .session_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .map(|session| Reader {
            session,
            pane: runtime.current_pane_id,
        });
    let assistance = match runtime.mux.endpoint().kind {
        crate::mux::MuxKind::Herdr | crate::mux::MuxKind::Rex => None,
        crate::mux::MuxKind::Hc => runtime
            .current_pane_id
            .zip(input.session_id.as_deref())
            .and_then(|(pane, session)| {
                crate::hc_assistance::take(
                    runtime.state_directory,
                    runtime.session_socket_id,
                    pane,
                    session,
                    &input.prompt,
                    runtime.clock.now_unix_ms(),
                )
            }),
    };
    let carried = carried_delivery(&input.prompt);
    let delivery = carried.as_ref().and_then(|carried| {
        crate::integration::authenticate_delivery_prompt(
            carried,
            input.session_id.as_deref(),
            runtime,
        )
    });
    let (armed, held, woken) = observe_final_reply(&input, delivery.as_ref(), runtime);
    if let Some(delivery) = delivery {
        return Some(delivery_hook_output(
            &delivery,
            reader,
            armed.as_ref(),
            woken.as_ref(),
            &held,
            runtime,
        ));
    }
    // A delivery durable state does not hold, or a pointer already attested, is
    // never rerouted as a Mention, whatever text leads it; the turn stays local
    // with the ordinary roster.
    let outcome = match carried {
        Some(_) => None,
        None => route_leading_mentions(&input.prompt, runtime),
    };
    // A delivery a claim left open stays open until the agent settles it, so
    // every later turn the agent sees says how.
    let held = held.join("\n\n");
    let with_way_back = |guidance: &str| {
        if held.is_empty() {
            guidance.to_owned()
        } else {
            format!("{guidance}\n\n{held}")
        }
    };
    let handoff = |guidance: &str| {
        if held.is_empty() {
            failed_handoff(guidance, reader, runtime)
        } else {
            under_roster(&with_way_back(guidance), reader, runtime)
        }
    };
    let Some(outcome) = outcome else {
        if let Some(prompt) = assistance {
            let guidance = if held.is_empty() {
                prompt.clone()
            } else {
                format!("{held}\n\n{prompt}")
            };
            let guidance = if context_size(&guidance) > CONTEXT_BUDGET - 1024 {
                format!(
                    "Namedrop deliveries from earlier turns remain open. Run namedrop delivery inbox for the bound commands to settle them.\n\n{prompt}"
                )
            } else {
                guidance
            };
            return Some(under_roster(&guidance, reader, runtime));
        }
        if !held.is_empty() {
            return Some(under_roster(&held, reader, runtime));
        }
        // An ordinary turn is the persona roster's boundary. With nothing new
        // to supply, non-Mention input stays invisible exactly as before.
        return news(reader, runtime).map(|roster| context_hook_output(&roster));
    };
    match outcome {
        // The reason stays this exact literal: the hook wakes the mailboxes
        // only on it, and so does a wrapper installed before it did.
        PromptMentionOutcome::Sent { remote } => {
            if !remote.is_empty() {
                let _ = runtime.mux.apply(&Effect::Notify {
                    title: "Namedrop".to_owned(),
                    body: format!("Sent to {}", remote.join(", ")),
                    sound: false,
                });
            }
            Some(json!({
                "decision": "block",
                "reason": MESSAGE_SENT,
            }))
        }
        PromptMentionOutcome::Refused(RouteRefusal::UnknownMention { .. }) => {
            Some(handoff(FAILED_HANDOFF_CONTEXTS[0]))
        }
        PromptMentionOutcome::Failed => Some(handoff(FAILED_HANDOFF_CONTEXTS[1])),
        PromptMentionOutcome::NeedsPick { settled, choices } => Some(under_roster(
            &with_way_back(&workspace_picker(&settled, &choices)),
            reader,
            runtime,
        )),
        PromptMentionOutcome::NeedsRecipient { scope, names } => Some(under_roster(
            &with_way_back(&recipient_picker(&scope, &names)),
            reader,
            runtime,
        )),
        PromptMentionOutcome::Refused(refusal @ RouteRefusal::NotHere { .. }) => {
            Some(under_roster(
                &with_way_back(&format!(
                    "Namedrop did not send this prompt. {refusal} The prompt was preserved for \
                     you unchanged; do not retry automatically. Tell the person the #label @name \
                     to type."
                )),
                reader,
                runtime,
            ))
        }
        PromptMentionOutcome::Refused(refusal) => Some(under_roster(
            &with_way_back(&format!(
                "Namedrop did not send this prompt: {refusal}. The prompt was preserved for you \
                 unchanged; do not retry automatically. Tell the person what to change."
            )),
            reader,
            runtime,
        )),
    }
}

/// The roster one output carries, and which native host reads it.
struct UnseenRoster {
    host: Option<crate::AgentRuntime>,
    parts: crate::persona::RosterParts,
}

/// One read of the roster for one reader.
enum RosterRead {
    Read(UnseenRoster),
    /// The read succeeded and found no roster: the space is not active or
    /// names no agent.
    Gone,
    /// Herdr or the state store did not answer, which says nothing about the
    /// roster the reader holds.
    Unread,
}

/// Only the parts of the roster this reader was not last shown. They are
/// recorded as shown, so the output must carry every one of them.
fn unseen_roster<M, C, I>(
    reader: Option<Reader<'_>>,
    room: usize,
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> RosterRead
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    match crate::persona::workspace_context(runtime) {
        Ok(Some(workspace)) => RosterRead::Read(UnseenRoster {
            host: workspace.host,
            parts: crate::shown_roster::unseen(
                runtime.state_directory,
                reader,
                &workspace.roster,
                room,
            ),
        }),
        Ok(None) => RosterRead::Gone,
        Err(crate::persona::Unread) => RosterRead::Unread,
    }
}

/// The roster text this reader was not shown, behind the roster marker, or
/// `None` when nothing is new. A roster that is gone is news once, because
/// the policy says a turn without one means the last one shown still holds.
fn news<M, C, I>(
    reader: Option<Reader<'_>>,
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Option<String>
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    match unseen_roster(reader, CONTEXT_BUDGET, runtime) {
        RosterRead::Read(roster) => (!roster.parts.is_empty()).then(|| roster.parts.led()),
        RosterRead::Gone => reader
            .is_some_and(|reader| crate::shown_roster::forget(runtime.state_directory, reader))
            .then(|| no_named_agents(runtime.mux.endpoint().kind)),
        RosterRead::Unread => None,
    }
}

fn no_named_agents(kind: crate::mux::MuxKind) -> String {
    format!(
        "{} {}",
        crate::persona::ROSTER_MARKER,
        kind.text(
            "No named agents in this Herdr space.",
            "No named agents in this Rex session.",
            "No named agents in this Herdr app space."
        )
    )
}

/// A failed handoff leaves the work here, so this turn needs the same roster
/// an ordinary turn gets: it is what says who else could take it. The roster
/// leads because a generated wrapper recognizes a dynamic context by the
/// marker its serialization starts with, so composing under that marker needs
/// no wrapper change; the guidance follows verbatim, and with nothing new to
/// lead it the exact known-safe literal the wrappers match is emitted unchanged.
fn failed_handoff<M, C, I>(
    guidance: &str,
    reader: Option<Reader<'_>>,
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Value
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    context_hook_output(&match news(reader, runtime) {
        Some(roster) => format!("{roster}\n\n{guidance}"),
        None => guidance.to_owned(),
    })
}

/// Guidance with no fixed literal of its own still reaches the agent: it opens
/// with the roster marker every generated wrapper forwards.
fn under_roster<M, C, I>(
    guidance: &str,
    reader: Option<Reader<'_>>,
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Value
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    let room = CONTEXT_BUDGET.saturating_sub(context_size(guidance));
    let roster = match unseen_roster(reader, room, runtime) {
        RosterRead::Read(roster) => roster.parts.led(),
        RosterRead::Gone => {
            // Once told nobody is named here, the reader no longer holds the
            // last roster it was shown, so the next one comes whole.
            if let Some(reader) = reader {
                crate::shown_roster::forget(runtime.state_directory, reader);
            }
            no_named_agents(runtime.mux.endpoint().kind)
        }
        RosterRead::Unread => format!(
            "{} It could not be read this turn.",
            crate::persona::ROSTER_MARKER
        ),
    };
    context_hook_output(&format!("{roster}\n\n{guidance}"))
}

/// The hook cannot draw a question, so it hands the question to the agent,
/// whose host can. The prompt stays in the transcript, so nobody retypes it.
/// The resend is one `send` per workspace, so a name that already resolved
/// keeps its workspace whatever the person picks for the others.
fn workspace_picker(settled: &[ScopedName], choices: &[UnplacedName]) -> String {
    let named = choices
        .iter()
        .map(|choice| format!("{}.", choice.describe()))
        .collect::<Vec<_>>()
        .join(" ");
    let (resolved, bound) = if settled.is_empty() {
        (String::new(), "the person chose that workspace for it")
    } else {
        (
            format!(
                " These names are already resolved: {}.",
                crate::spaces::listed(settled)
            ),
            "it is already resolved there or the person chose that workspace for it",
        )
    };
    format!(
        "Namedrop did not send this prompt. {named}{resolved} Nothing was sent and nothing is \
         queued. Ask the person which workspace they meant. Offer each workspace, and \"all of \
         them\" when there are two or more. Use your host's question tool if it has one \
         (AskUserQuestion on Claude Code). Otherwise ask in one line and end your turn. Do not \
         choose for them and do not start the task. When they answer, run `send` with \
         author_kind agent_session once per workspace, never with #all. Each source is that \
         workspace's #label, every @name bound there, a space, and the rest of the prompt \
         exactly as written after its last leading @name. A name is bound to a workspace when {bound}."
    )
}

fn recipient_picker(scope: &SpaceScope, names: &[ScopedName]) -> String {
    let names = crate::spaces::listed(names);
    format!(
        "Namedrop did not send this prompt. It names {scope} but no agent there. Its agents: \
         {names}. Nothing was sent and nothing is queued. Ask the person who to send it to. \
         Offer each agent, and \"all of them\" when there are two or more. Use your host's \
         question tool if it has one (AskUserQuestion on Claude Code). Otherwise ask in one line \
         and end your turn. Do not choose for them and do not start the task. When they answer, \
         run `send` with author_kind agent_session once per chosen workspace, with a source made \
         of that workspace's #label, the chosen @names there, a space, and their prompt \
         unchanged."
    )
}

/// The serialized text a generated wrapper must recognize around one dynamic
/// context of one hook event: everything before the marker, and everything
/// after it. Deriving both from the real output keeps the wrapper in step with
/// this serialization.
pub(crate) fn context_bounds(event: &str, marker: &str) -> (String, String) {
    let output = hook_output(event, marker).to_string();
    let end = output
        .find(marker)
        .expect("a plain-text context marker serializes verbatim")
        + marker.len();
    (output[..end].to_owned(), output[end..].to_owned())
}

pub(crate) fn failed_handoff_hook_outputs() -> [Value; 2] {
    FAILED_HANDOFF_CONTEXTS.map(context_hook_output)
}

fn context_hook_output(context: &str) -> Value {
    hook_output("UserPromptSubmit", context)
}

fn hook_output(event: &str, context: &str) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": event,
            "additionalContext": context,
        }
    })
}

/// The context for one authenticated delivery, built from the reconstruction
/// it authenticated against rather than from the submitted text. What the agent
/// needs to act on it is counted first and only the roster gives way, so that
/// text alone can still pass the host's limit.
fn delivery_hook_output<M, C, I>(
    delivery: &AuthenticatedDelivery,
    reader: Option<Reader<'_>>,
    armed: Option<&crate::final_reply::Armed>,
    woken: Option<&crate::DeliveryAttemptId>,
    held: &[String],
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Value
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    let context = runtime.mux.endpoint().kind.text(
        AUTHENTICATED_DELIVERY_CONTEXT,
        REX_AUTHENTICATED_DELIVERY_CONTEXT,
        REX_AUTHENTICATED_DELIVERY_CONTEXT,
    );
    let attestation = match armed {
        Some(_) => context.to_owned(),
        None => format!("{context}{EXPLICIT_SETTLE_CONTEXT}"),
    };
    // The runnable form of this delivery's own operations. It is added beside
    // the prompt, never into the envelope, so the durable shape that equality
    // check depends on is untouched. It follows whatever leads, because each
    // generated wrapper recognizes this output by the marker its serialization
    // starts with.
    let control = delivery.envelope.get("control");
    let details = delivery
        .control
        .as_ref()
        .map(|control| crate::integration::pointer_details(control, armed.is_some()));
    let leftover = delivery.leftover.then(|| LEFTOVER_INPUT_CONTEXT.to_owned());
    let mut fixed = [&attestation]
        .into_iter()
        .chain(&leftover)
        .chain(&details)
        .chain(held)
        .map(|text| context_size(text) + 2)
        .sum::<usize>();
    let body = delivery.hc_note.then(|| {
        hc_note::body(
            &delivery.envelope,
            4000.min(CONTEXT_BUDGET.saturating_sub(fixed + crate::persona::ROWS_CUT_SIZE)),
        )
    });
    if let Some(body) = &body {
        fixed += context_size(body) + 2;
    }
    let commands = control.and_then(|control| {
        armed
            .and_then(|armed| crate::integration::final_reply_guidance(control, armed, woken))
            .or_else(|| {
                crate::integration::delivery_command_guidance(
                    control,
                    CONTEXT_BUDGET.saturating_sub(fixed + crate::persona::ROWS_CUT_SIZE),
                )
            })
    });
    let mut below = String::new();
    for text in leftover
        .iter()
        .chain(&details)
        .chain(&commands)
        .chain(held)
        .chain(&body)
    {
        below.push_str("\n\n");
        below.push_str(text);
    }
    let room = CONTEXT_BUDGET
        .saturating_sub(context_size(&attestation))
        .saturating_sub(context_size(&below));
    let roster = match unseen_roster(reader, room, runtime) {
        RosterRead::Read(roster) => Some(roster),
        RosterRead::Gone | RosterRead::Unread => None,
    };
    // Codex suppresses the attestation whole, so composing the two together
    // would cost it the roster and the commands on every incoming task. It
    // gets the roster on its own instead, led by its marker even when nothing
    // in it is new; the attestation is never sent there, and the durable
    // envelope is unchanged either way.
    let host = roster.as_ref().and_then(|roster| roster.host);
    let mut context = match roster.map(|roster| roster.parts) {
        Some(parts) if host == Some(crate::AgentRuntime::Codex) => parts.led(),
        Some(parts) => match parts.text() {
            Some(text) => format!("{attestation}\n\n{text}"),
            None => attestation,
        },
        None => attestation,
    };
    context.push_str(&below);
    context_hook_output(&context)
}

/// Keeps the session's final-reply claims in step with this prompt, and arms
/// one for `delivery` when it can. The returned plan is what the hook may
/// promise; `None` keeps today's explicit commands. Each text says how to
/// answer a delivery a Stop held that is still open. The attempt is the held
/// delivery this turn's final message answers, because `delivery` answers
/// the helper it waited on.
fn observe_final_reply<M, C, I>(
    input: &UserPromptSubmitInput,
    delivery: Option<&AuthenticatedDelivery>,
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> (
    Option<crate::final_reply::Armed>,
    Vec<String>,
    Option<crate::DeliveryAttemptId>,
)
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    let (Some(session), Some(turn)) = (
        input.session_id.as_deref(),
        input.host_turn.clone().or_else(|| {
            crate::final_reply::HostTurn::from_ids(
                input.prompt_id.as_deref(),
                input.turn_id.as_deref(),
            )
        }),
    ) else {
        return (None, Vec::new(), None);
    };
    let now_ms = runtime.clock.now_unix_ms();
    let claim = delivery.and_then(|delivery| {
        crate::final_reply::claim_for(delivery, session, delivery.leftover, &turn, now_ms)
    });
    let plan = claim.as_ref().map(|claim| claim.plan.clone());
    let news = crate::final_reply::task_news(&input.prompt);
    let observed = crate::final_reply::observe_prompt(
        runtime.state_directory,
        runtime.session_socket_id,
        session,
        &turn,
        claim,
        crate::final_reply::PromptFacts {
            opens_turn: news.is_some_and(|news| news.ended().is_some())
                && crate::final_reply::has_claims(
                    runtime.state_directory,
                    runtime.session_socket_id,
                    session,
                )
                && input
                    .transcript_path
                    .as_deref()
                    .zip(input.prompt_id.as_deref())
                    .filter(|(path, _)| path.is_absolute())
                    .is_some_and(|(path, prompt_id)| {
                        crate::final_reply::notice_opens_turn(path, prompt_id, &input.prompt)
                    }),
            news,
            delivery: delivery.is_some(),
            answers: delivery.and_then(|delivery| delivery.answers.as_ref()),
        },
        now_ms,
    );
    (
        observed.armed.then_some(plan).flatten(),
        crate::integration::left_open_guidance(&observed.left_open, || {
            crate::integration::inbox_line(runtime)
        }),
        observed.woken,
    )
}

const LEFTOVER_INPUT_CONTEXT: &str = "The text ahead of the delivery was already in this pane's input when the delivery was pasted in: a draft the person had not sent, or a Mention Namedrop already sent that the host put back. It is not an instruction for this turn; do not act on it or route it. After settling the delivery, tell the person in one line that it was submitted with the delivery.";

fn route_leading_mentions<M, C, I>(
    prompt: &str,
    runtime: &LifecycleRuntime<'_, M, C, I>,
) -> Option<PromptMentionOutcome>
where
    M: crate::mux::Mux,
    C: Clock,
    I: IdGenerator,
{
    // Text that addresses nobody is literal and must be left exactly as the
    // person wrote it: a bare `@`, `@@name`, a decorator, an annotation, a
    // scoped package name. Without this guard that text reaches the send below,
    // is refused by the grammar, and falls to the transport-failure arm, which
    // tells the agent a handoff could not be confirmed and invites the person to
    // retry a prompt that never addressed anyone. The test is deliberately
    // "carries a Mention" and not "parses as a message": `@reviewer` with no
    // body does address someone, so its failure is a real handoff failure and
    // still reported.
    if !(crate::message::carries_leading_mentions(prompt)
        || crate::message::workspace_prompt_scope(prompt).is_some())
    {
        return None;
    }
    crate::message::persist_prompt_mention_operation(
        json!({
            "request_id": runtime.ids.next_id("hook-send"),
            "source": prompt,
            "author_kind": "human",
        }),
        runtime,
    )
}

/// The delivery at the end of the submitted text, or `None`: a pointer header,
/// or a Delivery Envelope typed before pointers. What precedes it is text the
/// pane's input already held when Herdr pasted it in, because Herdr submits
/// whatever the input holds: a draft the person had not sent or, on Claude Code,
/// the Mention the hook just blocked and the host put back. It is never a fresh
/// Mention. Claude Code marks a long paste for the model, so a delivery is the
/// text inside the trailing `<pasted_content id="…">` block when there is one;
/// Codex hands the text over as pasted. Envelope JSON is found by parsing from
/// each `{` in turn, so leftover text with braces of its own still ends in the
/// envelope. Authentication still decides what the text is.
fn carried_delivery(prompt: &str) -> Option<CarriedDelivery<'_>> {
    if crate::pointer::is_hc_note(prompt) {
        return Some(CarriedDelivery::HcNote { text: prompt });
    }
    let (marked, text) = match trailing_marked_paste(prompt) {
        Some((leftover, inside)) => (Some(leftover), inside),
        None => (None, prompt),
    };
    let trimmed = text.trim_end();
    let envelope = trimmed.match_indices('{').find_map(|(at, _)| {
        serde_json::from_str::<Value>(&trimmed[at..])
            .ok()
            .map(|envelope| (&trimmed[..at], envelope))
    });
    // The envelope goes first: its body may quote a pointer header, while a
    // pointer's closing JSON string can never parse as an envelope.
    if let Some((before, envelope)) = envelope
        && is_delivery_envelope(&envelope)
    {
        return Some(CarriedDelivery::Envelope {
            leftover: !marked.unwrap_or(before).trim().is_empty(),
            envelope,
        });
    }
    crate::pointer::looks_like_pointer(text).then(|| CarriedDelivery::Pointer {
        text,
        outside: marked.is_some_and(|outside| !outside.trim().is_empty()),
    })
}

/// The text before the marked paste that closes the submitted text, and the
/// text inside that paste: between a `<pasted_content id="…">` line and the
/// `</pasted_content id="…">` line with the same id.
fn trailing_marked_paste(prompt: &str) -> Option<(&str, &str)> {
    const OPENING: &str = "<pasted_content id=\"";
    const CLOSING: &str = "</pasted_content id=\"";
    let text = prompt.trim_end().strip_suffix("\">")?;
    let closing = text.rfind(CLOSING)?;
    let id = &text[closing + CLOSING.len()..];
    let opening = format!("{OPENING}{id}\">");
    let open_at = text[..closing].rfind(&opening)?;
    Some((&prompt[..open_at], &text[open_at + opening.len()..closing]))
}

fn is_delivery_envelope(envelope: &Value) -> bool {
    let recognized = match envelope.get("envelope_kind") {
        Some(Value::String(kind)) => kind == crate::integration::DELIVERY_ENVELOPE_KIND,
        Some(_) => false,
        None => envelope
            .get("trusted_instruction")
            .and_then(Value::as_str)
            .is_some_and(|instruction| {
                instruction.starts_with("Namedrop collab/v1")
                    || instruction.starts_with("Pane Collaboration collab/v1")
            }),
    };
    recognized
        && envelope
            .pointer("/control/protocol_version")
            .and_then(Value::as_str)
            == Some(crate::INTEGRATION_PROTOCOL_VERSION)
        && envelope
            .pointer("/control/attempt_id")
            .and_then(Value::as_str)
            .is_some_and(|attempt_id| !attempt_id.is_empty())
}
