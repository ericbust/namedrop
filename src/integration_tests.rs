use super::*;
use std::collections::BTreeMap;
use std::{fs, process::Command};

#[path = "../tests/support/bash_rules.rs"]
mod bash_rules;
use bash_rules::bash_rule_matches;

fn guidance_of(control: &Value) -> Option<String> {
    delivery_command_guidance(control, usize::MAX)
}

#[test]
fn claude_delivery_guidance_matches_managed_rules_for_every_automatic_operation() {
    let root = std::env::temp_dir().join(format!("namedrop-guidance-{}", std::process::id()));
    let home = root.join("home");
    let executable = root.join("runtime with spaces/namedrop");
    let state = root.join("plugin state");
    fs::create_dir_all(&state).unwrap();
    crate::install_integration_package(&home, AgentRuntime::ClaudeCode, &executable, &state)
        .unwrap();
    let catalog = operation_catalog();
    let operations = catalog
        .operations
        .iter()
        .chain(
            catalog
                .management_operations
                .iter()
                .filter(|op| op.automatic_permission),
        )
        .collect::<Vec<_>>();
    let settings: Value =
        serde_json::from_slice(&fs::read(home.join(".claude/settings.json")).unwrap()).unwrap();
    let rules = settings["permissions"]["allow"].as_array().unwrap();
    assert_eq!(operations.len(), 22);
    let herdr = json!({"HERDR_PLUGIN_STATE_DIR":state,"HERDR_SOCKET_PATH":"socket-a","HERDR_WORKSPACE_ID":"workspace-1","HERDR_PANE_ID":"pane-agent"});
    let neutral = json!({"NAMEDROP_STATE_DIR":state,"NAMEDROP_ENDPOINT":"socket-a","NAMEDROP_SPACE_ID":"workspace-1","NAMEDROP_PANE_ID":"pane-agent"});
    for (environment, location) in [
        (
            herdr,
            " --herdr-socket 'socket-a' --herdr-workspace 'workspace-1' --herdr-pane 'pane-agent' ",
        ),
        (
            neutral,
            " --endpoint 'socket-a' --space 'workspace-1' --pane 'pane-agent' ",
        ),
    ] {
        let tool = json!({
            "executable":executable,
            "environment":environment,
            "input_flag":"--input-json",
            "operations":operations.iter().map(|op| json!({"token":op.token,"argv":op.argv,"input":{}})).collect::<Vec<_>>()
        });
        // A context reference is what gives context.inspect a line.
        let guidance = guidance_of(&json!({"context_references":[{}], "tool": tool})).unwrap();
        for operation in &operations {
            let prefix = format!("{}: ", operation.token);
            let command = guidance.lines().find_map(|line| line.strip_prefix(&prefix));
            if ["reminder.set", "handoff.preview"].contains(&operation.token.as_str()) {
                assert!(
                    command.is_none(),
                    "{} was rendered: {guidance}",
                    operation.token
                );
                continue;
            }
            let command = command.unwrap();
            assert!(command.contains(location), "{command}");
            assert!(
                rules
                    .iter()
                    .any(|rule| bash_rule_matches(rule.as_str().unwrap(), command)),
                "{} guidance has no managed permission: {command}",
                operation.token
            );
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg_attr(windows, ignore = "runs a Unix shell command")]
fn delivery_guidance_quotes_shell_sensitive_arguments_and_preserves_safe_tokens() {
    let root =
        std::env::temp_dir().join(format!("namedrop-quoted-guidance-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let executable = root.join("fake runtime");
    crate::executable::write_executable(
        &executable,
        "#!/usr/bin/env python3\nimport json, sys\nprint(json.dumps(sys.argv[1:]))\n",
    );
    let marker = root.join("should-not-exist");
    let argv = vec![
        "send".to_owned(),
        "--no-reply".to_owned(),
        "AZaz09._/:=@+,-".to_owned(),
        "has space".to_owned(),
        "has'apostrophe".to_owned(),
        format!("$(touch '{}')", marker.display()),
        "a;b".to_owned(),
        "".to_owned(),
    ];
    let tool = json!({"executable":executable,"environment":{},"input_flag":"--input-json","operations":[{"token":"send","argv":argv,"input":{}}]});
    let guidance = guidance_of(&json!({"tool": tool})).unwrap();
    let command = guidance
        .lines()
        .find_map(|line| line.strip_prefix("send: "))
        .unwrap();
    assert!(
        command.contains(" send --no-reply AZaz09._/:=@+,- "),
        "safe argv tokens must be bare: {command}"
    );
    let output = Command::new("/bin/sh")
        .args(["-c", command])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let actual: Vec<String> = serde_json::from_slice(&output.stdout).unwrap();
    let mut expected = argv;
    expected.extend(["--input-json".to_owned(), "{}".to_owned()]);
    assert_eq!(actual, expected);
    assert!(!marker.exists(), "guidance executed shell substitution");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn delivery_guidance_says_only_what_its_own_lines_ask_for() {
    let guidance = |operations: Value| {
        guidance_of(&json!({"tool":{
            "executable":"/bin/namedrop","environment":{},"input_flag":"--input-json",
            "operations":operations
        }}))
        .unwrap()
    };
    let prose = |guidance: &str| guidance.lines().next().unwrap().to_owned();
    let complete = json!({"token":"complete.no-reply","argv":["complete","--no-reply"],"input":{"attempt_id":"attempt-1"}});

    let returned = prose(&guidance(json!([complete])));
    assert_eq!(returned, format!("{COMMAND_HEADER} {SANDBOX_SENTENCE}"));

    let reply = json!({"token":"reply","argv":["reply"],"input":{"attempt_id":"attempt-1","source":"@lead <reply body>"}});
    let asked = prose(&guidance(json!([reply, complete])));
    assert!(
        asked.starts_with(COMMAND_HEADER) && asked.ends_with(SANDBOX_SENTENCE),
        "{asked}"
    );
    for (need, sentence) in COMMAND_SENTENCES {
        assert_eq!(
            asked.contains(sentence),
            matches!(need, CommandNeed::AuthoredText),
            "{asked}"
        );
    }

    let mut tracked = reply.clone();
    tracked["input"]["work_outcome"] = json!("needs_continuation");
    let assign = json!({"token":"send","argv":["send"],"input":{
        "request_id":"assign-attempt-1-<new-assignment-key>-context",
        "source":"@<recipient> <specific new assignment instruction>",
        "context":{"snapshot":{"objective":"<context objective>","decisions":[]}}}});
    let nudged = prose(&guidance(json!([tracked, assign])));
    for (_, sentence) in COMMAND_SENTENCES {
        assert!(nudged.contains(sentence), "{sentence} is missing: {nudged}");
    }
}

fn rendered_tokens(guidance: &str) -> Vec<&str> {
    guidance
        .lines()
        .skip(1)
        .map(|line| line.split_once(": ").unwrap().0)
        .collect()
}

const UNRENDERED_LEAD: &str = "No line is shown for ";

/// The tokens the unrendered sentence names, or `None` when it is absent.
fn named_unrendered(guidance: &str) -> Option<Vec<&str>> {
    let prose = guidance.lines().next().unwrap();
    let (_, rest) = prose.split_once(UNRENDERED_LEAD)?;
    let named = rest.split_once(';').unwrap().0;
    Some(
        named
            .split(", ")
            .map(|token| token.trim_matches('`'))
            .collect(),
    )
}

#[test]
fn delivery_guidance_leaves_rarely_used_operations_to_control_tool() {
    let rendered = guidance_of(&json!({"context_references":[],"tool":{
        "executable":"/bin/namedrop","environment":{},"input_flag":"--input-json",
        "operations":[
            {"token":"reminder.set","argv":["reminder","set"],"input":{"body":"<what to do later>"}},
            {"token":"context.inspect","argv":["context","inspect"],"input":{"thread_id":"t"}},
            {"token":"handoff.preview","argv":["handoff","preview"],"input":{"source":"@<recipient> <x>"}},
            {"token":"handoff.preview","argv":["handoff","preview"],"input":{"source":"@<recipient> <x>","context":{"snapshot":{}}}},
            {"token":"context.read","argv":["context","read"],"input":{"grant_id":"g"}},
            {"token":"context.read","argv":["context","read"],"input":{"grant_id":"<grant_id from context.inspect>","selection":{"kind":"snapshot"}}},
            {"token":"complete.no-reply","argv":["complete","--no-reply"],"input":{"attempt_id":"a"}}
        ]
    }}))
    .unwrap();
    assert_eq!(
        rendered_tokens(&rendered),
        ["context.read", "complete.no-reply"]
    );
    assert!(
        !rendered.contains("snapshot contents"),
        "an unrendered line still drove the prose: {rendered}"
    );
    // context.read keeps a line, so only the operations with none are named.
    assert_eq!(
        named_unrendered(&rendered).unwrap(),
        ["reminder.set", "context.inspect", "handoff.preview"]
    );
}

#[test]
fn a_context_reference_renders_context_inspect_and_the_read_that_waits_on_it() {
    let guidance = |references: Value| {
        guidance_of(&json!({"context_references":references,"tool":{
            "executable":"/bin/namedrop","environment":{},"input_flag":"--input-json",
            "operations":[
                {"token":"reply","argv":["reply"],"input":{"attempt_id":"a","source":"@lead <reply body>"}},
                {"token":"reminder.set","argv":["reminder","set"],"input":{"body":"<what to do later>"}},
                {"token":"context.inspect","argv":["context","inspect"],"input":{"message_id":"m","reference_address_id":"r"}},
                {"token":"context.read","argv":["context","read"],"input":{"grant_id":"<grant_id from context.inspect>","selection":{"kind":"snapshot"}}}
            ]
        }}))
        .unwrap()
    };
    let referenced = guidance(json!([{"address_id":"r"}]));
    assert_eq!(
        rendered_tokens(&referenced),
        ["reply", "context.inspect", "context.read"]
    );
    assert_eq!(named_unrendered(&referenced).unwrap(), ["reminder.set"]);

    for references in [json!([]), Value::Null] {
        let unreferenced = guidance(references);
        assert_eq!(rendered_tokens(&unreferenced), ["reply"]);
        assert_eq!(
            named_unrendered(&unreferenced).unwrap(),
            ["reminder.set", "context.inspect", "context.read"]
        );
    }
}

#[test]
fn the_unrendered_sentence_says_how_to_build_a_line_in_rendered_order() {
    let guidance = guidance_of(&json!({"tool":{
        "executable":"/bin/namedrop","environment":{},"input_flag":"--input-json",
        "operations":[{"token":"reminder.set","argv":["reminder","set"],"input":{}}]
    }}))
    .unwrap();
    let prose = guidance.lines().next().unwrap();
    let order = [
        "`control.tool`",
        "executable",
        "`--plugin-state`",
        "argv",
        "`--herdr-socket`",
        "`--herdr-workspace`",
        "`--herdr-pane`",
        "input flag",
        "JSON",
    ]
    .map(|part| {
        prose
            .find(part)
            .unwrap_or_else(|| panic!("{part} is missing: {prose}"))
    });
    assert!(order.is_sorted(), "{prose}");
}

#[test]
fn a_reply_line_drops_only_the_fields_the_cli_derives_to_the_same_value() {
    let rendered = |input: Value| {
        let guidance = guidance_of(&json!({
            "attempt_id":"attempt-1","message_id":"message-1",
            "tool":{"executable":"/bin/namedrop","environment":{},"input_flag":"--input-json",
                "operations":[{"token":"reply","argv":["reply"],"input":input}]}
        }))
        .unwrap();
        let line = guidance.lines().nth(1).unwrap().to_owned();
        serde_json::from_str::<Value>(
            line.rsplit_once(" --input-json '")
                .unwrap()
                .1
                .strip_suffix('\'')
                .unwrap(),
        )
        .unwrap()
    };
    let bound = json!({"attempt_id":"attempt-1","source":"@lead <reply body>",
        "request_id":"reply-attempt-1","author_kind":"agent_session","in_reply_to":"message-1",
        "work_outcome":"needs_continuation"});
    assert_eq!(
        rendered(bound.clone()),
        json!({"attempt_id":"attempt-1","source":"@lead <reply body>","work_outcome":"needs_continuation"})
    );
    let mut unusual = bound;
    unusual["request_id"] = json!("custom");
    unusual["in_reply_to"] = json!("message-2");
    let kept = rendered(unusual);
    assert_eq!(kept["request_id"], "custom");
    assert_eq!(kept["in_reply_to"], "message-2");
    assert!(kept.get("author_kind").is_none(), "{kept}");
}

fn final_reply_control(tracked: bool) -> Value {
    let operation =
        |token: &str, argv: Value, input: Value| json!({"token":token,"argv":argv,"input":input});
    let mut reply = json!({"request_id":"reply-attempt-1","source":"@lead <reply body>",
        "in_reply_to":"message-1","author_kind":"agent_session","attempt_id":"attempt-1"});
    if tracked {
        reply["work_outcome"] = json!("needs_continuation");
    }
    json!({"attempt_id":"attempt-1","message_id":"message-1","context_references":[],"tool":{
    "executable":"/state/runtime/namedrop","input_flag":"--input-json",
    "environment":{"HERDR_PLUGIN_STATE_DIR":"/state","HERDR_SOCKET_PATH":"/tmp/herdr.sock",
                   "HERDR_WORKSPACE_ID":"w1","HERDR_PANE_ID":"w1:p3"},
    "operations":[
        operation("reply", json!(["reply"]), reply),
        operation("complete.no-reply", json!(["complete","--no-reply"]), json!({"attempt_id":"attempt-1"})),
        operation("reminder.set", json!(["reminder","set"]), json!({"in":"<duration at least 60s>"})),
        operation("context.inspect", json!(["context","inspect"]), json!({"thread_id":"thread-1"})),
        operation("context.read", json!(["context","read"]), json!({"grant_id":"<grant_id from context.inspect>"})),
    ]}})
}

#[test]
fn a_final_reply_delivery_says_what_the_stop_does_and_shows_only_the_other_line() {
    use crate::final_reply::{Armed, NoReplyCase};
    let control = final_reply_control(false);
    let reply = Armed::Reply {
        template: Value::Null,
        tracked: false,
    };
    let claude = final_reply_guidance(&control, &reply, None).unwrap();
    assert!(
        claude.starts_with(
            "Namedrop commands: your final message is your reply to @lead. Namedrop sends it when your turn ends, so run no settle command and write no status line. If your turn ends while you wait on a helper, Namedrop sends nothing, and your final message in the turn that the helper's answer starts is the reply. If it ends while background work you started this turn runs, Namedrop holds your final message, and your final message in the turn that work's notice starts is the reply. Whenever a later turn shows a line to answer this delivery, answer with that line. For no reply, run this line first."
        ),
        "{claude}"
    );
    assert_eq!(rendered_tokens(&claude), ["complete.no-reply"]);
    assert!(
        claude.contains(SANDBOX_SENTENCE) && !claude.contains("work_outcome"),
        "{claude}"
    );

    let tracked = final_reply_guidance(
        &final_reply_control(true),
        &Armed::Reply {
            template: Value::Null,
            tracked: true,
        },
        None,
    )
    .unwrap();
    assert!(tracked.contains(FINAL_REPLY_OUTCOME), "{tracked}");
    assert!(
        !tracked.contains("work_outcome is yours to set"),
        "{tracked}"
    );

    let own =
        final_reply_guidance(&control, &Armed::NoReply(NoReplyCase::AnswersOwn), None).unwrap();
    assert!(
        own.contains("To answer @lead instead, run this line."),
        "{own}"
    );
    assert_eq!(rendered_tokens(&own), ["reply"]);
    assert!(
        own.contains(COMMAND_SENTENCES[0].1) && own.contains(COMMAND_SENTENCES[1].1),
        "{own}"
    );

    let held = crate::DeliveryAttemptId::new("attempt-held");
    let woken = final_reply_guidance(
        &control,
        &Armed::NoReply(NoReplyCase::AnswersOwn),
        Some(&held),
    )
    .unwrap();
    // What the final message does comes first, and the line, which goes to
    // the helper, is described right before it.
    assert!(
        woken.starts_with(
            "Namedrop commands: this answers your message. Delivery attempt-held from an earlier turn waited on it, so your final message is your answer to delivery attempt-held, and Namedrop sends it there: run no settle command and write no status line. If this does not answer delivery attempt-held yet, send a new request rather than a reply, and end your turn while you wait for its answer. If your turn ends while you wait on a helper, Namedrop sends nothing, and your final message in the turn that the helper's answer starts is the reply. If it ends while background work you started this turn runs, Namedrop holds your final message, and your final message in the turn that work's notice starts is the reply. Whenever a later turn shows a line to answer delivery attempt-held, answer with that line. Namedrop closes this answer without a reply when your turn ends. To reply to @lead as well, run this line: it goes only to @lead, and your final message still answers delivery attempt-held."
        ),
        "{woken}"
    );
    assert_eq!(rendered_tokens(&woken), ["reply"]);
    for (case, text, woken) in [
        (
            NoReplyCase::ReportToHuman,
            REPORT_TO_HUMAN_GUIDANCE,
            REPORT_TO_HUMAN_WOKEN,
        ),
        (
            NoReplyCase::ResultSet,
            RESULT_SET_GUIDANCE,
            RESULT_SET_GUIDANCE,
        ),
    ] {
        assert_eq!(
            final_reply_guidance(&control, &Armed::NoReply(case), None).unwrap(),
            text
        );
        assert_eq!(
            final_reply_guidance(&control, &Armed::NoReply(case), Some(&held)).unwrap(),
            format!("{woken} {}", woken_sentence(&held, false))
        );
    }
    // A terminal's result answers the held delivery, which another agent may
    // have asked: the text never sends that answer to the person. It shows
    // no line that replies, so it asks again only with a new request.
    let result = final_reply_guidance(
        &control,
        &Armed::NoReply(NoReplyCase::ReportToHuman),
        Some(&held),
    )
    .unwrap();
    assert!(!result.contains("the person"), "{result}");
    assert!(
        result.contains("yet, send a new request, and end your turn")
            && !result.contains("rather than a reply"),
        "{result}"
    );
    let relayed = Armed::NoReply(NoReplyCase::Relayed);
    assert_eq!(
        final_reply_guidance(&control, &relayed, None).unwrap(),
        format!("{RELAYED_GUIDANCE} {}", final_reply_waiting(THIS_DELIVERY))
    );
    let mut channel = control.clone();
    channel["reply_mode"] = json!("channel");
    let channel = final_reply_guidance(&channel, &relayed, None).unwrap();
    assert!(
        channel.starts_with(&format!(
            "{RELAYED_GUIDANCE} {}{RELAYED_CHANNEL}",
            final_reply_waiting(THIS_DELIVERY)
        )),
        "{channel}"
    );
    assert_eq!(rendered_tokens(&channel), ["reply"]);
    for guidance in [&claude, &tracked, &own, &channel] {
        assert!(guidance.starts_with("Namedrop commands: "), "{guidance}");
        assert!(!guidance.contains("operator"), "{guidance}");
    }
}

fn nudge_control(assignments: usize) -> Value {
    let mut operations = vec![
        json!({"token":"complete.no-reply","argv":["complete","--no-reply"],"input":{"attempt_id":"a"}}),
        json!({"token":"handoff.results","argv":["handoff","results"],"input":{"coordination_id":"c"}}),
    ];
    for assignment in 0..assignments {
        for suffix in ["", "-context"] {
            operations.push(json!({"token":"send","argv":["send"],"input":{
                "request_id":format!("continue-a-assignment-{assignment}{suffix}"),
                "source":format!("@worker{assignment} <specific continuation instruction>"),
                "author_kind":"agent_session","coordination_id":"c",
                "assignment_id":format!("assignment-{assignment}"),"expected_revision":1,
            }}));
        }
    }
    json!({"tool":{
        "executable":"/state/runtime/namedrop",
        "environment":{"HERDR_PLUGIN_STATE_DIR":"/state","HERDR_SOCKET_PATH":"/socket",
                       "HERDR_WORKSPACE_ID":"w1","HERDR_PANE_ID":"w1:p1"},
        "input_flag":"--input-json",
        "operations":operations,
    }})
}

#[test]
fn a_many_assignment_nudge_stays_in_room_and_says_what_it_left_out() {
    let control = nudge_control(40);
    let whole = guidance_of(&control).unwrap();
    assert!(whole.len() > 10_000, "the fixture needs to overflow");
    assert!(!whole.contains("did not fit"), "{whole}");

    let room = 5_000;
    let fitted = delivery_command_guidance(&control, room).unwrap();
    assert!(crate::persona::context_size(&fitted) <= room, "{fitted}");
    assert!(fitted.contains("more bound lines did not fit"), "{fitted}");
    assert!(fitted.contains("`delivery inbox`"), "{fitted}");
    assert!(fitted.contains("\ncomplete.no-reply: "), "{fitted}");
    assert!(fitted.contains("\nhandoff.results: "), "{fitted}");
    assert!(
        fitted.contains("\nsend: ") && fitted.contains("assignment-0"),
        "the plain lines should outlast the context variants: {fitted}"
    );
    assert!(!fitted.contains("-context"), "{fitted}");

    let tiny = delivery_command_guidance(&control, 1).unwrap();
    assert!(tiny.contains("\ncomplete.no-reply: "), "{tiny}");
}

fn left_open(count: usize) -> Vec<crate::final_reply::WayBack> {
    (0..count)
        .map(|index| crate::final_reply::WayBack {
            attempt_id: crate::DeliveryAttemptId::new(format!("attempt-{index}")),
            line: format!("reply: namedrop reply {index}"),
            answers: true,
            failure: None,
            waits_on: Vec::new(),
            finished: false,
        })
        .collect()
}

#[test]
fn deliveries_left_open_past_the_third_are_counted_with_the_line_that_prints_them() {
    let all = left_open_guidance(&left_open(3), || panic!("nothing is left to print"));
    assert_eq!(all.len(), 3, "{all:?}");
    assert!(all.iter().all(|text| text.contains("\nreply: ")), "{all:?}");

    let capped = left_open_guidance(&left_open(4), || Some("the inbox line".to_owned()));
    assert_eq!(capped[..3], all[..], "{capped:?}");
    assert_eq!(
        capped[3..],
        [
            "Namedrop: 1 more delivery from earlier turns is still open, with no line here. To print each one with the lines that settle it, run this line.\nthe inbox line"
        ]
    );

    let unlocated = left_open_guidance(&left_open(5), || None);
    assert_eq!(
        unlocated[3..],
        [
            "Namedrop: 2 more deliveries from earlier turns are still open, with no line here. To print each one with the lines that settle it, run `delivery inbox`."
        ]
    );
}

/// A delivery with no line of its own still has its failed settle reported:
/// the agent may believe that answer was sent.
#[test]
fn a_failed_settle_past_the_third_delivery_is_still_reported() {
    let mut left_open = left_open(6);
    for failed in [1, 4, 5] {
        left_open[failed].failure = Some("the reply was refused".to_owned());
    }
    let guidance = left_open_guidance(&left_open, || None);
    assert!(
        guidance[1].starts_with(
            "Namedrop: your final message could not be sent, because of this error: the reply was refused\n"
        ),
        "{guidance:?}"
    );
    assert_eq!(
        guidance[3..],
        [
            "Namedrop: 3 more deliveries from earlier turns are still open, with no line here. Namedrop could not send your final message, or close the delivery, for 2 of them. To print each one with the lines that settle it, run `delivery inbox`."
        ]
    );
}

fn draft_control(
    reply_mode: crate::DeliveryReplyMode,
    context_references: Vec<DeliveryAddress>,
) -> DeliveryControl {
    let tool = IntegrationToolInvocation::new(
        "/state/runtime/namedrop",
        BTreeMap::from([
            ("HERDR_PLUGIN_STATE_DIR".to_owned(), "/state".to_owned()),
            ("HERDR_SOCKET_PATH".to_owned(), "/socket".to_owned()),
            ("HERDR_WORKSPACE_ID".to_owned(), "w1".to_owned()),
            ("HERDR_PANE_ID".to_owned(), "w1:p1".to_owned()),
        ]),
    );
    DeliveryControl::new(
        DeliveryControlDraft {
            attempt_id: DeliveryAttemptId::new("attempt"),
            thread_id: ThreadId::new("thread"),
            message_id: MessageId::new("message"),
            sender: DeliveryAddress::new(PaneAddressId::new("sender"), "operator"),
            recipients: vec![DeliveryAddress::new(PaneAddressId::new("me"), "me")],
            context_references,
            attached_context: None,
            context_request: None,
            result_set: None,
            permitted_operations: DELIVERY_PERMITTED_OPERATIONS
                .iter()
                .map(|token| (*token).to_owned())
                .collect(),
            reply_mode,
            review_grants: Vec::new(),
        },
        tool,
    )
    .unwrap()
}

#[test]
fn every_context_reference_is_named_when_there_is_more_than_one() {
    let references = vec![
        DeliveryAddress::new(PaneAddressId::new("address-a"), "alpha"),
        DeliveryAddress::new(PaneAddressId::new("address-b"), "beta"),
    ];
    let details = pointer_details(
        &draft_control(crate::DeliveryReplyMode::AgentThread, references),
        false,
    );
    assert!(details.contains("@alpha address-a"), "{details}");
    assert!(details.contains("@beta address-b"), "{details}");
    assert!(details.contains("reference_address_id"), "{details}");
    let one = pointer_details(
        &draft_control(
            crate::DeliveryReplyMode::AgentThread,
            vec![DeliveryAddress::new(
                PaneAddressId::new("address-a"),
                "alpha",
            )],
        ),
        false,
    );
    assert!(!one.contains("context_references"), "{one}");
}

#[test]
fn an_armed_direct_message_or_channel_rule_never_asks_for_the_bound_reply() {
    for mode in [
        crate::DeliveryReplyMode::DirectMessage,
        crate::DeliveryReplyMode::Channel,
    ] {
        let control = draft_control(mode, Vec::new());
        let armed = pointer_details(&control, true);
        assert!(!armed.contains("bound reply"), "{armed}");
        assert!(
            armed.contains("address the person as 'you'")
                || armed.contains("Address the person as 'you'"),
            "{armed}"
        );
        assert!(pointer_details(&control, false).contains("bound reply"));
        assert!(trusted_delivery_instruction(&control).contains("bound reply"));
    }
}

/// What Namedrop writes for a Rex endpoint uses the neutral names: the
/// envelope's keys, the registration line and its Codex sentence, every
/// rendered line, and the unrendered-line sentence. A Herdr endpoint keeps
/// Herdr's, byte for byte.
#[test]
#[cfg_attr(windows, ignore = "its fixtures are Unix absolute paths")]
fn a_rex_endpoint_s_envelope_and_lines_use_the_neutral_names() {
    let state = Path::new("/state dir");
    let herdr = tool_environment(state, "/tmp/h.sock", "w1", "w1:p1");
    assert_eq!(
        herdr,
        BTreeMap::from([
            ("HERDR_PANE_ID".to_owned(), "w1:p1".to_owned()),
            ("HERDR_PLUGIN_STATE_DIR".to_owned(), "/state dir".to_owned()),
            ("HERDR_SOCKET_PATH".to_owned(), "/tmp/h.sock".to_owned()),
            ("HERDR_WORKSPACE_ID".to_owned(), "w1".to_owned()),
        ])
    );
    let rex = tool_environment(state, "rex:/tmp/r.sock", "s1", "b1");
    assert_eq!(
        rex,
        BTreeMap::from([
            ("NAMEDROP_ENDPOINT".to_owned(), "rex:/tmp/r.sock".to_owned()),
            ("NAMEDROP_PANE_ID".to_owned(), "b1".to_owned()),
            ("NAMEDROP_SPACE_ID".to_owned(), "s1".to_owned()),
            ("NAMEDROP_STATE_DIR".to_owned(), "/state dir".to_owned()),
        ])
    );

    let executable = Path::new("/bin/namedrop");
    let register = |endpoint, space, pane| {
        registration_command(
            state,
            endpoint,
            space,
            pane,
            executable,
            AgentRuntime::Codex,
            "n1",
        )
        .unwrap()
    };
    let input = shell_single_quote(
        &json!({
            "runtime": AgentRuntime::Codex,
            "protocol_version": INTEGRATION_PROTOCOL_VERSION,
            "nonce": "n1",
            "capabilities": complete_capability_profile(),
        })
        .to_string(),
    );
    assert_eq!(
        register("/tmp/h.sock", "w1", "w1:p1"),
        format!(
            "'/bin/namedrop' --plugin-state '/state dir' register --herdr-socket '/tmp/h.sock' --herdr-workspace 'w1' --herdr-pane 'w1:p1' --input-json {input}"
        )
    );
    assert_eq!(
        register("rex:/tmp/r.sock", "s1", "b1"),
        format!(
            "'/bin/namedrop' --plugin-state '/state dir' register --endpoint 'rex:/tmp/r.sock' --space 's1' --pane 'b1' --input-json {input}"
        )
    );
    let sentence = |endpoint| {
        registration_prompt(
            state,
            endpoint,
            "s1",
            "b1",
            executable,
            AgentRuntime::Codex,
            "n1",
        )
        .unwrap()
    };
    assert!(
        sentence("/tmp/h.sock").contains(" This command writes to HERDR_PLUGIN_STATE_DIR outside")
    );
    assert!(
        sentence("rex:/tmp/r.sock").contains(" This command writes to NAMEDROP_STATE_DIR outside")
    );

    let control = |environment: &BTreeMap<String, String>| {
        json!({"tool":{
            "executable":"/bin/namedrop","environment":environment,"input_flag":"--input-json",
            "operations":[
                {"token":"reply","argv":["reply"],"input":{}},
                {"token":"reminder.set","argv":["reminder","set"],"input":{}}
            ]
        }})
    };
    let herdr_guidance = guidance_of(&control(&herdr)).unwrap();
    assert!(herdr_guidance.contains(
        "its argv, `--herdr-socket`, `--herdr-workspace`, `--herdr-pane`, then the input flag"
    ));
    assert!(herdr_guidance.contains(
        "reply: '/bin/namedrop' --plugin-state '/state dir' reply --herdr-socket '/tmp/h.sock' --herdr-workspace 'w1' --herdr-pane 'w1:p1' --input-json '{}'"
    ));
    let rex_guidance = guidance_of(&control(&rex)).unwrap();
    assert!(
        rex_guidance.contains("its argv, `--endpoint`, `--space`, `--pane`, then the input flag"),
        "{rex_guidance}"
    );
    assert!(
        rex_guidance.contains(
            "reply: '/bin/namedrop' --plugin-state '/state dir' reply --endpoint 'rex:/tmp/r.sock' --space 's1' --pane 'b1' --input-json '{}'"
        ),
        "{rex_guidance}"
    );
    assert!(!rex_guidance.contains("herdr"), "{rex_guidance}");
}
