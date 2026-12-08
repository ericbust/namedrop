use super::{rpc, wire};
use crate::{SpaceId, mux::*};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::AtomicBool,
    time::Duration,
};

#[derive(Default)]
struct Model {
    terminals: BTreeMap<String, wire::Terminal>,
    layout: BTreeMap<String, BTreeSet<String>>,
}

fn slot(terminal: &wire::Terminal) -> Option<PaneSlot> {
    if terminal.state != "live" || wire::local_terminal(&terminal.address).is_err() {
        return None;
    }
    let space = terminal
        .labels
        .get("herdr.space")
        .filter(|s| !s.is_empty())?;
    Some(PaneSlot {
        space: SpaceId::new(space),
        pane: PaneId::new(&terminal.address),
        tab: terminal
            .labels
            .get("herdr.tab")
            .filter(|s| !s.is_empty())
            .map(TabId::new),
    })
}

impl Model {
    fn replace(&mut self, terminals: Vec<wire::Terminal>) -> Vec<MuxEvent> {
        let old_spaces: BTreeSet<_> = self
            .terminals
            .values()
            .filter_map(slot)
            .map(|s| s.space)
            .collect();
        self.terminals = terminals
            .into_iter()
            .filter(|t| wire::local_terminal(&t.address).is_ok())
            .map(|t| (t.address.clone(), t))
            .collect();
        old_spaces
            .into_iter()
            .chain(self.terminals.values().filter_map(slot).map(|s| s.space))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(MuxEvent::Resync)
            .collect()
    }
    fn document(&mut self, value: Value) -> Vec<MuxEvent> {
        let layout: BTreeMap<String, BTreeSet<String>> = value["spaces"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|space| {
                Some((
                    space["id"].as_str()?.into(),
                    space["tabs"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|tab| tab["id"].as_str().map(str::to_owned))
                        .collect(),
                ))
            })
            .collect();
        let mut events = Vec::new();
        for (space, tabs) in &self.layout {
            match layout.get(space) {
                None => events.push(MuxEvent::SpaceClosed(SpaceId::new(space))),
                Some(current) => {
                    for tab in tabs.difference(current) {
                        events.push(MuxEvent::TabClosed {
                            space: SpaceId::new(space),
                            tab: TabId::new(tab),
                        });
                    }
                }
            }
        }
        self.layout = layout;
        events
    }
    fn event(&mut self, params: &Value) -> Result<Vec<MuxEvent>, MuxError> {
        let kind = params["type"]
            .as_str()
            .ok_or_else(|| MuxError::Protocol("Herdr app event has no type".into()))?;
        let mut events = Vec::new();
        let Some(address) = params["terminal"].as_str() else {
            return Ok(events);
        };
        if wire::local_terminal(address).is_err() {
            return Ok(events);
        }
        let before = self.terminals.get(address).and_then(slot);
        let data = &params["data"];
        match kind {
            "created" | "restarted" => {
                let terminal: wire::Terminal = wire::decode(data.clone())?;
                if terminal.address != address {
                    return Err(MuxError::Protocol(
                        "Herdr app event terminal mismatch".into(),
                    ));
                }
                self.terminals.insert(address.into(), terminal);
            }
            "labels" => {
                if let Some(terminal) = self.terminals.get_mut(address) {
                    terminal.labels = wire::decode(data["labels"].clone())?;
                }
            }
            "finished" | "lost" | "removed" => {
                self.terminals.remove(address);
            }
            "status" | "foreground" => {
                if let Some(terminal) = self.terminals.get_mut(address) {
                    if kind == "status" {
                        let had_agent = terminal
                            .status
                            .as_ref()
                            .and_then(|s| s.app.as_ref())
                            .is_some();
                        terminal.status = wire::decode(data["status"].clone())?;
                        if !had_agent
                            && terminal
                                .status
                                .as_ref()
                                .and_then(|s| s.app.as_ref())
                                .is_some()
                            && let Some(slot) = slot(terminal)
                        {
                            events.push(MuxEvent::AgentDetected(slot));
                        }
                    }
                    if let Some(slot) = slot(terminal) {
                        events.push(MuxEvent::AgentStatusChanged(slot));
                    }
                }
            }
            "title" | "size" | "keep" | "turn" | "name" => return Ok(events),
            _ => return Ok(events),
        }
        let after = self.terminals.get(address).and_then(slot);
        match (before, after) {
            (None, Some(to)) => events.push(MuxEvent::PaneAppeared(to)),
            (Some(from), Some(to)) if from != to => {
                if from.space != to.space {
                    events.push(MuxEvent::Resync(to.space.clone()));
                }
                if to.tab.is_some() {
                    events.push(MuxEvent::PaneMoved { from, to });
                } else {
                    events.push(MuxEvent::Resync(from.space));
                }
            }
            (Some(from), None) => {
                if kind == "labels" {
                    // A parked terminal is alive outside the app's spaces.
                    events.push(MuxEvent::Resync(from.space));
                } else {
                    events.push(MuxEvent::PaneClosed(from));
                }
            }
            (None, None) | (Some(_), Some(_)) => (),
        }
        Ok(events)
    }
}

pub(crate) struct HcEvents {
    socket: rpc::Socket,
    subscriber: rpc::Subscriber,
    model: Model,
    seq: u64,
    snapshot_seq: u64,
    initial: Option<Vec<MuxEvent>>,
}
impl HcEvents {
    pub(crate) fn open(socket: rpc::Socket, endpoint: &Endpoint) -> Result<Self, MuxError> {
        let status = socket.server_status()?;
        if endpoint.unix_socket().is_none() && endpoint.key != format!("hc:{}", status.core.id) {
            return Err(MuxError::Unavailable(
                "Herdr app core identity changed".into(),
            ));
        }
        let (subscriber, snapshot) = socket.subscribe(Budget::ADAPTER_DEFAULT, None)?;
        let mut model = Model::default();
        let mut initial = model.replace(snapshot.terminals);
        let document: wire::DocResult = wire::decode(socket.call(
            "doc.get",
            json!({"name":"herdr-app"}),
            Budget::ADAPTER_DEFAULT,
            None,
        )?)?;
        initial.extend(model.document(document.value));
        initial.extend(
            model
                .layout
                .keys()
                .map(|space| MuxEvent::Resync(SpaceId::new(space))),
        );
        Ok(Self {
            socket,
            subscriber,
            model,
            seq: snapshot.seq,
            snapshot_seq: snapshot.seq,
            initial: Some(initial),
        })
    }
    fn document(&mut self) -> Result<Vec<MuxEvent>, MuxError> {
        let doc: wire::DocResult = wire::decode(self.socket.call(
            "doc.get",
            json!({"name":"herdr-app"}),
            Budget::ADAPTER_DEFAULT,
            None,
        )?)?;
        Ok(self.model.document(doc.value))
    }
    pub(crate) fn popups(&self) -> Vec<String> {
        self.model
            .terminals
            .values()
            .filter(|t| {
                t.state == "live" && t.labels.get("namedrop.popup").is_some_and(|v| v == "true")
            })
            .map(|t| t.address.clone())
            .collect()
    }
    pub(crate) fn next(
        &mut self,
        within: Duration,
        stop: &AtomicBool,
    ) -> Result<Option<Vec<MuxEvent>>, MuxError> {
        if let Some(initial) = self.initial.take() {
            return Ok(Some(initial));
        }
        let Some(message) = self.subscriber.next(within, stop)? else {
            return Ok(None);
        };
        let method = message["method"]
            .as_str()
            .ok_or_else(|| MuxError::Protocol("Herdr app notification has no method".into()))?;
        let params = &message["params"];
        let seq = params["seq"]
            .as_u64()
            .ok_or_else(|| MuxError::Protocol("Herdr app notification has no sequence".into()))?;
        if method == "event" && seq <= self.snapshot_seq {
            return Ok(Some(Vec::new()));
        }
        if seq < self.seq {
            return Err(MuxError::Unavailable("Herdr app sequence restarted".into()));
        }
        self.seq = seq;
        let events = match method {
            "heartbeat" => Vec::new(),
            "missed" => {
                self.snapshot_seq = seq;
                let mut events = self
                    .model
                    .replace(wire::decode(params["terminals"].clone())?);
                events.extend(self.document()?);
                events
            }
            "event" if params["type"] == "doc" => {
                if params["data"]["name"] == "herdr-app" {
                    self.document()?
                } else {
                    Vec::new()
                }
            }
            "event" => self.model.event(params)?,
            _ => return Err(MuxError::Protocol("Unknown Herdr app notification".into())),
        };
        Ok(Some(events))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn records(text: &str) -> Vec<Value> {
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
    fn terminal() -> wire::Terminal {
        records(include_str!("fixtures/app_close.jsonl"))
            .iter()
            .find_map(|r| {
                let p = &r["msg"]["params"];
                (p["type"] == "created").then(|| wire::decode(p["data"].clone()).unwrap())
            })
            .unwrap()
    }
    #[test]
    fn label_moves_park_finished_and_reappearance_have_distinct_transitions() {
        let mut model = Model::default();
        let original = terminal();
        let id = original.address.clone();
        let from = slot(&original).unwrap();
        assert_eq!(
            model.replace(vec![original.clone()]),
            vec![MuxEvent::Resync(from.space.clone())]
        );
        let mut labels = original.labels.clone();
        labels.insert("herdr.tab".into(), "tb-new".into());
        let to = PaneSlot {
            tab: Some(TabId::new("tb-new")),
            ..from.clone()
        };
        let event = |kind: &str, data: Value| json!({"terminal":id,"type":kind,"data":data});
        assert_eq!(
            model
                .event(&event("labels", json!({"labels":labels})))
                .unwrap(),
            vec![MuxEvent::PaneMoved {
                from: from.clone(),
                to: to.clone()
            }]
        );
        labels.remove("herdr.space");
        labels.remove("herdr.tab");
        assert_eq!(
            model
                .event(&event("labels", json!({"labels":labels})))
                .unwrap(),
            vec![MuxEvent::Resync(from.space.clone())]
        );
        assert_eq!(model.terminals[&id].state, "live");
        assert_eq!(
            model
                .event(&event("labels", json!({"labels":original.labels})))
                .unwrap(),
            vec![MuxEvent::PaneAppeared(from.clone())]
        );
        for kind in ["title", "size", "keep", "turn"] {
            assert!(model.event(&event(kind, json!({}))).unwrap().is_empty());
        }
        assert_eq!(
            model.event(&event("finished", json!({}))).unwrap(),
            vec![MuxEvent::PaneClosed(from.clone())]
        );
        let mut finished = original.clone();
        finished.state = "finished".into();
        assert!(model.replace(vec![finished]).is_empty());
        assert_eq!(model.terminals[&id].labels, original.labels);
        assert!(
            model
                .event(&event("removed", json!({})))
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn recorded_snapshots_and_lifecycle_events_are_accepted_and_remote_terminals_are_ignored() {
        let mut kinds = BTreeSet::new();
        for fixture in [
            include_str!("fixtures/events.jsonl"),
            include_str!("fixtures/app_close.jsonl"),
            include_str!("fixtures/claude.jsonl"),
            include_str!("fixtures/codex.jsonl"),
        ] {
            let mut model = Model::default();
            for record in records(fixture) {
                let msg = &record["msg"];
                if record["dir"] == "event" && msg["method"] == "event" {
                    let p = &msg["params"];
                    kinds.insert(p["type"].as_str().unwrap().to_owned());
                    model.event(p).unwrap();
                }
            }
        }
        for kind in [
            "created",
            "restarted",
            "lost",
            "removed",
            "finished",
            "status",
            "foreground",
            "title",
            "size",
            "labels",
        ] {
            assert!(kinds.contains(kind), "missing recorded {kind}");
        }
        let mut remote = terminal();
        remote.address = "remote/t1".into();
        assert!(Model::default().replace(vec![remote]).is_empty());
    }
    #[test]
    fn document_diff_closes_tabs_and_spaces_without_guessing_moves() {
        let mut model = Model::default();
        let docs = records(include_str!("fixtures/app.jsonl"))
            .into_iter()
            .filter_map(|r| r["msg"]["result"].get("value").cloned())
            .collect::<Vec<_>>();
        let full = docs
            .iter()
            .find(|d| {
                d["spaces"][0]["tabs"]
                    .as_array()
                    .is_some_and(|a| a.len() >= 2)
            })
            .unwrap()
            .clone();
        assert!(model.document(full.clone()).is_empty());
        let space = full["spaces"][0]["id"].as_str().unwrap();
        let tab = full["spaces"][0]["tabs"][1]["id"].as_str().unwrap();
        let mut smaller = full.clone();
        smaller["spaces"][0]["tabs"]
            .as_array_mut()
            .unwrap()
            .remove(1);
        assert_eq!(
            model.document(smaller),
            vec![MuxEvent::TabClosed {
                space: SpaceId::new(space),
                tab: TabId::new(tab)
            }]
        );
        assert_eq!(
            model.document(json!({"spaces":[]})),
            vec![MuxEvent::SpaceClosed(SpaceId::new(space))]
        );
    }
    #[test]
    fn missed_fixture_replaces_the_entire_membership_snapshot() {
        let record = records(include_str!("fixtures/missed.jsonl"))
            .into_iter()
            .find(|r| r["msg"]["method"] == "missed")
            .unwrap();
        let terminals: Vec<wire::Terminal> =
            wire::decode(record["msg"]["params"]["terminals"].clone()).unwrap();
        let mut model = Model::default();
        let previous = slot(&terminal()).unwrap();
        model.replace(vec![terminal()]);
        let events = model.replace(terminals);
        assert!(events.contains(&MuxEvent::Resync(previous.space)));
        assert!(
            model
                .terminals
                .values()
                .filter_map(slot)
                .all(|s| !s.space.as_str().is_empty())
        );
    }
    #[test]
    fn a_cross_space_move_wakes_the_destination_and_a_tabless_move_uses_resync() {
        let mut model = Model::default();
        let terminal = terminal();
        let address = terminal.address.clone();
        let from = slot(&terminal).unwrap();
        let mut labels = terminal.labels.clone();
        model.replace(vec![terminal]);
        labels.insert("herdr.space".into(), "new-space".into());
        let events = model
            .event(&json!({"terminal":address,"type":"labels","data":{"labels":labels}}))
            .unwrap();
        assert_eq!(events[0], MuxEvent::Resync(SpaceId::new("new-space")));
        assert!(
            matches!(&events[1],MuxEvent::PaneMoved {from:old,to} if old == &from && to.space.as_str() == "new-space")
        );
        labels.remove("herdr.tab");
        assert_eq!(
            model
                .event(&json!({"terminal":address,"type":"labels","data":{"labels":labels}}))
                .unwrap(),
            vec![MuxEvent::Resync(SpaceId::new("new-space"))]
        );
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        sync::Arc,
    };
    fn fixture_terminal() -> Value {
        include_str!("fixtures/app_close.jsonl")
            .lines()
            .map(|s| serde_json::from_str::<Value>(s).unwrap())
            .find(|r| r["msg"]["params"]["type"] == "created")
            .unwrap()["msg"]["params"]["data"]
            .clone()
    }
    fn fake_core(
        path: &std::path::Path,
        seq: u64,
        notifications: Vec<Value>,
        documents: usize,
    ) -> std::thread::JoinHandle<Vec<String>> {
        let listener = UnixListener::bind(path).unwrap();
        let path = path.to_owned();
        std::thread::spawn(move || {
            let mut subscriber = None;
            let mut peers = Vec::new();
            let mut calls = Vec::new();
            let mut docs = 0;
            loop {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let method = request["method"].as_str().unwrap();
                calls.push(method.into());
                assert!(request["params"].get("caller").is_none());
                let result = match method {
                    "server.status" => json!({"core":{"id":"same-core"},"pid":std::process::id()}),
                    "events.subscribe" => {
                        assert_eq!(request["params"], json!({}));
                        json!({"seq":seq,"terminals":[fixture_terminal()]})
                    }
                    "doc.get" => {
                        docs += 1;
                        assert_eq!(request["params"], json!({"name":"herdr-app"}));
                        json!({"version":docs,"value":{"spaces":[]}})
                    }
                    _ => panic!("unexpected request {request}"),
                };
                writeln!(
                    stream,
                    "{}",
                    json!({"jsonrpc":"2.0","id":request["id"],"result":result})
                )
                .unwrap();
                if method == "server.status" {
                    peers.push(stream.try_clone().unwrap());
                }
                if method == "events.subscribe" {
                    subscriber = Some(stream);
                } else if method == "doc.get" {
                    if docs == 1 {
                        for notification in &notifications {
                            writeln!(subscriber.as_mut().unwrap(), "{notification}").unwrap();
                        }
                    }
                    if docs == documents {
                        break;
                    }
                }
            }
            drop(subscriber);
            drop(listener);
            std::fs::remove_file(path).unwrap();
            calls
        })
    }
    fn socket(path: &std::path::Path) -> rpc::Socket {
        rpc::Socket::new(path.to_owned(), Budget::ADAPTER_DEFAULT, Arc::default())
    }
    #[test]
    fn eof_core_restart_same_identity_seq_zero_and_subscribe_document_reread() {
        let path =
            std::path::PathBuf::from(format!("/tmp/nd-e-restart-{}.sock", std::process::id()));
        let first = fake_core(&path, 123, vec![], 1);
        let endpoint = Endpoint::parse("hc:same-core");
        let mut stream = HcEvents::open(socket(&path), &endpoint).unwrap();
        assert!(
            stream
                .next(Duration::from_secs(1), &AtomicBool::new(false))
                .unwrap()
                .unwrap()
                .iter()
                .any(|e| matches!(e, MuxEvent::Resync(_)))
        );
        assert!(
            stream
                .next(Duration::from_secs(1), &AtomicBool::new(false))
                .is_err()
        );
        assert_eq!(
            first.join().unwrap(),
            ["server.status", "events.subscribe", "doc.get"]
        );
        let second = fake_core(&path, 0, vec![], 1);
        let mut stream = HcEvents::open(socket(&path), &endpoint).unwrap();
        assert_eq!(stream.seq, 0);
        assert!(
            stream
                .next(Duration::from_secs(1), &AtomicBool::new(false))
                .unwrap()
                .unwrap()
                .iter()
                .any(|e| matches!(e, MuxEvent::Resync(_)))
        );
        assert_eq!(
            second.join().unwrap(),
            ["server.status", "events.subscribe", "doc.get"]
        );
    }
    #[test]
    fn foreign_docs_and_noisy_events_do_not_read_docs_but_missed_always_does() {
        let path =
            std::path::PathBuf::from(format!("/tmp/nd-e-missed-{}.sock", std::process::id()));
        let address = fixture_terminal()["address"].as_str().unwrap().to_owned();
        let notifications = vec![
            json!({"method":"event","params":{"seq":1,"type":"doc","data":{"name":"other-doc"}}}),
            json!({"method":"event","params":{"seq":2,"type":"title","terminal":address,"data":{"title":"spin"}}}),
            json!({"method":"event","params":{"seq":3,"type":"size","terminal":address,"data":{"rows":30}}}),
            json!({"method":"missed","params":{"seq":4,"terminals":[]}}),
        ];
        let core = fake_core(&path, 0, notifications, 2);
        let mut stream = HcEvents::open(socket(&path), &Endpoint::parse("hc:same-core")).unwrap();
        let stop = AtomicBool::new(false);
        stream.next(Duration::from_secs(1), &stop).unwrap();
        for _ in 0..3 {
            assert!(
                stream
                    .next(Duration::from_secs(1), &stop)
                    .unwrap()
                    .unwrap()
                    .is_empty()
            );
        }
        assert!(
            stream
                .next(Duration::from_secs(1), &stop)
                .unwrap()
                .unwrap()
                .iter()
                .any(|e| matches!(e, MuxEvent::Resync(_)))
        );
        assert_eq!(
            core.join().unwrap(),
            ["server.status", "events.subscribe", "doc.get", "doc.get"]
        );
    }
    #[test]
    fn missed_snapshot_discards_lower_and_equal_queued_events() {
        let path = std::path::PathBuf::from(format!("/tmp/nd-e-stale-{}.sock", std::process::id()));
        let terminal = fixture_terminal();
        let address = terminal["address"].as_str().unwrap();
        let core = fake_core(
            &path,
            0,
            vec![
                json!({"method":"missed","params":{"seq":10,"terminals":[terminal]}}),
                json!({"method":"event","params":{"seq":9,"type":"removed","terminal":address}}),
                json!({"method":"event","params":{"seq":10,"type":"removed","terminal":address}}),
                json!({"method":"event","params":{"seq":11,"type":"future-kind","terminal":address}}),
                json!({"method":"event","params":{"seq":12,"type":"removed","terminal":address}}),
            ],
            2,
        );
        let mut stream = HcEvents::open(socket(&path), &Endpoint::parse("hc:same-core")).unwrap();
        let stop = AtomicBool::new(false);
        stream.next(Duration::from_secs(1), &stop).unwrap();
        stream.next(Duration::from_secs(1), &stop).unwrap();
        for _ in 0..3 {
            assert_eq!(
                stream.next(Duration::from_secs(1), &stop).unwrap(),
                Some(Vec::new())
            );
            assert!(stream.model.terminals.contains_key(address));
        }
        assert!(matches!(
            stream
                .next(Duration::from_secs(1), &stop)
                .unwrap()
                .unwrap()
                .as_slice(),
            [MuxEvent::PaneClosed(_)]
        ));
        assert_eq!(
            core.join().unwrap(),
            ["server.status", "events.subscribe", "doc.get", "doc.get"]
        );
    }
    #[test]
    fn a_sequence_regression_requests_a_new_subscription() {
        let path = std::path::PathBuf::from(format!("/tmp/nd-e-seq-{}.sock", std::process::id()));
        let core = fake_core(
            &path,
            20,
            vec![json!({"method":"heartbeat","params":{"seq":0}})],
            1,
        );
        let mut stream = HcEvents::open(socket(&path), &Endpoint::parse("hc:same-core")).unwrap();
        let stop = AtomicBool::new(false);
        stream.next(Duration::from_secs(1), &stop).unwrap();
        assert!(matches!(
            stream.next(Duration::from_secs(1), &stop),
            Err(MuxError::Unavailable(_))
        ));
        core.join().unwrap();
    }
}
