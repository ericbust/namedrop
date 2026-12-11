use crate::final_reply::HostTurn;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(crate) const SANDBOX_NOTE: &str = "Antigravity: run Namedrop commands normally in the sandbox; the hook carries them out. If a Namedrop command fails with a socket or permission error, report it instead of retrying with BypassSandbox.";
const SENT_CONTEXT: &str = "Namedrop already sent this message. Give only a one-line acknowledgement; do not carry out the request or send it again.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HookAdapter {
    Native,
    Antigravity,
}

#[derive(Default)]
pub struct HookOutput {
    pub value: Option<Value>,
    policy_marker: Option<PathBuf>,
}

impl From<Option<Value>> for HookOutput {
    fn from(value: Option<Value>) -> Self {
        Self {
            value,
            policy_marker: None,
        }
    }
}

impl HookOutput {
    pub fn write(self, adapter: HookAdapter, mut writer: impl Write) -> io::Result<()> {
        if let Some(value) = adapter.render(self.value) {
            serde_json::to_writer(&mut writer, &value)?;
            writer.flush()?;
            if let Some(marker) = self.policy_marker {
                use std::os::unix::fs::OpenOptionsExt;
                fs::create_dir_all(marker.parent().expect("policy directory"))?;
                match fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(marker)
                {
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AntigravityInput {
    hook_event_name: String,
    conversation_id: String,
    #[serde(default)]
    root_conversation_id: Option<String>,
    transcript_path: String,
    #[serde(default)]
    last_user_input: String,
    invocation_num: Option<u64>,
    initial_num_steps: Option<u64>,
    cwd: Option<String>,
    termination_reason: Option<String>,
    fully_idle: Option<bool>,
    continuation_active: Option<bool>,
    error: Option<String>,
}

impl HookAdapter {
    pub fn for_runtime(runtime: crate::AgentRuntime) -> Self {
        match runtime {
            crate::AgentRuntime::Antigravity => Self::Antigravity,
            crate::AgentRuntime::Codex | crate::AgentRuntime::ClaudeCode => Self::Native,
        }
    }

    pub fn from_name(name: Option<&str>) -> Self {
        match name {
            Some("antigravity") => Self::Antigravity,
            _ => Self::Native,
        }
    }

    pub(crate) fn registers_without_prompt(self, state: &Path, session: &str) -> bool {
        self == Self::Antigravity && crate::hook_runs::ran(state, session)
    }

    pub fn hooks_in_pane(self) -> bool {
        self != Self::Antigravity
            || crate::agy_modes::hook_mode(
                &crate::terminal::ancestor_pids(std::process::id()).collect::<Vec<_>>(),
            ) != crate::agy_modes::Mode::OutsidePane
    }

    pub fn blocks_prompt(self) -> bool {
        self == Self::Native
    }

    pub fn shows_update_notice(self) -> bool {
        self == Self::Native
    }

    pub fn deduplicate_prompt(self, state: &Path, socket: Option<&str>, input: &str) -> String {
        if self == Self::Antigravity
            && let Some(socket) = socket
            && let Ok(mut value) = serde_json::from_str::<Value>(input)
            && value["hook_event_name"] == "UserPromptSubmit"
            && let Some(session) = value["session_id"].as_str()
            && let Ok(turn) = serde_json::from_value::<HostTurn>(value["host_turn"].clone())
            && let Ok(bytes) = fs::read(crate::turn_phase::record_path(
                state,
                socket,
                session,
                "antigravity",
            ))
            && let Ok(record) = serde_json::from_slice::<Value>(&bytes)
            && serde_json::from_value::<HostTurn>(record.clone()).ok() == Some(turn)
            && record["prompt_hash"] == prompt_hash(&value)
        {
            value["hook_event_name"] = json!("PreInvocation");
            value["host_turn"] = Value::Null;
            return value.to_string();
        }
        input.to_owned()
    }

    /// A skipped event never reaches home resolution or a state writer.
    pub fn normalize(self, input: &str) -> Option<String> {
        if self == Self::Native {
            return Some(input.to_owned());
        }
        let input: AntigravityInput = serde_json::from_str(input).ok()?;
        if input.conversation_id.trim().is_empty()
            || input
                .root_conversation_id
                .as_ref()
                .is_some_and(|root| root != &input.conversation_id)
        {
            return None;
        }
        let (event, turn) = match input.hook_event_name.as_str() {
            "SessionStart" => ("SessionStart", None),
            "PreInvocation" if input.invocation_num == Some(0) => {
                let steps = input.initial_num_steps?;
                if user_input_at(&input.transcript_path, steps) {
                    (
                        "UserPromptSubmit",
                        Some(HostTurn::antigravity(&input.conversation_id, steps)),
                    )
                } else {
                    ("PreInvocation", None)
                }
            }
            "Stop"
                if input.termination_reason.as_deref() == Some("NO_TOOL_CALL")
                    && input.fully_idle == Some(true)
                    && input.continuation_active == Some(false)
                    && input.error.as_deref().is_none_or(str::is_empty) =>
            {
                ("Stop", None)
            }
            _ => return None,
        };
        Some(
            json!({
                "hook_event_name": event,
                "session_id": input.conversation_id,
                "transcript_path": input.transcript_path,
                "prompt": input.last_user_input,
                "cwd": input.cwd,
                "source": "resume",
                "host_turn": turn,
                "antigravity": true,
            })
            .to_string(),
        )
    }

    pub fn render(self, output: Option<Value>) -> Option<Value> {
        if self == Self::Native {
            return output;
        }
        let Some(output) = output else {
            return Some(json!({}));
        };
        let mut context = Vec::new();
        if let Some(text) = output["hookSpecificOutput"]["additionalContext"].as_str() {
            context.push(text);
        }
        if output["decision"] == "block" && output["reason"] == crate::MESSAGE_SENT {
            context.push(SENT_CONTEXT);
        }
        Some(if context.is_empty() {
            json!({})
        } else {
            json!({"injectSteps": [{"systemMessage": {"systemMessage": format!("{SANDBOX_NOTE}\n\n{}", context.join("\n\n"))}}]})
        })
    }

    pub fn record_turn(self, state: &Path, socket: Option<&str>, input: &str, routed: bool) {
        if self != Self::Antigravity {
            return;
        }
        let Some(socket) = socket else { return };
        let Ok(input) = serde_json::from_str::<Value>(input) else {
            return;
        };
        if input["hook_event_name"] != "UserPromptSubmit" {
            return;
        }
        let (Some(session), Ok(turn)) = (
            input["session_id"].as_str(),
            serde_json::from_value::<HostTurn>(input["host_turn"].clone()),
        ) else {
            return;
        };
        let path = crate::turn_phase::record_path(state, socket, session, "antigravity");
        if fs::create_dir_all(path.parent().expect("turn directory")).is_ok() {
            let mut record = serde_json::to_value(&turn).expect("turn serializes");
            if routed {
                record["prompt_hash"] = json!(prompt_hash(&input));
            }
            crate::turn_phase::write(&path, &record.to_string());
        }
        crate::turn_phase::record(
            state,
            socket,
            session,
            crate::turn_phase::TurnEdge::Prompt,
            crate::Clock::now_unix_ms(&crate::SystemClock),
        );
    }

    pub fn stopped_turn(self, state: &Path, socket: &str, session: &str) -> Option<HostTurn> {
        if self != Self::Antigravity {
            return None;
        }
        let path = crate::turn_phase::record_path(state, socket, session, "antigravity");
        let turn = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        match &turn {
            HostTurn::Antigravity { conversation, .. } if conversation == session => Some(turn),
            _ => None,
        }
    }

    pub fn execute_hook(
        self,
        state: &Path,
        socket: &str,
        input: &str,
        execute: impl FnOnce(&str) -> Option<Value>,
        session: impl FnOnce(&str) -> Option<Value>,
    ) -> HookOutput {
        if self == Self::Native {
            return execute(input).into();
        }
        let session_start = serde_json::from_str::<Value>(input)
            .is_ok_and(|input| input["hook_event_name"] == "SessionStart");
        self.record_turn(state, Some(socket), input, false);
        let value = if session_start { None } else { execute(input) };
        let routed = value.as_ref().is_some_and(|value| {
            value["decision"] == "block" && value["reason"] == crate::MESSAGE_SENT
        });
        if routed {
            self.record_turn(state, Some(socket), input, true);
        }
        let mut output = HookOutput::from(value);
        if let Some((session_input, marker)) = self.session_input(state, socket, input)
            && let Some(policy) = session(&session_input)
            && let Some(policy) = policy["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .filter(|text| !text.is_empty())
        {
            let context = output
                .value
                .as_ref()
                .and_then(|output| output["hookSpecificOutput"]["additionalContext"].as_str())
                .unwrap_or_default();
            let combined = format!("{policy}\n\n{context}");
            let value = output.value.get_or_insert_with(|| json!({}));
            value["hookSpecificOutput"]["additionalContext"] = json!(combined);
            output.policy_marker = Some(marker);
        }
        output
    }

    fn session_input(self, state: &Path, socket: &str, input: &str) -> Option<(String, PathBuf)> {
        if self != Self::Antigravity {
            return None;
        }
        let mut input: Value = serde_json::from_str(input).ok()?;
        if input["hook_event_name"] != "UserPromptSubmit"
            && input["hook_event_name"] != "SessionStart"
            && input["hook_event_name"] != "PreInvocation"
        {
            return None;
        }
        let session = input["session_id"].as_str()?;
        let marker = crate::turn_phase::record_path(state, socket, session, "antigravity-policy");
        if marker.exists() {
            return None;
        }
        input["hook_event_name"] = json!("SessionStart");
        Some((input.to_string(), marker))
    }
}

fn prompt_hash(input: &Value) -> String {
    crate::lower_hex(&Sha256::digest(
        input["prompt"].as_str().unwrap_or_default().as_bytes(),
    ))
}

fn user_input_at(path: &str, initial_steps: u64) -> bool {
    use std::io::BufReader;
    let Some(index) = initial_steps.checked_sub(1) else {
        return false;
    };
    let Ok(file) = fs::File::open(path) else {
        return true;
    };
    user_input_in(BufReader::new(file), index)
}

fn user_input_in(reader: impl std::io::BufRead, index: u64) -> bool {
    reader
        .lines()
        .map_while(Result::ok)
        .find_map(|line| {
            let step: Value = serde_json::from_str(&line).ok()?;
            (step["step_index"].as_u64()? >= index).then_some(step["type"] == "USER_INPUT")
        })
        .unwrap_or(true)
}

pub fn transcript_final_text(bytes: &[u8], initial_num_steps: u64) -> Option<String> {
    let mut text = None;
    for record in bytes
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
    {
        if record["step_index"]
            .as_u64()
            .is_none_or(|step| step < initial_num_steps.saturating_sub(1))
        {
            continue;
        }
        if record["type"] == "PLANNER_RESPONSE"
            && record
                .get("tool_calls")
                .is_none_or(|calls| calls.is_null() || calls.as_array().is_some_and(Vec::is_empty))
        {
            text = record["content"]
                .as_str()
                .filter(|text| !text.trim().is_empty())
                .map(str::to_owned);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    const SESSION: &str = include_str!("../experimental/agy/fixtures/hook-SessionStart.json");
    const PROMPT: &str = include_str!("../experimental/agy/fixtures/hook-PreInvocation.json");
    const STOP: &str = include_str!("../experimental/agy/fixtures/hook-Stop.json");
    const TRANSCRIPT: &[u8] = include_bytes!("../experimental/agy/fixtures/transcript.jsonl");

    fn prompt() -> String {
        let mut input: Value = serde_json::from_str(PROMPT).unwrap();
        input["transcriptPath"] = json!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/experimental/agy/fixtures/transcript.jsonl"
        ));
        input.to_string()
    }

    #[test]
    fn antigravity_executes_policy_and_prompt_handlers_once_at_their_own_boundaries() {
        let root =
            std::env::temp_dir().join(format!("namedrop-agy-handlers-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let adapter = HookAdapter::Antigravity;
        for (index, first) in [SESSION.to_owned(), prompt()].iter().enumerate() {
            let policy_calls = std::cell::Cell::new(0);
            let prompt_calls = std::cell::Cell::new(0);
            let socket = format!("socket-{index}");
            for (pass, input) in [first.to_owned(), prompt(), prompt()].iter().enumerate() {
                let input = adapter.normalize(input).unwrap();
                let output = adapter.execute_hook(
                    &root,
                    &socket,
                    &input,
                    |input| {
                        assert_eq!(
                            serde_json::from_str::<Value>(input).unwrap()["hook_event_name"],
                            "UserPromptSubmit"
                        );
                        prompt_calls.set(prompt_calls.get() + 1);
                        Some(json!({"decision":"block","reason":crate::MESSAGE_SENT}))
                    },
                    |input| {
                        assert_eq!(
                            serde_json::from_str::<Value>(input).unwrap()["hook_event_name"],
                            "SessionStart"
                        );
                        policy_calls.set(policy_calls.get() + 1);
                        Some(json!({"hookSpecificOutput":{"additionalContext":"policy"}}))
                    },
                );
                let mut bytes = Vec::new();
                output.write(adapter, &mut bytes).unwrap();
                let rendered = String::from_utf8(bytes).unwrap();
                assert_eq!(rendered.contains("policy"), pass == 0);
            }
            assert_eq!(policy_calls.get(), 1);
            assert_eq!(prompt_calls.get(), if index == 0 { 2 } else { 3 });
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn antigravity_policy_runs_once_per_endpoint_and_conversation_on_either_start_path() {
        let root = std::env::temp_dir().join(format!("namedrop-agy-policy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let adapter = HookAdapter::Antigravity;
        for (index, first) in [SESSION.to_owned(), prompt(), {
            let mut input: Value = serde_json::from_str(&prompt()).unwrap();
            input["initialNumSteps"] = json!(4);
            input.to_string()
        }]
        .iter()
        .enumerate()
        {
            let input = adapter.normalize(first).unwrap();
            let socket = format!("socket-{index}");
            assert!(adapter.session_input(&root, &socket, &input).is_some());
            let empty = adapter.execute_hook(&root, &socket, &input, |_| None, |_| None);
            empty.write(adapter, Vec::new()).unwrap();
            assert!(adapter.session_input(&root, &socket, &input).is_some());
            adapter
                .execute_hook(
                    &root,
                    &socket,
                    &input,
                    |_| None,
                    |_| Some(json!({"hookSpecificOutput":{"additionalContext":"policy"}})),
                )
                .write(adapter, Vec::new())
                .unwrap();
            for later in [SESSION.to_owned(), prompt(), prompt()] {
                let normalized = adapter.normalize(&later).unwrap();
                assert!(adapter.session_input(&root, &socket, &normalized).is_none());
            }
            let mut switched: Value =
                serde_json::from_str(&adapter.normalize(&prompt()).unwrap()).unwrap();
            switched["session_id"] = json!("resumed-conversation");
            assert!(
                adapter
                    .session_input(&root, &socket, &switched.to_string())
                    .is_some()
            );
            adapter
                .execute_hook(
                    &root,
                    &socket,
                    &switched.to_string(),
                    |_| None,
                    |_| Some(json!({"hookSpecificOutput":{"additionalContext":"policy"}})),
                )
                .write(adapter, Vec::new())
                .unwrap();
            assert!(
                adapter
                    .session_input(&root, &socket, &switched.to_string())
                    .is_none()
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn antigravity_optional_fields_and_background_invocations_do_not_replay_input() {
        let adapter = HookAdapter::Antigravity;
        let mut input: Value = serde_json::from_str(&prompt()).unwrap();
        input.as_object_mut().unwrap().remove("rootConversationId");
        input.as_object_mut().unwrap().remove("lastUserInput");
        let normalized: Value =
            serde_json::from_str(&adapter.normalize(&input.to_string()).unwrap()).unwrap();
        assert_eq!(normalized["prompt"], "");
        for steps in [0, 2, 3, 4] {
            input["initialNumSteps"] = json!(steps);
            assert!(
                serde_json::from_str::<Value>(&adapter.normalize(&input.to_string()).unwrap())
                    .unwrap()["hook_event_name"]
                    == "PreInvocation",
                "steps {steps}"
            );
        }
        input["initialNumSteps"] = json!(5);
        assert!(adapter.normalize(&input.to_string()).is_some());
        assert_eq!(
            adapter.render(Some(json!({"systemMessage":"update"}))),
            Some(json!({}))
        );
        assert_eq!(transcript_final_text(b"{\"step_index\":1,\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":null,\"content\":\"done\"}", 1).as_deref(), Some("done"));
    }

    #[test]
    fn building_policy_does_not_mark_it_as_written() {
        let root = std::env::temp_dir().join(format!(
            "namedrop-agy-unwritten-policy-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let adapter = HookAdapter::Antigravity;
        let input = adapter.normalize(SESSION).unwrap();
        let session = serde_json::from_str::<Value>(&input).unwrap()["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let _output = adapter.execute_hook(
            &root,
            "socket",
            &input,
            |_| panic!("prompt"),
            |_| Some(json!({"hookSpecificOutput":{"additionalContext":"policy"}})),
        );
        assert!(
            !crate::turn_phase::record_path(&root, "socket", &session, "antigravity-policy")
                .exists()
        );
        assert!(adapter.session_input(&root, "socket", &input).is_some());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn policy_is_marked_only_after_a_successful_stdout_flush() {
        struct Failure(bool);
        impl io::Write for Failure {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if self.0 {
                    Ok(bytes.len())
                } else {
                    Err(io::Error::other("write failed"))
                }
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::other("flush failed"))
            }
        }
        let root =
            std::env::temp_dir().join(format!("namedrop-agy-policy-stdout-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let adapter = HookAdapter::Antigravity;
        let input = adapter.normalize(SESSION).unwrap();
        let build = || {
            adapter.execute_hook(
                &root,
                "socket",
                &input,
                |_| None,
                |_| Some(json!({"hookSpecificOutput":{"additionalContext":"policy"}})),
            )
        };
        for flush_failure in [false, true] {
            assert!(build().write(adapter, Failure(flush_failure)).is_err());
            assert!(adapter.session_input(&root, "socket", &input).is_some());
        }
        let mut bytes = Vec::new();
        build().write(adapter, &mut bytes).unwrap();
        assert!(String::from_utf8(bytes).unwrap().contains("policy"));
        assert!(adapter.session_input(&root, "socket", &input).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn transcript_guard_does_not_read_past_the_needed_step() {
        struct FirstLine(std::io::Cursor<&'static [u8]>);
        impl io::Read for FirstLine {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                assert!(
                    self.0.position() < self.0.get_ref().len() as u64,
                    "read beyond the turn boundary"
                );
                self.0.read(buffer)
            }
        }
        let reader = FirstLine(std::io::Cursor::new(
            b"{\"step_index\":4,\"type\":\"SYSTEM_MESSAGE\"}\n",
        ));
        assert!(!user_input_in(std::io::BufReader::new(reader), 4));
    }

    #[test]
    fn late_transcript_flush_still_routes_the_prompt() {
        let root = std::env::temp_dir().join(format!("namedrop-agy-late-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("transcript.jsonl");
        let mut payload: Value = serde_json::from_str(&prompt()).unwrap();
        payload["transcriptPath"] = json!(path);
        payload["initialNumSteps"] = json!(5);
        for content in [
            None,
            Some(""),
            Some("{\"step_index\":3,\"type\":\"PLANNER_RESPONSE\"}\n{partial"),
        ] {
            if let Some(content) = content {
                fs::write(&path, content).unwrap();
            }
            let input: Value = serde_json::from_str(
                &HookAdapter::Antigravity
                    .normalize(&payload.to_string())
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(input["hook_event_name"], "UserPromptSubmit");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn transcript_guard_stops_at_the_first_step_at_or_after_the_boundary() {
        let root =
            std::env::temp_dir().join(format!("namedrop-agy-boundary-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("transcript.jsonl");
        fs::write(&path, "{\"step_index\":4,\"type\":\"SYSTEM_MESSAGE\"}\n{\"step_index\":4,\"type\":\"USER_INPUT\"}\n").unwrap();
        assert!(!user_input_at(path.to_str().unwrap(), 5));
        fs::write(&path, "{\"step_index\":5,\"type\":\"SYSTEM_MESSAGE\"}\n").unwrap();
        assert!(!user_input_at(path.to_str().unwrap(), 5));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn antigravity_registration_requires_a_namedrop_hook_run() {
        let root =
            std::env::temp_dir().join(format!("namedrop-agy-registration-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let adapter = HookAdapter::Antigravity;
        assert!(!adapter.registers_without_prompt(&root, "conversation"));
        crate::hook_runs::record_hook_run(
            &json!({"session_id":"conversation", "antigravity":true}).to_string(),
            &root,
            None,
        );
        assert!(adapter.registers_without_prompt(&root, "conversation"));
        assert!(!adapter.registers_without_prompt(&root, "other"));
        assert!(!HookAdapter::Native.registers_without_prompt(&root, "conversation"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn antigravity_recorded_events_normalize_to_the_shared_handlers() {
        for (fixture, event) in [
            (SESSION, "SessionStart"),
            (prompt().as_str(), "UserPromptSubmit"),
            (STOP, "Stop"),
        ] {
            let normalized: Value =
                serde_json::from_str(&HookAdapter::Antigravity.normalize(fixture).unwrap())
                    .unwrap();
            let original: Value = serde_json::from_str(fixture).unwrap();
            assert_eq!(normalized["hook_event_name"], event);
            assert_eq!(normalized["session_id"], original["conversationId"]);
            assert_eq!(normalized["prompt"], original["lastUserInput"]);
            assert_eq!(normalized["transcript_path"], original["transcriptPath"]);
            assert_eq!(normalized["cwd"], original["cwd"]);
            assert!(normalized.get("prompt_id").is_none());
            assert!(normalized.get("turn_id").is_none());
            if event == "UserPromptSubmit" {
                let turn: HostTurn =
                    serde_json::from_value(normalized["host_turn"].clone()).unwrap();
                assert_eq!(
                    turn,
                    HostTurn::antigravity(original["conversationId"].as_str().unwrap(), 1)
                );
            }
        }
    }

    #[test]
    fn antigravity_later_invocations_subagents_and_incomplete_stops_are_noops() {
        for fixture in [SESSION, PROMPT, STOP] {
            let mut payload: Value = serde_json::from_str(fixture).unwrap();
            payload["conversationId"] = json!("child");
            assert_eq!(
                HookAdapter::Antigravity.normalize(&payload.to_string()),
                None
            );
        }
        for change in [
            json!({"invocationNum":1}),
            json!({"initialNumSteps":null}),
            json!({"invocationNum":null}),
        ] {
            let mut payload: Value = serde_json::from_str(&prompt()).unwrap();
            payload
                .as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            assert_eq!(
                HookAdapter::Antigravity.normalize(&payload.to_string()),
                None
            );
        }
        for change in [
            json!({"fullyIdle":false}),
            json!({"continuationActive":true}),
            json!({"error":"failed"}),
            json!({"terminationReason":"ERROR"}),
        ] {
            let mut payload: Value = serde_json::from_str(STOP).unwrap();
            payload
                .as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            assert_eq!(
                HookAdapter::Antigravity.normalize(&payload.to_string()),
                None
            );
        }
    }

    #[test]
    fn antigravity_output_contains_only_its_exact_injection_schema() {
        let adapter = HookAdapter::Antigravity;
        assert_eq!(adapter.render(None), Some(json!({})));
        assert_eq!(adapter.render(Some(json!({}))), Some(json!({})));
        assert_eq!(adapter.render(Some(json!({"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"policy"}, "systemMessage":"update"}))), Some(json!({"injectSteps":[{"systemMessage":{"systemMessage":format!("{SANDBOX_NOTE}\n\npolicy")}}]})));
        assert_eq!(
            adapter.render(Some(
                json!({"decision":"block", "reason":crate::MESSAGE_SENT})
            )),
            Some(
                json!({"injectSteps":[{"systemMessage":{"systemMessage":format!("{SANDBOX_NOTE}\n\n{SENT_CONTEXT}")}}]})
            )
        );
        assert!(!adapter.blocks_prompt());
    }

    #[test]
    fn antigravity_transcript_final_text_is_bounded_by_the_turn_start() {
        assert_eq!(
            transcript_final_text(TRANSCRIPT, 1).as_deref(),
            Some("MAPLE-42 AZURE-17")
        );
        assert_eq!(transcript_final_text(TRANSCRIPT, 5), None);
        let mut transcript = TRANSCRIPT.to_vec();
        transcript.extend_from_slice(b"\n{\"step_index\":5,\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[{}],\"content\":\"tool request\"}\n");
        assert_eq!(transcript_final_text(&transcript, 5), None);
        transcript.extend_from_slice(b"{\"step_index\":6,\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[],\"content\":\"final\"}\n");
        assert_eq!(
            transcript_final_text(&transcript, 5).as_deref(),
            Some("final")
        );
        assert_eq!(transcript_final_text(&transcript, 8), None);
    }

    #[test]
    fn antigravity_interrupted_or_failed_routing_does_not_consume_the_prompt() {
        let root =
            std::env::temp_dir().join(format!("namedrop-agy-interrupted-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let adapter = HookAdapter::Antigravity;
        let input = adapter.normalize(&prompt()).unwrap();
        let interrupted = std::panic::catch_unwind(|| {
            adapter.execute_hook(
                &root,
                "socket",
                &input,
                |_| {
                    assert_eq!(
                        adapter.deduplicate_prompt(&root, Some("socket"), &input),
                        input
                    );
                    panic!("interrupted before routing returned")
                },
                |_| None,
            )
        });
        assert!(interrupted.is_err());
        assert_eq!(
            adapter.deduplicate_prompt(&root, Some("socket"), &input),
            input
        );
        adapter.execute_hook(
            &root,
            "socket",
            &input,
            |_| Some(json!({"hookSpecificOutput":{"additionalContext":"routing failed"}})),
            |_| None,
        );
        assert_eq!(
            adapter.deduplicate_prompt(&root, Some("socket"), &input),
            input
        );
        adapter.execute_hook(
            &root,
            "socket",
            &input,
            |_| Some(json!({"decision":"block","reason":crate::MESSAGE_SENT})),
            |_| None,
        );
        assert_ne!(
            adapter.deduplicate_prompt(&root, Some("socket"), &input),
            input
        );
        let mut retyped: Value = serde_json::from_str(&input).unwrap();
        retyped["prompt"] = json!("@reviewer a different request");
        let retyped = retyped.to_string();
        assert_eq!(
            adapter.deduplicate_prompt(&root, Some("socket"), &retyped),
            retyped
        );
        assert_eq!(
            adapter.deduplicate_prompt(&root, Some("other-socket"), &input),
            input
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn antigravity_stop_remembers_only_its_conversation_and_endpoint() {
        let root = std::env::temp_dir().join(format!("namedrop-agy-turn-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let adapter = HookAdapter::Antigravity;
        let input = adapter.normalize(&prompt()).unwrap();
        let payload: Value = serde_json::from_str(&input).unwrap();
        let session = payload["session_id"].as_str().unwrap();
        adapter.record_turn(&root, Some("socket"), &input, false);
        assert_eq!(
            adapter.stopped_turn(&root, "socket", session),
            Some(HostTurn::antigravity(session, 1))
        );
        assert_eq!(adapter.stopped_turn(&root, "other", session), None);
        assert_eq!(adapter.stopped_turn(&root, "socket", "other"), None);
        let mut next: Value = serde_json::from_str(&prompt()).unwrap();
        next["initialNumSteps"] = json!(5);
        adapter.record_turn(
            &root,
            Some("socket"),
            &adapter.normalize(&next.to_string()).unwrap(),
            false,
        );
        assert_eq!(
            adapter.stopped_turn(&root, "socket", session),
            Some(HostTurn::antigravity(session, 5))
        );
        assert_ne!(
            HostTurn::antigravity(session, 1),
            HostTurn::from_ids(Some(session), None).unwrap()
        );
        fs::remove_dir_all(root).unwrap();
    }
}
