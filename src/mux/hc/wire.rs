use crate::mux::{Gone, MuxError};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Deserialize)]
pub(crate) struct Core {
    pub id: String,
}
#[derive(Debug, Deserialize)]
pub(crate) struct ServerStatus {
    pub core: Core,
    pub pid: u32,
}
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Status {
    #[serde(default)]
    pub app: Option<String>,
    pub state: StatusState,
    #[serde(default)]
    pub kind: Option<StatusKind>,
    #[serde(default)]
    pub title: Option<String>,
}
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Foreground {
    pub pid: u32,
}
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Terminal {
    pub address: String,
    pub state: String,
    pub labels: BTreeMap<String, String>,
    pub cwd: String,
    pub created_ms: u64,
    #[serde(default)]
    pub reported: bool,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub foreground: Option<Foreground>,
    #[serde(default)]
    pub status: Option<Status>,
    #[serde(default)]
    pub title: String,
    pub rows: u64,
}
#[derive(Debug, Deserialize)]
pub(crate) struct ListResult {
    pub terminals: Vec<Terminal>,
}
#[derive(Debug, Deserialize)]
pub(crate) struct ReadResult {
    pub text: String,
}
#[derive(Debug, Deserialize)]
pub(crate) struct DocResult {
    pub value: Value,
    pub version: u64,
}
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub(crate) struct SubscribeResult {
    pub terminals: Vec<Terminal>,
    pub seq: u64,
}

pub(crate) fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, MuxError> {
    serde_json::from_value(value)
        .map_err(|e| MuxError::Protocol(format!("Invalid Herdr app reply: {e}")))
}
pub(crate) fn rpc_error(value: &Value) -> MuxError {
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("Herdr app RPC failed")
        .to_owned();
    match value["data"]["kind"].as_str() {
        Some("not_found" | "finished") => MuxError::Gone(Gone::Pane, message),
        Some("timeout") => MuxError::Timeout(message),
        Some("unavailable" | "machine_unknown" | "needs_update") => MuxError::Unavailable(message),
        Some(_) => MuxError::Protocol(message),
        None => MuxError::Protocol("Herdr app RPC error has no data.kind".into()),
    }
}
pub(crate) fn local_terminal(terminal: &str) -> Result<(), MuxError> {
    if terminal.starts_with('t')
        && terminal.len() > 1
        && terminal[1..].bytes().all(|b| b.is_ascii_alphanumeric())
    {
        Ok(())
    } else {
        Err(MuxError::Unavailable(
            "Namedrop requires a local Herdr app terminal address".into(),
        ))
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(from = "String")]
pub(crate) enum StatusState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
    Unknown(String),
}
impl From<String> for StatusState {
    fn from(value: String) -> Self {
        match value.as_str() {
            "idle" => Self::Idle,
            "working" => Self::Working,
            "done" => Self::Done,
            "blocked" => Self::Blocked,
            "error" => Self::Error,
            _ => Self::Unknown(value),
        }
    }
}
#[derive(Clone, Debug, Deserialize)]
#[serde(from = "String")]
pub(crate) enum StatusKind {
    Permission,
    Question,
    Auth,
    Unknown(String),
}
impl From<String> for StatusKind {
    fn from(value: String) -> Self {
        match value.as_str() {
            "permission" => Self::Permission,
            "question" => Self::Question,
            "auth" => Self::Auth,
            _ => Self::Unknown(value),
        }
    }
}

#[cfg(test)]
mod fixture_tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    #[test]
    fn recorded_core_exchanges_decode_through_typed_read_boundary() {
        let mut covered = BTreeSet::new();
        let mut errors = 0;
        for fixture in [
            include_str!("fixtures/identity.jsonl"),
            include_str!("fixtures/claude.jsonl"),
            include_str!("fixtures/codex.jsonl"),
            include_str!("fixtures/events.jsonl"),
            include_str!("fixtures/app.jsonl"),
            include_str!("fixtures/labels.jsonl"),
            include_str!("fixtures/send_shell.jsonl"),
        ] {
            let mut pending = BTreeMap::new();
            for line in fixture.lines() {
                let record: Value = serde_json::from_str(line).unwrap();
                let message = &record["msg"];
                let Some(id) = message["id"].as_u64() else {
                    continue;
                };
                let key = (record["conn"].as_str().unwrap().to_owned(), id);
                if record["dir"] == "send" {
                    pending.insert(key, message["method"].as_str().unwrap().to_owned());
                    continue;
                }
                if record["dir"] != "recv" {
                    continue;
                }
                let Some(method) = pending.remove(&key) else {
                    continue;
                };
                if let Some(error) = message.get("error") {
                    let kind = error["data"]["kind"].as_str().unwrap();
                    let mapped = rpc_error(error);
                    match kind {
                        "not_found" | "finished" => {
                            assert!(matches!(mapped, MuxError::Gone(Gone::Pane, _)))
                        }
                        _ => assert_eq!(mapped.to_string(), error["message"].as_str().unwrap()),
                    }
                    errors += 1;
                    continue;
                }
                let mut result = message["result"].clone();
                if let Some(object) = result.as_object_mut() {
                    object.insert("future_field".into(), serde_json::json!({"unknown":true}));
                }
                match method.as_str() {
                    "server.status" => {
                        let _: ServerStatus = decode(result).unwrap();
                    }
                    "terminal.get" => {
                        let _: Terminal = decode(result).unwrap();
                    }
                    "terminal.list" => {
                        let _: ListResult = decode(result).unwrap();
                    }
                    "terminal.read" => {
                        let _: ReadResult = decode(result).unwrap();
                    }
                    "doc.get" => {
                        let _: DocResult = decode(result).unwrap();
                    }
                    "events.subscribe" => {
                        let _: SubscribeResult = decode(result).unwrap();
                    }
                    _ => continue,
                }
                covered.insert(method);
            }
        }
        for method in [
            "server.status",
            "terminal.get",
            "terminal.list",
            "terminal.read",
            "doc.get",
            "events.subscribe",
        ] {
            assert!(
                covered.contains(method),
                "no captured {method} reply decoded"
            );
        }
        assert!(errors > 0);
    }
}
