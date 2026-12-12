#![cfg(feature = "test-support")]

#[path = "support/binary.rs"]
mod binary;

#[path = "support/cleanup.rs"]
mod cleanup;
#[path = "support/delivered.rs"]
mod delivered;
#[path = "support/executable.rs"]
mod executable;

#[path = "support/xws.rs"]
mod xws;

use namedrop::{
    ActorKind, MutationAttribution, PaneAddressId, PaneBindingId, StateNamespace, StateStore,
    execute_message_operation, send_operator_message,
};
use serde_json::json;
use xws::Fixture;

#[test]
fn operator_attention_uses_human_alias_without_capturing_a_pane_named_operator() {
    use namedrop::{AttentionItemDraft, AttentionItemId, AttentionSourceKind};
    let f = Fixture::new();
    f.register_all();
    f.rename("w1", "lead", "operator");
    let mut runtime = f.runtime("w1", "unused");
    runtime.current_pane_id = None;
    send_operator_message("attention-human", "@planner inspect", None, &runtime).unwrap();
    let pane_address: String = f
        .db()
        .query_row(
            "SELECT address_id FROM alias_claims WHERE session_socket_id='socket-a'
         AND worktree_id='w1' AND alias='operator' AND claim_state='active'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let ns = StateNamespace::for_space("socket-a", "w1");
    let mut store = StateStore::open(&f.state).unwrap();
    store
        .transaction(|tx| {
            for (id, source) in [("human", "operator:local"), ("pane", pane_address.as_str())] {
                tx.open_attention_item(
                    &ns,
                    &AttentionItemDraft {
                        id: AttentionItemId::new(id),
                        source_kind: AttentionSourceKind::PaneBinding,
                        source_id: source.to_owned(),
                        summary: id.to_owned(),
                    },
                    &MutationAttribution::new(ActorKind::Human, "test", 42),
                )?;
            }
            Ok(())
        })
        .unwrap();
    let rows = store.dashboard_rows(&ns).unwrap();
    let alias = |id: &str| {
        rows.attention
            .iter()
            .find(|row| row.item.id.as_str() == id)
            .unwrap()
            .subject_alias
            .as_deref()
    };
    assert_eq!(alias("pane"), Some("operator"));
    assert_eq!(alias("human"), Some("you"));
    let frame = namedrop::dashboard::snapshot::build(&rows, None, 42);
    let human = frame
        .attention
        .iter()
        .find(|item| item.summary.text == "human")
        .unwrap();
    assert_eq!(human.subject_alias.as_deref(), Some("you"));
    assert_eq!(human.message_id, None);
}

#[test]
fn operator_attention_normalizes_an_exact_remote_operator_envoy() {
    use namedrop::{AttentionItemDraft, AttentionItemId, AttentionSourceKind};
    let f = Fixture::new();
    f.register_all();
    let mut runtime = f.runtime("w1", "unused");
    runtime.current_pane_id = None;
    send_operator_message("attention-remote", "#ws2 @tester inspect", None, &runtime).unwrap();
    let envoy: String = f
        .db()
        .query_row(
            "SELECT address_id FROM space_envoys WHERE session_socket_id='socket-a'
         AND worktree_id='w2' AND origin_space_id='w1' AND origin_address_id='operator:local'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let ns = StateNamespace::for_space("socket-a", "w2");
    let mut store = StateStore::open(&f.state).unwrap();
    store
        .transaction(|tx| {
            tx.open_attention_item(
                &ns,
                &AttentionItemDraft {
                    id: AttentionItemId::new("remote-human"),
                    source_kind: AttentionSourceKind::PaneBinding,
                    source_id: envoy.clone(),
                    summary: "Remote operator".to_owned(),
                },
                &MutationAttribution::new(ActorKind::Human, "test", 42),
            )
        })
        .unwrap();
    let rows = store.dashboard_rows(&ns).unwrap();
    let attention = rows
        .attention
        .iter()
        .find(|row| row.item.id.as_str() == "remote-human")
        .unwrap();
    assert_eq!(attention.subject_alias.as_deref(), Some("you"));
    let frame = namedrop::dashboard::snapshot::build(&rows, None, 42);
    assert_eq!(frame.attention[0].subject_alias.as_deref(), Some("you"));
}

#[test]
fn cross_space_operator_terminal_relay_returns_to_the_human_and_routes_the_next_reply() {
    use namedrop::{AgentSessionId, DeliveryAttemptId, MessageId, TerminalRelayEnd};
    for complete_no_reply in [false, true] {
        let f = Fixture::new();
        f.register_all();
        let mut runtime = f.runtime("w1", "unused");
        runtime.current_pane_id = None;
        let sent = send_operator_message("remote-question", "#ws2 @tester inspect", None, &runtime)
            .unwrap();
        let envelope = f.herdr.last_envelope("pane-2-tester");
        let remote = StateNamespace::for_space("socket-a", "w2");
        let home = StateNamespace::for_space("socket-a", "w1");
        let mut store = StateStore::open(&f.state).unwrap();
        let ending = TerminalRelayEnd {
            agent_session_id: AgentSessionId::new(xws::session("pane-2-tester")),
            attempt_id: DeliveryAttemptId::new(envelope["control"]["attempt_id"].as_str().unwrap()),
            turn_started_at_ms: 0,
            ended_at_ms: 50,
            text: "Which option?".to_owned(),
        };
        let at = MutationAttribution::new(ActorKind::Plugin, "test-relay", 50);
        let deliveries_before: i64 = f
            .db()
            .query_row("SELECT COUNT(*) FROM mailbox_deliveries", [], |row| {
                row.get(0)
            })
            .unwrap();
        let prompts_before = f.herdr.prompts.lock().unwrap().len();
        if complete_no_reply {
            namedrop::execute_integration_operation(
                "complete",
                json!({"attempt_id":envelope["control"]["attempt_id"]}),
                &f.runtime("w2", "pane-2-tester"),
            )
            .unwrap();
        }
        let relayed = store
            .transaction(|tx| tx.relay_final_message(&remote, &ending, &at))
            .unwrap();
        assert!(relayed.is_some(), "operator envoys must relay");
        assert!(
            store
                .transaction(|tx| tx.relay_final_message(&remote, &ending, &at))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            f.db()
                .query_row("SELECT COUNT(*) FROM mailbox_deliveries", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            deliveries_before
        );
        assert_eq!(f.herdr.prompts.lock().unwrap().len(), prompts_before);
        assert_eq!(f.db().query_row("SELECT COUNT(*) FROM message_recipients r JOIN collaboration_messages m USING (session_socket_id,worktree_id,message_id) WHERE m.grammar_version='terminal-relay/v1'", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
        let frame =
            namedrop::dashboard::snapshot::build(&store.dashboard_rows(&home).unwrap(), None, 50);
        let wire = serde_json::to_value(&frame).unwrap();
        let message = relayed_message(&wire);
        assert_eq!(message["kind"], "reply");
        assert_eq!(message["thread_id"], sent["thread_id"]);
        assert!(message["legs"].as_array().unwrap().is_empty());
        assert_eq!(wire["attention"], json!([]));
        assert_ne!(wire["health"]["level"], "needs_you");
        let origin =
            namedrop::dashboard::snapshot::build(&store.dashboard_rows(&remote).unwrap(), None, 50);
        let origin = serde_json::to_value(&origin).unwrap();
        assert_eq!(relayed_message(&origin)["kind"], "reply");
        assert_eq!(origin["attention"], json!([]));
        f.advance(20);
        send_operator_message(
            "remote-answer",
            "@tester First option",
            Some(&MessageId::new(message["message_id"].as_str().unwrap())),
            &runtime,
        )
        .unwrap();
        let followup = f.herdr.last_envelope("pane-2-tester");
        assert_ne!(
            followup["control"]["attempt_id"],
            envelope["control"]["attempt_id"]
        );
        assert_eq!(Fixture::untrusted_body(&followup), "First option");
    }
}

fn relayed_message(wire: &serde_json::Value) -> &serde_json::Value {
    wire["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["body"]["text"] == "Which option?")
        .expect("relay in the conversation")
}

#[test]
fn cross_space_scraped_relay_keeps_its_label_and_attention_on_both_sides() {
    use namedrop::{
        AgentSessionId, AttentionItemDraft, AttentionItemId, AttentionSourceKind,
        DeliveryAttemptId, MessageId, TerminalRelayEnd,
    };
    let f = Fixture::new();
    f.register_all();
    let mut runtime = f.runtime("w1", "unused");
    runtime.current_pane_id = None;
    send_operator_message("remote-question", "#ws2 @tester inspect", None, &runtime).unwrap();
    let envelope = f.herdr.last_envelope("pane-2-tester");
    let attempt = envelope["control"]["attempt_id"].as_str().unwrap();
    f.db()
        .execute(
            "INSERT INTO transition_facts VALUES ('socket-a','w2',1000000,
             'terminal_relay_attempt',?1,'activated','plugin','terminal-relay',10)",
            [attempt],
        )
        .unwrap();
    let remote = StateNamespace::for_space("socket-a", "w2");
    let home = StateNamespace::for_space("socket-a", "w1");
    let mut store = StateStore::open(&f.state).unwrap();
    let at = MutationAttribution::new(ActorKind::Plugin, "test-relay", 50);
    let relay = store
        .transaction(|tx| {
            tx.relay_final_message(
                &remote,
                &TerminalRelayEnd {
                    agent_session_id: AgentSessionId::new(xws::session("pane-2-tester")),
                    attempt_id: DeliveryAttemptId::new(attempt),
                    turn_started_at_ms: 0,
                    ended_at_ms: 50,
                    text: "Which option?".to_owned(),
                },
                &at,
            )
        })
        .unwrap()
        .unwrap();
    let copy: String = f
        .db()
        .query_row(
            "SELECT message_id FROM bridged_messages WHERE origin_message_id=?1",
            [relay.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    for (ns, source) in [(&remote, relay.as_str()), (&home, copy.as_str())] {
        store
            .transaction(|tx| {
                tx.open_attention_item(
                    ns,
                    &AttentionItemDraft {
                        id: AttentionItemId::new(format!("terminal-relay:{attempt}")),
                        source_kind: AttentionSourceKind::TerminalRelay,
                        source_id: source.to_owned(),
                        summary: "@tester answered in their terminal and may need your reply."
                            .to_owned(),
                    },
                    &at,
                )
            })
            .unwrap();
    }
    let wire = |store: &mut StateStore, ns: &StateNamespace| {
        serde_json::to_value(namedrop::dashboard::snapshot::build(
            &store.dashboard_rows(ns).unwrap(),
            None,
            50,
        ))
        .unwrap()
    };
    let origin = wire(&mut store, &remote);
    assert_eq!(relayed_message(&origin)["kind"], "terminal_relay");
    let held = wire(&mut store, &home);
    let message = relayed_message(&held);
    assert_eq!(message["kind"], "terminal_relay");
    let card = held["attention"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["source_kind"] == "terminal_relay")
        .unwrap();
    assert_eq!(card["response"]["kind"], "reply");
    assert_eq!(card["response"]["address_id"], "envoy:w2:address-w2-tester");
    assert_eq!(card["response"]["message_id"], message["message_id"]);
    assert_eq!(held["health"]["level"], "needs_you");
    f.advance(20);
    send_operator_message(
        "remote-answer",
        "@tester First option",
        Some(&MessageId::new(message["message_id"].as_str().unwrap())),
        &runtime,
    )
    .unwrap();
    for ns in [&home, &remote] {
        assert!(!store.dashboard_rows(ns).unwrap().attention.iter().any(
            |item| item.item.source_kind == AttentionSourceKind::TerminalRelay
                && item.item.resolved_at_ms.is_none()
        ));
    }
}

#[test]
fn cross_space_operator_terminal_relay_is_suppressed_after_a_real_reply() {
    use namedrop::{AgentSessionId, DeliveryAttemptId, TerminalRelayEnd};
    let f = Fixture::new();
    f.register_all();
    let mut runtime = f.runtime("w1", "unused");
    runtime.current_pane_id = None;
    send_operator_message("remote-question", "#ws2 @tester inspect", None, &runtime).unwrap();
    let envelope = f.herdr.last_envelope("pane-2-tester");
    f.advance(5);
    f.reply_to("w2", "pane-2-tester", &envelope, "@operator Done.");
    let mut store = StateStore::open(&f.state).unwrap();
    let relayed = store
        .transaction(|tx| {
            tx.relay_final_message(
                &StateNamespace::for_space("socket-a", "w2"),
                &TerminalRelayEnd {
                    agent_session_id: AgentSessionId::new(xws::session("pane-2-tester")),
                    attempt_id: DeliveryAttemptId::new(
                        envelope["control"]["attempt_id"].as_str().unwrap(),
                    ),
                    turn_started_at_ms: 0,
                    ended_at_ms: 50,
                    text: "Which option?".to_owned(),
                },
                &MutationAttribution::new(ActorKind::Plugin, "test-relay", 50),
            )
        })
        .unwrap();
    assert!(relayed.is_none());
    assert_eq!(f.db().query_row("SELECT COUNT(*) FROM collaboration_messages WHERE grammar_version='terminal-relay/v1'", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
}

#[test]
fn cross_space_agent_envoys_do_not_relay() {
    use namedrop::{AgentSessionId, DeliveryAttemptId, TerminalRelayEnd};
    for author_kind in ["human", "agent_session"] {
        let f = Fixture::new();
        f.register_all();
        execute_message_operation("send", json!({"request_id":"agent-question", "source":"#ws2 @tester inspect", "author_kind":author_kind}), &f.runtime("w1", "pane-1-lead")).unwrap();
        f.wake("w1");
        let envelope = f.herdr.last_envelope("pane-2-tester");
        let mut store = StateStore::open(&f.state).unwrap();
        let relayed = store
            .transaction(|tx| {
                tx.relay_final_message(
                    &StateNamespace::for_space("socket-a", "w2"),
                    &TerminalRelayEnd {
                        agent_session_id: AgentSessionId::new(xws::session("pane-2-tester")),
                        attempt_id: DeliveryAttemptId::new(
                            envelope["control"]["attempt_id"].as_str().unwrap(),
                        ),
                        turn_started_at_ms: 0,
                        ended_at_ms: 50,
                        text: "Which option?".to_owned(),
                    },
                    &MutationAttribution::new(ActorKind::Plugin, "test-relay", 50),
                )
            })
            .unwrap();
        assert!(relayed.is_none());
        assert_eq!(f.db().query_row("SELECT COUNT(*) FROM collaboration_messages WHERE grammar_version='terminal-relay/v1'", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
    }
}

#[test]
fn paneless_operator_round_trip_uses_the_ledger_without_an_operator_pane() {
    let f = Fixture::new();
    f.register_all();
    f.rename("w1", "lead", "operator");
    f.herdr.prompts.lock().unwrap().clear();
    f.herdr.commands.lock().unwrap().clear();
    f.herdr.notifications.lock().unwrap().clear();
    let mut runtime = f.runtime("w1", "unused");
    runtime.current_pane_id = None;

    assert!(
        execute_message_operation(
            "send",
            json!({"request_id":"pane-required","source":"@planner investigate"}),
            &runtime,
        )
        .unwrap_err()
        .to_string()
        .contains("current Herdr pane")
    );
    let sent =
        send_operator_message("operator-local", "@planner investigate", None, &runtime).unwrap();
    let envelope = f.herdr.last_envelope("pane-1-planner");
    assert_eq!(envelope["control"]["sender"]["alias"], "operator");
    assert_eq!(envelope["control"]["message_id"], sent["message_id"]);
    assert_eq!(envelope["control"]["reply_mode"], "agent_thread");
    let operator = envelope["control"]["sender"]["address_id"]
        .as_str()
        .unwrap();
    let db = f.db();
    let assert_disposition =
        |workspace: &str, envelope: &serde_json::Value, reply: &serde_json::Value| {
            let disposition: (String, String) = db
                .query_row(
                    "SELECT disposition_kind, disposition_id FROM delivery_dispositions
             WHERE worktree_id = ?1 AND attempt_id = ?2",
                    [
                        workspace,
                        envelope["control"]["attempt_id"].as_str().unwrap(),
                    ],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(
                disposition,
                (
                    "reply".to_owned(),
                    reply["message_id"].as_str().unwrap().to_owned()
                )
            );
        };
    let count = |query: &str| {
        db.query_row(query, [operator], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM pane_addresses WHERE address_id = ?1"),
        1
    );
    for table in [
        "alias_claims",
        "pane_bindings",
        "agent_session_observations",
        "integration_registrations",
    ] {
        assert_eq!(
            count(&format!(
                "SELECT COUNT(*) FROM {table} WHERE address_id = ?1"
            )),
            0,
            "{table}"
        );
    }
    let author: (String, Option<String>) = db.query_row(
        "SELECT author_kind, author_session_snapshot FROM collaboration_messages WHERE message_id = ?1",
        [sent["message_id"].as_str().unwrap()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(author, ("human".to_owned(), None));

    f.rename("w1", "planner", "worker");
    let replay =
        send_operator_message("operator-local", "@planner investigate", None, &runtime).unwrap();
    assert_eq!(replay["message_id"], sent["message_id"]);
    assert_eq!(replay["idempotent_replay"], true);
    assert_eq!(f.herdr.envelopes("pane-1-planner").len(), 1);
    let before_refusals = f.message_rows();
    assert!(
        send_operator_message(
            "operator-local",
            "@worker different content",
            None,
            &runtime
        )
        .is_err()
    );
    assert!(
        send_operator_message("operator-unknown", "@ghost investigate", None, &runtime)
            .unwrap_err()
            .to_string()
            .contains("ghost")
    );
    let mut missing_workspace = f.runtime("w1", "unused");
    missing_workspace.current_pane_id = None;
    missing_workspace.workspace_id = None;
    assert!(
        send_operator_message(
            "operator-no-home",
            "@worker investigate",
            None,
            &missing_workspace
        )
        .unwrap_err()
        .to_string()
        .contains("explicit source workspace")
    );
    assert_eq!(f.message_rows(), before_refusals);

    let reply = f.reply_to("w1", "pane-1-planner", &envelope, "@operator answer-local");
    assert_disposition("w1", &envelope, &reply);
    let rows = f.message_rows();
    let dispositions = f.count("SELECT COUNT(*) FROM delivery_dispositions");
    let replay = f.reply_to("w1", "pane-1-planner", &envelope, "@operator answer-local");
    assert_eq!(replay["message_id"], reply["message_id"]);
    assert_eq!(replay["idempotent_replay"], true);
    assert_eq!(f.message_rows(), rows);
    assert_eq!(
        f.count("SELECT COUNT(*) FROM delivery_dispositions"),
        dispositions
    );
    assert_eq!(reply["thread_id"], sent["thread_id"]);
    assert_eq!(f.delivery_states("w1", &reply["message_id"]), ["settled"]);
    assert_eq!(f.delivery_states("w1", &sent["message_id"]), ["settled"]);
    let target: String = db
        .query_row(
            "SELECT in_reply_to FROM collaboration_messages WHERE message_id = ?1",
            [reply["message_id"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(target, sent["message_id"].as_str().unwrap());
    let recipient: String = db
        .query_row(
            "SELECT address_id FROM message_recipients WHERE message_id = ?1",
            [reply["message_id"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(recipient, operator);
    assert!(
        f.herdr.envelopes("pane-1-lead").is_empty(),
        "the pane holding @operator must not capture the reply"
    );

    let mut projection_store = StateStore::open(&f.state).unwrap();
    let frame = namedrop::dashboard::snapshot::build(
        &projection_store
            .dashboard_rows(&StateNamespace::for_space("socket-a", "w1"))
            .unwrap(),
        None,
        42,
    );
    assert_eq!(
        frame
            .participants
            .iter()
            .filter(|lane| lane.address_id == "human")
            .count(),
        1
    );
    assert!(
        frame
            .participants
            .iter()
            .any(|lane| lane.address_id == "address-w1-lead" && lane.alias == "@operator")
    );
    let ns = StateNamespace::for_space("socket-a", "w1");
    assert!(
        StateStore::open(&f.state)
            .unwrap()
            .transaction(|tx| tx.bind_pane(
                &ns,
                &PaneBindingId::new("operator-binding"),
                &PaneAddressId::new(operator),
                "pane-1-lead",
                &MutationAttribution::new(ActorKind::Human, "test", 42),
            ))
            .is_err()
    );

    for (request, source, recipients) in [
        (
            "operator-remote",
            "#ws2 @tester investigate",
            vec![("w2", "pane-2-tester")],
        ),
        (
            "operator-all",
            "#all @lead investigate",
            vec![("w2", "pane-2-lead"), ("w3", "pane-3-lead")],
        ),
    ] {
        let sent = send_operator_message(request, source, None, &runtime).unwrap();
        for (workspace, pane) in recipients {
            let envelope = f.herdr.last_envelope(pane);
            let body = format!("{request}-{workspace}");
            let reply = f.reply_to(workspace, pane, &envelope, &format!("@operator {body}"));
            assert_disposition(workspace, &envelope, &reply);
            let rows = f.message_rows();
            let dispositions = f.count("SELECT COUNT(*) FROM delivery_dispositions");
            let replay = f.reply_to(workspace, pane, &envelope, &format!("@operator {body}"));
            assert_eq!(replay["message_id"], reply["message_id"]);
            assert_eq!(replay["idempotent_replay"], true);
            assert_eq!(f.message_rows(), rows);
            assert_eq!(
                f.count("SELECT COUNT(*) FROM delivery_dispositions"),
                dispositions
            );
            let (target, thread, state): (String, String, String) = db
                .query_row(
                    "SELECT m.in_reply_to, m.thread_id, d.state
                 FROM collaboration_messages m JOIN mailbox_deliveries d
                   USING (session_socket_id, worktree_id, message_id)
                 WHERE m.worktree_id = 'w1' AND m.body = ?1 AND d.address_id = ?2",
                    [&body, operator],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            assert_eq!(target, sent["message_id"].as_str().unwrap());
            assert_eq!(thread, sent["thread_id"].as_str().unwrap());
            assert_eq!(state, "settled");
        }
        let replay = send_operator_message(request, source, None, &runtime).unwrap();
        assert_eq!(replay["message_id"], sent["message_id"]);
        assert_eq!(replay["idempotent_replay"], true);
    }

    f.drain("w1");
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM mailbox_deliveries WHERE address_id = ?1 AND state <> 'settled'"
        ),
        0
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM delivery_attempts WHERE address_id = ?1"),
        0
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM pane_bindings WHERE address_id = ?1"),
        0
    );
    assert!(
        db.prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query([])
            .unwrap()
            .next()
            .unwrap()
            .is_none()
    );
    assert!(f.herdr.notifications.lock().unwrap().is_empty());
    assert!(f.herdr.runs.lock().unwrap().is_empty());
    let prompts = f.herdr.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 4);
    assert!(prompts.iter().all(|(pane, _)| {
        [
            "pane-1-planner",
            "pane-2-tester",
            "pane-2-lead",
            "pane-3-lead",
        ]
        .contains(&pane.as_str())
    }));
    println!(
        "operator round trips verified locally, through #ws2, and through #all; replies persisted and settled with zero operator attempts, bindings, notifications, or pane input"
    );
}

#[test]
fn operator_followup_and_projection_keep_one_human_lane_after_window_rolls() {
    use namedrop::MessageId;
    use namedrop::dashboard::snapshot::{HUMAN, ParticipantKind, build};
    let f = Fixture::new();
    f.register_all();
    let mut runtime = f.runtime("w1", "unused");
    runtime.current_pane_id = None;
    let sent =
        send_operator_message("thread-first", "@planner investigate", None, &runtime).unwrap();
    let envelope = f.herdr.last_envelope("pane-1-planner");
    let reply = f.reply_to("w1", "pane-1-planner", &envelope, "@operator answer");
    let target = MessageId::new(reply["message_id"].as_str().unwrap());
    let followup = send_operator_message(
        "thread-followup",
        "@planner continue",
        Some(&target),
        &runtime,
    )
    .unwrap();
    assert_eq!(followup["thread_id"], sent["thread_id"]);
    assert_eq!(
        send_operator_message(
            "thread-followup",
            "@planner continue",
            Some(&target),
            &runtime
        )
        .unwrap()["message_id"],
        followup["message_id"]
    );
    let original = MessageId::new(sent["message_id"].as_str().unwrap());
    assert!(
        send_operator_message(
            "thread-followup",
            "@planner continue",
            Some(&original),
            &runtime
        )
        .is_err()
    );
    let before = f.message_rows();
    assert!(
        send_operator_message(
            "wrong-workspace",
            "@planner continue",
            Some(&MessageId::new("missing-target")),
            &runtime
        )
        .is_err()
    );
    assert_eq!(f.message_rows(), before);
    send_operator_message(
        "waiting-request",
        "@planner another request",
        None,
        &runtime,
    )
    .unwrap();
    let ns = StateNamespace::for_space("socket-a", "w1");
    let mut store = StateStore::open(&f.state).unwrap();
    let frame = build(&store.dashboard_rows(&ns).unwrap(), None, 42);
    assert_eq!(
        frame
            .participants
            .iter()
            .filter(|lane| lane.kind == ParticipantKind::Human)
            .count(),
        1
    );
    assert!(
        frame
            .participants
            .iter()
            .all(|lane| lane.address_id != "operator:local")
    );
    let projected_reply = frame
        .messages
        .iter()
        .find(|row| row.message_id == reply["message_id"].as_str().unwrap())
        .unwrap();
    assert_eq!(projected_reply.legs[0].to, HUMAN);
    assert!(
        frame.participants[0]
            .waiting_on
            .contains(&"@planner".to_owned())
    );
    let history = store.dashboard_history(&ns, None, 100).unwrap().unwrap();
    assert!(
        history
            .legs
            .iter()
            .any(|leg| leg.message_id == projected_reply.message_id && leg.address_id == HUMAN)
    );
    for index in 0..151 {
        f.agent_send(
            "w1",
            "pane-1-lead",
            &format!("window-{index}"),
            "@planner later",
        );
    }
    let rows = store.dashboard_rows(&ns).unwrap();
    assert!(rows.messages.iter().all(|row| !row.author_is_human));
    let frame = build(&rows, None, 42);
    assert_eq!(frame.participants[0].address_id, HUMAN);
    assert_eq!(
        frame
            .participants
            .iter()
            .filter(|lane| lane.kind == ParticipantKind::Human)
            .count(),
        1
    );
    drop(store);
    let mut reopened = StateStore::open(&f.state).unwrap();
    let frame = build(&reopened.dashboard_rows(&ns).unwrap(), None, 42);
    assert_eq!(frame.participants[0].address_id, HUMAN);
    let replay =
        send_operator_message("thread-first", "@planner investigate", None, &runtime).unwrap();
    assert_eq!(replay["message_id"], sent["message_id"]);
    let remote =
        send_operator_message("projection-remote", "#ws2 @tester inspect", None, &runtime).unwrap();
    let envelope = f.herdr.last_envelope("pane-2-tester");
    f.reply_to("w2", "pane-2-tester", &envelope, "@operator remote-answer");
    let remote_ns = StateNamespace::for_space("socket-a", "w2");
    let frame = build(&reopened.dashboard_rows(&remote_ns).unwrap(), None, 42);
    assert_eq!(
        frame
            .participants
            .iter()
            .filter(|lane| lane.kind == ParticipantKind::Human)
            .count(),
        1
    );
    assert!(
        frame
            .messages
            .iter()
            .any(|row| row.legs.iter().any(|leg| leg.to == HUMAN))
    );
    assert!(frame.messages.iter().any(|row| row.author == HUMAN));
    assert!(remote["message_id"].is_string());
}

#[test]
fn duplicate_workspace_labels_and_dashboard_hash_targets_refuse_without_messages() {
    use namedrop::dashboard::snapshot::SpaceKey;
    let f = Fixture::new();
    f.register_all();
    let mut runtime = f.runtime("w1", "unused");
    runtime.current_pane_id = None;
    f.herdr.labels.lock().unwrap()[2].1 = "ws2".to_owned();
    let before = f.message_rows();
    let error =
        send_operator_message("duplicate-label", "#ws2 @lead inspect", None, &runtime).unwrap_err();
    assert!(
        error.to_string().contains("w2") && error.to_string().contains("w3"),
        "{error}"
    );
    let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w2"));
    assert!(
        send_operator_message(
            "hash-target",
            &format!("#{} @lead inspect", key.as_str()),
            None,
            &runtime
        )
        .is_err()
    );
    assert_eq!(f.message_rows(), before);
}

#[test]
fn operator_identity_survives_reopen_and_refuses_pane_lifecycle_mutations() {
    use namedrop::{
        AgentRuntime, AgentSessionId, PaneAddressDraft, PaneRoleId, execute_lifecycle_operation,
    };
    let f = Fixture::new();
    f.register_all();
    let mut runtime = f.runtime("w1", "unused");
    runtime.current_pane_id = None;
    let sent = send_operator_message("guard-create", "@planner inspect", None, &runtime).unwrap();
    let ns = StateNamespace::for_space("socket-a", "w1");
    let id = PaneAddressId::new("operator:local");
    let attribution = MutationAttribution::new(ActorKind::Human, "test", 42);
    let binding = PaneBindingId::new("forbidden-binding");
    macro_rules! refuses {
        ($mutation:expr) => {
            assert!(
                StateStore::open(&f.state)
                    .unwrap()
                    .transaction($mutation)
                    .unwrap_err()
                    .to_string()
                    .contains("the person's identity")
            );
        };
    }
    refuses!(|tx| tx.bind_pane(&ns, &binding, &id, "pane-1-lead", &attribution));
    refuses!(|tx| tx.rebind_pane(&ns, &binding, &id, "pane-1-lead", &attribution));
    refuses!(|tx| tx.unbind_pane(&ns, &id, &attribution));
    refuses!(|tx| tx.retire_pane_address(&ns, &id, &attribution));
    refuses!(|tx| tx.remove_pane_address(&ns, &id, &attribution));
    refuses!(|tx| tx.cancel_and_remove_pane_address(&ns, &id, &attribution));
    refuses!(|tx| tx.replace_alias(&ns, &id, "other", &attribution));
    refuses!(|tx| tx.set_address_persona(&ns, &id, Some("Changed.")));
    refuses!(|tx| tx.set_address_collaboration_disabled(&ns, &id, true, &attribution));
    refuses!(|tx| tx.observe_agent_session(
        &ns,
        "forbidden-observation",
        &id,
        &AgentSessionId::new("session"),
        "idle",
        &attribution
    ));
    refuses!(|tx| tx.issue_integration_challenge(
        &ns,
        "forbidden-registration",
        &id,
        AgentRuntime::Codex,
        "nonce",
        &attribution
    ));
    for (address, role) in [
        ("operator:local", "other-role"),
        ("other-address", "role-operator"),
    ] {
        refuses!(|tx| tx.create_pane_address(
            &ns,
            &PaneAddressDraft {
                id: PaneAddressId::new(address),
                role_id: PaneRoleId::new(role),
                role_name: "other".to_owned(),
                role_description: "other".to_owned(),
                alias: "other".to_owned(),
            },
            &attribution
        ));
    }
    for (operation, input) in [
        (
            "address.rename",
            json!({"address_id":"operator:local", "alias":"other"}),
        ),
        (
            "address.persona",
            json!({"address_id":"operator:local", "description":"other"}),
        ),
        ("address.retire", json!({"address_id":"operator:local"})),
        ("address.remove", json!({"address_id":"operator:local"})),
        (
            "address.bind",
            json!({"address_id":"operator:local", "pane_id":"pane-1-lead"}),
        ),
    ] {
        assert!(
            execute_lifecycle_operation(operation, input, &f.runtime("w1", "pane-1-lead")).is_err()
        );
    }
    assert_eq!(
        send_operator_message("guard-create", "@planner inspect", None, &runtime).unwrap()["message_id"],
        sent["message_id"]
    );
    let db = f.db();
    let stored: (String, i64, i64, String, Option<String>, Option<String>) = db.query_row(
        "SELECT role_id, retired, collaboration_disabled, pane_type, persona, remote_commands_terminal_id FROM pane_addresses WHERE worktree_id='w1' AND address_id='operator:local'",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
    ).unwrap();
    assert_eq!(
        stored,
        (
            "role-operator".to_owned(),
            0,
            0,
            "agent".to_owned(),
            None,
            None
        )
    );
    for table in [
        "alias_claims",
        "pane_bindings",
        "agent_session_observations",
        "integration_registrations",
    ] {
        assert_eq!(
            f.count(&format!(
                "SELECT COUNT(*) FROM {table} WHERE address_id='operator:local'"
            )),
            0
        );
    }
}

#[test]
fn conflicting_reserved_identity_is_never_adopted_or_rewritten() {
    for conflict in [
        "role",
        "address",
        "shared-role",
        "retired",
        "bound",
        "terminal",
    ] {
        let f = Fixture::new();
        f.register_all();
        let db = f.db();
        db.execute("INSERT INTO pane_roles (session_socket_id,worktree_id,role_id,name,description) VALUES ('socket-a','w1','role-operator',?1,?2)",
            if conflict == "role" { ["wrong", "wrong"] } else { ["operator", "Paneless local operator."] }).unwrap();
        let address = if conflict == "shared-role" {
            "someone-else"
        } else {
            "operator:local"
        };
        let role = if conflict == "address" {
            "role-w1-lead"
        } else {
            "role-operator"
        };
        db.execute("INSERT INTO pane_addresses (session_socket_id,worktree_id,address_id,role_id,retired,collaboration_disabled,created_at_ms,pane_type) VALUES ('socket-a','w1',?1,?2,?3,0,1,?4)",
            rusqlite::params![address, role, conflict == "retired", if conflict == "terminal" { "terminal" } else { "agent" }]).unwrap();
        if conflict == "bound" {
            db.execute("INSERT INTO pane_bindings (session_socket_id,worktree_id,binding_id,address_id,pane_id,active,bound_at_ms) VALUES ('socket-a','w1','bad-binding','operator:local','bad-pane',1,1)", []).unwrap();
        }
        let before = f.message_rows();
        let mut runtime = f.runtime("w1", "unused");
        runtime.current_pane_id = None;
        assert!(
            send_operator_message("conflict", "@planner inspect", None, &runtime)
                .unwrap_err()
                .to_string()
                .contains("the person's reserved address conflicts with existing state"),
            "{conflict}"
        );
        assert_eq!(f.message_rows(), before);
        assert_eq!(
            f.count("SELECT COUNT(*) FROM pane_addresses WHERE role_id='role-operator'"),
            if conflict == "address" { 0 } else { 1 }
        );
    }
}

#[test]
fn conflicting_operator_identity_keeps_home_and_envoy_projection_in_agent_lanes() {
    let conflicts = [
        "UPDATE pane_roles SET name='wrong' WHERE role_id='role-operator'",
        "UPDATE pane_roles SET description='wrong' WHERE role_id='role-operator'",
        "UPDATE pane_addresses SET role_id='role-w1-lead' WHERE address_id='operator:local'",
        "UPDATE pane_addresses SET retired=1 WHERE address_id='operator:local'",
        "UPDATE pane_addresses SET collaboration_disabled=1 WHERE address_id='operator:local'",
        "UPDATE pane_addresses SET pane_type='terminal' WHERE address_id='operator:local'",
        "UPDATE pane_addresses SET remote_commands_terminal_id='terminal' WHERE address_id='operator:local'",
        "UPDATE pane_addresses SET persona='legacy' WHERE address_id='operator:local'",
        "INSERT INTO pane_addresses (session_socket_id,worktree_id,address_id,role_id,retired,collaboration_disabled,created_at_ms) VALUES ('socket-a','w1','shared','role-operator',0,0,1)",
        "INSERT INTO alias_claims (session_socket_id,worktree_id,alias,address_id,claim_state) VALUES ('socket-a','w1','legacy','operator:local','tombstone')",
        "INSERT INTO pane_bindings (session_socket_id,worktree_id,binding_id,address_id,pane_id,active,bound_at_ms) VALUES ('socket-a','w1','legacy','operator:local','legacy',0,1)",
        "INSERT INTO agent_session_observations (session_socket_id,worktree_id,observation_id,address_id,agent_session_id,status,observed_at_ms) VALUES ('socket-a','w1','legacy','operator:local','legacy','idle',1)",
        "INSERT INTO integration_registrations (session_socket_id,worktree_id,registration_id,address_id,agent_session_id,runtime,protocol_version,capability_profile,active) SELECT session_socket_id,worktree_id,'legacy','operator:local',agent_session_id,runtime,protocol_version,capability_profile,0 FROM integration_registrations WHERE worktree_id='w1' AND address_id='address-w1-lead'",
    ];
    for conflict in conflicts {
        let f = Fixture::new();
        f.register_all();
        f.sql("INSERT INTO pane_roles (session_socket_id,worktree_id,role_id,name,description) VALUES ('socket-a','w1','role-operator','operator','Paneless local operator.');
            INSERT INTO pane_addresses (session_socket_id,worktree_id,address_id,role_id,retired,collaboration_disabled,created_at_ms) VALUES ('socket-a','w1','operator:local','role-operator',0,0,1);
            INSERT INTO pane_addresses (session_socket_id,worktree_id,address_id,role_id,retired,collaboration_disabled,created_at_ms) VALUES ('socket-a','w2','legacy-envoy','role-w2-lead',0,0,1);
            INSERT INTO space_envoys (session_socket_id,worktree_id,address_id,origin_space_id,origin_address_id,origin_alias,origin_label,host_label) VALUES ('socket-a','w2','legacy-envoy','w1','operator:local','operator','ws1','ws2');");
        f.sql(conflict);
        let runtime = f.runtime("w1", "unused");
        assert!(
            send_operator_message("conflict", "@planner inspect", None, &runtime)
                .unwrap_err()
                .to_string()
                .contains("the person's reserved address conflicts with existing state"),
            "{conflict}"
        );
        assert_eq!(f.message_rows(), (0, 0), "{conflict}");
        let mut store = StateStore::open(&f.state).unwrap();
        let home = store
            .dashboard_rows(&StateNamespace::for_space("socket-a", "w1"))
            .unwrap();
        assert_eq!(
            home.addresses
                .iter()
                .filter(|row| row.address_id == "operator:local")
                .count(),
            1,
            "conflicting home identity must remain an ordinary record: {conflict}"
        );
        for workspace in ["w1", "w2"] {
            let frame = namedrop::dashboard::snapshot::build(
                &store
                    .dashboard_rows(&StateNamespace::for_space("socket-a", workspace))
                    .unwrap(),
                None,
                42,
            );
            assert_eq!(
                frame
                    .participants
                    .iter()
                    .filter(|lane| lane.address_id == "human")
                    .count(),
                0,
                "conflicting identity must not create a human lane in {workspace}: {conflict}"
            );
        }
    }
}

#[test]
fn conflicting_operator_pane_receives_ordinary_alias_send_without_silent_settlement() {
    let f = Fixture::new();
    f.register_all();
    f.sql("INSERT INTO pane_roles (session_socket_id,worktree_id,role_id,name,description) VALUES ('socket-a','w1','role-operator','wrong','legacy pane');
        INSERT INTO pane_addresses (session_socket_id,worktree_id,address_id,role_id,retired,collaboration_disabled,created_at_ms) VALUES ('socket-a','w1','operator:local','role-operator',0,0,1);
        UPDATE alias_claims SET address_id='operator:local' WHERE worktree_id='w1' AND address_id='address-w1-lead';
        UPDATE pane_bindings SET address_id='operator:local' WHERE worktree_id='w1' AND address_id='address-w1-lead';
        UPDATE agent_session_observations SET address_id='operator:local' WHERE worktree_id='w1' AND address_id='address-w1-lead';
        UPDATE integration_registrations SET address_id='operator:local' WHERE worktree_id='w1' AND address_id='address-w1-lead';");
    assert!(
        send_operator_message(
            "conflict",
            "@planner inspect",
            None,
            &f.runtime("w1", "unused")
        )
        .is_err()
    );
    f.herdr.prompts.lock().unwrap().clear();
    let sent = f.agent_send("w1", "pane-1-planner", "legacy-send", "@lead inspect");
    assert_eq!(
        f.delivery_states("w1", &sent["message_id"]),
        ["submitted"],
        "the conflicting reserved address is an ordinary pane recipient"
    );
    assert_eq!(f.herdr.envelopes("pane-1-lead").len(), 1);
    let mut store = StateStore::open(&f.state).unwrap();
    let namespace = StateNamespace::for_space("socket-a", "w1");
    let frame =
        namedrop::dashboard::snapshot::build(&store.dashboard_rows(&namespace).unwrap(), None, 42);
    let message = frame
        .messages
        .iter()
        .find(|row| row.message_id == sent["message_id"].as_str().unwrap())
        .unwrap();
    assert_eq!(message.legs[0].to, "operator:local");
    let history = store
        .dashboard_history(&namespace, None, 100)
        .unwrap()
        .unwrap();
    assert_eq!(history.legs[0].address_id, "operator:local");
    assert!(
        frame
            .participants
            .iter()
            .any(|lane| lane.address_id == "operator:local")
    );
    assert!(
        frame
            .participants
            .iter()
            .all(|lane| lane.address_id != "human")
    );
}

#[test]
fn synchronous_terminal_completion_keeps_the_queued_successor_retryable() {
    use namedrop::{
        LifecycleRuntime,
        mux::{
            Allowance, Applied, Closing, Depth, Effect, Endpoint, InputKind, InputOutcome, MuxAct,
            MuxError, MuxInput, MuxRead, NewSpace, NewTab, PaneId, PaneInput, PaneProcess, Scope,
            Screen, ScreenRequest, Survey, TabId,
        },
    };
    use std::{path::PathBuf, sync::atomic::Ordering};

    /// The fixture's space, whose every line typed into a pane runs that
    /// pane's terminal command to its end before the delivery returns.
    struct CompletingTerminal<'a>(&'a Fixture);
    impl MuxRead for CompletingTerminal<'_> {
        fn endpoint(&self) -> &Endpoint {
            self.0.herdr.space.endpoint()
        }
        fn survey(&self, scope: Scope<'_>, depth: Depth) -> Result<Survey, MuxError> {
            self.0.herdr.space.survey(scope, depth)
        }
        fn screen(&self, pane: &PaneId, request: ScreenRequest) -> Result<Screen, MuxError> {
            self.0.herdr.space.screen(pane, request)
        }
        fn process(&self, pane: &PaneId) -> Result<PaneProcess, MuxError> {
            self.0.herdr.space.process(pane)
        }
        fn tab_label(&self, tab: &TabId) -> Result<Option<String>, MuxError> {
            self.0.herdr.space.tab_label(tab)
        }
        fn integration_root(&self) -> Result<Option<PathBuf>, MuxError> {
            self.0.herdr.space.integration_root()
        }
        fn within<'a>(&'a self, allowance: Allowance<'a>) -> Box<dyn MuxRead + 'a> {
            self.0.herdr.space.within(allowance)
        }
    }
    impl MuxAct for CompletingTerminal<'_> {
        fn apply(&self, effect: &Effect) -> Result<Applied, MuxError> {
            self.0.herdr.space.apply(effect)
        }
        fn open_space(&self, cwd: &str, label: &str) -> Result<NewSpace, MuxError> {
            self.0.herdr.space.open_space(cwd, label)
        }
        fn open_tab(
            &self,
            space: &namedrop::SpaceId,
            cwd: &str,
            label: &str,
        ) -> Result<NewTab, MuxError> {
            self.0.herdr.space.open_tab(space, cwd, label)
        }
        fn close(&self, closing: &Closing) -> Result<(), MuxError> {
            self.0.herdr.space.close(closing)
        }
    }
    impl MuxInput for CompletingTerminal<'_> {
        fn deliver(&self, input: PaneInput<'_>) -> InputOutcome {
            let ran = matches!(input.kind(), InputKind::Line(_)).then(|| input.pane().clone());
            let outcome = self.0.herdr.space.deliver(input);
            if let Some(pane) = ran {
                assert_eq!(self.0.run_terminal("w1", pane.as_str()), Ok(0));
            }
            outcome
        }
    }

    let f = Fixture::new();
    f.add_terminal("w1", "shell", "pane-shell");
    f.herdr.shells_busy.store(true, Ordering::Relaxed);
    for request in ["first", "second"] {
        send_operator_message(request, "@shell true", None, &f.runtime("w1", "unused")).unwrap();
    }
    f.herdr.shells_busy.store(false, Ordering::Relaxed);
    let executor = CompletingTerminal(&f);
    let runtime = LifecycleRuntime {
        state_directory: &f.state,
        home_directory: None,
        agent_config: namedrop::AgentConfigDirectories::default(),
        cwd: &f.root,
        workspace_id: Some("w1"),
        current_pane_id: None,
        session_socket_id: "socket-a",
        mux: &executor,
        clock: &f.clock,
        ids: &f.ids,
    };
    let report = namedrop::drain_mailboxes(&runtime).unwrap();
    assert_eq!(f.texts("SELECT state FROM mailbox_deliveries WHERE address_id='address-w1-shell' ORDER BY rowid"), ["settled", "queued"]);
    assert!(report.terminal_running.is_empty());
    assert_eq!(
        report.terminal_waiting,
        [PaneAddressId::new("address-w1-shell")]
    );
    assert!(report.awaits_retry());
    namedrop::drain_mailboxes(&runtime).unwrap();
    assert_eq!(f.count("SELECT COUNT(*) FROM delivery_attempts"), 2);
    assert_eq!(
        f.count("SELECT COUNT(*) FROM terminal_executions WHERE completed_at_ms IS NOT NULL"),
        2
    );
    assert_eq!(f.herdr.runs.lock().unwrap().len(), 2);
}

#[test]
fn terminal_dispatch_precedes_agent_confirmation_probes() {
    use namedrop::mux::fake::{Call, Read};
    use std::sync::atomic::Ordering;

    let f = Fixture::new();
    f.register_all();
    f.add_terminal("w1", "shell", "pane-shell");
    let runtime = f.runtime("w1", "unused");
    f.herdr.shells_busy.store(true, Ordering::Relaxed);
    f.herdr
        .statuses
        .lock()
        .unwrap()
        .insert("pane-1-planner".into(), "working".into());
    send_operator_message("agent", "@planner inspect", None, &runtime).unwrap();
    send_operator_message("terminal", "@shell true", None, &runtime).unwrap();
    assert_eq!(f.count("SELECT count(*) FROM delivery_attempts"), 0);

    // The planner sorts ahead of the shell by address. Both are now ready.
    f.herdr.statuses.lock().unwrap().clear();
    f.herdr.shells_busy.store(false, Ordering::Relaxed);
    f.herdr.commands.lock().unwrap().clear();
    namedrop::drain_mailboxes(&runtime).unwrap();
    assert_eq!(f.herdr.envelopes("pane-1-planner").len(), 1);
    let calls = f.herdr.commands.lock().unwrap();
    let shell = calls
        .iter()
        .position(xws::runs_line)
        .expect("shell command");
    assert!(
        !calls[..shell].iter().any(|call| matches!(call,
            Call::Read(Read::Process(pane)) if pane.as_str() != "pane-shell"
        )),
        "the terminal waited for an unrelated agent process lookup"
    );
    assert!(
        !calls[..shell]
            .iter()
            .any(|call| matches!(call, Call::Input(_))),
        "the terminal waited behind an agent prompt"
    );
    for agent in ["pane-1-planner", "pane-1-lead"] {
        let probes = calls.iter().filter(
            |call| matches!(call, Call::Read(Read::Process(pane)) if pane.as_str() == agent),
        );
        assert!(probes.count() <= 1, "duplicate process lookup for {agent}");
    }
}

#[test]
fn terminal_retry_excludes_stale_and_disabled_heads() {
    use std::sync::atomic::Ordering;
    for blocked in ["stale", "disabled", "paused"] {
        let f = Fixture::new();
        f.add_terminal("w1", "shell", "pane-shell");
        f.herdr.shells_busy.store(true, Ordering::Relaxed);
        send_operator_message("queued", "@shell true", None, &f.runtime("w1", "unused")).unwrap();
        match blocked {
            "stale" => f.herdr.terminals.lock().unwrap().clear(),
            "disabled" => f.sql("UPDATE pane_addresses SET collaboration_disabled=1 WHERE address_id='address-w1-shell'"),
            "paused" => f.sql("UPDATE worktrees SET paused=1 WHERE worktree_id='w1'"),
            _ => unreachable!(),
        }
        let report = namedrop::drain_mailboxes(&f.runtime("w1", "unused")).unwrap();
        assert!(!report.awaits_terminal(), "{blocked}: {report:?}");
        assert_eq!(f.count("SELECT COUNT(*) FROM delivery_attempts"), 0);
    }
}

mod http {
    use super::*;
    use namedrop::dashboard::snapshot::SpaceKey;
    use serde_json::Value;
    use std::{
        fs,
        io::{self, BufRead, BufReader, Read, Write},
        net::{Shutdown, TcpStream},
        os::unix::fs::PermissionsExt,
        path::Path,
        process::{Child, Stdio},
        thread,
        time::{Duration, Instant},
    };

    struct Server {
        child: Child,
        port: u16,
        cookie: String,
        csrf: String,
        root: std::path::PathBuf,
    }

    struct Response {
        status: u16,
        head: String,
        body: String,
    }

    fn assert_refusal_response(
        reader: impl Read,
        expected_status: &str,
        expected_body: &str,
    ) -> io::Result<()> {
        let mut reader = BufReader::new(reader);
        let mut head = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("incomplete refusal headers: {head:?}"),
                ));
            }
            if line == "\r\n" {
                break;
            }
            head.push_str(&line);
        }
        assert_eq!(head.lines().next(), Some(expected_status), "{head}");
        for expected in [
            "Content-Type: text/plain; charset=utf-8".to_owned(),
            "Connection: close".to_owned(),
            format!("Content-Length: {}", expected_body.len()),
        ] {
            assert!(head.lines().any(|line| line == expected), "{head}");
        }
        let mut body = vec![0; expected_body.len()];
        reader.read_exact(&mut body).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("incomplete refusal body for {expected_status}: {error}"),
            )
        })?;
        assert_eq!(body, expected_body.as_bytes());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn refusal_response_is_complete_before_connection_reset() {
        use std::{net::TcpListener, os::fd::AsRawFd};

        let response = b"HTTP/1.1 413 Payload Too Large\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: 27\r\nConnection: close\r\n\r\nRequest body is too large.\n";
        for length in [response.len(), response.len() - 1, 0] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let mut stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let (mut peer, _) = listener.accept().unwrap();
            peer.write_all(&response[..length]).unwrap();
            let linger = libc::linger {
                l_onoff: 1,
                l_linger: 0,
            };
            assert_eq!(
                unsafe {
                    libc::setsockopt(
                        peer.as_raw_fd(),
                        libc::SOL_SOCKET,
                        libc::SO_LINGER,
                        (&linger as *const libc::linger).cast(),
                        std::mem::size_of_val(&linger) as libc::socklen_t,
                    )
                },
                0
            );
            drop(peer);
            let result = assert_refusal_response(
                &mut stream,
                "HTTP/1.1 413 Payload Too Large",
                "Request body is too large.\n",
            );
            if length == response.len() {
                result.expect("read the complete refusal before the reset");
                let error = stream.read(&mut [0]).expect_err("the peer sent a reset");
                assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
            } else {
                let error =
                    result.expect_err("a reset must not hide a missing or truncated refusal");
                assert!(
                    matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionReset | io::ErrorKind::UnexpectedEof
                    ),
                    "{error}"
                );
            }
        }
    }

    impl Server {
        fn start(f: &Fixture, ui: Option<&Path>) -> Self {
            let mut responses = serde_json::Map::new();
            for args in [
                vec!["workspace", "list"],
                vec!["worktree", "list", "--workspace", "w1", "--json"],
                vec!["pane", "list", "--workspace", "w1"],
                vec!["pane", "list", "--workspace", "w2"],
                vec!["pane", "list", "--workspace", "w3"],
            ] {
                responses.insert(args.join(" "), json!(f.herdr.reply(&args).unwrap()));
            }
            let responses_file = f.root.join("http-herdr-responses.json");
            fs::write(&responses_file, serde_json::to_vec(&responses).unwrap()).unwrap();
            let shim = f.root.join("http-herdr");
            executable::write_executable(
                &shim,
                r#"#!/usr/bin/python3
import json, os, subprocess, sys, time
args = sys.argv[1:]
root = os.path.dirname(__file__)
with open(os.path.join(root, 'http-herdr-parents'), 'a') as parents:
    parents.write(str(os.getppid()) + '\n')
def wait_for_gate(name):
    gate = os.path.join(root, name + '-gate')
    if os.path.exists(gate):
        open(os.path.join(root, name + '-started'), 'w').close()
        deadline = time.monotonic() + 15
        while os.path.exists(gate):
            if time.monotonic() >= deadline:
                sys.stderr.write('HTTP test gate timed out: ' + name)
                sys.exit(1)
            time.sleep(0.01)
if args == ['workspace', 'list']:
    wait_for_gate('http-discovery')
with open(os.path.join(root, 'http-herdr-responses.json')) as source:
    responses = json.load(source)
key = ' '.join(args)
if key in responses:
    print(responses[key])
elif args[:2] == ['worktree', 'list']:
    sys.stderr.write('{"error":{"code":"not_git_worktree"}}')
    sys.exit(1)
elif args[:2] == ['pane', 'process-info']:
    pane = args[3]
    busy = os.path.exists(os.path.join(root, pane + '-busy'))
    blocked = os.path.exists(os.path.join(root, pane + '-gate'))
    with open(os.path.join(root, 'http-process-info.jsonl'), 'a') as log:
        log.write(json.dumps({'pane': pane, 'blocked': blocked, 'at': time.monotonic(), 'parent': os.getppid()}) + '\n')
    print(json.dumps({'result': {'process_info': {
        'shell_pid': 42, 'foreground_process_group_id': 43 if busy or blocked else 42,
        'foreground_processes': [{'pid': os.getppid()}]}}}))
elif args[:2] == ['pane', 'run']:
    pane = args[2]
    busy = os.path.join(root, pane + '-busy')
    open(busy, 'w').close()
    with open(os.path.join(root, 'http-terminal-runs.jsonl'), 'a') as log:
        log.write(json.dumps({'pane': pane, 'command': args[3]}) + '\n')
    subprocess.Popen([sys.executable, __file__, 'finish-terminal', pane, args[3]],
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                     start_new_session=True)
    print('{}')
elif args[0] == 'finish-terminal':
    subprocess.run(args[2], shell=True, check=False)
    os.unlink(os.path.join(root, args[1] + '-busy'))
elif args[:2] in [['agent', 'prompt'], ['pane', 'report-metadata'], ['notification', 'show']]:
    if args[:2] == ['agent', 'prompt']:
        wait_for_gate('http-prompt')
    with open(os.path.join(root, 'http-herdr-invocations.jsonl'), 'a') as log:
        log.write(json.dumps({'args': args, 'socket': os.environ.get('HERDR_SOCKET_PATH')}) + '\n')
    print('{}')
else:
    sys.stderr.write('unexpected Herdr invocation: ' + key)
    sys.exit(1)
"#,
            );
            let mut command = crate::binary::namedrop();
            command
                .arg("--plugin-state")
                .arg(&f.state)
                .arg("dashboard-server")
                .env("HERDR_BIN_PATH", &shim)
                .env("TMPDIR", &f.root)
                .env("HOME", f.root.join("home"))
                .env("CODEX_HOME", f.root.join("home/.codex"))
                .env("NAMEDROP_CHANNEL_ROUTER", "off")
                .env_remove("HERDR_SOCKET_PATH")
                .env_remove("HERDR_WORKSPACE_ID")
                .env_remove("HERDR_PANE_ID")
                .env_remove("HERDR_PLUGIN_STATE_DIR")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Some(ui) = ui {
                command.arg("--ui").arg(ui);
            }
            let mut child = command.spawn().unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let info = loop {
                if let Ok(bytes) = fs::read(f.state.join("dashboard/server.json"))
                    && let Ok(info) = serde_json::from_slice::<Value>(&bytes)
                    && info["pid"] == child.id()
                {
                    break info;
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("dashboard did not start");
                }
                thread::sleep(Duration::from_millis(20));
            };
            let port = info["port"].as_u64().unwrap() as u16;
            let session = fs::read_to_string(f.state.join("dashboard/session")).unwrap();
            let mut server = Self {
                child,
                port,
                cookie: format!("namedrop_dashboard_{port}={session}"),
                csrf: String::new(),
                root: f.root.clone(),
            };
            let response = server.request("GET", "/api/session", &[("Cookie", &server.cookie)], "");
            assert_eq!(response.status, 200, "{}", response.body);
            server.csrf = serde_json::from_str::<Value>(&response.body).unwrap()["csrf_token"]
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(server.csrf.len(), 64);
            server
        }

        fn raw(&self, request: &str) -> Response {
            let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            stream.shutdown(Shutdown::Write).unwrap();
            let mut bytes = Vec::new();
            stream
                .read_to_end(&mut bytes)
                .expect("reading dashboard response without a reset");
            let raw = String::from_utf8(bytes).unwrap();
            let (head, body) = raw.split_once("\r\n\r\n").unwrap();
            Response {
                status: head.split(' ').nth(1).unwrap().parse().unwrap(),
                head: head.to_owned(),
                body: body.to_owned(),
            }
        }

        fn request(
            &self,
            method: &str,
            path: &str,
            headers: &[(&str, &str)],
            body: &str,
        ) -> Response {
            let mut request = format!("{method} {path} HTTP/1.1\r\n");
            if !headers
                .iter()
                .any(|(key, _)| key.eq_ignore_ascii_case("host"))
            {
                request.push_str(&format!("Host: 127.0.0.1:{}\r\n", self.port));
            }
            for (key, value) in headers {
                request.push_str(&format!("{key}: {value}\r\n"));
            }
            if method == "POST"
                && !headers
                    .iter()
                    .any(|(key, _)| key.eq_ignore_ascii_case("content-length"))
            {
                request.push_str(&format!("Content-Length: {}\r\n", body.len()));
            }
            request.push_str("\r\n");
            request.push_str(body);
            self.raw(&request)
        }

        /// A request and a response whose bodies are bytes, as an image is.
        fn bytes(
            &self,
            method: &str,
            path: &str,
            headers: &[(&str, &str)],
            body: &[u8],
        ) -> (u16, String, Vec<u8>) {
            let mut request = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n",
                self.port
            );
            for (key, value) in headers {
                request.push_str(&format!("{key}: {value}\r\n"));
            }
            if method == "POST"
                && !headers
                    .iter()
                    .any(|(key, _)| key.eq_ignore_ascii_case("content-length"))
            {
                request.push_str(&format!("Content-Length: {}\r\n", body.len()));
            }
            request.push_str("\r\n");
            let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
            stream.shutdown(Shutdown::Write).unwrap();
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).unwrap();
            let split = raw
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .unwrap();
            let head = String::from_utf8(raw[..split].to_vec()).unwrap();
            (
                head.split(' ').nth(1).unwrap().parse().unwrap(),
                head,
                raw[split + 4..].to_vec(),
            )
        }

        fn upload(&self, image: &[u8]) -> (u16, String) {
            let (status, _, body) = self.bytes(
                "POST",
                "/api/images",
                &[
                    ("Cookie", self.cookie.as_str()),
                    ("X-Namedrop-Csrf", self.csrf.as_str()),
                ],
                image,
            );
            (status, String::from_utf8(body).unwrap())
        }

        fn post(&self, path: &str, body: &str, extra: &[(&str, &str)]) -> Response {
            let mut headers = vec![
                ("Cookie", self.cookie.as_str()),
                ("X-Namedrop-Csrf", self.csrf.as_str()),
                ("Content-Type", "application/json"),
            ];
            headers.extend_from_slice(extra);
            self.request("POST", path, &headers, body)
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let parents =
                fs::read_to_string(self.root.join("http-herdr-parents")).unwrap_or_default();
            for pid in parents.lines().filter_map(|line| line.parse::<i32>().ok()) {
                let command = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                let environment = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
                let state = format!("HERDR_PLUGIN_STATE_DIR={}/state", self.root.display());
                if String::from_utf8_lossy(&command).contains(self.root.to_str().unwrap())
                    || environment
                        .split(|byte| *byte == 0)
                        .any(|entry| entry == state.as_bytes())
                {
                    unsafe {
                        libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "requires an external attack script and output path; runs only against the isolated fake-Herdr server"]
    fn external_security_attack() {
        let script = std::env::var_os("NAMEDROP_SECURITY_ATTACK_SCRIPT")
            .expect("set NAMEDROP_SECURITY_ATTACK_SCRIPT to the Python attack script");
        let output_path = std::env::var_os("NAMEDROP_SECURITY_ATTACK_OUTPUT")
            .expect("set NAMEDROP_SECURITY_ATTACK_OUTPUT to the result JSON path");
        let f = Fixture::new();
        f.register_all();
        f.rename("w1", "planner", "claude");
        let server = Server::start(&f, None);
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let mut nonce = [0u8; 16];
        fs::File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut nonce)
            .unwrap();
        let nonce = nonce
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let entries = f.state.join("dashboard/entry");
        fs::create_dir_all(&entries).unwrap();
        fs::set_permissions(&entries, fs::Permissions::from_mode(0o700)).unwrap();
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(entries.join(&nonce))
            .unwrap();
        let entry = format!(
            "http://127.0.0.1:{}/w/{}?n={nonce}",
            server.port,
            key.as_str()
        );
        let output = crate::binary::command("python3")
            .arg(script)
            .arg(entry)
            .arg(key.as_str())
            .arg(f.state.join("namedrop.sqlite3"))
            .arg(&output_path)
            .env("HERDR_BIN_PATH", f.root.join("http-herdr"))
            .env_remove("HERDR_SOCKET_PATH")
            .env_remove("HERDR_WORKSPACE_ID")
            .env_remove("HERDR_PANE_ID")
            .env_remove("HERDR_PLUGIN_STATE_DIR")
            .output()
            .unwrap();
        println!("{}", String::from_utf8_lossy(&output.stdout));
        assert!(
            output.status.success(),
            "attack process failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&fs::read(output_path).unwrap()).unwrap();
        let results = report["results"].as_array().expect("attack report results");
        assert!(!results.is_empty(), "attack script must report cases");
        let failures: Vec<_> = results
            .iter()
            .filter(|result| result["ok"] != true)
            .collect();
        assert!(failures.is_empty(), "failed attacks: {failures:?}");
    }

    #[test]
    fn unrelated_cookies_do_not_block_pages_or_operator_posts() {
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        for (i, prefix) in [
            "stray; ",
            "theme=a; theme=b; ",
            "namedrop_dashboard_1=a; namedrop_dashboard_1=b; ",
        ]
        .iter()
        .enumerate()
        {
            let cookie = format!("{prefix}{}", server.cookie);
            let page = server.request("GET", "/", &[("Cookie", &cookie)], "");
            assert_eq!(page.status, 200, "cookie {cookie}: {}", page.body);
            let body = json!({"request_id":format!("cookie-{i}"), "source":"@planner inspect"})
                .to_string();
            let post = server.request(
                "POST",
                &format!("/w/{}/messages", key.as_str()),
                &[
                    ("Cookie", &cookie),
                    ("X-Namedrop-Csrf", &server.csrf),
                    ("Content-Type", "application/json"),
                ],
                &body,
            );
            assert_eq!(post.status, 200, "cookie {cookie}: {}", post.body);
        }
        let duplicate = format!("{}; {}", server.cookie, server.cookie);
        assert_eq!(
            server
                .request("GET", "/", &[("Cookie", &duplicate)], "")
                .status,
            400
        );
    }

    #[test]
    fn early_refusals_are_readable_after_a_large_body() {
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let body = "x".repeat(1024 * 1024);
        for (extra, expected_status, expected_body) in [
            (
                "",
                "HTTP/1.1 413 Payload Too Large",
                "Request body is too large.\n",
            ),
            (
                "Origin: http://foreign.example\r\n",
                "HTTP/1.1 403 Forbidden",
                "Forbidden.\n",
            ),
            (
                "Content-Length: 1\r\n",
                "HTTP/1.1 400 Bad Request",
                "Bad request.\n",
            ),
        ] {
            let request = format!(
                "POST /w/{}/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nCookie: {}\r\nX-Namedrop-Csrf: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}\r\n{body}",
                key.as_str(),
                server.port,
                server.cookie,
                server.csrf,
                body.len()
            );
            let stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut writer = stream.try_clone().unwrap();
            let write_result = thread::scope(|scope| {
                let write = scope.spawn(move || writer.write_all(request.as_bytes()));
                assert_refusal_response(stream, expected_status, expected_body)
                    .expect("read the complete refusal response");
                write.join().unwrap()
            });
            if let Err(error) = write_result {
                assert!(
                    matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                    ),
                    "{error}"
                );
            }
        }
        assert_eq!(f.message_rows(), (0, 0));
    }

    #[test]
    fn early_refusal_stops_draining_a_body_larger_than_two_mib() {
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let body = vec![b'x'; 16 * 1024 * 1024];
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "POST /w/{}/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nCookie: {}\r\nX-Namedrop-Csrf: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            key.as_str(),
            server.port,
            server.cookie,
            server.csrf,
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 413 "), "{response}");
        let error = stream
            .write_all(&body)
            .expect_err("the server must close instead of draining the entire oversized body");
        assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
            ),
            "the drain must stop rather than wait for the write timeout: {error}"
        );
        assert_eq!(f.message_rows(), (0, 0));
    }

    #[test]
    fn early_refusal_stops_draining_a_trickling_body() {
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "POST /w/{}/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nCookie: {}\r\nX-Namedrop-Csrf: {}\r\nContent-Type: application/json\r\nContent-Length: 1048576\r\n\r\n",
            key.as_str(),
            server.port,
            server.cookie,
            server.csrf
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 413 "), "{response}");
        let started = Instant::now();
        let error = loop {
            match stream.write_all(b"x") {
                Ok(()) => {
                    assert!(
                        started.elapsed() < Duration::from_secs(1),
                        "the server kept draining a trickling body past its 250 ms deadline"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => break error,
            }
        };
        assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
            ),
            "the drain must close the connection: {error}"
        );
        assert_eq!(f.message_rows(), (0, 0));
    }

    #[test]
    fn operator_input_errors_remain_useful_bad_requests() {
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let path = format!("/w/{}/messages", key.as_str());
        for (source, reply, expected) in [
            ("@planner", None, "body"),
            ("@ghost inspect", None, "ghost"),
            ("#missing @planner inspect", None, "missing"),
            ("@planner inspect", Some("missing-message"), "message"),
        ] {
            let response = server.post(
                &path,
                &json!({"request_id":source,"source":source,"in_reply_to":reply}).to_string(),
                &[],
            );
            assert_eq!(response.status, 400, "{}", response.body);
            assert!(response.body.contains(expected), "{}", response.body);
        }
    }

    #[test]
    fn herdr_discovery_errors_are_safe_service_failures() {
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let responses = f.root.join("http-herdr-responses.json");
        let mut values: Value = serde_json::from_slice(&fs::read(&responses).unwrap()).unwrap();
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let path = format!("/w/{}/messages", key.as_str());
        for command in ["workspace list", "worktree list --workspace w1 --json"] {
            let original = values[command].clone();
            values[command] = json!("secret-herdr-diagnostic-/private/runtime");
            fs::write(&responses, serde_json::to_vec(&values).unwrap()).unwrap();
            let response = server.post(
                &path,
                &json!({"request_id":command,"source":"#all @lead inspect"}).to_string(),
                &[],
            );
            assert_eq!(response.status, 503, "{}", response.body);
            assert_eq!(
                serde_json::from_str::<Value>(&response.body).unwrap(),
                json!({"error":"Message service is temporarily unavailable."})
            );
            values[command] = original;
        }
        assert_eq!(f.message_rows(), (0, 0));
    }

    #[test]
    fn reserved_operator_conflicts_are_safe_internal_failures() {
        let f = Fixture::new();
        f.register_all();
        f.sql("INSERT INTO pane_roles (session_socket_id,worktree_id,role_id,name,description) VALUES ('socket-a','w1','role-operator','secret-wrong-role','private-detail');");
        let server = Server::start(&f, None);
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let response = server.post(
            &format!("/w/{}/messages", key.as_str()),
            &json!({"request_id":"internal","source":"@planner inspect"}).to_string(),
            &[],
        );
        assert_eq!(response.status, 500, "{}", response.body);
        assert_eq!(
            serde_json::from_str::<Value>(&response.body).unwrap(),
            json!({"error":"Message could not be sent."})
        );
        assert_eq!(f.message_rows(), (0, 0));
    }

    #[test]
    fn store_busy_errors_are_safe_service_failures() {
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let db = f.db();
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let response = server.post(
            &format!("/w/{}/messages", key.as_str()),
            &json!({"request_id":"busy","source":"@planner inspect"}).to_string(),
            &[],
        );
        db.execute_batch("ROLLBACK").unwrap();
        assert_eq!(response.status, 503, "{}", response.body);
        assert!(!response.body.contains("database"), "{}", response.body);
        assert_eq!(f.message_rows(), (0, 0));
    }

    struct Gate(std::path::PathBuf);

    impl Gate {
        fn new(f: &Fixture, name: &str) -> Self {
            let path = f.root.join(format!("{name}-gate"));
            fs::write(&path, b"").unwrap();
            Self(path)
        }
    }

    impl Drop for Gate {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn wait_until(description: &str, ready: impl Fn() -> bool) {
        // Serial dispatch can wait through multiple hookless confirmation windows.
        let deadline = Instant::now() + Duration::from_secs(20);
        while !ready() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {description}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn prompts(f: &Fixture) -> Vec<Value> {
        fs::read_to_string(f.root.join("http-herdr-invocations.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|call| call["args"][0] == "agent")
            .collect()
    }

    fn wait_for_submitted(f: &Fixture, count: i64) {
        wait_until("recorded prompt submission", || {
            prompts(f).len() == count as usize
                && f.count("SELECT COUNT(*) FROM delivery_attempt_state WHERE state IN ('submitted','acknowledged')") == count
        });
    }

    fn delivery_ids(receipt: &Value) -> Vec<&Value> {
        receipt["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|delivery| &delivery["delivery_id"])
            .collect()
    }

    fn terminal_posts_finish(commands: &[&str], workspace: &str) {
        let f = Fixture::new();
        f.add_terminal(workspace, "shell", "pane-shell");
        f.sql("UPDATE pane_addresses SET remote_commands_terminal_id='t-pane-shell' WHERE pane_type='terminal'");
        let gate = Gate::new(&f, "pane-shell");
        let server = Server::start(&f, None);
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let path = format!("/w/{}/messages", key.as_str());
        let output = f.root.join("executed");
        for (i, command) in commands.iter().enumerate() {
            let routing = if workspace == "w1" { "" } else { "#ws2 " };
            let source = format!(
                "{routing}@shell {command}; echo {i} >> '{}'",
                output.display()
            );
            let body = json!({"request_id":format!("terminal-{i}"), "source":source}).to_string();
            let response = server.post(&path, &body, &[]);
            assert_eq!(response.status, 200, "{}", response.body);
        }
        wait_until("every POST drain observes the blocked shell", || {
            fs::read_to_string(f.root.join("http-process-info.jsonl"))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|entry| entry["pane"] == "pane-shell" && entry["blocked"] == true)
                .count()
                >= commands.len()
        });
        assert_eq!(f.count("SELECT COUNT(*) FROM terminal_executions"), 0);
        drop(gate);
        let deadline = Instant::now() + Duration::from_secs(15);
        let expected = commands.len() as i64;
        while f.count("SELECT COUNT(*) FROM mailbox_deliveries WHERE address_id LIKE 'address-%-shell' AND state='settled'") != expected {
            assert!(Instant::now() < deadline, "terminal commands stranded: {:?}",
                f.texts("SELECT state FROM mailbox_deliveries WHERE address_id LIKE 'address-%-shell' ORDER BY rowid"));
            thread::sleep(Duration::from_millis(20));
        }
        let executions = fs::read_to_string(output).unwrap();
        assert_eq!(
            executions.lines().collect::<Vec<_>>(),
            (0..commands.len())
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            f.count(
                "SELECT COUNT(*) FROM delivery_attempts WHERE address_id LIKE 'address-%-shell'"
            ),
            expected
        );
        assert_eq!(
            f.count("SELECT COUNT(*) FROM terminal_executions WHERE completed_at_ms IS NOT NULL"),
            expected
        );
        assert_eq!(
            fs::read_to_string(f.root.join("http-terminal-runs.jsonl"))
                .unwrap()
                .lines()
                .count(),
            commands.len()
        );
    }

    fn cli(f: &Fixture, args: &[&str], input: Value) -> Value {
        let output = crate::binary::namedrop()
            .args(["--herdr-pane", "pane-1-lead"])
            .args(args)
            .arg("--input-json")
            .arg(input.to_string())
            .current_dir(f.root.join("repo"))
            .env("HERDR_PLUGIN_STATE_DIR", &f.state)
            .env("HERDR_SOCKET_PATH", "socket-a")
            .env("HERDR_WORKSPACE_ID", "w1")
            .env("HERDR_PANE_ID", "pane-1-lead")
            .env("HERDR_BIN_PATH", f.root.join("http-herdr"))
            .env("TMPDIR", &f.root)
            .env("HOME", f.root.join("home"))
            .env("CODEX_HOME", f.root.join("home/.codex"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["data"].clone()
    }

    fn hold_pane_lock(f: &Fixture, pane: &str) -> fs::File {
        use sha2::{Digest, Sha256};
        use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
        let directory = f.state.join("pane-effects");
        fs::create_dir_all(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let key = namedrop::lower_hex(&Sha256::digest(
            serde_json::to_vec(&("socket-a", pane)).unwrap(),
        ));
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(directory.join(format!("{key}.lock")))
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        lock
    }

    #[test]
    fn cli_forwarded_send_retries_a_contended_recipient_without_another_event() {
        let f = Fixture::new();
        f.register_all();
        let _server = Server::start(&f, None);
        let lock = hold_pane_lock(&f, "pane-2-tester");
        let started = Instant::now();
        let receipt = cli(
            &f,
            &["send", "--json"],
            json!({
                "request_id":"forwarded-lock", "source":"#ws2 @tester inspect",
                "author_kind":"agent_session"
            }),
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the send waited on the contended pane: {receipt}"
        );
        assert_eq!(receipt["dispatch"], "scheduled", "{receipt}");
        assert_eq!(
            f.texts("SELECT state FROM mailbox_deliveries WHERE worktree_id='w2'"),
            ["queued"]
        );
        assert!(prompts(&f).is_empty());
        drop(lock);
        wait_for_submitted(&f, 1);
        let envelope: Value = delivered::envelope_of(prompts(&f)[0]["args"][3].as_str().unwrap());
        namedrop::execute_integration_operation(
            "complete",
            json!({"attempt_id":envelope["control"]["attempt_id"]}),
            &f.runtime("w2", "pane-2-tester"),
        )
        .unwrap();
        assert_eq!(
            f.texts("SELECT state FROM mailbox_deliveries WHERE worktree_id='w2'"),
            ["settled"]
        );
        assert_eq!(prompts(&f).len(), 1);
        assert_eq!(
            f.count("SELECT COUNT(*) FROM delivery_attempts WHERE worktree_id='w2'"),
            1
        );
    }

    #[test]
    fn cli_handoff_resolve_retries_a_contended_report_without_another_event() {
        let f = Fixture::new();
        f.register_all();
        let _server = Server::start(&f, None);
        let coordination = cli(
            &f,
            &["handoff", "begin"],
            json!({
                "request_id":"begin-lock", "deliverable":"Inspect the result"
            }),
        )["coordination_id"]
            .clone();
        let lock = hold_pane_lock(&f, "pane-1-lead");
        let started = Instant::now();
        let receipt = cli(
            &f,
            &["handoff", "resolve"],
            json!({
                "request_id":"resolve-lock", "coordination_id":coordination,
                "outcome":"blocked", "report":"Inspection needs input", "reason":"Missing input"
            }),
        );
        assert!(started.elapsed() >= Duration::from_secs(2), "{receipt}");
        assert_eq!(f.texts("SELECT state FROM mailbox_deliveries"), ["queued"]);
        assert!(prompts(&f).is_empty());
        drop(lock);
        wait_for_submitted(&f, 1);
        let envelope: Value = delivered::envelope_of(prompts(&f)[0]["args"][3].as_str().unwrap());
        namedrop::execute_integration_operation(
            "complete",
            json!({"attempt_id":envelope["control"]["attempt_id"]}),
            &f.runtime("w1", "pane-1-lead"),
        )
        .unwrap();
        assert_eq!(
            f.texts("SELECT state FROM mailbox_deliveries WHERE worktree_id='w1'"),
            ["settled"]
        );
        assert_eq!(prompts(&f).len(), 1);
        assert_eq!(f.count("SELECT COUNT(*) FROM delivery_attempts"), 1);
    }

    #[test]
    fn contended_pane_lock_retries_without_an_unrelated_event() {
        use sha2::{Digest, Sha256};

        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let lock = hold_pane_lock(&f, "pane-1-planner");
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let started = Instant::now();
        let response = server.post(
            &format!("/w/{}/messages", key.as_str()),
            &json!({"request_id":"contended", "source":"@planner inspect"}).to_string(),
            &[],
        );
        assert_eq!(response.status, 200, "{}", response.body);
        let completed_drains = || {
            fs::read_to_string(f.root.join("http-herdr-invocations.jsonl"))
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .filter(|call| {
                    call["args"][0] == "pane"
                        && call["args"][1] == "report-metadata"
                        && call["args"][2] == "pane-1-planner"
                        && call["args"][4] == "namedrop"
                })
                .count()
        };
        wait_until("initial contended drain finishes", || {
            completed_drains() >= 1
        });
        wait_until("worker retry times out while the pane stays locked", || {
            completed_drains() >= 2
        });
        assert!(started.elapsed() >= Duration::from_secs(2));
        assert_eq!(f.texts("SELECT state FROM mailbox_deliveries"), ["queued"]);
        assert!(prompts(&f).is_empty());
        drop(lock);

        wait_for_submitted(&f, 1);
        let calls = prompts(&f);
        let envelope: Value = delivered::envelope_of(calls[0]["args"][3].as_str().unwrap());
        f.reply_to("w1", "pane-1-planner", &envelope, "@operator done");
        let scope = namedrop::lower_hex(&Sha256::digest("socket-a\0w1"));
        let worker_directory = f.state.join("agent-status-reconciliation").join(scope);
        wait_until("settled mailbox watcher releases its worker lock", || {
            let Ok(worker_lock) = fs::File::open(worker_directory.join("worker.lock")) else {
                return false;
            };
            if worker_lock.try_lock().is_err() {
                return false;
            }
            let Ok(entries) = fs::read_dir(&worker_directory) else {
                return false;
            };
            !entries
                .filter_map(Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().starts_with("pending-"))
        });
        let invocations = f.root.join("http-herdr-invocations.jsonl");
        let settled_calls = fs::read(&invocations).unwrap();
        thread::sleep(Duration::from_millis(500));
        assert_eq!(
            fs::read(&invocations).unwrap(),
            settled_calls,
            "settled watcher must stop polling Herdr"
        );
        assert_eq!(prompts(&f).len(), 1);
        assert_eq!(
            f.count("SELECT COUNT(*) FROM delivery_attempts WHERE address_id='address-w1-planner'"),
            1
        );
    }

    #[test]
    fn grace_deadline_retries_a_contended_successor_without_another_event() {
        use sha2::{Digest, Sha256};
        use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
        use std::sync::atomic::Ordering;
        use std::time::{SystemTime, UNIX_EPOCH};

        let f = Fixture::new();
        f.register_all();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        f.clock.0.store(now - 27_000, Ordering::Relaxed);
        send_operator_message(
            "grace-first",
            "@planner inspect",
            None,
            &f.runtime("w1", "unused"),
        )
        .unwrap();
        let envelope = f.herdr.last_envelope("pane-1-planner");
        assert!(
            f.hook("w1", "pane-1-planner", &envelope.to_string())
                .is_some()
        );
        assert_eq!(
            f.texts("SELECT state FROM mailbox_deliveries"),
            ["acknowledged"]
        );
        let server = Server::start(&f, None);
        let key = namedrop::lower_hex(&Sha256::digest(
            serde_json::to_vec(&("socket-a", "pane-1-planner")).unwrap(),
        ));
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .mode(0o600)
            .open(f.state.join("pane-effects").join(format!("{key}.lock")))
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let response = server.post(
            &format!("/w/{}/messages", key.as_str()),
            &json!({"request_id":"grace-successor", "source":"@planner inspect again"}).to_string(),
            &[],
        );
        assert_eq!(response.status, 200, "{}", response.body);
        assert_eq!(
            f.count("SELECT COUNT(*) FROM mailbox_deliveries WHERE state='queued'"),
            1
        );
        wait_until("grace deadline settles the first attempt", || {
            f.count("SELECT COUNT(*) FROM mailbox_deliveries WHERE state='settled'") == 1
        });
        let metadata_calls = || {
            fs::read_to_string(f.root.join("http-herdr-invocations.jsonl"))
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .filter(|call| call["args"][0] == "pane" && call["args"][1] == "report-metadata")
                .count()
        };
        let before = metadata_calls();
        wait_until("grace drain finishes after the pane lock timeout", || {
            metadata_calls() > before
        });
        assert!(prompts(&f).is_empty());
        drop(lock);
        wait_for_submitted(&f, 1);
        assert_eq!(f.count("SELECT COUNT(*) FROM delivery_attempts"), 2);
    }

    #[test]
    fn unsafe_pane_effects_directory_fails_with_a_durable_diagnostic() {
        for agent_sender in [false, true] {
            let f = Fixture::new();
            f.register_all();
            let directory = f.state.join("pane-effects");
            fs::create_dir_all(&directory).unwrap();
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o777)).unwrap();
            let server = Server::start(&f, None);
            let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
            if agent_sender {
                let receipt = cli(
                    &f,
                    &["send"],
                    json!({
                        "request_id":"unsafe-effects", "source":"@planner inspect", "author_kind":"agent_session"
                    }),
                );
                assert!(receipt["message_id"].is_string(), "{receipt}");
            } else {
                let response = server.post(
                    &format!("/w/{}/messages", key.as_str()),
                    &json!({"request_id":"unsafe-effects", "source":"@planner inspect"})
                        .to_string(),
                    &[],
                );
                assert_eq!(response.status, 200, "{}", response.body);
            }
            wait_until("permanent pane lock fault fails the delivery", || {
                f.texts("SELECT state FROM mailbox_deliveries") == ["failed"]
            });
            let mut store = StateStore::open(&f.state).unwrap();
            let rows = store
                .dashboard_rows(&StateNamespace::for_space("socket-a", "w1"))
                .unwrap();
            assert!(
                rows.attention.iter().any(|row| {
                    let summary = row.item.summary.to_lowercase();
                    summary.contains("@planner")
                        && !summary.contains("address-w1-planner")
                        && !summary.contains("gate")
                        && !summary.contains("pane effects")
                        && !summary.contains("retrying delivery")
                        && summary
                            .contains("namedrop's pane lock for @planner is not private to you")
                        && summary.contains(
                            "send it again, or ask the agent that sent it to send it again",
                        )
                }),
                "permanent pane lock failure needs an actionable durable diagnostic: {:?}",
                rows.attention
                    .iter()
                    .map(|row| &row.item.summary)
                    .collect::<Vec<_>>()
            );
            assert!(prompts(&f).is_empty());
        }
    }

    #[test]
    fn terminal_fast_pair_settles_without_an_unrelated_drain() {
        terminal_posts_finish(&["true", "true"], "w1");
    }

    #[test]
    fn terminal_long_then_short_settles_without_an_unrelated_drain() {
        terminal_posts_finish(&["sleep 1", "true"], "w1");
    }

    #[test]
    fn terminal_burst_settles_once_per_request_in_bounded_time() {
        terminal_posts_finish(&["true"; 8], "w1");
    }

    #[test]
    fn terminal_forwarded_only_queue_starts_a_watcher() {
        terminal_posts_finish(&["true", "true"], "w2");
    }

    #[test]
    fn terminal_forwarded_queue_progresses_while_the_source_shell_stays_busy() {
        let f = Fixture::new();
        f.add_terminal("w1", "local", "pane-local");
        f.add_terminal("w2", "remote", "pane-remote");
        f.sql("UPDATE pane_addresses SET remote_commands_terminal_id='t-pane-remote' WHERE address_id='address-w2-remote'");
        let local = Gate::new(&f, "pane-local");
        let remote = Gate::new(&f, "pane-remote");
        let server = Server::start(&f, None);
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let path = format!("/w/{}/messages", key.as_str());
        for (i, source) in ["@local true", "#ws2 @remote true"].iter().enumerate() {
            let response = server.post(
                &path,
                &json!({"request_id":format!("fair-{i}"), "source":source}).to_string(),
                &[],
            );
            assert_eq!(response.status, 200, "{}", response.body);
        }
        wait_until("forwarded drain observes the blocked remote shell", || {
            fs::read_to_string(f.root.join("http-process-info.jsonl"))
                .unwrap_or_default()
                .contains("pane-remote")
        });
        drop(remote);
        wait_until("forwarded terminal while source stays busy", || {
            f.count("SELECT COUNT(*) FROM terminal_executions WHERE worktree_id='w2' AND completed_at_ms IS NOT NULL") == 1
        });
        assert!(local.0.exists());
        assert_eq!(
            f.texts("SELECT state FROM mailbox_deliveries WHERE address_id='address-w1-local'"),
            ["queued"]
        );
        assert_eq!(
            f.count("SELECT COUNT(*) FROM delivery_attempts WHERE worktree_id='w2'"),
            1
        );
    }

    #[test]
    fn terminal_wake_hook_starts_forwarded_workers_before_waiting_for_the_source() {
        use std::sync::atomic::Ordering;

        struct Hook(Child);
        impl Drop for Hook {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let f = Fixture::new();
        f.add_terminal("w1", "local", "pane-local");
        f.add_terminal("w2", "remote", "pane-remote");
        f.sql("UPDATE pane_addresses SET remote_commands_terminal_id='t-pane-remote' WHERE address_id='address-w2-remote'");
        f.herdr.shells_busy.store(true, Ordering::Relaxed);
        for (i, source) in ["@local true", "#ws2 @remote true"].iter().enumerate() {
            send_operator_message(
                &format!("hook-{i}"),
                source,
                None,
                &f.runtime("w1", "unused"),
            )
            .unwrap();
        }
        let local = Gate::new(&f, "pane-local");
        let _server = Server::start(&f, None);
        let _hook = Hook(
            crate::binary::namedrop()
                .args(["hook", "mailbox-wake", "--state-directory"])
                .arg(&f.state)
                .env("TMPDIR", &f.root)
                .env("HERDR_BIN_PATH", f.root.join("http-herdr"))
                .env("HERDR_SOCKET_PATH", "socket-a")
                .env("HERDR_WORKSPACE_ID", "w1")
                .env_remove("HERDR_PANE_ID")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        wait_until("forwarded worker behind busy source", || {
            f.count("SELECT COUNT(*) FROM terminal_executions WHERE worktree_id='w2' AND completed_at_ms IS NOT NULL") == 1
        });
        assert!(local.0.exists());
        assert_eq!(
            f.count("SELECT COUNT(*) FROM terminal_executions WHERE worktree_id='w1'"),
            0
        );
    }

    fn post_returns_before_prompt(source: &str, workspace: &str, pane: &str) {
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let gate = Gate::new(&f, "http-prompt");
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let path = format!("/w/{}/messages", key.as_str());
        let body = json!({"request_id":"http-gated", "source":source}).to_string();
        let expected_rows = if workspace == "w1" { 1 } else { 2 };
        let receipt = thread::scope(|scope| {
            let (send, receive) = std::sync::mpsc::channel();
            let (server, path, body) = (&server, &path, &body);
            scope.spawn(move || send.send(server.post(path, body, &[])).unwrap());
            wait_until("blocked Herdr prompt", || {
                f.root.join("http-prompt-started").exists()
            });
            let response = receive.recv_timeout(Duration::from_secs(1));
            if response.is_err() {
                drop(gate);
                let _ = receive.recv_timeout(Duration::from_secs(5));
                panic!("POST did not reach EOF while the Herdr prompt gate stayed shut");
            }
            let response = response.unwrap();
            assert_eq!(response.status, 200, "{}", response.body);
            let receipt: Value = serde_json::from_str(&response.body).unwrap();
            assert!(receipt.get("drain").is_none());
            assert!(receipt.get("drains").is_none());
            let message_id = receipt["message_id"].as_str().unwrap();
            let stored: String = f.db().query_row(
                "SELECT m.message_id FROM collaboration_messages m JOIN idempotency_records i
                 ON i.session_socket_id=m.session_socket_id AND i.worktree_id=m.worktree_id
                 AND i.message_id=m.message_id WHERE i.request_id='http-gated' AND i.worktree_id='w1'",
                [], |row| row.get(0),
            ).unwrap();
            assert_eq!(stored, message_id);
            assert_eq!(
                f.count("SELECT COUNT(*) FROM mailbox_deliveries"),
                expected_rows
            );
            assert!(prompts(&f).is_empty());
            let replay = server.post(path, body, &[]);
            assert_eq!(replay.status, 200, "{}", replay.body);
            let replay: Value = serde_json::from_str(&replay.body).unwrap();
            assert_eq!(replay["message_id"], receipt["message_id"]);
            assert_eq!(replay["thread_id"], receipt["thread_id"]);
            assert_eq!(delivery_ids(&replay), delivery_ids(&receipt));
            assert_eq!(replay["forwarded"], receipt["forwarded"]);
            assert_eq!(replay["idempotent_replay"], true);
            assert!(f.root.join("http-prompt-gate").exists());
            assert!(prompts(&f).is_empty());
            drop(gate);
            receipt
        });
        wait_for_submitted(&f, 1);
        let prompts = prompts(&f);
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0]["args"][2], pane);
        assert_eq!(prompts[0]["socket"], "socket-a");
        let envelope: Value = delivered::envelope_of(prompts[0]["args"][3].as_str().unwrap());
        assert_eq!(
            &envelope["control"]["message_id"],
            if workspace == "w1" {
                &receipt["message_id"]
            } else {
                &receipt["forwarded"][0]["message_id"]
            }
        );
        assert_eq!(f.count("SELECT COUNT(*) FROM delivery_attempts"), 1);
        assert_eq!(
            f.count("SELECT COUNT(*) FROM mailbox_deliveries"),
            expected_rows
        );
        let stored_workspace: String = f
            .db()
            .query_row(
                "SELECT worktree_id FROM mailbox_deliveries WHERE state IN ('submitted','acknowledged')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_workspace, workspace);
        assert_eq!(
            f.count("SELECT COUNT(*) FROM collaboration_messages"),
            expected_rows
        );
    }

    #[test]
    fn post_reaches_eof_before_local_prompt_returns() {
        post_returns_before_prompt("@planner inspect", "w1", "pane-1-planner");
    }

    #[test]
    fn post_reaches_eof_before_forwarded_prompt_returns() {
        post_returns_before_prompt("#ws2 @tester inspect", "w2", "pane-2-tester");
    }

    #[test]
    fn disconnected_post_still_drains_home_and_forwarded_workspaces() {
        use std::os::fd::AsRawFd;
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let gate = Gate::new(&f, "http-discovery");
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let body =
            json!({"request_id":"http-reset", "source":"#ws1 #ws2 @planner @tester inspect"})
                .to_string();
        let request = format!(
            "POST /w/{}/messages HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nCookie: {}\r\nX-Namedrop-Csrf: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            key.as_str(),
            server.port,
            server.cookie,
            server.csrf,
            body.len(),
        );
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        wait_until("Herdr discovery before commit", || {
            f.root.join("http-discovery-started").exists()
        });
        let linger = libc::linger {
            l_onoff: 1,
            l_linger: 0,
        };
        assert_eq!(
            unsafe {
                libc::setsockopt(
                    stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_LINGER,
                    (&linger as *const libc::linger).cast(),
                    std::mem::size_of_val(&linger) as libc::socklen_t,
                )
            },
            0
        );
        drop(stream);
        drop(gate);
        wait_for_submitted(&f, 2);
        let calls = prompts(&f);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["args"][2], "pane-1-planner");
        assert_eq!(calls[1]["args"][2], "pane-2-tester");
        assert_eq!(f.count("SELECT COUNT(*) FROM delivery_attempts"), 2);
        assert_eq!(f.count("SELECT COUNT(*) FROM collaboration_messages"), 2);
        assert_eq!(
            f.count("SELECT COUNT(*) FROM idempotency_records WHERE request_id='http-reset'"),
            1
        );
    }

    #[test]
    fn concurrent_identical_posts_append_and_deliver_once() {
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let path = format!("/w/{}/messages", key.as_str());
        let body = json!({"request_id":"http-concurrent", "source":"@planner inspect"}).to_string();
        let barrier = std::sync::Barrier::new(2);
        let responses = thread::scope(|scope| {
            let post = || {
                barrier.wait();
                server.post(&path, &body, &[])
            };
            let first = scope.spawn(post);
            let second = scope.spawn(post);
            [first.join().unwrap(), second.join().unwrap()]
        });
        let receipts = responses.map(|response| {
            assert_eq!(response.status, 200, "{}", response.body);
            serde_json::from_str::<Value>(&response.body).unwrap()
        });
        assert_eq!(receipts[0]["message_id"], receipts[1]["message_id"]);
        assert_eq!(receipts[0]["thread_id"], receipts[1]["thread_id"]);
        assert_eq!(delivery_ids(&receipts[0]), delivery_ids(&receipts[1]));
        assert_eq!(
            receipts
                .iter()
                .filter(|receipt| receipt["idempotent_replay"] == true)
                .count(),
            1
        );
        assert_eq!(f.count("SELECT COUNT(*) FROM collaboration_messages"), 1);
        assert_eq!(f.count("SELECT COUNT(*) FROM mailbox_deliveries"), 1);
        wait_for_submitted(&f, 1);
        assert_eq!(f.count("SELECT COUNT(*) FROM delivery_attempts"), 1);
        let invocations = fs::read_to_string(f.root.join("http-herdr-invocations.jsonl")).unwrap();
        let prompts: Vec<Value> = invocations
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|call| call["args"][0] == "agent")
            .collect();
        assert_eq!(prompts.len(), 1);
        let envelope: Value = delivered::envelope_of(prompts[0]["args"][3].as_str().unwrap());
        assert_eq!(envelope["control"]["message_id"], receipts[0]["message_id"]);
    }

    #[test]
    fn review_requests_require_browser_authority_and_cannot_renew_grants_on_replay() {
        let f = Fixture::new();
        f.register_all();
        let runtime = f.runtime("w1", "pane-1-lead");
        let begun = namedrop::execute_handoff_operation(
            "handoff.begin",
            json!({"request_id":"review-begin", "deliverable":"Review this handoff"}),
            &runtime,
        )
        .unwrap();
        let id = &begun["coordination_id"];
        namedrop::execute_handoff_operation(
            "handoff.resolve",
            json!({"request_id":"review-blocked", "coordination_id":id,
                "outcome":"blocked", "report":"Stopped here.", "reason":"Superseded."}),
            &runtime,
        )
        .unwrap();
        let server = Server::start(&f, None);
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let path = format!("/w/{}/coordinations/review", key.as_str());
        let body = json!({"request_id":"review-click", "reviewer":xws::address_id("w1", "planner"),
            "coordination_ids":[id]})
        .to_string();
        let grants = || {
            f.count("SELECT COUNT(*) FROM transition_facts WHERE entity_kind='coordination_review_grant'")
        };
        assert_eq!(server.request("POST", &path, &[], &body).status, 401);
        assert_eq!(
            server
                .request("POST", &path, &[("Cookie", &server.cookie)], &body)
                .status,
            403
        );
        assert_eq!(
            server
                .post(&path, &body, &[("Origin", "http://evil.example")])
                .status,
            403
        );
        assert_eq!(grants(), 0);

        let mut invalid: Value = serde_json::from_str(&body).unwrap();
        invalid["request_id"] = json!("");
        assert_eq!(server.post(&path, &invalid.to_string(), &[]).status, 409);
        invalid["request_id"] = json!("unused");
        invalid["actor_kind"] = json!("human");
        assert_eq!(server.post(&path, &invalid.to_string(), &[]).status, 400);
        let mut operator_runtime = runtime;
        operator_runtime.current_pane_id = None;
        send_operator_message(
            "existing-post",
            "@planner Unrelated.",
            None,
            &operator_runtime,
        )
        .unwrap();
        invalid.as_object_mut().unwrap().remove("actor_kind");
        invalid["request_id"] = json!("existing-post");
        assert_eq!(server.post(&path, &invalid.to_string(), &[]).status, 409);
        assert_eq!(grants(), 0, "invalid or colliding requests grant nothing");

        let first = server.post(&path, &body, &[]);
        assert_eq!(first.status, 200, "{}", first.body);
        assert_eq!(grants(), 1);
        let replay = server.post(&path, &body, &[]);
        assert_eq!(
            replay.status, 409,
            "a replay must not issue another grant: {}",
            replay.body
        );
        assert_eq!(grants(), 1, "a replay cannot renew or restore the grant");
    }

    #[test]
    fn valid_csrf_post_uses_url_namespace_and_replays_with_bounded_strict_json() {
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));
        let path = format!("/w/{}/messages", key.as_str());
        let page = server.request(
            "GET",
            &format!("/w/{}", key.as_str()),
            &[("Cookie", &server.cookie)],
            "",
        );
        assert_eq!(page.status, 200);
        assert!(
            page.head
                .contains(&format!("X-Namedrop-Csrf: {}\r\n", server.csrf))
        );
        assert_eq!(
            page.body,
            include_str!("../src/dashboard/channels/index.html")
        );
        assert_eq!(server.request("GET", "/api/session", &[], "").status, 401);
        let body = json!({"request_id":"http-first", "source":"@planner inspect"}).to_string();
        let origin = format!("http://127.0.0.1:{}", server.port);
        let first = server.post(&path, &body, &[("Origin", &origin)]);
        assert_eq!(first.status, 200, "{}", first.body);
        let first: Value = serde_json::from_str(&first.body).unwrap();
        let replay = server.post(&path, &body, &[]);
        assert_eq!(replay.status, 200, "{}", replay.body);
        let replay: Value = serde_json::from_str(&replay.body).unwrap();
        assert_eq!(first["message_id"], replay["message_id"]);
        assert_eq!(replay["idempotent_replay"], true);
        let stored: (String, String, Option<String>) = f.db().query_row(
            "SELECT worktree_id,author_kind,author_session_snapshot FROM collaboration_messages WHERE message_id=?1",
            [first["message_id"].as_str().unwrap()], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).unwrap();
        assert_eq!(stored, ("w1".to_owned(), "human".to_owned(), None));
        wait_for_submitted(&f, 1);
        let invocations = fs::read_to_string(f.root.join("http-herdr-invocations.jsonl")).unwrap();
        let prompts: Vec<Value> = invocations
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|call| call["args"][0] == "agent")
            .collect();
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0]["socket"], "socket-a");
        assert_eq!(prompts[0]["args"][2], "pane-1-planner");
        let followup = server.post(
            &path,
            &json!({
                "request_id": "http-followup", "source": "@planner continue",
                "in_reply_to": first["message_id"],
            })
            .to_string(),
            &[],
        );
        assert_eq!(followup.status, 200, "{}", followup.body);
        let followup: Value = serde_json::from_str(&followup.body).unwrap();
        assert_eq!(followup["thread_id"], first["thread_id"]);
        let before = f.message_rows();
        assert_eq!(
            server
                .post(
                    &path,
                    &json!({"request_id":"http-first", "source":"@planner changed"}).to_string(),
                    &[]
                )
                .status,
            400
        );
        let ghost = server.post(
            &path,
            &json!({"request_id":"http-ghost", "source":"@ghost inspect"}).to_string(),
            &[],
        );
        assert_eq!(ghost.status, 400);
        assert!(ghost.body.contains("ghost"));
        for body in [
            json!({"request_id":"empty-source", "source":" \t"}).to_string(),
            json!({"request_id":" ", "source":"@planner inspect"}).to_string(),
            json!({"request_id":"x".repeat(129), "source":"@planner inspect"}).to_string(),
            json!({"request_id":"bad-target", "source":"@planner inspect", "in_reply_to":"x".repeat(129)}).to_string(),
            json!({"request_id":"bad-target", "source":"@planner inspect", "in_reply_to":" "}).to_string(),
            "{\"request_id\":\"duplicate\",\"request_id\":\"other\",\"source\":\"@planner inspect\"}".to_owned(),
            "[]".to_owned(), "{".to_owned(),
        ] {
            assert_eq!(server.post(&path, &body, &[]).status, 400, "{body}");
        }
        for field in [
            "socket",
            "workspace",
            "author",
            "author_kind",
            "context",
            "attempt_id",
            "tracking",
        ] {
            let mut body =
                json!({"request_id":format!("unknown-{field}"), "source":"@planner inspect"});
            body[field] = json!("chosen-by-body");
            assert_eq!(
                server.post(&path, &body.to_string(), &[]).status,
                400,
                "{field}"
            );
        }
        let huge = json!({"request_id":"huge", "source":"x".repeat(65536)}).to_string();
        assert_eq!(server.post(&path, &huge, &[]).status, 413);
        assert_eq!(
            server
                .post("/w/00000000000000000000/messages", &body, &[])
                .status,
            404
        );
        assert_eq!(f.message_rows(), before);
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\xff\xfe\x80 pixels";

    #[test]
    fn an_image_sent_from_channels_reaches_the_agent_as_a_path_and_the_thread_as_an_image() {
        use sha2::{Digest, Sha256};
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let key = SpaceKey::of(&StateNamespace::for_space("socket-a", "w1"));

        let (status, answer) = server.upload(PNG);
        assert_eq!(status, 200, "{answer}");
        let answer: Value = serde_json::from_str(&answer).unwrap();
        let name = answer["name"].as_str().unwrap();
        assert_eq!(
            name,
            format!("{}.png", namedrop::lower_hex(&Sha256::digest(PNG)))
        );
        let stored = f.state.join("channel-images").join(name);
        assert_eq!(fs::read(&stored).unwrap(), PNG);
        assert_eq!(
            fs::metadata(&stored).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let line = answer["line"].as_str().unwrap();
        assert_eq!(line, format!("Image: {}", stored.display()));

        let (status, head, body) = server.bytes(
            "GET",
            &format!("/api/images/{name}"),
            &[
                ("Cookie", &server.cookie),
                ("Sec-Fetch-Site", "same-origin"),
            ],
            b"",
        );
        assert_eq!(status, 200, "{head}");
        assert_eq!(body, PNG);
        for header in [
            "Content-Type: image/png",
            "X-Content-Type-Options: nosniff",
            "Cache-Control: private, max-age=2592000, immutable",
            "Content-Security-Policy: default-src 'none'",
        ] {
            assert!(head.contains(header), "{header}: {head}");
        }
        assert!(!head.contains("no-store"), "{head}");

        let source = format!("@planner what does this show?\n\n{line}");
        let sent = server.post(
            &format!("/w/{}/messages", key.as_str()),
            &json!({"request_id":"with-image", "source":source}).to_string(),
            &[],
        );
        assert_eq!(sent.status, 200, "{}", sent.body);
        let sent: Value = serde_json::from_str(&sent.body).unwrap();
        wait_for_submitted(&f, 1);
        let prompt = prompts(&f)[0]["args"].to_string();
        assert!(prompt.contains(stored.to_str().unwrap()), "{prompt}");
        assert!(!prompt.contains("base64"), "{prompt}");

        let history = server.request(
            "GET",
            &format!("/w/{}/messages", key.as_str()),
            &[("Cookie", &server.cookie)],
            "",
        );
        assert_eq!(history.status, 200, "{}", history.body);
        let history: Value = serde_json::from_str(&history.body).unwrap();
        let message = history
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["message_id"] == sent["message_id"])
            .unwrap();
        assert_eq!(message["images"], json!([name]));
        assert_eq!(message["body"]["text"], "what does this show?");
        let full = server.request(
            "GET",
            &format!(
                "/w/{}/messages/{}/body",
                key.as_str(),
                sent["message_id"].as_str().unwrap()
            ),
            &[
                ("Cookie", &server.cookie),
                ("X-Namedrop-Csrf", &server.csrf),
            ],
            "",
        );
        assert_eq!(full.status, 200, "{}", full.body);
        let full: Value = serde_json::from_str(&full.body).unwrap();
        assert_eq!(full["body"]["text"], "what does this show?");

        let plain = server.post(
            &format!("/w/{}/messages", key.as_str()),
            &json!({"request_id":"text-only", "source":"@planner no image here"}).to_string(),
            &[],
        );
        assert_eq!(plain.status, 200, "{}", plain.body);
        let plain: Value = serde_json::from_str(&plain.body).unwrap();
        let history = server.request(
            "GET",
            &format!("/w/{}/messages", key.as_str()),
            &[("Cookie", &server.cookie)],
            "",
        );
        let history: Value = serde_json::from_str(&history.body).unwrap();
        let message = history
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["message_id"] == plain["message_id"])
            .unwrap();
        assert!(message.get("images").is_none(), "{message}");
        assert_eq!(message["body"]["text"], "no image here");

        // A line that names a file in any other directory is text the person must see.
        let elsewhere = format!("Image: /tmp/channel-images/{name}");
        let foreign = server.post(
            &format!("/w/{}/messages", key.as_str()),
            &json!({"request_id":"elsewhere", "source":format!("@planner look\n\n{elsewhere}")})
                .to_string(),
            &[],
        );
        assert_eq!(foreign.status, 200, "{}", foreign.body);
        let foreign: Value = serde_json::from_str(&foreign.body).unwrap();
        let history = server.request(
            "GET",
            &format!("/w/{}/messages", key.as_str()),
            &[("Cookie", &server.cookie)],
            "",
        );
        let history: Value = serde_json::from_str(&history.body).unwrap();
        let message = history
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["message_id"] == foreign["message_id"])
            .unwrap();
        assert!(message.get("images").is_none(), "{message}");
        assert_eq!(
            message["body"]["text"],
            format!("look\n\n{elsewhere}"),
            "{message}"
        );

        let five = format!("@planner too many\n\n{}", [line; 5].join("\n"));
        let before = f.message_rows();
        assert_eq!(
            server
                .post(
                    &format!("/w/{}/messages", key.as_str()),
                    &json!({"request_id":"five-images", "source":five}).to_string(),
                    &[],
                )
                .status,
            400
        );
        assert_eq!(f.message_rows(), before);
    }

    #[test]
    fn two_uploads_of_the_same_image_at_once_both_succeed() {
        use sha2::{Digest, Sha256};
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        for round in 0..4u8 {
            let mut image = PNG.to_vec();
            image.extend((0..3_000_000u32).map(|n| (n % 251) as u8 ^ round));
            let start = std::sync::Barrier::new(2);
            let answers: Vec<(u16, String)> = thread::scope(|scope| {
                let uploads: Vec<_> = (0..2)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            server.upload(&image)
                        })
                    })
                    .collect();
                uploads
                    .into_iter()
                    .map(|upload| upload.join().unwrap())
                    .collect()
            });
            let name = format!("{}.png", namedrop::lower_hex(&Sha256::digest(&image)));
            for (status, answer) in &answers {
                assert_eq!(*status, 200, "round {round}: {answer}");
                let answer: Value = serde_json::from_str(answer).unwrap();
                assert_eq!(answer["name"], name.as_str(), "round {round}");
            }
            assert_eq!(
                fs::read(f.state.join("channel-images").join(&name)).unwrap(),
                image,
                "round {round}"
            );
        }
        assert_eq!(
            fs::read_dir(f.state.join("channel-images"))
                .unwrap()
                .count(),
            4,
            "one file for each image and no upload leftover"
        );
    }

    #[test]
    fn image_routes_refuse_other_files_other_sites_and_other_names() {
        let f = Fixture::new();
        f.register_all();
        let server = Server::start(&f, None);
        let signed = [
            ("Cookie", server.cookie.as_str()),
            ("X-Namedrop-Csrf", server.csrf.as_str()),
        ];
        let stored = || {
            fs::read_dir(f.state.join("channel-images"))
                .map(|entries| entries.count())
                .unwrap_or(0)
        };

        for (bytes, expected) in [
            (b"just text".as_slice(), 415),
            (
                b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script/></svg>",
                415,
            ),
            (b"MZ\x90\0 not an image whatever its name says", 415),
            (b"", 415),
        ] {
            assert_eq!(server.upload(bytes).0, expected, "{bytes:?}");
        }
        let too_large = (10 * 1024 * 1024 + 1).to_string();
        let mut oversized = signed.to_vec();
        oversized.push(("Content-Length", &too_large));
        assert_eq!(server.bytes("POST", "/api/images", &oversized, b"").0, 413);
        for (headers, expected) in [
            (vec![("X-Namedrop-Csrf", server.csrf.as_str())], 401),
            (vec![("Cookie", server.cookie.as_str())], 403),
            (
                [signed.as_slice(), &[("Origin", "https://attacker.example")]].concat(),
                403,
            ),
            (
                [signed.as_slice(), &[("Sec-Fetch-Site", "cross-site")]].concat(),
                403,
            ),
            (
                [signed.as_slice(), &[("Sec-Fetch-Site", "same-site")]].concat(),
                403,
            ),
        ] {
            assert_eq!(
                server.bytes("POST", "/api/images", &headers, PNG).0,
                expected,
                "{headers:?}"
            );
        }
        assert_eq!(server.bytes("GET", "/api/images", &signed, b"").0, 405);
        assert_eq!(stored(), 0);

        let (status, answer) = server.upload(PNG);
        assert_eq!(status, 200, "{answer}");
        let answer: Value = serde_json::from_str(&answer).unwrap();
        let name = answer["name"].as_str().unwrap();
        let path = format!("/api/images/{name}");
        let cookie = [("Cookie", server.cookie.as_str())];
        assert_eq!(server.bytes("GET", &path, &cookie, b"").0, 200);
        assert_eq!(server.bytes("GET", &path, &[], b"").0, 401);
        assert_eq!(
            server
                .bytes(
                    "GET",
                    &path,
                    &[cookie[0], ("Sec-Fetch-Site", "cross-site")],
                    b""
                )
                .0,
            403
        );
        assert_eq!(server.bytes("POST", &path, &signed, b"").0, 405);
        let missing = format!("/api/images/{}.png", "0".repeat(64));
        for other in [
            missing.as_str(),
            "/api/images/../dashboard/session",
            "/api/images/..%2Fdashboard%2Fsession",
            "/api/images/session",
            &format!("/api/images/{}", name.replace(".png", ".gif")),
            &format!("/api/images/{}", name.to_uppercase()),
            &format!("/api/images/{name}/"),
        ] {
            assert_eq!(server.bytes("GET", other, &cookie, b"").0, 404, "{other}");
        }
    }

    #[test]
    fn sound_choices_change_one_field_at_a_time_and_survive_a_restart() {
        let f = Fixture::new();
        let file = f.state.join("dashboard/sounds.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            json!({"version": 1, "default": "chime", "muted": false,
                   "agents": {"pane-address-9-9-9": "knock"}})
            .to_string(),
        )
        .unwrap();
        let server = Server::start(&f, None);
        let read = |server: &Server| {
            let response = server.request(
                "GET",
                "/api/sounds",
                &[("Cookie", server.cookie.as_str())],
                "",
            );
            assert_eq!(response.status, 200, "{}", response.body);
            assert!(
                response
                    .head
                    .lines()
                    .any(|line| line == "Content-Type: application/json"),
                "{}",
                response.head
            );
            serde_json::from_str::<Value>(&response.body).unwrap()
        };
        let gone = "pane-address-9-9-9";
        assert_eq!(
            read(&server),
            json!({"default": "chime", "muted": false, "agents": {gone: "knock"}}),
            "the page sees every stored pick, as a save compares against them"
        );
        let stored = fs::read(&file).unwrap();
        let stale = json!({"kind": "agent", "agent": gone, "sound": "pop", "was": null});
        let response = server.post("/api/sounds", &stale.to_string(), &[]);
        assert_eq!(response.status, 409, "{}", response.body);
        assert_eq!(
            serde_json::from_str::<Value>(&response.body).unwrap(),
            json!({"default": "chime", "muted": false, "agents": {gone: "knock"}}),
        );
        assert_eq!(fs::read(&file).unwrap(), stored, "a stale change");
        let clear = json!({"kind": "agent", "agent": gone, "sound": null, "was": "knock"});
        let response = server.post("/api/sounds", &clear.to_string(), &[]);
        assert_eq!(response.status, 200, "{}", response.body);
        let (lead, tester) = ("address-w1-lead", "address-w2-tester");
        // A channel member that is not a direct message peer keeps its pick.
        let member = "pane-address-1-2-3";
        for (change, expected) in [
            (
                json!({"kind": "default", "sound": "bell", "was": "chime"}),
                json!({"default": "bell", "muted": false, "agents": {}}),
            ),
            (
                json!({"kind": "muted", "muted": true, "was": false}),
                json!({"default": "bell", "muted": true, "agents": {}}),
            ),
            (
                json!({"kind": "agent", "agent": lead, "sound": "pop", "was": null}),
                json!({"default": "bell", "muted": true, "agents": {lead: "pop"}}),
            ),
            (
                json!({"kind": "agent", "agent": member,
                       "sound": "soft", "was": null}),
                json!({"default": "bell", "muted": true,
                       "agents": {lead: "pop", member: "soft"}}),
            ),
            (
                json!({"kind": "agent", "agent": tester, "sound": "none", "was": null}),
                json!({"default": "bell", "muted": true,
                       "agents": {lead: "pop", member: "soft", tester: "none"}}),
            ),
            (
                json!({"kind": "agent", "agent": lead, "sound": null, "was": "pop"}),
                json!({"default": "bell", "muted": true,
                       "agents": {member: "soft", tester: "none"}}),
            ),
        ] {
            let response = server.post("/api/sounds", &change.to_string(), &[]);
            assert_eq!(response.status, 200, "{change}: {}", response.body);
            assert_eq!(
                serde_json::from_str::<Value>(&response.body).unwrap(),
                expected,
                "{change}"
            );
            assert_eq!(read(&server), expected, "{change}");
        }
        let settled = read(&server);
        let stored = fs::read(&file).unwrap();
        let same = json!({"kind": "agent", "agent": tester, "sound": "none", "was": "none"});
        assert_eq!(
            server.post("/api/sounds", &same.to_string(), &[]).status,
            200
        );
        assert_eq!(
            fs::read(&file).unwrap(),
            stored,
            "a change to the same value"
        );
        for stale in [
            json!({"kind": "agent", "agent": tester, "sound": "none", "was": null}),
            json!({"kind": "default", "sound": "ping", "was": "chime"}),
            json!({"kind": "muted", "muted": false, "was": false}),
        ] {
            let response = server.post("/api/sounds", &stale.to_string(), &[]);
            assert_eq!(response.status, 409, "{stale}: {}", response.body);
            assert_eq!(
                serde_json::from_str::<Value>(&response.body).unwrap(),
                settled,
                "{stale}"
            );
            assert_eq!(fs::read(&file).unwrap(), stored, "{stale}");
        }
        assert_eq!(read(&server), settled, "stale changes");

        let unmute = json!({"kind": "muted", "muted": false, "was": true}).to_string();
        let without_csrf = [
            ("Cookie", server.cookie.as_str()),
            ("Content-Type", "application/json"),
        ];
        for (method, headers, body, expected) in [
            ("POST", without_csrf.as_slice(), unmute.as_str(), 403),
            ("GET", &[], "", 401),
            ("PUT", &[], unmute.as_str(), 405),
        ] {
            let response = server.request(method, "/api/sounds", headers, body);
            assert_eq!(response.status, expected, "{method} {headers:?}");
        }
        let cross_site = server.post("/api/sounds", &unmute, &[("Sec-Fetch-Site", "cross-site")]);
        assert_eq!(cross_site.status, 403);
        for body in [
            "not json".to_owned(),
            json!({"kind": "default", "sound": "trumpet", "was": "bell"}).to_string(),
            json!({"kind": "default", "sound": "ping"}).to_string(),
            json!({"kind": "agent", "agent": "pane/address", "sound": "pop", "was": null})
                .to_string(),
            json!({"kind": "muted", "muted": false, "was": true, "agent": "pane-address-1-2-3"})
                .to_string(),
        ] {
            assert_eq!(server.post("/api/sounds", &body, &[]).status, 400, "{body}");
        }
        assert_eq!(fs::read(&file).unwrap(), stored, "refused changes");

        drop(server);
        let server = Server::start(&f, None);
        assert_eq!(read(&server), settled);
    }

    #[test]
    fn csrf_origin_host_and_framing_refuse_before_any_database_is_opened() {
        let mut f = Fixture::new();
        let empty_state = f.root.join("empty-state");
        fs::create_dir(&empty_state).unwrap();
        f.state = empty_state;
        let server = Server::start(&f, None);
        let path = "/w/00000000000000000000/messages";
        let body = r#"{"request_id":"refused","source":"@planner inspect"}"#;
        assert_eq!(
            server
                .request(
                    "POST",
                    path,
                    &[
                        ("Cookie", &server.cookie),
                        ("Content-Type", "application/json")
                    ],
                    body
                )
                .status,
            403
        );
        assert_eq!(
            server
                .request(
                    "POST",
                    path,
                    &[
                        ("X-Namedrop-Csrf", &server.csrf),
                        ("Content-Type", "application/json")
                    ],
                    body
                )
                .status,
            401
        );
        assert_eq!(
            server
                .post(path, body, &[("Origin", "https://foreign.example")])
                .status,
            403
        );
        assert_eq!(server.post(path, body, &[("Origin", "null")]).status, 403);
        assert_eq!(
            server
                .post(
                    path,
                    body,
                    &[("Origin", &format!("http://localhost:{}", server.port))]
                )
                .status,
            403
        );
        assert_eq!(
            server
                .post(path, body, &[("Host", "attacker.example")])
                .status,
            403
        );
        assert_eq!(
            server
                .post(path, body, &[("Sec-Fetch-Site", "cross-site")])
                .status,
            403
        );
        assert_eq!(
            server
                .post(path, body, &[("Sec-Fetch-Site", "same-site")])
                .status,
            403
        );
        assert_eq!(
            server
                .request(
                    "POST",
                    path,
                    &[
                        ("Cookie", &server.cookie),
                        ("X-Namedrop-Csrf", "wrong"),
                        ("Content-Type", "application/json")
                    ],
                    body
                )
                .status,
            403
        );
        for name in [
            "Host",
            "Cookie",
            "X-Namedrop-Csrf",
            "Origin",
            "Content-Length",
            "Content-Type",
            "Sec-Fetch-Site",
        ] {
            let request = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nCookie: {}\r\nX-Namedrop-Csrf: {}\r\nContent-Type: application/json\r\nOrigin: http://127.0.0.1:{}\r\nContent-Length: {}\r\nSec-Fetch-Site: same-origin\r\n{name}: duplicate\r\n\r\n{body}",
                server.port,
                server.cookie,
                server.csrf,
                server.port,
                body.len()
            );
            assert_eq!(server.raw(&request).status, 400, "duplicate {name}");
        }
        for extra in [
            "Transfer-Encoding: chunked\r\n",
            "Expect: 100-continue\r\n",
            " folded: value\r\n",
            "Bad Name: value\r\n",
            "Host : value\r\n",
        ] {
            assert_eq!(
                server
                    .post(path, body, &[("X-Injected", &format!("value\r\n{extra}"))])
                    .status,
                400,
                "{extra}"
            );
        }
        let auth = format!(
            "Host: 127.0.0.1:{}\r\nCookie: {}\r\nX-Namedrop-Csrf: {}\r\nContent-Type: application/json\r\n",
            server.port, server.cookie, server.csrf
        );
        for length in ["-1", "+1", "12x", "", "0x10"] {
            assert_eq!(
                server
                    .raw(&format!(
                        "POST {path} HTTP/1.1\r\n{auth}Content-Length: {length}\r\n\r\n{body}"
                    ))
                    .status,
                400,
                "{length}"
            );
        }
        assert_eq!(
            server
                .raw(&format!("POST {path} HTTP/1.1\r\n{auth}\r\n{body}"))
                .status,
            400
        );
        assert_eq!(
            server
                .raw(&format!(
                    "POST {path} HTTP/1.1\r\n{auth}Content-Length: 65537\r\n\r\n"
                ))
                .status,
            413
        );
        assert_eq!(
            server
                .raw(&format!(
                    "POST {path} HTTP/1.1\r\n{auth}Content-Length: 100\r\n\r\n{{}}"
                ))
                .status,
            400
        );
        assert_eq!(
            server
                .raw(&format!(
                    "POST {path} HTTP/1.1\r\n{auth}X-Padding: {}\r\n\r\n",
                    "x".repeat(8192)
                ))
                .status,
            400
        );
        assert_eq!(
            server
                .request(
                    "POST",
                    path,
                    &[
                        ("Cookie", &server.cookie),
                        ("X-Namedrop-Csrf", &server.csrf)
                    ],
                    body
                )
                .status,
            400
        );
        assert_eq!(
            server
                .request(
                    "POST",
                    path,
                    &[
                        ("Cookie", &server.cookie),
                        ("X-Namedrop-Csrf", &server.csrf),
                        ("Content-Type", "text/plain")
                    ],
                    body
                )
                .status,
            400
        );
        let duplicate_cookie = format!("{}; {}", server.cookie, server.cookie);
        assert_eq!(
            server
                .request(
                    "POST",
                    path,
                    &[
                        ("Cookie", &duplicate_cookie),
                        ("X-Namedrop-Csrf", &server.csrf),
                        ("Content-Type", "application/json")
                    ],
                    body
                )
                .status,
            400
        );
        assert_eq!(server.post(path, body, &[]).status, 404);
        assert!(
            !f.state.join("namedrop.sqlite3").exists(),
            "invalid requests must not initialize the database"
        );
    }

    #[test]
    fn custom_index_bytes_are_unchanged_and_session_tokens_are_distinct() {
        let f = Fixture::new();
        let ui = f.root.join("ui");
        fs::create_dir(&ui).unwrap();
        let asset = "<!doctype html>\n<script src=\"/app.js\"></script>\n";
        fs::write(ui.join("index.html"), asset).unwrap();
        let server = Server::start(&f, Some(&ui));
        let response = server.request("GET", "/", &[("Cookie", &server.cookie)], "");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, asset);
        assert!(
            response
                .head
                .contains(&format!("X-Namedrop-Csrf: {}\r\n", server.csrf))
        );
        assert!(
            response
                .head
                .contains(&format!("Content-Length: {}\r\n", asset.len()))
        );
        let other = Fixture::new();
        let other_server = Server::start(&other, None);
        assert_ne!(server.csrf, other_server.csrf);
        assert_eq!(
            server
                .request(
                    "POST",
                    "/w/00000000000000000000/messages",
                    &[
                        ("Cookie", &server.cookie),
                        ("X-Namedrop-Csrf", &other_server.csrf),
                        ("Content-Type", "application/json")
                    ],
                    "{}"
                )
                .status,
            403
        );
    }
}

#[test]
fn tracked_attention_offers_a_new_message_without_operator_tracking_authority() {
    use namedrop::{
        AttentionItemDraft, AttentionItemId, AttentionSourceKind, MessageId,
        execute_handoff_operation,
    };

    for (workspace, pane, mention) in [
        ("w1", "pane-1-planner", "@planner"),
        ("w2", "pane-2-tester", "#ws2 @tester"),
    ] {
        let f = Fixture::new();
        f.register_all();
        let lead = f.runtime("w1", "pane-1-lead");
        let coordination = execute_handoff_operation(
            "handoff.begin",
            json!({"request_id":"begin", "deliverable":"Review the result"}),
            &lead,
        )
        .unwrap()["coordination_id"]
            .clone();
        let assignment = f
            .try_send(
                "w1",
                "pane-1-lead",
                json!({
                    "request_id":"assignment", "source":format!("{mention} Review the result"),
                    "author_kind":"agent_session", "coordination_id":coordination,
                }),
            )
            .unwrap();
        f.drain(workspace);
        let envelope = f.herdr.last_envelope(pane);
        let mut store = StateStore::open(&f.state).unwrap();
        let attention = |store: &mut StateStore, space: &str, thread: &str| {
            let ns = StateNamespace::for_space("socket-a", space);
            store
                .transaction(|tx| {
                    tx.open_attention_item(
                        &ns,
                        &AttentionItemDraft {
                            id: AttentionItemId::new("tracked-anchor"),
                            source_kind: AttentionSourceKind::AutomaticReplyLimit,
                            source_id: thread.to_owned(),
                            summary: "Tracked thread needs a response".into(),
                        },
                        &MutationAttribution::new(ActorKind::Human, "test", 42),
                    )
                })
                .unwrap();
            let rows = store.dashboard_rows(&ns).unwrap();
            serde_json::to_value(namedrop::dashboard::snapshot::build(&rows, None, 42)).unwrap()["attention"]
                .as_array().unwrap().iter().find(|item| item["attention_id"] == "tracked-anchor").unwrap().clone()
        };
        for (space, thread, message) in [
            ("w1", &assignment["thread_id"], &assignment["message_id"]),
            (
                workspace,
                &envelope["control"]["thread_id"],
                &envelope["control"]["message_id"],
            ),
        ] {
            let card = attention(&mut store, space, thread.as_str().unwrap());
            assert_eq!(card["conversation"]["message_id"], *message);
            assert_eq!(card["response"]["kind"], "message", "request in {space}");
        }
        let reply = execute_message_operation("reply", json!({
            "request_id":"completed", "source":"@lead Reviewed", "author_kind":"agent_session",
            "in_reply_to":envelope["control"]["message_id"], "attempt_id":envelope["control"]["attempt_id"],
            "work_outcome":"completed",
        }), &f.runtime(workspace, pane)).unwrap();
        for space in ["w1", workspace] {
            let (thread, message): (String, String) = f.db().query_row(
                "SELECT m.thread_id,m.message_id FROM collaboration_messages m
                 WHERE m.session_socket_id='socket-a' AND m.worktree_id=?1
                   AND (m.message_id=?2 OR EXISTS (
                     SELECT 1 FROM bridged_messages copy WHERE copy.session_socket_id=m.session_socket_id
                       AND copy.worktree_id=m.worktree_id AND copy.message_id=m.message_id
                       AND copy.origin_space_id=?3 AND copy.origin_message_id=?2))",
                rusqlite::params![space,reply["message_id"].as_str().unwrap(),workspace],
                |row| Ok((row.get(0)?,row.get(1)?)),
            ).unwrap();
            let card = attention(&mut store, space, &thread);
            assert_eq!(card["conversation"]["message_id"], message);
            assert_eq!(card["response"]["kind"], "message", "reply in {space}");
        }
        let mut operator = f.runtime("w1", "unused");
        operator.current_pane_id = None;
        let before = f.message_rows();
        let error = send_operator_message(
            "tracked-reply",
            "@lead Decide",
            Some(&MessageId::new(assignment["message_id"].as_str().unwrap())),
            &operator,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("tracked work requires an agent-authored message")
        );
        assert_eq!(f.message_rows(), before);
        let source = format!(
            "@lead Review coordination {}",
            coordination.as_str().unwrap()
        );
        let sent = send_operator_message("safe-response", &source, None, &operator).unwrap();
        let stored: (String, Option<String>, String) = f.db().query_row(
            "SELECT author_kind,in_reply_to,authored_source FROM collaboration_messages WHERE worktree_id='w1' AND message_id=?1",
            [sent["message_id"].as_str().unwrap()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_eq!(stored, ("human".to_owned(), None, source));
        let results = execute_handoff_operation(
            "handoff.results",
            json!({"coordination_id":coordination}),
            &lead,
        )
        .unwrap();
        assert_eq!(results["outcome"], "open");
        assert_eq!(results["assignments"][0]["work_outcome"], "completed");
        assert!(reply["message_id"].is_string());
    }
}

#[test]
fn direct_message_round_trip_binds_operator_identity_and_ignores_body_mentions() {
    use namedrop::send_operator_direct_message;
    let f = Fixture::new();
    f.register_all();
    f.rename("w1", "lead", "operator");
    let peer = f.db().query_row("SELECT address_id FROM alias_claims WHERE worktree_id='w1' AND alias='planner' AND claim_state='active'",[],|row|row.get::<_,String>(0)).unwrap();
    let peer = PaneAddressId::new(peer);
    let mut runtime = f.runtime("w1", "unused");
    runtime.current_pane_id = None;
    let sent = send_operator_direct_message(
        "dm-send",
        "Private question for @operator and #ws2 @tester",
        &peer,
        &runtime,
    )
    .unwrap();
    let envelope = f.herdr.last_envelope("pane-1-planner");
    assert_eq!(envelope["control"]["reply_mode"], "direct_message");
    assert_eq!(
        envelope["control"]["sender"]["address_id"],
        "operator:local"
    );
    assert!(
        envelope["trusted_instruction"]
            .as_str()
            .unwrap()
            .contains("Private direct message")
    );
    assert_eq!(
        envelope["control"]["recipients"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        envelope["control"]["context_references"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let prompts = f.herdr.prompts.lock().unwrap().len();
    let replied = f.reply_to(
        "w1",
        "pane-1-planner",
        &envelope,
        "@operator @unknown Private reply mentioning @operator and #ws2 @tester",
    );
    assert_eq!(replied["thread_id"], sent["thread_id"]);
    assert_eq!(replied["recipients"].as_array().unwrap().len(), 1);
    assert_eq!(replied["recipients"][0]["address_id"], "operator:local");
    let reply_body: String = f
        .db()
        .query_row(
            "SELECT body FROM collaboration_messages WHERE message_id=?1",
            [replied["message_id"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        reply_body,
        "@unknown Private reply mentioning @operator and #ws2 @tester"
    );
    assert_eq!(f.herdr.prompts.lock().unwrap().len(), prompts);
    let replay = send_operator_direct_message(
        "dm-send",
        "Private question for @operator and #ws2 @tester",
        &peer,
        &runtime,
    )
    .unwrap();
    assert_eq!(replay["message_id"], sent["message_id"]);
    assert_eq!(replay["idempotent_replay"], true);
    let mut store = StateStore::open(&f.state).unwrap();
    let ns = StateNamespace::for_space("socket-a", "w1");
    let rows = store.dashboard_rows(&ns).unwrap();
    assert!(rows.messages.is_empty());
    assert!(rows.mailbox.is_empty());
    assert!(rows.threads.is_empty());
    assert!(rows.attention.is_empty());
    let allowance: i64 = f
        .db()
        .query_row(
            "SELECT reply_allowance FROM thread_controls WHERE worktree_id='w1' AND thread_id=?1",
            [sent["thread_id"].as_str().unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(allowance, 10);
    f.rename("w1", "planner", "renamed");
    f.db().execute("UPDATE thread_controls SET paused=1,reply_allowance=0 WHERE worktree_id='w1' AND thread_id=?1",[sent["thread_id"].as_str().unwrap()]).unwrap();
    let next = send_operator_direct_message(
        "dm-zero-allowance",
        "Operator question at zero allowance",
        &peer,
        &runtime,
    )
    .unwrap();
    let next_envelope = f.herdr.last_envelope("pane-1-planner");
    assert_eq!(next_envelope["control"]["message_id"], next["message_id"]);
    assert_eq!(next["thread_id"], sent["thread_id"]);
    assert_eq!(next["recipients"][0]["alias"], "renamed");
    let next_reply = f.reply_to(
        "w1",
        "pane-1-planner",
        &next_envelope,
        "@operator Direct answer at zero allowance",
    );
    assert_eq!(next_reply["thread_id"], sent["thread_id"]);
    assert!(
        send_operator_message(
            "public-reply-to-private",
            "@renamed Public attempt",
            Some(&namedrop::MessageId::new(
                sent["message_id"].as_str().unwrap()
            )),
            &runtime
        )
        .is_err()
    );
    let public = send_operator_message(
        "unrelated-public-send",
        "@renamed Unrelated public work",
        None,
        &runtime,
    )
    .unwrap();
    assert_ne!(public["thread_id"], sent["thread_id"]);
}

#[test]
fn direct_messages_reject_missing_live_peers_before_commit_and_replay_after_closure() {
    use namedrop::send_operator_direct_message;
    let f = Fixture::new();
    f.register_all();
    let peer = f.db().query_row("SELECT address_id FROM alias_claims WHERE worktree_id='w1' AND alias='planner' AND claim_state='active'",[],|row|row.get::<_,String>(0)).unwrap();
    let peer = PaneAddressId::new(peer);
    let mut runtime = f.runtime("w1", "unused");
    runtime.current_pane_id = None;
    let sent =
        send_operator_direct_message("dm-before-close", "Private hello", &peer, &runtime).unwrap();
    let before = f.message_rows();
    f.herdr
        .missing_panes
        .lock()
        .unwrap()
        .insert("pane-1-planner".to_owned());
    let error = send_operator_direct_message("dm-after-close", "Do not commit", &peer, &runtime)
        .unwrap_err();
    assert!(error.to_string().contains("conversation is closed"));
    assert_eq!(f.message_rows(), before);
    f.herdr.unreadable.lock().unwrap().insert("w1".to_owned());
    let error = send_operator_direct_message("dm-unavailable", "Do not commit", &peer, &runtime)
        .unwrap_err();
    assert!(error.to_string().contains("conversation is closed"));
    assert_eq!(f.message_rows(), before);
    let replay =
        send_operator_direct_message("dm-before-close", "Private hello", &peer, &runtime).unwrap();
    assert_eq!(replay["message_id"], sent["message_id"]);
    assert_eq!(replay["idempotent_replay"], true);
    assert_eq!(f.message_rows(), before);
}

#[test]
fn same_named_agents_receive_separate_direct_messages_in_their_home_workspace() {
    use namedrop::send_operator_direct_message;
    let f = Fixture::new();
    f.register_all();
    let mut sent = Vec::new();
    for (space, pane) in [("w1", "pane-1-lead"), ("w2", "pane-2-lead")] {
        let peer = f.db().query_row("SELECT address_id FROM alias_claims WHERE worktree_id=?1 AND alias='lead' AND claim_state='active'",[space],|row|row.get::<_,String>(0)).unwrap();
        let mut runtime = f.runtime(space, "unused");
        runtime.current_pane_id = None;
        let message = send_operator_direct_message(
            "dm-collision",
            "Private hello @tester",
            &PaneAddressId::new(peer),
            &runtime,
        )
        .unwrap();
        let envelope = f.herdr.last_envelope(pane);
        assert_eq!(envelope["control"]["message_id"], message["message_id"]);
        let reply = f.reply_to(space, pane, &envelope, "@operator Private answer");
        assert_eq!(reply["thread_id"], message["thread_id"]);
        sent.push(message);
    }
    assert_ne!(sent[0]["message_id"], sent[1]["message_id"]);
    let copies: i64 = f
        .db()
        .query_row("SELECT COUNT(*) FROM bridged_messages", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(copies, 0);
}
