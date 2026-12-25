use super::{HcMux, wire};
use crate::mux::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

const INPUT_BUDGET: Budget = Budget {
    timeout: Duration::from_secs(65),
    max_output_bytes: 1024 * 1024,
};

#[derive(Deserialize)]
struct Sent {
    status: Option<String>,
    started: Option<bool>,
    #[serde(rename = "turn")]
    _turn: u64,
}

enum Target {
    Prompt,
    Line,
    Keys,
}

#[derive(Debug, PartialEq)]
enum Ready {
    Idle,
    Done,
}

impl HcMux {
    pub(super) fn send_input(
        &self,
        pane: &PaneId,
        kind: InputKind<'_>,
        note_owner: Option<crate::pane_effects::HcNoteOwner<'_>>,
    ) -> InputOutcome {
        if let Err(error) = wire::local_terminal(pane.as_str()) {
            return InputOutcome::Refused(error.to_string());
        }
        if let InputKind::Line(line) = kind
            && line.contains(['\n', '\r'])
        {
            return InputOutcome::Refused("A Herdr app terminal line holds a line break".into());
        }
        let terminal = match self.socket.terminal_get(pane.as_str()) {
            Ok(terminal) if terminal.state == "live" => terminal,
            Ok(_) => return declined(Retry::OnEvent, "Herdr app terminal is no longer live"),
            Err(error) => return before_input(error),
        };
        let mut saved_doctor_request = None;
        let (method, params, target) = match kind {
            InputKind::Prompt(request) => {
                let ready = match prompt_gate(&self.endpoint, &terminal, request.expect) {
                    Ok(ready) => ready,
                    Err(outcome) => return outcome,
                };
                let params = match ready {
                    Ready::Idle => {
                        json!({"terminal":pane.as_str(),"text":request.text,"if":"idle"})
                    }
                    Ready::Done => {
                        let Some(owner) = note_owner else {
                            return declined(
                                Retry::OnEvent,
                                "Herdr app agent is done and can only take an owned note now",
                            );
                        };
                        let note = match owner {
                            crate::pane_effects::HcNoteOwner::Delivery => {
                                crate::pointer::hc_done_note(request.text)
                            }
                            crate::pane_effects::HcNoteOwner::DoctorAssistance(_) => {
                                Some(crate::hc_assistance::note(request.text))
                            }
                        };
                        let Some(note) = note.filter(|note| crate::pointer::shell_inert(note))
                        else {
                            return InputOutcome::Refused("Invalid Herdr app message note".into());
                        };
                        let current = match self.socket.terminal_get(pane.as_str()) {
                            Ok(current) => current,
                            Err(error) => return before_input(error),
                        };
                        if !same_program(&terminal, &current) {
                            return declined(Retry::OnEvent, "Herdr app agent session changed");
                        }
                        match prompt_gate(&self.endpoint, &current, request.expect) {
                            Ok(Ready::Done) => (),
                            Ok(Ready::Idle) => {
                                return declined(Retry::OnEvent, "Herdr app agent session changed");
                            }
                            Err(outcome) => return outcome,
                        }
                        if let crate::pane_effects::HcNoteOwner::DoctorAssistance(destination) =
                            owner
                        {
                            let SessionClaim::Reported(session) = &request.expect.session else {
                                return InputOutcome::Refused(
                                    "Doctor requires the agent's session identity".into(),
                                );
                            };
                            if let Err(error) = crate::hc_assistance::save(
                                &destination.state_directory,
                                &destination.endpoint,
                                pane.as_str(),
                                session.as_str(),
                                request.text,
                                destination.now_ms,
                            ) {
                                return declined(Retry::AfterDelay, &error.to_string());
                            }
                            saved_doctor_request = Some(destination);
                        }
                        json!({"terminal":pane.as_str(),"text":note})
                    }
                };
                ("terminal.send", params, Target::Prompt)
            }
            InputKind::Line(line) => (
                "terminal.send",
                json!({"terminal":pane.as_str(),"text":one_line(line)}),
                Target::Line,
            ),
            InputKind::Keys { recipient, keys } => {
                if recipient == Recipient::Agent
                    && (!terminal.reported
                        || super::read::pane_facts_bound(terminal.clone(), &self.endpoint)
                            .ok()
                            .and_then(|facts| facts.agent)
                            .is_none_or(|agent| agent.kind == AgentKind::Unreported))
                {
                    return declined(Retry::OnEvent, "Herdr app terminal has no reported agent");
                }
                let keys: Vec<_> = keys.iter().map(key_name).collect();
                (
                    "terminal.keys",
                    json!({"terminal":pane.as_str(),"keys":keys}),
                    Target::Keys,
                )
            }
        };
        let outcome = match self.socket.call_raw(method, params, INPUT_BUDGET, None) {
            Err(error) => InputOutcome::Ambiguous(error.to_string()),
            Ok(Err(error)) => rejected(&error),
            Ok(Ok(result)) => accepted(target, result),
        };
        let definite_rejection = match &outcome {
            InputOutcome::Declined(_, why) | InputOutcome::Refused(why) => Some(why),
            InputOutcome::Delivered | InputOutcome::Ambiguous(_) => None,
        };
        if let (Some(destination), Some(why)) = (saved_doctor_request, definite_rejection)
            && let Err(error) = crate::hc_assistance::clear(
                &destination.state_directory,
                &destination.endpoint,
                pane.as_str(),
            )
        {
            return InputOutcome::Refused(format!(
                "{why}; could not clear Doctor request: {error}"
            ));
        }
        outcome
    }
}

fn prompt_gate(
    endpoint: &Endpoint,
    terminal: &wire::Terminal,
    expect: &AgentIdentity,
) -> Result<Ready, InputOutcome> {
    if !terminal.reported {
        return Err(declined(
            Retry::OnEvent,
            "Herdr app agent has not reported yet",
        ));
    }
    let Some(status) = &terminal.status else {
        return Err(declined(
            Retry::OnEvent,
            "Herdr app terminal has no agent status",
        ));
    };
    if status.app.as_deref().is_none_or(str::is_empty) {
        return Err(declined(
            Retry::OnEvent,
            "Herdr app terminal has no reported agent",
        ));
    }
    if matches!(status.kind, Some(wire::StatusKind::Auth)) {
        return Err(declined(
            Retry::OnEvent,
            "Herdr app agent requires authentication",
        ));
    }
    if terminal.foreground.is_none() {
        return Err(declined(
            Retry::OnEvent,
            "Herdr app agent has no live program",
        ));
    }
    let facts = super::read::pane_facts_bound(terminal.clone(), endpoint).map_err(before_input)?;
    if facts
        .agent
        .as_ref()
        .is_none_or(|actual| actual.kind != expect.kind || actual.session != expect.session)
    {
        return Err(declined(Retry::OnEvent, "Herdr app agent session changed"));
    }
    match status.state {
        wire::StatusState::Idle => Ok(Ready::Idle),
        wire::StatusState::Done => Ok(Ready::Done),
        wire::StatusState::Working | wire::StatusState::Blocked | wire::StatusState::Error => Err(
            declined(Retry::OnEvent, "Herdr app agent cannot take a prompt now"),
        ),
        wire::StatusState::Unknown(_) => Err(InputOutcome::Refused(
            "Herdr app agent reported an unknown state".into(),
        )),
    }
}

fn same_program(before: &wire::Terminal, after: &wire::Terminal) -> bool {
    after.state == "live"
        && after.reported
        && before.foreground.as_ref().map(|f| f.pid) == after.foreground.as_ref().map(|f| f.pid)
        && before.status.as_ref().and_then(|s| s.app.as_deref())
            == after.status.as_ref().and_then(|s| s.app.as_deref())
}

fn before_input(error: MuxError) -> InputOutcome {
    match error {
        MuxError::Gone(_, why) => declined(Retry::OnEvent, &why),
        MuxError::Timeout(why) | MuxError::Unavailable(why) => declined(Retry::AfterDelay, &why),
        MuxError::Protocol(why) | MuxError::TooLarge(why) => InputOutcome::Refused(why),
    }
}
fn declined(retry: Retry, why: &str) -> InputOutcome {
    InputOutcome::Declined(retry, why.into())
}
fn rejected(error: &Value) -> InputOutcome {
    let why = error["message"]
        .as_str()
        .unwrap_or("Herdr app input rejected");
    match error["data"]["kind"].as_str() {
        Some("status_mismatch" | "blocked" | "not_found" | "finished") => {
            declined(Retry::OnEvent, why)
        }
        Some("unavailable") => declined(Retry::AfterDelay, why),
        Some("cancelled" | "timeout" | "internal") | None => InputOutcome::Ambiguous(why.into()),
        Some("invalid_params" | "config" | "machine_unknown" | "needs_update") => {
            InputOutcome::Refused(why.into())
        }
        Some(_) => InputOutcome::Ambiguous(why.into()),
    }
}
fn accepted(target: Target, value: Value) -> InputOutcome {
    match target {
        Target::Keys => {
            if value.get("turn").and_then(Value::as_u64).is_some()
                && value
                    .get("status")
                    .is_some_and(|v| v.is_null() || v.is_string())
            {
                InputOutcome::Delivered
            } else {
                InputOutcome::Ambiguous("Invalid Herdr app keys reply".into())
            }
        }
        Target::Prompt | Target::Line => {
            let sent = match serde_json::from_value::<Sent>(value) {
                Ok(sent) => sent,
                Err(_) => return InputOutcome::Ambiguous("Invalid Herdr app send reply".into()),
            };
            match target {
                Target::Prompt if sent.status.is_some() && sent.started == Some(true) => {
                    InputOutcome::Delivered
                }
                Target::Prompt if sent.status.is_some() && sent.started == Some(false) => {
                    InputOutcome::Ambiguous(
                        "Herdr app agent did not start working after the prompt".into(),
                    )
                }
                Target::Prompt => {
                    InputOutcome::Ambiguous("Herdr app program changed during the send".into())
                }
                Target::Line => InputOutcome::Delivered,
                Target::Keys => unreachable!(),
            }
        }
    }
}
fn key_name(key: &Key) -> &'static str {
    match key {
        Key::Enter => "enter",
        Key::Escape => "esc",
        Key::CtrlC => "ctrl+c",
        Key::CtrlU => "ctrl+u",
        Key::Up => "up",
        Key::Down => "down",
    }
}
fn one_line(line: &str) -> String {
    line.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
