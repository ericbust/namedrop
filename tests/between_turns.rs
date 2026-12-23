//! Mail for an agent session whose prompt box the person may be typing in, and
//! for a Claude Code session that finished its turn while its background
//! agents run on. Herdr reads that screen as working; the session's own turn
//! edges say a prompt typed now starts its next turn.
#![cfg(feature = "test-support")]
#[path = "support/binary.rs"]
mod binary;
#[path = "support/cleanup.rs"]
mod cleanup;
#[path = "support/codex_app_server.rs"]
mod codex_app_server;

use namedrop::{
    ActorKind, AgentRuntime, AgentSessionId, Clock, DeliveryId, DrainReport, HealthSeverity,
    IdGenerator, LifecycleRuntime, MessageDraft, MessageId, MessageRecipientDraft,
    MutationAttribution, PaneAddressDraft, PaneAddressId, PaneBindingId, PaneRoleId,
    StateNamespace, StateStore, ThreadId, complete_capability_profile, diagnose_collaboration,
    drain_mailboxes, execute_integration_operation, issue_registration_challenge,
    mux::{
        AgentState, Depth, Effect, InputOutcome, Key, MuxError, Recipient as KeysFor, Style, Wrap,
        fake::{
            CHECKOUT_LISTINGS, FakeMux, Listing, Op, ScopeKind, ScreenShape, SentInput,
            StrictSpace, Takes, runs,
        },
    },
    recheck_drafts,
    turn_phase::{TurnEdge, record, record_restored, record_transcript},
};
use serde_json::json;
use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(1);

/// The end of Claude Code 2.1.322's screen, as Herdr renders it, after its
/// turn ended with one background agent still running.
const EMPTY_BOX: &str = include_str!("fixtures/between-turns/claude-2.1.322-waiting-empty.ansi");
/// A screen of the same session with a draft the person has not sent.
const DRAFT_BOX: &str = include_str!("fixtures/between-turns/claude-2.1.322-waiting-draft.ansi");
/// Claude Code with the person in shell mode, which they enter by typing `!`.
const SHELL_MODE: &str = include_str!("fixtures/between-turns/claude-2.1.322-idle-shell-mode.ansi");
/// Claude Code with its model picker open: no prompt box on screen.
const MODEL_PICKER: &str =
    include_str!("fixtures/between-turns/claude-2.1.322-idle-model-picker.ansi");
/// The end of Codex 0.167.0's screen, idle, with its box empty and with a draft.
const CODEX_EMPTY: &str = include_str!("fixtures/between-turns/codex-0.167.0-idle-empty.ansi");
const CODEX_DRAFT: &str = include_str!("fixtures/between-turns/codex-0.167.0-idle-draft.ansi");

const SESSION: &str = "session-1";
const QUEUED_AT_MS: u64 = 1_000;

/// @recipient's pane, `pane-recipient` in `workspace-1`, which holds `/repo`.
/// Herdr lists `workspace-1` with no checkout stamp. The space answers
/// `workspace list`, `worktree list`, and `pane list --workspace`, and reads
/// the screen only as `pane read --source recent --format ansi`, with any
/// line count. It takes `agent prompt` and `agent send-keys` to
/// `pane-recipient` whatever the agent's status, and any `pane
/// report-metadata`. The observer keeps what each input carried, as the old
/// fake did, and redraws the screen after a batch of ctrl+u.
struct Recipient {
    space: StrictSpace,
    prompts: Arc<Mutex<Vec<String>>>,
    /// The keys each `send-keys` call pressed in the pane.
    keys: Arc<Mutex<Vec<Vec<String>>>>,
    /// Whether the delete key empties the box, as it does in Claude Code
    /// 2.1.322.
    delete_empties: Arc<AtomicBool>,
    /// The screens the next batches of the delete key leave, first first.
    /// Once they are used up, `delete_empties` decides.
    after_delete: Arc<Mutex<VecDeque<String>>>,
    /// How long a prompt that reached the pane takes to be confirmed.
    confirm_ms: Arc<AtomicU64>,
}

/// Herdr's word for a key, as `agent send-keys` takes it.
fn key_word(key: Key) -> &'static str {
    match key {
        Key::Enter => "enter",
        Key::Escape => "esc",
        Key::CtrlC => "ctrl+c",
        Key::CtrlU => "ctrl+u",
        Key::Up => "up",
        Key::Down => "down",
    }
}

impl Recipient {
    fn new(endpoint: &str, host: AgentRuntime, status: &str) -> Self {
        let world = FakeMux::world()
            .endpoint(endpoint)
            .space("workspace-1")
            .checkout("/repo")
            .unstamped()
            .pane("pane-recipient")
            .terminal("terminal-recipient")
            .tab("tab-1");
        let world = match host {
            AgentRuntime::ClaudeCode => world.claude().screen(EMPTY_BOX),
            AgentRuntime::Codex => world.codex().screen(CODEX_EMPTY),
            AgentRuntime::Antigravity => world.antigravity(),
        };
        let mux = world
            .session(SESSION)
            .state(AgentState::parse(status))
            .screen_shape(ScreenShape {
                wrap: Wrap::AsDrawn,
                style: Style::Ansi,
                lines: None,
            })
            .build();
        mux.answer("pane-recipient", InputOutcome::Delivered);
        let recipient = Self {
            space: StrictSpace::new(
                mux,
                &listings(),
                Takes::nothing()
                    .input(|attempt| {
                        attempt.pane.as_str() == "pane-recipient"
                            && matches!(
                                attempt.input,
                                SentInput::Prompt(_)
                                    | SentInput::Keys {
                                        recipient: KeysFor::Agent,
                                        ..
                                    }
                            )
                    })
                    .effect(|effect| {
                        matches!(effect, Effect::Identify { .. } | Effect::Badges { .. })
                    }),
            ),
            prompts: Arc::default(),
            keys: Arc::default(),
            delete_empties: Arc::new(AtomicBool::new(true)),
            after_delete: Arc::default(),
            confirm_ms: Arc::default(),
        };
        let (prompts, keys, delete_empties, after_delete, confirm_ms) = (
            Arc::clone(&recipient.prompts),
            Arc::clone(&recipient.keys),
            Arc::clone(&recipient.delete_empties),
            Arc::clone(&recipient.after_delete),
            Arc::clone(&recipient.confirm_ms),
        );
        recipient
            .space
            .on_input(move |mux, attempt| match &attempt.input {
                SentInput::Prompt(prompt) => {
                    prompts.lock().unwrap().push(prompt.clone());
                    std::thread::sleep(Duration::from_millis(confirm_ms.load(Ordering::Relaxed)));
                }
                SentInput::Keys { keys: pressed, .. } => {
                    keys.lock().unwrap().push(
                        pressed
                            .iter()
                            .map(|key| key_word(*key).to_owned())
                            .collect(),
                    );
                    if attempt.outcome == InputOutcome::Delivered
                        && pressed.iter().all(|key| *key == Key::CtrlU)
                    {
                        if let Some(next) = after_delete.lock().unwrap().pop_front() {
                            mux.set_screen("pane-recipient", Some(&next));
                        } else if delete_empties.load(Ordering::Relaxed) {
                            mux.set_screen("pane-recipient", Some(EMPTY_BOX));
                        }
                    }
                }
                SentInput::Line(_) => {}
            });
        recipient
    }

    /// How many times the code read the pane's screen.
    fn screen_reads(&self) -> usize {
        self.space.screen_reads("pane-recipient")
    }

    /// How many `pane list --workspace` the code ran.
    fn pane_lists(&self) -> usize {
        self.space
            .reads()
            .iter()
            .filter(|read| runs(read, Listing::PanesOf))
            .count()
    }
}

/// `workspace list`, `worktree list --cwd /repo`, `worktree list
/// --workspace workspace-1`, and `pane list --workspace workspace-1`: every
/// listing but `pane list` and `workspace get`.
fn listings() -> Vec<(ScopeKind, Depth)> {
    let mut listings = CHECKOUT_LISTINGS.to_vec();
    listings.push((ScopeKind::Space, Depth::Panes));
    listings
}

#[derive(Default)]
struct TestClock(AtomicU64);

impl Clock for TestClock {
    fn now_unix_ms(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    fn wait_ms(&self, _: u64) {}
}

struct SequenceIds(AtomicU64);

impl IdGenerator for SequenceIds {
    fn next_id(&self, kind: &str) -> String {
        format!("{kind}-{}", self.0.fetch_add(1, Ordering::Relaxed))
    }
}

struct Fixture {
    /// The runtime's `session_socket_id`: Herdr's socket, or a `rex:` endpoint.
    endpoint: &'static str,
    root: PathBuf,
    home: PathBuf,
    herdr: Recipient,
    clock: TestClock,
    ids: SequenceIds,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        cleanup::remove_fixture(&self.root).unwrap();
    }
}

fn address(id: &str, alias: &str) -> PaneAddressDraft {
    PaneAddressDraft {
        id: PaneAddressId::new(id),
        role_id: PaneRoleId::new(format!("role-{id}")),
        role_name: alias.to_owned(),
        role_description: format!("{alias} test role"),
        alias: alias.to_owned(),
    }
}

impl Fixture {
    /// @recipient, a `host` agent Herdr reads as `status`, with one message
    /// from the person queued for it.
    fn new(host: AgentRuntime, status: &str) -> Self {
        Self::on("socket-a", host, status)
    }

    /// `new` on the multiplexer `endpoint` names.
    fn on(endpoint: &'static str, host: AgentRuntime, status: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "namedrop-between-turns-{}-{}",
            std::process::id(),
            NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("home")).unwrap();
        let fixture = Self {
            endpoint,
            herdr: Recipient::new(endpoint, host, status),
            clock: TestClock::default(),
            ids: SequenceIds(AtomicU64::new(1)),
            home: root.join("home"),
            root,
        };
        let namespace = StateNamespace::for_space(endpoint, "workspace-1");
        let attribution = MutationAttribution::new(ActorKind::Plugin, "test", 10);
        let author = address("address-author", "author");
        let recipient = address("address-recipient", "recipient");
        let thread_id = ThreadId::new("thread-1");
        StateStore::open(fixture.state())
            .unwrap()
            .transaction(|transaction| {
                transaction.activate_worktree(&namespace, &attribution)?;
                transaction.create_pane_address(&namespace, &author, &attribution)?;
                transaction.create_pane_address(&namespace, &recipient, &attribution)?;
                transaction.bind_pane(
                    &namespace,
                    &PaneBindingId::new("binding-recipient"),
                    &recipient.id,
                    "pane-recipient",
                    &attribution,
                )?;
                transaction.observe_agent_session(
                    &namespace,
                    "observation-recipient",
                    &recipient.id,
                    &AgentSessionId::new(SESSION),
                    status,
                    &attribution,
                )?;
                transaction.create_thread(&namespace, &thread_id, "Test thread", &attribution)?;
                transaction.complete_reconciliation(&namespace)?;
                Ok(())
            })
            .unwrap();
        let challenge =
            issue_registration_challenge(&recipient.id, host, &fixture.runtime()).unwrap();
        execute_integration_operation(
            "register",
            json!({"runtime": host, "protocol_version": "collab/v1", "nonce": challenge.nonce,
                   "capabilities": complete_capability_profile()}),
            &fixture.runtime(),
        )
        .unwrap();
        StateStore::open(fixture.state())
            .unwrap()
            .transaction(|transaction| {
                transaction.append_message(
                    &namespace,
                    &MessageDraft {
                        thread_id,
                        message_id: MessageId::new("message-1"),
                        in_reply_to: None,
                        author_address_id: author.id,
                        author_kind: ActorKind::Human,
                        author_alias_snapshot: "author".to_owned(),
                        author_agent_session_snapshot: None,
                        request_id: "request-1".to_owned(),
                        authored_source: "@recipient Are the tests green?".to_owned(),
                        body: "Are the tests green?".to_owned(),
                        grammar_version: "mention/v1".to_owned(),
                        recipients: vec![MessageRecipientDraft {
                            address_id: recipient.id,
                            alias_snapshot: "recipient".to_owned(),
                            agent_session_snapshot: Some(AgentSessionId::new(SESSION)),
                            delivery_id: DeliveryId::new("delivery-1"),
                        }],
                        context_references: Vec::new(),
                    },
                    &MutationAttribution::new(ActorKind::Human, "test", QUEUED_AT_MS),
                )
            })
            .unwrap();
        fixture.clock.0.store(QUEUED_AT_MS, Ordering::Relaxed);
        fixture
    }

    fn state(&self) -> &Path {
        &self.root
    }

    fn runtime(&self) -> LifecycleRuntime<'_, FakeMux, TestClock, SequenceIds> {
        LifecycleRuntime {
            state_directory: self.state(),
            home_directory: Some(&self.home),
            agent_config: namedrop::AgentConfigDirectories::default(),
            cwd: Path::new("/repo"),
            workspace_id: None,
            current_pane_id: Some("pane-recipient"),
            session_socket_id: self.endpoint,
            mux: &self.herdr.space,
            clock: &self.clock,
            ids: &self.ids,
        }
    }

    fn edge(&self, edge: TurnEdge, at_ms: u64) {
        record(self.state(), self.endpoint, SESSION, edge, at_ms);
    }

    fn screen(&self, screen: Option<&str>) {
        self.herdr.space.set_screen("pane-recipient", screen);
    }

    /// The bodies one drain typed into the pane.
    fn drain(&self) -> Vec<String> {
        self.drain_report().1
    }

    /// One drain's report, and the bodies it typed into the pane.
    fn drain_report(&self) -> (DrainReport, Vec<String>) {
        let report = drain_mailboxes(&self.runtime()).unwrap();
        (report, self.typed())
    }

    /// The mailbox worker's recheck of the boxes `held` names, and the bodies
    /// it typed into the pane.
    fn recheck(&self, held: &DrainReport) -> (DrainReport, Vec<String>) {
        let report = recheck_drafts(
            &LifecycleRuntime {
                workspace_id: Some("workspace-1"),
                ..self.runtime()
            },
            held.draft_held.clone(),
        )
        .unwrap();
        (report, self.typed())
    }

    fn typed(&self) -> Vec<String> {
        std::mem::take(&mut *self.herdr.prompts.lock().unwrap())
    }

    fn set_status(&self, status: &str) {
        self.herdr
            .space
            .set_state("pane-recipient", AgentState::parse(status));
    }

    fn long_wait(&self) -> Option<namedrop::HealthIssue> {
        self.clock.0.store(QUEUED_AT_MS + 61_000, Ordering::Relaxed);
        diagnose_collaboration(&self.runtime())
            .issues
            .into_iter()
            .find(|issue| issue.code == "ND-DELIVERY-005")
    }
}

#[test]
fn a_claude_session_that_ended_its_turn_takes_mail_while_its_background_agents_run() {
    let fixture = Fixture::new(AgentRuntime::ClaudeCode, "working");
    fixture.edge(TurnEdge::Prompt, 2_000);
    fixture.edge(TurnEdge::Stop, 3_000);
    let typed = fixture.drain();
    assert_eq!(typed.len(), 1, "{typed:?}");
    assert!(typed[0].contains("Are the tests green?"), "{typed:?}");
}

#[test]
fn a_turn_still_running_gets_nothing_until_it_ends() {
    let fixture = Fixture::new(AgentRuntime::ClaudeCode, "working");
    fixture.edge(TurnEdge::Stop, 2_000);
    // A task notice, the person, or an earlier delivery started a turn.
    fixture.edge(TurnEdge::Prompt, 3_000);
    assert_eq!(fixture.drain(), Vec::<String>::new());
    // A session whose hooks never recorded an edge is read as Herdr reads it.
    let unrecorded = Fixture::new(AgentRuntime::ClaudeCode, "working");
    assert_eq!(unrecorded.drain(), Vec::<String>::new());
    assert_eq!(unrecorded.herdr.screen_reads(), 0);
    // The same turn's Stop takes the mail.
    fixture.edge(TurnEdge::Stop, 4_000);
    assert_eq!(fixture.drain().len(), 1);
}

#[test]
fn a_session_waiting_on_a_question_gets_nothing_even_after_its_stop() {
    for status in ["blocked", "unknown"] {
        let fixture = Fixture::new(AgentRuntime::ClaudeCode, status);
        fixture.edge(TurnEdge::Stop, 2_000);
        assert_eq!(fixture.drain(), Vec::<String>::new(), "{status}");
    }
}

#[test]
fn a_draft_or_an_unreadable_prompt_box_keeps_the_mail_queued() {
    let fixture = Fixture::new(AgentRuntime::ClaudeCode, "working");
    fixture.edge(TurnEdge::Stop, 2_000);
    for screen in [Some(DRAFT_BOX), Some("no prompt box drawn here\n"), None] {
        fixture.screen(screen);
        assert_eq!(fixture.drain(), Vec::<String>::new(), "{screen:?}");
    }
    fixture.screen(Some(EMPTY_BOX));
    assert_eq!(fixture.drain().len(), 1);
}

#[test]
fn codex_mail_still_waits_for_herdr_to_read_the_session_idle() {
    let fixture = Fixture::new(AgentRuntime::Codex, "working");
    fixture.edge(TurnEdge::Stop, 2_000);
    assert_eq!(fixture.drain(), Vec::<String>::new());
    assert_eq!(fixture.herdr.screen_reads(), 0);
    fixture.set_status("idle");
    assert_eq!(fixture.drain().len(), 1);
}

#[test]
fn doctor_says_why_mail_has_waited_over_a_minute() {
    let fixture = Fixture::new(AgentRuntime::ClaudeCode, "working");
    fixture
        .clock
        .0
        .store(QUEUED_AT_MS + 59_000, Ordering::Relaxed);
    assert!(
        diagnose_collaboration(&fixture.runtime())
            .issues
            .iter()
            .all(|issue| issue.code != "ND-DELIVERY-005")
    );

    let running = fixture.long_wait().expect("a turn that runs on is shown");
    assert_eq!(
        running.summary,
        "A message to @recipient has waited 1 minute."
    );
    assert_eq!(running.severity, HealthSeverity::Info);
    assert!(running.explanation.contains("working"), "{running:?}");
    assert_eq!(running.diagnostic["held_by"], "status");
    assert_eq!(running.diagnostic["delivery_id"], "delivery-1");

    fixture.edge(TurnEdge::Stop, 2_000);
    fixture.screen(Some(DRAFT_BOX));
    let draft = fixture.long_wait().expect("a draft in the way is shown");
    assert_eq!(draft.severity, HealthSeverity::Notice);
    assert!(draft.explanation.contains("draft"), "{draft:?}");
    assert_eq!(draft.diagnostic["held_by"], "draft");
    assert_eq!(draft.diagnostic["agent_status"], "working");

    fixture.screen(Some(EMPTY_BOX));
    assert_eq!(fixture.long_wait(), None);

    fixture.set_status("idle");
    fixture.screen(Some(DRAFT_BOX));
    let idle_draft = fixture
        .long_wait()
        .expect("a draft in an idle box is shown");
    assert_eq!(idle_draft.diagnostic["held_by"], "draft");
    assert_eq!(idle_draft.diagnostic["agent_status"], "idle");
    fixture.screen(Some(MODEL_PICKER));
    assert_eq!(fixture.long_wait(), None);
}

#[test]
fn an_idle_claude_session_with_a_draft_gets_nothing_typed_into_it() {
    let fixture = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    for screen in [DRAFT_BOX, SHELL_MODE] {
        fixture.screen(Some(screen));
        let (report, typed) = fixture.drain_report();
        assert_eq!(typed, Vec::<String>::new(), "{screen}");
        assert_eq!(report.draft_held.len(), 1, "{report:?}");
        assert_eq!(report.draft_held[0].pane_id, "pane-recipient");
    }
    let done = Fixture::new(AgentRuntime::ClaudeCode, "done");
    done.screen(Some(DRAFT_BOX));
    assert_eq!(done.drain(), Vec::<String>::new());
}

#[test]
fn an_idle_claude_session_whose_draft_fills_the_pane_gets_nothing_typed_into_it() {
    // An 80-line draft, as Claude Code 2.1.322 draws it, in a pane too short
    // for the box: the screen starts inside the box, below its `❯` line.
    let tall = include_str!("fixtures/between-turns/claude-2.1.322-tall-draft.ansi");
    let below_the_top: String = tall
        .lines()
        .skip_while(|line| !line.starts_with('\u{276f}'))
        .skip(1)
        .collect::<Vec<_>>()
        .join("\n");
    for screen in [tall.to_owned(), below_the_top] {
        let fixture = Fixture::new(AgentRuntime::ClaudeCode, "idle");
        fixture.screen(Some(&screen));
        let (report, typed) = fixture.drain_report();
        assert_eq!(typed, Vec::<String>::new(), "{screen}");
        assert_eq!(report.draft_held.len(), 1, "{report:?}");
    }
}

#[test]
fn an_idle_claude_session_with_an_empty_box_takes_the_mail() {
    // The box as Claude Code leaves it after a turn: the suggested next
    // prompt drawn faint, with the cursor on its first letter.
    let suggested = EMPTY_BOX.replace(
        "\u{276f}\u{a0}\u{1b}[0m\u{1b}[7m \u{1b}[0m",
        "\u{276f}\u{a0}\u{1b}[0m\u{1b}[7mr\u{1b}[0m\u{1b}[2mun the tests\u{1b}[0m",
    );
    assert_ne!(suggested, EMPTY_BOX);
    for screen in [EMPTY_BOX.to_owned(), suggested] {
        let fixture = Fixture::new(AgentRuntime::ClaudeCode, "idle");
        fixture.screen(Some(&screen));
        let (report, typed) = fixture.drain_report();
        assert_eq!(typed.len(), 1, "{screen}");
        assert!(typed[0].contains("Are the tests green?"), "{typed:?}");
        assert!(report.draft_held.is_empty(), "{report:?}");
    }
}

#[test]
fn an_idle_claude_session_whose_box_namedrop_does_not_recognize_still_takes_the_mail() {
    // Herdr's idle is the proof, as before Namedrop read the box, so a screen
    // it can't read never strands the mail.
    for screen in [Some(MODEL_PICKER), Some("no prompt box drawn here\n"), None] {
        let fixture = Fixture::new(AgentRuntime::ClaudeCode, "idle");
        fixture.screen(screen);
        let (report, typed) = fixture.drain_report();
        assert_eq!(typed.len(), 1, "{screen:?}");
        assert!(report.draft_held.is_empty(), "{report:?}");
    }
}

#[test]
fn an_idle_codex_session_with_a_draft_gets_nothing_typed_into_it() {
    let fixture = Fixture::new(AgentRuntime::Codex, "idle");
    fixture.screen(Some(CODEX_DRAFT));
    let (held, typed) = fixture.drain_report();
    assert_eq!(typed, Vec::<String>::new());
    assert_eq!(held.draft_held.len(), 1, "{held:?}");
    fixture.screen(Some(CODEX_EMPTY));
    let (_, typed) = fixture.recheck(&held);
    assert_eq!(typed.len(), 1, "{typed:?}");
}

#[test]
fn draft_held_mail_goes_in_once_the_box_empties_with_no_stop_or_status_event() {
    for (status, edges) in [("idle", false), ("working", true)] {
        let fixture = Fixture::new(AgentRuntime::ClaudeCode, status);
        if edges {
            fixture.edge(TurnEdge::Prompt, 2_000);
            fixture.edge(TurnEdge::Stop, 3_000);
        }
        fixture.screen(Some(DRAFT_BOX));
        let (mut held, typed) = fixture.drain_report();
        assert_eq!(typed, Vec::<String>::new(), "{status}");
        assert_eq!(held.draft_held.len(), 1, "{status}: {held:?}");

        // While the draft stays, a recheck reads the box and nothing else.
        for _ in 0..3 {
            let (reads, lists) = (fixture.herdr.screen_reads(), fixture.herdr.pane_lists());
            let typed;
            (held, typed) = fixture.recheck(&held);
            assert_eq!(typed, Vec::<String>::new(), "{status}");
            assert_eq!(held.draft_held.len(), 1, "{status}: {held:?}");
            assert_eq!(fixture.herdr.screen_reads(), reads + 1);
            assert_eq!(fixture.herdr.pane_lists(), lists);
        }

        // The person clears the draft; Herdr's status does not change.
        fixture.screen(Some(EMPTY_BOX));
        let (delivered, typed) = fixture.recheck(&held);
        assert_eq!(typed.len(), 1, "{status}: {typed:?}");
        assert!(typed[0].contains("Are the tests green?"), "{typed:?}");
        assert!(delivered.draft_held.is_empty(), "{status}: {delivered:?}");
    }
}

/// The text of `DRAFT_BOX`'s box.
const DRAFT_TEXT: &str = "draft for scenario c, keep me";

impl Fixture {
    /// Namedrop's hook sent `prompt` as a message and blocked it at `at_ms`,
    /// and Claude Code put it back into the box.
    fn sent_mention(&self, at_ms: u64, prompt: &str) {
        self.edge(TurnEdge::Prompt, at_ms);
        self.edge(TurnEdge::Blocked, at_ms);
        record_restored(self.state(), self.endpoint, SESSION, at_ms, prompt);
    }

    /// The keys each call pressed in the pane since the last call.
    fn keys(&self) -> Vec<Vec<String>> {
        std::mem::take(&mut *self.herdr.keys.lock().unwrap())
    }
}

/// The batches of the key that deletes a row of Claude Code's prompt box,
/// each with as many presses as `rows` says.
fn delete_batches(rows: &[usize]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|rows| vec!["ctrl+u".to_owned(); *rows])
        .collect()
}

fn no_keys() -> Vec<Vec<String>> {
    Vec::new()
}

/// `DRAFT_BOX` with `text` in its box. A line of `text` after the first is a
/// further row of the box, as Claude Code 2.1.322 draws it.
fn box_holding(text: &str) -> String {
    let drawn = DRAFT_BOX.replace(DRAFT_TEXT, &text.replace('\n', "\n  "));
    assert_ne!(drawn, DRAFT_BOX);
    drawn
}

/// Claude Code 2.1.322 puts a prompt a hook blocked back into the prompt box,
/// so a mention the person sent from the pane stays there. Namedrop deletes it
/// with the key that deletes a row of the box, then types the answer into the
/// empty box.
#[test]
fn a_box_holding_only_the_mention_namedrop_sent_is_cleared_and_takes_the_mail() {
    for (status, edges) in [("idle", false), ("working", true)] {
        let fixture = Fixture::new(AgentRuntime::ClaudeCode, status);
        if edges {
            fixture.edge(TurnEdge::Prompt, 2_000);
            fixture.edge(TurnEdge::Stop, 3_000);
        }
        // Claude Code wraps and indents the text it puts back.
        fixture.sent_mention(4_000, "draft for  scenario c,\nkeep me");
        fixture.screen(Some(DRAFT_BOX));
        let (report, typed) = fixture.drain_report();
        assert_eq!(fixture.keys(), delete_batches(&[1]), "{status}");
        assert_eq!(typed.len(), 1, "{status}: {typed:?}");
        assert!(typed[0].contains("Are the tests green?"), "{typed:?}");
        assert!(report.draft_held.is_empty(), "{status}: {report:?}");
    }
}

/// One press deletes a row of the box or joins a line to the one above. A
/// batch has as many presses as the box has rows, so no key is pressed in a
/// box the batch already emptied, and the box is read before each batch.
#[test]
fn a_mention_of_several_lines_is_deleted_in_batches_no_longer_than_the_box() {
    let fixture = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    fixture.sent_mention(4_000, "@lead one\ntwo\nthree");
    fixture.screen(Some(&box_holding("@lead one\ntwo\nthree")));
    // Three presses delete `three`, join its line, and delete `two`. Its
    // emptied row is still in the box.
    *fixture.herdr.after_delete.lock().unwrap() = [box_holding("@lead one\n")].into();
    let (report, typed) = fixture.drain_report();
    assert_eq!(fixture.keys(), delete_batches(&[3, 2]));
    assert_eq!(typed.len(), 1, "{typed:?}");
    assert!(report.draft_held.is_empty(), "{report:?}");
}

/// Anything else in the box is the person's, and no key is pressed: text they
/// added to the mention, took from it, or typed in its place, and whatever
/// the box holds once a later prompt took the mention with it.
#[test]
fn a_box_that_holds_more_or_other_than_the_sent_mention_is_a_draft() {
    for sent in [
        // The person typed after the mention.
        "draft for scenario c",
        // The person typed in front of it.
        "keep me",
        // The person deleted the name in front, to send the rest elsewhere.
        "@lead draft for scenario c, keep me",
        "another mention, keep me",
        "",
    ] {
        let fixture = Fixture::new(AgentRuntime::ClaudeCode, "idle");
        fixture.sent_mention(4_000, sent);
        fixture.screen(Some(DRAFT_BOX));
        let (report, typed) = fixture.drain_report();
        assert_eq!((fixture.keys(), typed), (no_keys(), Vec::new()), "{sent:?}");
        assert_eq!(report.draft_held.len(), 1, "{sent:?}: {report:?}");
    }

    // The person sent a prompt after the mention, then typed the same words.
    let later = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    later.sent_mention(4_000, DRAFT_TEXT);
    later.edge(TurnEdge::Prompt, 5_000);
    later.edge(TurnEdge::Stop, 6_000);
    later.screen(Some(DRAFT_BOX));
    assert_eq!((later.drain(), later.keys()), (Vec::new(), no_keys()));

    // Codex puts no prompt back, so nothing is deleted from its box.
    let codex = Fixture::new(AgentRuntime::Codex, "idle");
    codex.sent_mention(4_000, "my unsent draft");
    codex.screen(Some(CODEX_DRAFT));
    assert_eq!((codex.drain(), codex.keys()), (Vec::new(), no_keys()));
}

/// A mention too tall for the box shows only its last rows, whether Claude
/// Code scrolled the box or the pane cut its top off. Namedrop cannot see
/// that the rest is the mention, so it deletes nothing and the mail waits.
#[test]
fn a_mention_taller_than_the_box_shows_is_left_alone() {
    let tall = include_str!("fixtures/between-turns/claude-2.1.322-tall-draft.ansi");
    let below_the_top: String = tall
        .lines()
        .skip_while(|line| !line.starts_with('\u{276f}'))
        .skip(1)
        .collect::<Vec<_>>()
        .join("\n");
    let mention: String = (1..=80).map(|line| format!("tall line {line}\n")).collect();
    for screen in [tall.to_owned(), below_the_top] {
        let fixture = Fixture::new(AgentRuntime::ClaudeCode, "idle");
        fixture.sent_mention(4_000, &mention);
        fixture.screen(Some(&screen));
        let (report, typed) = fixture.drain_report();
        assert_eq!((fixture.keys(), typed), (no_keys(), Vec::new()));
        assert_eq!(report.draft_held.len(), 1, "{report:?}");
    }
}

/// The kept mention is good for the one time Claude Code put it back. Once
/// the box was seen empty, or a turn no hook saw start has ended, as after a
/// `!` shell command, the same words in the box are a draft the person typed.
#[test]
fn the_same_words_typed_again_after_the_box_emptied_are_a_draft() {
    // Doctor reads the box while it is empty, well after the block.
    let emptied = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    emptied.sent_mention(4_000, DRAFT_TEXT);
    emptied.screen(Some(EMPTY_BOX));
    assert_eq!(emptied.long_wait(), None);
    emptied.screen(Some(DRAFT_BOX));
    let (report, typed) = emptied.drain_report();
    assert_eq!((emptied.keys(), typed), (no_keys(), Vec::new()));
    assert_eq!(report.draft_held.len(), 1, "{report:?}");

    // A Stop arrives with no turn known to run.
    let unseen_turn = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    unseen_turn.sent_mention(4_000, DRAFT_TEXT);
    unseen_turn.edge(TurnEdge::Stop, 5_000);
    unseen_turn.screen(Some(DRAFT_BOX));
    assert_eq!(
        (unseen_turn.drain(), unseen_turn.keys()),
        (Vec::new(), no_keys())
    );

    // The mention was sent while a turn ran. That turn's Stop leaves the
    // mention in the box, so it is still deleted.
    let mid_turn = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    mid_turn.edge(TurnEdge::Prompt, 2_000);
    mid_turn.sent_mention(4_000, DRAFT_TEXT);
    mid_turn.edge(TurnEdge::Stop, 5_000);
    mid_turn.screen(Some(DRAFT_BOX));
    assert_eq!(mid_turn.drain().len(), 1);
    assert_eq!(mid_turn.keys(), delete_batches(&[1]));

    // Deleted once, the mention is forgotten: the same words are a draft.
    mid_turn.screen(Some(DRAFT_BOX));
    assert_eq!(mid_turn.long_wait(), None);
    assert_eq!(mid_turn.keys(), no_keys());
    assert_eq!(
        namedrop::turn_phase::restored(mid_turn.state(), "socket-a", SESSION),
        None
    );
}

/// A draft held the mail, and the person then sent it as a mention. The
/// recheck finds the same words in the box, now put back by Claude Code.
#[test]
fn held_mail_goes_in_once_the_draft_was_sent_as_a_mention() {
    let fixture = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    fixture.screen(Some(DRAFT_BOX));
    let (held, typed) = fixture.drain_report();
    assert_eq!((fixture.keys(), typed), (no_keys(), Vec::new()));
    assert_eq!(held.draft_held.len(), 1, "{held:?}");
    fixture.sent_mention(4_000, DRAFT_TEXT);
    let (delivered, typed) = fixture.recheck(&held);
    assert_eq!(fixture.keys(), delete_batches(&[1]));
    assert_eq!(typed.len(), 1, "{typed:?}");
    assert!(delivered.draft_held.is_empty(), "{delivered:?}");
}

/// The person starts typing while the mention is being deleted. Their text is
/// not part of the mention, so no further key is pressed and the mail waits
/// behind what is now their draft.
#[test]
fn text_the_person_types_while_the_mention_is_deleted_stops_the_keys() {
    for theirs in [
        // Behind what is left of the mention.
        "@lead one and my new words",
        // In place of it.
        "my new words",
        // The keys left more than they found.
        "@lead one\ntwo\nthree and my new words",
    ] {
        let fixture = Fixture::new(AgentRuntime::ClaudeCode, "idle");
        fixture.sent_mention(4_000, "@lead one\ntwo\nthree");
        fixture.screen(Some(&box_holding("@lead one\ntwo\nthree")));
        *fixture.herdr.after_delete.lock().unwrap() =
            [box_holding("@lead one\ntwo"), box_holding(theirs)].into();
        let (held, typed) = fixture.drain_report();
        assert_eq!(
            (fixture.keys(), typed),
            (delete_batches(&[3, 2]), Vec::new()),
            "{theirs:?}"
        );
        assert_eq!(held.draft_held.len(), 1, "{theirs:?}: {held:?}");
        // The recheck presses nothing either, and Doctor calls it a draft.
        let (held, typed) = fixture.recheck(&held);
        assert_eq!((fixture.keys(), typed), (no_keys(), Vec::new()));
        assert_eq!(held.draft_held.len(), 1, "{theirs:?}: {held:?}");
        let issue = fixture.long_wait().expect("Doctor explains the wait");
        assert_eq!(issue.diagnostic["held_by"], "draft", "{theirs:?}");
    }
}

/// The keys leave the mention where it is, as in a session that takes them
/// another way. Nothing is typed behind it, one batch is pressed, and Doctor
/// says what is in the way.
#[test]
fn a_sent_mention_the_keys_leave_holds_the_mail_until_the_person_clears_it() {
    let fixture = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    fixture.herdr.delete_empties.store(false, Ordering::Relaxed);
    fixture.sent_mention(4_000, DRAFT_TEXT);
    fixture.screen(Some(DRAFT_BOX));
    let (held, typed) = fixture.drain_report();
    assert_eq!((fixture.keys(), typed), (delete_batches(&[1]), Vec::new()));
    assert_eq!(held.draft_held.len(), 1, "{held:?}");
    // The worker's recheck reads the box and presses no key.
    let (held, typed) = fixture.recheck(&held);
    assert_eq!((fixture.keys(), typed), (no_keys(), Vec::new()));
    assert_eq!(held.draft_held.len(), 1, "{held:?}");
    let issue = fixture.long_wait().expect("Doctor explains the wait");
    assert_eq!(issue.diagnostic["held_by"], "sent_prompt", "{issue:?}");
    assert_eq!(fixture.keys(), no_keys());
    fixture.screen(Some(EMPTY_BOX));
    let (_, typed) = fixture.recheck(&held);
    assert_eq!(typed.len(), 1, "{typed:?}");
}

#[test]
fn the_recheck_stops_once_no_draft_holds_mail() {
    // The person sends the draft: its turn starts, so the mail waits on the
    // turn, which Herdr's events and the Stop cover.
    let sent = Fixture::new(AgentRuntime::ClaudeCode, "working");
    sent.edge(TurnEdge::Stop, 2_000);
    sent.screen(Some(DRAFT_BOX));
    let (held, _) = sent.drain_report();
    assert_eq!(held.draft_held.len(), 1);
    sent.edge(TurnEdge::Prompt, 3_000);
    sent.screen(Some(EMPTY_BOX));
    let (report, typed) = sent.recheck(&held);
    assert_eq!(typed, Vec::<String>::new());
    assert!(report.draft_held.is_empty(), "{report:?}");

    // The mailbox empties while the draft stays: the box is not read again.
    let cancelled = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    cancelled.screen(Some(DRAFT_BOX));
    let (held, _) = cancelled.drain_report();
    assert_eq!(held.draft_held.len(), 1);
    StateStore::open(cancelled.state())
        .unwrap()
        .transaction(|transaction| {
            transaction.cancel_sender_delivery(
                &StateNamespace::for_space("socket-a", "workspace-1"),
                &PaneAddressId::new("address-author"),
                &DeliveryId::new("delivery-1"),
                &MutationAttribution::new(ActorKind::Human, "test", QUEUED_AT_MS),
            )
        })
        .unwrap();
    let reads = cancelled.herdr.screen_reads();
    let (report, typed) = cancelled.recheck(&held);
    assert_eq!(typed, Vec::<String>::new());
    assert!(report.draft_held.is_empty(), "{report:?}");
    assert_eq!(cancelled.herdr.screen_reads(), reads);

    // Delivered mail leaves nothing to recheck.
    let delivered = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    delivered.screen(Some(DRAFT_BOX));
    let (held, _) = delivered.drain_report();
    delivered.screen(Some(EMPTY_BOX));
    let (report, typed) = delivered.recheck(&held);
    assert_eq!(typed.len(), 1);
    assert!(report.draft_held.is_empty(), "{report:?}");
    delivered.set_status("working");
    let (report, _) = delivered.drain_report();
    assert!(report.draft_held.is_empty(), "{report:?}");
}

const REX: &str = "rex:/tmp/nd-test-rex.sock";

impl Fixture {
    /// The transcript the Stop hook named, holding `entries` of the main
    /// thread as type and time.
    fn transcript(&self, entries: &[(&str, &str)]) {
        let path = self.root.join("session-1.jsonl");
        let lines: String = entries
            .iter()
            .map(|(kind, time)| {
                let entry = json!({"type": kind, "isSidechain": false, "timestamp": time,
                    "message": {"role": kind, "content": "<bash-input>echo hi</bash-input>"}});
                format!("{entry}\n")
            })
            .collect();
        fs::write(&path, lines).unwrap();
        record_transcript(self.state(), self.endpoint, SESSION, &path);
    }

    /// How many delivery attempts the store holds, sent or not.
    fn attempts(&self) -> u32 {
        rusqlite::Connection::open(self.state().join("namedrop.sqlite3"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM delivery_attempts", [], |row| {
                row.get(0)
            })
            .unwrap()
    }
}

/// Claude Code reports `working` to Rex too while its background commands run,
/// so its Stop hook and its transcript say that the turn is over.
#[test]
fn a_claude_session_in_rex_takes_mail_between_turns_once_its_records_show_no_turn() {
    let fixture = Fixture::on(REX, AgentRuntime::ClaudeCode, "working");
    fixture.edge(TurnEdge::Prompt, 2_000);
    fixture.edge(TurnEdge::Stop, 3_000);
    // No transcript is known yet, as after an update.
    assert_eq!(fixture.drain(), Vec::<String>::new());
    // A `!` shell command started a turn, which no prompt hook sees.
    let answer = ("assistant", "1970-01-01T00:00:02.900Z");
    fixture.transcript(&[
        answer,
        ("system", "1970-01-01T00:00:03.100Z"),
        ("user", "1970-01-01T00:00:03.500Z"),
        ("system", "1970-01-01T00:00:03.600Z"),
    ]);
    assert_eq!(fixture.drain(), Vec::<String>::new());
    // Mail that waits makes no attempt, so nothing piles up in its history.
    assert_eq!(fixture.attempts(), 0);

    fixture.transcript(&[answer, ("system", "1970-01-01T00:00:03.100Z")]);
    let typed = fixture.drain();
    assert_eq!(typed.len(), 1, "{typed:?}");
    assert!(typed[0].contains("Are the tests green?"), "{typed:?}");
    assert_eq!(fixture.attempts(), 1);
}

/// Claude Code's transcript gets a `!` shell command only once it ends. While
/// it runs, only the screen shows it.
#[test]
fn mail_in_rex_waits_while_the_screen_shows_a_running_shell_command() {
    let fixture = Fixture::on(REX, AgentRuntime::ClaudeCode, "working");
    fixture.edge(TurnEdge::Stop, 3_000);
    fixture.transcript(&[("assistant", "1970-01-01T00:00:02.900Z")]);
    let running = EMPTY_BOX.replace("auto mode on", "auto mode on · esc to interrupt");
    assert_ne!(running, EMPTY_BOX);
    fixture.screen(Some(&running));
    assert_eq!(fixture.drain(), Vec::<String>::new());
    assert_eq!(fixture.attempts(), 0);
    fixture.screen(Some(EMPTY_BOX));
    assert_eq!(fixture.drain().len(), 1);
}

/// Claude Code's prompt hook runs as soon as the prompt is in, before the
/// delivery is confirmed: on Rex, the turn this hook records can be what
/// confirms it. The agent must get the message's details all the same.
#[test]
fn the_prompt_hook_in_rex_waits_for_its_delivery_to_be_confirmed() {
    let fixture = Fixture::on(REX, AgentRuntime::ClaudeCode, "working");
    fixture.edge(TurnEdge::Stop, 3_000);
    fixture.transcript(&[("assistant", "1970-01-01T00:00:02.900Z")]);
    fixture.herdr.confirm_ms.store(300, Ordering::Relaxed);
    let prompts = Arc::clone(&fixture.herdr.prompts);
    let (state, home) = (fixture.root.clone(), fixture.home.clone());
    let hook = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(10);
        let prompt = loop {
            if let Some(prompt) = prompts.lock().unwrap().first() {
                break prompt.clone();
            }
            assert!(Instant::now() < until, "nothing was typed into the pane");
            std::thread::sleep(Duration::from_millis(5));
        };
        let pane = Recipient::new(REX, AgentRuntime::ClaudeCode, "working");
        let input = json!({"hook_event_name": "UserPromptSubmit", "session_id": SESSION,
            "prompt_id": "turn", "prompt": prompt});
        namedrop::execute_user_prompt_submit_hook(
            &input.to_string(),
            &LifecycleRuntime {
                state_directory: &state,
                home_directory: Some(&home),
                agent_config: namedrop::AgentConfigDirectories::default(),
                cwd: Path::new("/repo"),
                workspace_id: Some("workspace-1"),
                current_pane_id: Some("pane-recipient"),
                session_socket_id: REX,
                mux: &*pane.space,
                clock: &TestClock(AtomicU64::new(QUEUED_AT_MS)),
                ids: &SequenceIds(AtomicU64::new(900)),
            },
        )
    });
    assert_eq!(fixture.drain().len(), 1);
    let output = hook.join().unwrap().expect("the hook gave no context");
    let context = output["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        context.contains("this prompt matches an outstanding delivery"),
        "{context}"
    );
}

/// The Herdr app takes no prompt for a working agent, so its mail waits
/// without an attempt that could only fail.
#[test]
fn mail_in_the_herdr_app_waits_for_a_working_agent_without_an_attempt() {
    let fixture = Fixture::on(
        "hc:/tmp/nd-test-hc.sock",
        AgentRuntime::ClaudeCode,
        "working",
    );
    fixture.edge(TurnEdge::Stop, 3_000);
    fixture.transcript(&[("assistant", "1970-01-01T00:00:02.900Z")]);
    assert_eq!(fixture.drain(), Vec::<String>::new());
    assert_eq!(fixture.attempts(), 0);
}

/// On Rex, a screen fault is no proof that the box is empty: the read
/// failed, or the screen held an escape sequence the box reader would
/// misread. So mail to an idle agent waits, Doctor names the fault, and the
/// draft recheck reads the screen again until a read works.
#[test]
fn a_rex_screen_fault_holds_mail_to_an_idle_agent_until_a_read_works() {
    let refused = "Rex's screen holds an escape sequence Namedrop does not read: \"\\u{1b}[2J\"";
    for fault in [None, Some(refused)] {
        let fixture = Fixture::on(REX, AgentRuntime::ClaudeCode, "idle");
        let fail = || match fault {
            None => fixture.screen(None),
            Some(why) => fixture
                .herdr
                .space
                .fail(Op::Screen, MuxError::Unavailable(why.into())),
        };
        fail();
        let (held, typed) = fixture.drain_report();
        assert_eq!(typed, Vec::<String>::new(), "{fault:?}");
        assert_eq!(held.draft_held.len(), 1, "{fault:?}: {held:?}");

        fail();
        let waiting = fixture.long_wait().expect("Doctor lists the pane");
        assert_eq!(waiting.diagnostic["held_by"], "screen_unread", "{fault:?}");
        assert_eq!(waiting.diagnostic["pane_id"], "pane-recipient");
        if let Some(why) = fault {
            assert_eq!(waiting.diagnostic["screen_fault"], why);
            assert!(waiting.explanation.contains(why), "{}", waiting.explanation);
        }

        fail();
        let (still, typed) = fixture.recheck(&held);
        assert_eq!(typed, Vec::<String>::new(), "{fault:?}");
        assert_eq!(still.draft_held.len(), 1, "{fault:?}: {still:?}");

        fixture.screen(Some(EMPTY_BOX));
        let (delivered, typed) = fixture.recheck(&still);
        assert_eq!(typed.len(), 1, "{fault:?}: {typed:?}");
        assert!(delivered.draft_held.is_empty(), "{fault:?}: {delivered:?}");
        assert!(
            typed[0].contains(" --endpoint 'rex:/tmp/nd-test-rex.sock' --space ")
                && !typed[0].contains("--herdr-"),
            "the pointer's line names the Rex endpoint with the neutral flags: {typed:?}"
        );
    }
}

/// Herdr's idle stays the proof a prompt may go in, as before Namedrop read
/// the box, so a failed read on a Herdr endpoint still delivers, and Doctor's
/// diagnostic for Herdr holds no screen fault.
#[test]
fn a_herdr_screen_read_that_fails_still_delivers_to_an_idle_agent() {
    let fixture = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    fixture.screen(None);
    let (report, typed) = fixture.drain_report();
    assert_eq!(typed.len(), 1, "{typed:?}");
    assert!(report.draft_held.is_empty(), "{report:?}");
    assert!(
        typed[0].contains(" --herdr-socket 'socket-a' --herdr-workspace "),
        "{typed:?}"
    );
}

#[test]
fn antigravity_delivers_only_to_an_empty_between_turns_prompt_on_every_host() {
    let cases = [
        (
            include_str!("fixtures/between-turns/antigravity-1.5.28-idle-empty.vt"),
            "idle",
            true,
            "",
        ),
        (
            include_str!("fixtures/between-turns/antigravity-1.5.28-idle-cleared.vt"),
            "idle",
            true,
            "",
        ),
        (
            include_str!("fixtures/between-turns/antigravity-1.5.28-idle-draft.vt"),
            "idle",
            false,
            "draft",
        ),
        (
            include_str!("fixtures/between-turns/antigravity-1.5.28-working.vt"),
            "working",
            false,
            "status",
        ),
        (
            include_str!("fixtures/between-turns/antigravity-1.5.28-working-queued.vt"),
            "working",
            false,
            "status",
        ),
        (
            include_str!("fixtures/between-turns/antigravity-1.5.28-done-idle.vt"),
            "done",
            true,
            "",
        ),
    ];
    for endpoint in ["socket-a", "rex:socket-a", "hc:socket-a"] {
        for (screen, status, deliver, held_by) in cases {
            let f = Fixture::on(endpoint, AgentRuntime::Antigravity, status);
            f.screen(Some(screen));
            let (report, typed) = f.drain_report();
            assert_eq!(
                typed.len(),
                usize::from(deliver),
                "{endpoint} {status} {report:?}"
            );
            assert!(f.herdr.keys.lock().unwrap().is_empty());
            if !deliver {
                let issue = f.long_wait().unwrap();
                assert_eq!(issue.diagnostic["held_by"], held_by);
                assert!(!issue.explanation.contains("background agents"));
            }
        }
        for (screen, held_by) in [
            (cases[3].0, "screen_busy"),
            (cases[4].0, "draft"),
            ("Run this command?", "prompt_box_unseen"),
            ("Allow access to this URL?", "prompt_box_unseen"),
            ("Allow calling this tool?", "prompt_box_unseen"),
            ("unrecognized screen", "prompt_box_unseen"),
        ] {
            let f = Fixture::on(endpoint, AgentRuntime::Antigravity, "idle");
            f.screen(Some(screen));
            assert!(f.drain().is_empty(), "{endpoint} {screen}");
            let issue = f.long_wait().unwrap();
            assert_eq!(issue.diagnostic["held_by"], held_by);
            assert!(!issue.explanation.contains("background agents"));
        }
        let f = Fixture::on(endpoint, AgentRuntime::Antigravity, "idle");
        f.screen(None);
        assert!(f.drain().is_empty());
        let issue = f.long_wait().unwrap();
        assert_eq!(issue.diagnostic["held_by"], "screen_unread");
        for screen in [cases[2].0, cases[4].0] {
            let f = Fixture::on(endpoint, AgentRuntime::Antigravity, "idle");
            f.screen(Some(screen));
            let (held, typed) = f.drain_report();
            assert!(typed.is_empty());
            assert_eq!(held.draft_held.len(), 1);
            f.screen(Some(cases[1].0));
            let (ready, typed) = f.recheck(&held);
            assert_eq!(typed.len(), 1);
            assert!(ready.draft_held.is_empty());
        }
    }
}

fn agy_screen_recheck(screen: Option<&str>, held_by: &str) {
    let clean = include_str!("fixtures/between-turns/antigravity-1.5.28-done-idle.vt");
    for endpoint in ["socket-a", "rex:socket-a", "hc:socket-a"] {
        for status in ["idle", "done"] {
            let f = Fixture::on(endpoint, AgentRuntime::Antigravity, status);
            f.edge(TurnEdge::Stop, 2_000);
            f.screen(screen);
            let (mut held, typed) = f.drain_report();
            assert!(typed.is_empty());
            assert_eq!(held.draft_held.len(), 1, "{endpoint} {status}: {held:?}");
            let issue = f.long_wait().unwrap();
            assert_eq!(issue.diagnostic["held_by"], held_by);
            for _ in 0..3 {
                let (reads, lists) = (f.herdr.screen_reads(), f.herdr.pane_lists());
                let typed;
                (held, typed) = f.recheck(&held);
                assert!(typed.is_empty());
                assert_eq!(held.draft_held.len(), 1);
                assert_eq!(f.herdr.screen_reads(), reads + 1);
                assert_eq!(f.herdr.pane_lists(), lists);
            }
            f.screen(Some(clean));
            let (ready, typed) = f.recheck(&held);
            assert_eq!(typed.len(), 1, "{endpoint} {status}: {ready:?}");
            assert!(ready.draft_held.is_empty());
            assert!(f.herdr.keys.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn antigravity_stale_working_frame_rechecks_without_another_host_event() {
    agy_screen_recheck(
        Some(include_str!(
            "fixtures/between-turns/antigravity-1.5.28-working.vt"
        )),
        "screen_busy",
    );
}

#[test]
fn antigravity_unseen_box_rechecks_without_draining_each_tick() {
    agy_screen_recheck(Some("unknown dialog"), "prompt_box_unseen");
}

#[test]
fn antigravity_failed_screen_read_rechecks_on_every_host() {
    agy_screen_recheck(None, "screen_unread");
}

#[test]
fn antigravity_unseen_box_doctor_names_the_screen_action() {
    let f = Fixture::new(AgentRuntime::Antigravity, "idle");
    f.screen(Some("unknown dialog"));
    let issue = f.long_wait().unwrap();
    assert!(!issue.explanation.contains("report it ready"), "{issue:?}");
    assert!(issue.explanation.contains("empty prompt"), "{issue:?}");
    assert!(issue.repair.prompt.contains("empty prompt"), "{issue:?}");
}

#[test]
fn antigravity_app_done_note_attests_only_its_exact_session_and_dispatch() {
    use sha2::{Digest, Sha256};
    let f = Fixture::on("hc:socket-a", AgentRuntime::Antigravity, "done");
    f.screen(Some(include_str!(
        "fixtures/between-turns/antigravity-1.5.28-done-idle.vt"
    )));
    let typed = f.drain();
    assert_eq!(typed.len(), 1);
    let sender = typed[0]
        .split_once(" from ")
        .unwrap()
        .1
        .split_once(". Its trusted details")
        .unwrap()
        .0;
    let note = format!(
        ": Namedrop message {} waiting from {sender}. Read Namedrop hook context. If absent, run namedrop delivery inbox.",
        namedrop::lower_hex(&Sha256::digest(typed[0].as_bytes()))
    );
    let adapter = namedrop::hook_adapter::HookAdapter::Antigravity;
    let payload = json!({"hookEventName":"PreInvocation", "conversationId":SESSION, "rootConversationId":SESSION,
        "transcriptPath":concat!(env!("CARGO_MANIFEST_DIR"), "/experimental/agy/fixtures/transcript.jsonl"),
        "invocationNum":0, "initialNumSteps":1, "lastUserInput":note});
    let presented = || {
        rusqlite::Connection::open(f.root.join("namedrop.sqlite3")).unwrap()
            .query_row("SELECT COUNT(*) FROM delivery_attempt_state WHERE pointer_presented_at_ms IS NOT NULL", [], |row| row.get::<_, i64>(0)).unwrap()
    };
    let invoke = |payload: &serde_json::Value| {
        adapter
            .render(namedrop::execute_user_prompt_submit_hook(
                &adapter.normalize(&payload.to_string()).unwrap(),
                &f.runtime(),
            ))
            .unwrap_or_else(|| json!({}))
            .to_string()
    };
    for (key, value) in [
        ("conversationId", "wrong-session".to_owned()),
        ("lastUserInput", note.replacen("waiting", "changed", 1)),
        ("lastUserInput", format!("draft {note}")),
    ] {
        let mut wrong = payload.clone();
        wrong[key] = json!(value);
        wrong["rootConversationId"] = wrong["conversationId"].clone();
        assert!(!invoke(&wrong).contains("Namedrop verification:"));
        assert_eq!(presented(), 0);
    }
    let context = invoke(&payload);
    assert!(context.contains("Namedrop verification:"), "{context}");
    assert!(context.contains("Are the tests green?"), "{context}");
    assert!(
        context.contains("your final message is your reply"),
        "{context}"
    );
    assert!(context.contains("BypassSandbox"), "{context}");
    assert_eq!(presented(), 1);
    assert!(!invoke(&payload).contains("Namedrop verification:"));
    assert_eq!(presented(), 1);
}

#[test]
fn an_unseen_delivery_pointer_stays_submitted_then_is_held() {
    let f = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    let (sent, typed) = f.drain_report();
    assert_eq!(typed.len(), 1);
    let namespace = StateNamespace::for_space(f.endpoint, "workspace-1");
    let state = || {
        StateStore::open(f.state())
            .unwrap()
            .transaction(|tx| tx.delivery_attempt_state(&namespace, &sent.submitted[0]))
            .unwrap()
    };
    assert_eq!(state(), namedrop::DeliveryState::Submitted);
    assert_eq!(sent.pending_grace.len(), 1);
    assert_eq!(sent.next_due_ms(), Some(QUEUED_AT_MS + 35_000));
    assert!(sent.needs_mailbox_worker());
    f.clock.0.store(36_000, Ordering::Relaxed);
    let (later, typed) = f.drain_report();
    assert!(typed.is_empty());
    assert_eq!(later.held, sent.submitted);
    assert_eq!(state(), namedrop::DeliveryState::Held);
    let health = diagnose_collaboration(&f.runtime());
    assert!(
        health
            .issues
            .iter()
            .any(|issue| issue.code == "ND-DELIVERY-001"),
        "{health:?}"
    );
}

fn submit_pointer(f: &Fixture, pointer: &str) {
    assert!(
        namedrop::execute_user_prompt_submit_hook(
            &json!({"hook_event_name":"UserPromptSubmit", "session_id":SESSION, "prompt":pointer})
                .to_string(),
            &f.runtime(),
        )
        .is_some()
    );
}

fn attempt_state(f: &Fixture, attempt: &namedrop::DeliveryAttemptId) -> namedrop::DeliveryState {
    StateStore::open(f.state())
        .unwrap()
        .transaction(|tx| {
            tx.delivery_attempt_state(
                &StateNamespace::for_space(f.endpoint, "workspace-1"),
                attempt,
            )
        })
        .unwrap()
}

fn emulate_submission(f: &Fixture, host: AgentRuntime, fast: bool, enter_works: bool) {
    let root = f.root.clone();
    let home = f.home.clone();
    let endpoint = f.endpoint;
    let pointer = Mutex::new(String::new());
    let clock = TestClock(AtomicU64::new(QUEUED_AT_MS));
    let ids = SequenceIds(AtomicU64::new(10_000));
    f.herdr.space.on_input(move |mux, attempt| {
        let submit = match &attempt.input {
            SentInput::Prompt(text) => {
                *pointer.lock().unwrap() = text.clone();
                let held = text;
                let screen = match host {
                    AgentRuntime::ClaudeCode => format!("────\n❯ {held}\n────"),
                    AgentRuntime::Codex => format!("› {held}\n\n"),
                    AgentRuntime::Antigravity => format!("────\n> {held}\n────\n? for shortcuts"),
                };
                mux.set_screen("pane-recipient", Some(&screen));
                mux.set_state("pane-recipient", AgentState::Idle);
                fast
            }
            SentInput::Keys { keys: pressed, .. } => {
                assert_eq!(pressed, &[Key::Enter]);
                enter_works
            }
            SentInput::Line(_) => panic!("an agent delivery typed a shell line"),
        };
        if submit {
            let runtime = LifecycleRuntime {
                state_directory: &root,
                home_directory: Some(&home),
                agent_config: namedrop::AgentConfigDirectories::default(),
                cwd: Path::new("/repo"),
                workspace_id: None,
                current_pane_id: Some("pane-recipient"),
                session_socket_id: endpoint,
                mux,
                clock: &clock,
                ids: &ids,
            };
            let payload = json!({"hook_event_name":"UserPromptSubmit", "session_id":SESSION,
                "prompt":pointer.lock().unwrap().clone()});
            let payload = if host == AgentRuntime::Antigravity {
                namedrop::hook_adapter::HookAdapter::Antigravity.normalize(&json!({
                    "hookEventName":"PreInvocation", "conversationId":SESSION, "rootConversationId":SESSION,
                    "transcriptPath":concat!(env!("CARGO_MANIFEST_DIR"), "/experimental/agy/fixtures/transcript.jsonl"),
                    "invocationNum":0, "initialNumSteps":1, "lastUserInput":payload["prompt"],
                }).to_string()).unwrap()
            } else {
                payload.to_string()
            };
            assert!(namedrop::execute_user_prompt_submit_hook(&payload, &runtime).is_some());
            mux.set_screen("pane-recipient", Some(EMPTY_BOX));
        }
    });
}

#[test]
fn a_pointer_left_by_an_ignored_first_enter_is_submitted_once_more() {
    for host in [
        AgentRuntime::ClaudeCode,
        AgentRuntime::Codex,
        AgentRuntime::Antigravity,
    ] {
        let f = Fixture::new(host, "idle");
        if host == AgentRuntime::Antigravity {
            f.screen(Some("────\n> \n────\n? for shortcuts"));
        }
        emulate_submission(&f, host, false, true);
        let (report, typed) = f.drain_report();
        assert_eq!(typed.len(), 1);
        assert_eq!(*f.herdr.keys.lock().unwrap(), [vec!["enter"]]);
        assert_eq!(
            attempt_state(&f, &report.submitted[0]),
            namedrop::DeliveryState::Acknowledged
        );
        assert_eq!(f.drain_report().1.len(), 0);
        assert_eq!(f.herdr.keys.lock().unwrap().len(), 1);
    }
}

#[test]
fn a_second_ignored_enter_leaves_the_attempt_submitted() {
    let f = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    emulate_submission(&f, AgentRuntime::ClaudeCode, false, false);
    let (sent, typed) = f.drain_report();
    assert_eq!(typed.len(), 1);
    assert_eq!(f.herdr.keys.lock().unwrap().len(), 1);
    assert_eq!(
        attempt_state(&f, &sent.submitted[0]),
        namedrop::DeliveryState::Submitted
    );
    f.clock.0.store(36_000, Ordering::Relaxed);
    let (later, typed) = f.drain_report();
    assert_eq!(later.held, sent.submitted);
    assert!(typed.is_empty());
    assert_eq!(f.herdr.keys.lock().unwrap().len(), 1);
}

#[test]
fn a_fast_hook_receives_the_pointer_before_the_mux_returns() {
    for host in [
        AgentRuntime::ClaudeCode,
        AgentRuntime::Codex,
        AgentRuntime::Antigravity,
    ] {
        let f = Fixture::new(host, "idle");
        if host == AgentRuntime::Antigravity {
            f.screen(Some("────\n> \n────\n? for shortcuts"));
        }
        emulate_submission(&f, host, true, false);
        let (sent, typed) = f.drain_report();
        assert_eq!(typed.len(), 1);
        assert!(f.herdr.keys.lock().unwrap().is_empty());
        assert_eq!(
            attempt_state(&f, &sent.submitted[0]),
            namedrop::DeliveryState::Acknowledged
        );
    }
}

#[test]
fn a_late_hook_acknowledges_a_submitted_pointer() {
    let f = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    let (sent, typed) = f.drain_report();
    assert_eq!(
        attempt_state(&f, &sent.submitted[0]),
        namedrop::DeliveryState::Submitted
    );
    submit_pointer(&f, &typed[0]);
    assert_eq!(
        attempt_state(&f, &sent.submitted[0]),
        namedrop::DeliveryState::Acknowledged
    );
    f.clock.0.store(36_000, Ordering::Relaxed);
    assert_eq!(f.drain_report().0.settled, sent.submitted);
}

#[test]
fn an_inactive_binding_pointer_does_not_block_a_reused_pane() {
    let f = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    let (sent, _) = f.drain_report();
    f.screen(Some(MODEL_PICKER));
    f.set_status("idle");
    let namespace = StateNamespace::for_space(f.endpoint, "workspace-1");
    let next = address("address-next", "next");
    let attribution = MutationAttribution::new(ActorKind::Plugin, "test", 2_000);
    StateStore::open(f.state())
        .unwrap()
        .transaction(|tx| {
            tx.unbind_pane(
                &namespace,
                &PaneAddressId::new("address-recipient"),
                &attribution,
            )?;
            tx.create_pane_address(&namespace, &next, &attribution)?;
            tx.bind_pane(
                &namespace,
                &PaneBindingId::new("binding-next"),
                &next.id,
                "pane-recipient",
                &attribution,
            )?;
            tx.observe_agent_session(
                &namespace,
                "observation-next",
                &next.id,
                &AgentSessionId::new(SESSION),
                "idle",
                &attribution,
            )
        })
        .unwrap();
    let challenge =
        issue_registration_challenge(&next.id, AgentRuntime::ClaudeCode, &f.runtime()).unwrap();
    execute_integration_operation(
        "register",
        json!({"runtime":"claude-code", "protocol_version":"collab/v1", "nonce":challenge.nonce,
        "capabilities":complete_capability_profile()}),
        &f.runtime(),
    )
    .unwrap();
    StateStore::open(f.state())
        .unwrap()
        .transaction(|tx| {
            tx.append_message(
                &namespace,
                &MessageDraft {
                    thread_id: ThreadId::new("thread-1"),
                    message_id: MessageId::new("message-2"),
                    in_reply_to: None,
                    author_address_id: PaneAddressId::new("address-author"),
                    author_kind: ActorKind::Human,
                    author_alias_snapshot: "author".into(),
                    author_agent_session_snapshot: None,
                    request_id: "request-2".into(),
                    authored_source: "@recipient Next question".into(),
                    body: "Next question".into(),
                    grammar_version: "mention/v1".into(),
                    context_references: vec![],
                    recipients: vec![MessageRecipientDraft {
                        address_id: next.id,
                        alias_snapshot: "next".into(),
                        agent_session_snapshot: Some(AgentSessionId::new(SESSION)),
                        delivery_id: DeliveryId::new("delivery-2"),
                    }],
                },
                &MutationAttribution::new(ActorKind::Human, "test", 1_000),
            )
        })
        .unwrap();
    let (later, typed) = f.drain_report();
    assert_eq!(later.submitted.len(), 1);
    assert_eq!(typed.len(), 1);
    StateStore::open(f.state())
        .unwrap()
        .transaction(|tx| {
            tx.transition_delivery_attempt(
                &namespace,
                &sent.submitted[0],
                namedrop::DeliveryState::Cancelled,
                &attribution,
            )
        })
        .unwrap();
    assert!(f.drain_report().1.is_empty());
}

#[test]
fn served_codex_keeps_its_receipt_but_no_daemon_requires_the_hook() {
    for (in_process, with_home) in [(false, true), (false, false), (true, true), (true, false)] {
        let f = Fixture::new(AgentRuntime::Codex, "idle");
        let _server = codex_app_server::start_server(&f.home.join(".codex"));
        let client = in_process.then(codex_app_server::in_process_codex);
        if let Some(client) = &client {
            f.herdr.space.set_process(
                "pane-recipient",
                Some(namedrop::mux::PaneProcess {
                    shell_pid: None,
                    foreground_group: Some(client.pid()),
                    foreground_pids: vec![client.pid()],
                    tty: None,
                }),
            );
        }
        let codex = f.home.join(".codex");
        let sent = drain_mailboxes(&LifecycleRuntime {
            home_directory: with_home.then_some(f.home.as_path()),
            agent_config: namedrop::AgentConfigDirectories {
                codex: Some(&codex),
                ..Default::default()
            },
            ..f.runtime()
        })
        .unwrap();
        assert_eq!(f.typed().len(), 1);
        assert_eq!(
            attempt_state(&f, &sent.submitted[0]),
            if in_process {
                namedrop::DeliveryState::Submitted
            } else {
                namedrop::DeliveryState::Acknowledged
            }
        );
        assert!(f.herdr.keys.lock().unwrap().is_empty());
    }
}

#[test]
fn a_hook_during_the_first_wait_acknowledges_without_another_enter() {
    struct HookClock<'a> {
        fixture: &'a Fixture,
        fired: AtomicBool,
    }
    impl Clock for HookClock<'_> {
        fn now_unix_ms(&self) -> u64 {
            self.fixture.clock.now_unix_ms()
        }
        fn wait_ms(&self, _: u64) {
            let pointer = self.fixture.herdr.prompts.lock().unwrap().first().cloned();
            if let Some(pointer) = pointer
                && !self.fired.swap(true, Ordering::Relaxed)
            {
                submit_pointer(self.fixture, &pointer);
            }
        }
    }
    let f = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    let clock = HookClock {
        fixture: &f,
        fired: AtomicBool::new(false),
    };
    let report = drain_mailboxes(&LifecycleRuntime {
        state_directory: f.state(),
        home_directory: Some(&f.home),
        agent_config: namedrop::AgentConfigDirectories::default(),
        cwd: Path::new("/repo"),
        workspace_id: None,
        current_pane_id: Some("pane-recipient"),
        session_socket_id: f.endpoint,
        mux: &*f.herdr.space,
        clock: &clock,
        ids: &f.ids,
    })
    .unwrap();
    assert!(clock.fired.load(Ordering::Relaxed));
    assert_eq!(
        attempt_state(&f, &report.submitted[0]),
        namedrop::DeliveryState::Acknowledged
    );
    assert!(f.herdr.keys.lock().unwrap().is_empty());
}

#[test]
fn a_hook_receipt_outweighs_a_late_transport_error() {
    let f = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    emulate_submission(&f, AgentRuntime::ClaudeCode, true, false);
    f.herdr.space.script(
        "pane-recipient",
        InputOutcome::Ambiguous("reply lost after submission".into()),
    );
    let (report, typed) = f.drain_report();
    assert_eq!(typed.len(), 1);
    assert!(report.held.is_empty());
    assert_eq!(
        attempt_state(&f, &report.submitted[0]),
        namedrop::DeliveryState::Acknowledged
    );
    assert!(f.herdr.keys.lock().unwrap().is_empty());
}

#[test]
fn ambiguous_agent_input_recovers_on_each_host_before_holding() {
    for endpoint in ["socket-a", "rex:default", "hc:default"] {
        for accepted in [false, true] {
            let f = Fixture::on(endpoint, AgentRuntime::ClaudeCode, "idle");
            emulate_submission(&f, AgentRuntime::ClaudeCode, false, accepted);
            f.herdr.space.script(
                "pane-recipient",
                InputOutcome::Ambiguous("Enter was not observed".into()),
            );
            let (report, typed) = f.drain_report();
            assert_eq!(typed.len(), 1);
            assert_eq!(*f.herdr.keys.lock().unwrap(), [vec!["enter"]]);
            let attempt = if accepted {
                &report.submitted[0]
            } else {
                &report.held[0]
            };
            assert_eq!(
                attempt_state(&f, attempt),
                if accepted {
                    namedrop::DeliveryState::Acknowledged
                } else {
                    namedrop::DeliveryState::Held
                }
            );
        }
    }
}

#[test]
fn only_confirmation_holds_recover_from_an_exact_live_session_hook() {
    for confirmation_hold in [false, true] {
        let f = Fixture::new(AgentRuntime::ClaudeCode, "idle");
        let (sent, typed) = f.drain_report();
        let attempt = &sent.submitted[0];
        if confirmation_hold {
            f.clock.0.store(36_000, Ordering::Relaxed);
            assert_eq!(f.drain_report().0.held, sent.submitted);
        } else {
            StateStore::open(f.state())
                .unwrap()
                .transaction(|tx| {
                    tx.hold_delivery_attempt(
                        &StateNamespace::for_space(f.endpoint, "workspace-1"),
                        attempt,
                        &MutationAttribution::new(ActorKind::Human, "test", 2_000),
                    )
                })
                .unwrap();
        }
        let hook = |session: &str| {
            namedrop::execute_user_prompt_submit_hook(
            &json!({"hook_event_name":"UserPromptSubmit", "session_id":session,"prompt":typed[0]}).to_string(), &f.runtime())
        };
        let cause: Option<String> = rusqlite::Connection::open(f.state().join("namedrop.sqlite3"))
            .unwrap()
            .query_row(
                "SELECT hold_cause FROM delivery_attempt_state WHERE attempt_id=?1",
                [attempt.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            cause.as_deref(),
            confirmation_hold.then_some("confirmation_missing")
        );
        let _ = namedrop::execute_user_prompt_submit_hook(
            &json!({"hook_event_name":"UserPromptSubmit", "prompt":typed[0]}).to_string(),
            &f.runtime(),
        );
        assert_eq!(attempt_state(&f, attempt), namedrop::DeliveryState::Held);
        let _ = hook("other-session");
        assert_eq!(attempt_state(&f, attempt), namedrop::DeliveryState::Held);
        let context = hook(SESSION);
        assert_eq!(
            attempt_state(&f, attempt),
            if confirmation_hold {
                namedrop::DeliveryState::Acknowledged
            } else {
                namedrop::DeliveryState::Held
            }
        );
        if confirmation_hold {
            assert!(context.is_some());
            let inbox =
                execute_integration_operation("delivery.inbox", json!({}), &f.runtime()).unwrap();
            assert_eq!(inbox["envelopes"].as_array().unwrap().len(), 1);
            let reply = namedrop::execute_message_operation(
                "reply",
                json!({
                    "attempt_id":attempt, "request_id":"late-hook-reply", "source":"@author Received.", "in_reply_to":"message-1", "author_kind":"agent_session"
                }),
                &f.runtime(),
            );
            assert!(reply.is_ok(), "{reply:?}");
            let health = diagnose_collaboration(&f.runtime());
            assert!(
                !health
                    .issues
                    .iter()
                    .any(|issue| issue.code == "ND-DELIVERY-001"),
                "{health:?}"
            );
        }
    }
}

#[test]
fn a_replaced_live_session_cannot_revive_a_confirmation_hold() {
    let f = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    let (sent, typed) = f.drain_report();
    f.clock.0.store(36_000, Ordering::Relaxed);
    assert_eq!(f.drain_report().0.held, sent.submitted);
    f.herdr.space.set_session("pane-recipient", "replacement");
    let _ = namedrop::execute_user_prompt_submit_hook(
        &json!({"hook_event_name":"UserPromptSubmit", "session_id":SESSION,"prompt":typed[0]})
            .to_string(),
        &f.runtime(),
    );
    assert_eq!(
        attempt_state(&f, &sent.submitted[0]),
        namedrop::DeliveryState::Held
    );
}

#[test]
fn refused_codex_hooks_name_the_plugin_update_in_the_hold() {
    let f = Fixture::new(AgentRuntime::Codex, "idle");
    let (sent, _) = f.drain_report();
    namedrop::record_hook_run(
        &json!({"hook_event_name":"UserPromptSubmit", "session_id":SESSION}).to_string(),
        f.state(),
        Some(&f.home.join("removed-plugin")),
    );
    f.clock.0.store(36_000, Ordering::Relaxed);
    assert_eq!(f.drain_report().0.held, sent.submitted);
    let health = diagnose_collaboration(&f.runtime());
    let issue = health
        .issues
        .iter()
        .find(|issue| issue.code == "ND-DELIVERY-001")
        .unwrap();
    assert!(
        serde_json::to_string(issue)
            .unwrap()
            .contains("plugin changed"),
        "{issue:?}"
    );
}

#[test]
fn inbox_excludes_dispatching_work_while_its_hook_can_receive_it() {
    let f = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    let root = f.root.clone();
    let home = f.home.clone();
    f.herdr.space.on_input(move |mux, attempt| {
        if let SentInput::Prompt(prompt) = &attempt.input {
            let runtime = LifecycleRuntime {
                state_directory: &root, home_directory: Some(&home),
                agent_config: namedrop::AgentConfigDirectories::default(), cwd: Path::new("/repo"),
                workspace_id: None, current_pane_id: Some("pane-recipient"),
                session_socket_id: "socket-a", mux, clock: &TestClock::default(), ids: &SequenceIds(AtomicU64::new(1000)),
            };
            let inbox = execute_integration_operation("delivery.inbox", json!({}), &runtime).unwrap();
            assert!(inbox["envelopes"].as_array().unwrap().is_empty());
            assert!(namedrop::execute_user_prompt_submit_hook(&json!({"hook_event_name":"UserPromptSubmit", "session_id":SESSION,"prompt":prompt}).to_string(), &runtime).is_some());
        }
    });
    let (sent, _) = f.drain_report();
    assert_eq!(
        attempt_state(&f, &sent.submitted[0]),
        namedrop::DeliveryState::Acknowledged
    );
}

#[test]
fn discovery_failure_during_confirmation_keeps_the_scheduled_attempt() {
    let f = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    f.herdr.space.on_input(|mux, attempt| {
        if matches!(attempt.input, SentInput::Prompt(_)) {
            mux.fail(
                Op::Survey,
                MuxError::Unavailable("temporary discovery failure".into()),
            );
        }
    });
    let (sent, _) = f.drain_report();
    assert_eq!(sent.submitted.len(), 1);
    assert!(sent.needs_mailbox_worker());
    assert_eq!(
        attempt_state(&f, &sent.submitted[0]),
        namedrop::DeliveryState::Submitted
    );
    assert!(f.herdr.keys.lock().unwrap().is_empty());
}

#[test]
fn confirmation_holds_remain_in_the_exact_sessions_inbox() {
    let f = Fixture::new(AgentRuntime::Codex, "idle");
    let (sent, _) = f.drain_report();
    f.clock.0.store(36_000, Ordering::Relaxed);
    assert_eq!(f.drain_report().0.held, sent.submitted);
    let inbox = execute_integration_operation("delivery.inbox", json!({}), &f.runtime()).unwrap();
    assert_eq!(
        inbox["envelopes"][0]["control"]["attempt_id"],
        json!(sent.submitted[0])
    );
    assert!(inbox.get("held").is_none(), "{inbox}");
}

#[test]
fn explicit_receipts_revive_only_confirmation_holds_from_the_live_registered_session() {
    for operation in ["ack", "complete", "reply"] {
        for boundary in [
            "valid",
            "ordinary hold",
            "replacement",
            "unregistered",
            "other attempt session",
        ] {
            let f = Fixture::new(AgentRuntime::Codex, "idle");
            let (sent, _) = f.drain_report();
            let attempt = &sent.submitted[0];
            if boundary == "ordinary hold" {
                StateStore::open(f.state())
                    .unwrap()
                    .transaction(|tx| {
                        tx.hold_delivery_attempt(
                            &StateNamespace::for_space(f.endpoint, "workspace-1"),
                            attempt,
                            &MutationAttribution::new(ActorKind::Human, "test", 2_000),
                        )
                    })
                    .unwrap();
            } else {
                f.clock.0.store(36_000, Ordering::Relaxed);
                assert_eq!(f.drain_report().0.held, sent.submitted);
            }
            let db = rusqlite::Connection::open(f.state().join("namedrop.sqlite3")).unwrap();
            match boundary {
                "replacement" => f.herdr.space.set_session("pane-recipient", "replacement"),
                "unregistered" => {
                    db.execute("UPDATE integration_registrations SET active=0", [])
                        .unwrap();
                }
                "other attempt session" => {
                    f.herdr.space.set_session("pane-recipient", "replacement");
                    StateStore::open(f.state())
                        .unwrap()
                        .transaction(|tx| {
                            tx.observe_agent_session(
                                &StateNamespace::for_space(f.endpoint, "workspace-1"),
                                "replacement-observation",
                                &PaneAddressId::new("address-recipient"),
                                &AgentSessionId::new("replacement"),
                                "idle",
                                &MutationAttribution::new(ActorKind::Plugin, "test", 36_000),
                            )
                        })
                        .unwrap();
                    let challenge = issue_registration_challenge(
                        &PaneAddressId::new("address-recipient"),
                        AgentRuntime::Codex,
                        &f.runtime(),
                    )
                    .unwrap();
                    execute_integration_operation("register", json!({"runtime":"codex", "protocol_version":"collab/v1", "nonce":challenge.nonce, "capabilities":complete_capability_profile()}), &f.runtime()).unwrap();
                }
                _ => {}
            }
            let result = if operation == "reply" {
                namedrop::execute_message_operation("reply", json!({
                    "attempt_id":attempt, "request_id":"fallback-reply", "source":"@author Received.",
                    "in_reply_to":"message-1", "author_kind":"agent_session"
                }), &f.runtime()).map(|_| ())
            } else {
                execute_integration_operation(
                    operation,
                    json!({"attempt_id":attempt}),
                    &f.runtime(),
                )
                .map(|_| ())
            };
            assert_eq!(
                result.is_ok(),
                boundary == "valid",
                "{operation}: {boundary}: {result:?}"
            );
            assert_eq!(
                attempt_state(&f, attempt),
                if boundary == "valid" {
                    if operation == "ack" {
                        namedrop::DeliveryState::Acknowledged
                    } else {
                        namedrop::DeliveryState::Settled
                    }
                } else {
                    namedrop::DeliveryState::Held
                }
            );
            if boundary == "valid" {
                let attention: i64 = db.query_row("SELECT COUNT(*) FROM attention_items WHERE source_kind='delivery_attempt' AND resolved_at_ms IS NULL", [], |row| row.get(0)).unwrap();
                assert_eq!(attention, 0);
            }
        }
    }
}

#[test]
fn known_refused_hooks_skip_confirmation_at_dispatch() {
    let f = Fixture::new(AgentRuntime::Codex, "idle");
    namedrop::record_hook_run(
        &json!({"session_id":SESSION}).to_string(),
        f.state(),
        Some(&f.home.join("removed-plugin")),
    );
    let (sent, _) = f.drain_report();
    assert_eq!(
        attempt_state(&f, &sent.submitted[0]),
        namedrop::DeliveryState::Acknowledged
    );
    assert!(sent.pending_grace.is_empty());
    assert!(f.herdr.keys.lock().unwrap().is_empty());
}

#[test]
fn recovery_enter_requires_a_fresh_opening() {
    for (host, status, stopped, expected) in [
        (AgentRuntime::Codex, AgentState::Blocked, false, false),
        (AgentRuntime::Codex, AgentState::Working, false, false),
        (AgentRuntime::ClaudeCode, AgentState::Working, false, false),
        (AgentRuntime::ClaudeCode, AgentState::Blocked, true, false),
        (AgentRuntime::ClaudeCode, AgentState::Working, true, true),
        (AgentRuntime::Codex, AgentState::Done, false, true),
    ] {
        let f = Fixture::new(host, "idle");
        if stopped {
            f.edge(TurnEdge::Stop, 900);
        }
        let label = format!("{host:?} {status:?} {stopped}");
        f.herdr.space.on_input(move |mux, attempt| {
            if let SentInput::Prompt(text) = &attempt.input {
                let screen = if host == AgentRuntime::ClaudeCode {
                    format!("────\n❯ {text}\n────")
                } else {
                    format!("› {text}\n\n")
                };
                mux.set_screen("pane-recipient", Some(&screen));
                mux.set_state("pane-recipient", status.clone());
            }
        });
        let (sent, _) = f.drain_report();
        assert_eq!(
            !f.herdr.keys.lock().unwrap().is_empty(),
            expected,
            "{label}"
        );
        f.clock.0.store(36_000, Ordering::Relaxed);
        assert_eq!(f.drain_report().0.held, sent.submitted);
    }
}

#[test]
fn recorded_collapsed_pastes_never_authorize_enter() {
    for (host, screen) in [
        (
            AgentRuntime::ClaudeCode,
            include_str!("fixtures/between-turns/claude-2.1.322-paste-placeholder.ansi"),
        ),
        (
            AgentRuntime::Codex,
            include_str!("fixtures/between-turns/codex-0.167.0-paste-placeholder.ansi"),
        ),
    ] {
        let f = Fixture::new(host, "idle");
        f.herdr.space.on_input(move |mux, attempt| {
            if matches!(attempt.input, SentInput::Prompt(_)) {
                mux.set_screen("pane-recipient", Some(screen));
            }
        });
        let (sent, _) = f.drain_report();
        assert!(f.herdr.keys.lock().unwrap().is_empty());
        f.clock.0.store(36_000, Ordering::Relaxed);
        assert_eq!(f.drain_report().0.held, sent.submitted);
    }
}

#[test]
fn acknowledgement_grace_starts_when_a_late_receipt_arrives() {
    for held in [false, true] {
        let f = Fixture::new(AgentRuntime::Codex, "idle");
        let (sent, typed) = f.drain_report();
        if held {
            f.clock.0.store(36_000, Ordering::Relaxed);
            assert_eq!(f.drain_report().0.held, sent.submitted);
        }
        f.clock.0.store(50_000, Ordering::Relaxed);
        submit_pointer(&f, &typed[0]);
        let (grace, _) = f.drain_report();
        assert!(grace.settled.is_empty());
        assert_eq!(grace.pending_grace[0].due_at_ms, 80_000);
        f.clock.0.store(80_000, Ordering::Relaxed);
        assert_eq!(f.drain_report().0.settled, sent.submitted);
    }
}

#[test]
fn passive_confirmation_waits_leave_the_pane_lock_available() {
    use std::os::fd::AsRawFd;
    struct LockClock<'a>(&'a Fixture, AtomicU64);
    impl Clock for LockClock<'_> {
        fn now_unix_ms(&self) -> u64 {
            self.0.clock.now_unix_ms()
        }
        fn wait_ms(&self, _: u64) {
            if self.0.herdr.prompts.lock().unwrap().is_empty() {
                return;
            }
            for entry in fs::read_dir(self.0.state().join("pane-effects")).unwrap() {
                let path = entry.unwrap().path();
                if path.extension().is_some_and(|ext| ext == "lock") {
                    let file = fs::File::open(path).unwrap();
                    assert_eq!(
                        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                        0,
                        "confirmation kept the pane lock during a passive wait"
                    );
                    self.1.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    let f = Fixture::new(AgentRuntime::ClaudeCode, "idle");
    emulate_submission(&f, AgentRuntime::ClaudeCode, false, false);
    let clock = LockClock(&f, AtomicU64::new(0));
    let runtime = f.runtime();
    let _ = drain_mailboxes(&LifecycleRuntime {
        clock: &clock,
        state_directory: runtime.state_directory,
        home_directory: runtime.home_directory,
        agent_config: runtime.agent_config,
        cwd: runtime.cwd,
        workspace_id: runtime.workspace_id,
        current_pane_id: runtime.current_pane_id,
        session_socket_id: runtime.session_socket_id,
        mux: runtime.mux,
        ids: runtime.ids,
    })
    .unwrap();
    assert_eq!(clock.1.load(Ordering::Relaxed), 50);
}
