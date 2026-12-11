use super::*;

const POLL_MS: u64 = 100;
const WAIT_MS: u64 = 2_500;
pub(super) const WINDOW_MS: u64 = WAIT_MS * 2;

pub(super) fn unconfirmed<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
    pane: &DiscoveredPane,
) -> Result<bool, String> {
    let Some(mut store) =
        StateStore::open_read_only(runtime.state_directory).map_err(|error| error.to_string())?
    else {
        return Ok(false);
    };
    store
        .transaction(|tx| {
            tx.unconfirmed_pointer_for_pane(
                &StateNamespace::for_space(runtime.session_socket_id, &pane.workspace_id),
                &pane.pane_id,
            )
        })
        .map_err(|error| error.to_string())
}

fn wait_for_hook(
    clock: &impl Clock,
    mut finished: impl FnMut() -> Result<bool, String>,
) -> Result<bool, String> {
    let started = std::time::Instant::now();
    for poll in 0..=WAIT_MS / POLL_MS {
        if finished()? {
            return Ok(true);
        }
        let remaining = WAIT_MS.saturating_sub(started.elapsed().as_millis() as u64);
        if remaining == 0 {
            break;
        }
        if poll < WAIT_MS / POLL_MS {
            clock.wait_ms(POLL_MS.min(remaining));
        }
    }
    Ok(false)
}

pub(super) fn confirm<M, C, I>(
    runtime: &LifecycleRuntime<'_, M, C, I>,
    namespace: &StateNamespace,
    candidate: &DispatchCandidate,
    attempt: &DeliveryAttemptId,
    prompt: &str,
    effects: &crate::pane_effects::PaneEffects,
) where
    M: crate::mux::Mux,
    C: Clock,
{
    let Ok(Some(mut store)) = StateStore::open_read_only(runtime.state_directory) else {
        return;
    };
    let mut finished = || {
        store
            .transaction(|tx| {
                Ok(!matches!(
                    tx.delivery_attempt_state(namespace, attempt)?,
                    DeliveryState::Dispatching | DeliveryState::Submitted
                ))
            })
            .map_err(|error| error.to_string())
    };
    if wait_for_hook(runtime.clock, &mut finished) != Ok(false) {
        return;
    }
    let Ok(discovered) = discover(runtime) else {
        return;
    };
    let Some(pane) = discovered.panes.iter().find(|pane| {
        discovered.workspace_id == namespace.space_id.as_str()
            && pane.pane_id == candidate.pane_id
            && pane.agent_session_id() == Some(&candidate.agent_session_id)
    }) else {
        return;
    };
    let Some(agent) = crate::integration::pane_agent_runtime(pane) else {
        return;
    };
    if let Ok(screen) = read_screen(runtime, &candidate.pane_id)
        && box_holds_pointer(&screen, agent, prompt)
        && finished() == Ok(false)
    {
        let _ = effects.submit_prompt(runtime.mux);
        let _ = wait_for_hook(runtime.clock, finished);
    }
}

fn box_holds_pointer(screen: &str, agent: crate::AgentRuntime, prompt: &str) -> bool {
    let lines = cells(screen);
    let Some(Found::Box { held, .. }) = find_box(&lines, agent) else {
        return false;
    };
    let text: String = typed(&held).collect();
    text == prompt
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
        || paste_placeholder(&text, prompt)
}

fn paste_placeholder(text: &str, prompt: &str) -> bool {
    let Some(inner) = text
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return false;
    };
    if let Some(rest) = inner.strip_prefix("Pastedtext#") {
        let Some((number, lines)) = rest.split_once('+') else {
            return false;
        };
        return !number.is_empty()
            && number.bytes().all(|ch| ch.is_ascii_digit())
            && lines
                .strip_suffix("lines")
                .and_then(|n| n.parse::<usize>().ok())
                == Some(prompt.lines().count());
    }
    inner
        .strip_prefix("PastedContent")
        .and_then(|rest| rest.strip_suffix("chars"))
        .and_then(|n| n.parse::<usize>().ok())
        == Some(prompt.chars().count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct WaitClock(Cell<u64>);
    impl Clock for WaitClock {
        fn now_unix_ms(&self) -> u64 {
            self.0.get()
        }
        fn wait_ms(&self, ms: u64) {
            self.0.set(self.0.get() + ms);
        }
    }

    fn candidate() -> DispatchCandidate {
        DispatchCandidate {
            alias: "recipient".into(),
            delivery_id: crate::DeliveryId::new("delivery"),
            pane_type: crate::PaneType::Agent,
            address_id: crate::PaneAddressId::new("address"),
            binding_id: crate::PaneBindingId::new("binding"),
            pane_id: "pane".into(),
            agent_session_id: crate::AgentSessionId::new("session"),
            registration_id: "registration".into(),
            message_id: crate::MessageId::new("message"),
            retry_of_attempt_id: None,
            settled_delay_ms: 0,
        }
    }

    #[test]
    fn a_store_open_fault_leaves_confirmation_unconfirmed_without_input() {
        let root = std::env::temp_dir().join(format!(
            "namedrop-confirmation-store-{}",
            std::process::id()
        ));
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(root.join("namedrop.sqlite3"), "not sqlite").unwrap();
        let mux = crate::mux::fake::FakeMux::world()
            .space("space")
            .pane("pane")
            .claude()
            .idle()
            .build();
        let clock = WaitClock(Cell::new(0));
        let runtime = LifecycleRuntime {
            state_directory: &root,
            home_directory: None,
            agent_config: Default::default(),
            cwd: &root,
            workspace_id: Some("space"),
            current_pane_id: None,
            session_socket_id: "socket",
            mux: &mux,
            clock: &clock,
            ids: &(),
        };
        let pane = crate::DiscoveredPane {
            pane_id: "pane".into(),
            terminal_id: "terminal".into(),
            tab_id: "tab".into(),
            workspace_id: "space".into(),
            cwd: None,
            pane_label: None,
            agent: Some(crate::mux::AgentIdentity {
                kind: crate::mux::AgentKind::Known(crate::AgentRuntime::ClaudeCode),
                label: None,
                session: crate::mux::SessionClaim::Reported(crate::AgentSessionId::new("session")),
            }),
            agent_status: Some(AgentState::Idle),
            idle_state_label: None,
        };
        mux.set_screen("pane", Some("an unseen composer"));
        let reach = agent_wait(&runtime, &pane).unwrap();
        assert!(
            matches!(reach, AgentWait::ConfirmationStore(..)),
            "{reach:?}"
        );
        let mut report = DrainReport::default();
        report.note_draft(&Reach::Waits(reach), &candidate().address_id, &candidate());
        assert!(report.needs_mailbox_worker());
        let effects = crate::pane_effects::PaneEffects::acquire(&root, "socket", "pane").unwrap();
        confirm(
            &runtime,
            &StateNamespace::for_space("socket", "space"),
            &candidate(),
            &DeliveryAttemptId::new("attempt"),
            "pointer",
            &effects,
        );
        assert!(mux.attempts().is_empty());
        assert_eq!(clock.0.get(), 0);
        drop(effects);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_hook_seen_in_time_ends_the_wait_immediately() {
        let clock = WaitClock(Cell::new(0));
        assert!(wait_for_hook(&clock, || Ok(clock.0.get() == 200)).unwrap());
        assert_eq!(clock.0.get(), 200);
        assert!(wait_for_hook(&clock, || Ok(true)).unwrap());
        assert_eq!(clock.0.get(), 200);
    }

    #[test]
    fn an_unseen_hook_waits_only_until_the_deadline() {
        let clock = WaitClock(Cell::new(0));
        assert!(!wait_for_hook(&clock, || Ok(false)).unwrap());
        assert_eq!(clock.0.get(), WAIT_MS);
    }

    #[test]
    fn the_recorded_paste_placeholders_allow_enter() {
        for (agent, screen) in [
            (
                crate::AgentRuntime::ClaudeCode,
                include_str!(
                    "../../tests/fixtures/between-turns/claude-2.1.322-paste-placeholder.ansi"
                ),
            ),
            (
                crate::AgentRuntime::Codex,
                include_str!(
                    "../../tests/fixtures/between-turns/codex-0.167.0-paste-placeholder.ansi"
                ),
            ),
        ] {
            let prompt = if agent == crate::AgentRuntime::ClaudeCode {
                vec!["pointer"; 19].join("\n")
            } else {
                "p".repeat(2870)
            };
            assert!(box_holds_pointer(screen, agent, &prompt));
            assert!(!box_holds_pointer(screen, agent, "Namedrop message nonce"));
        }
    }

    #[test]
    fn only_the_pointer_or_a_paste_placeholder_allows_enter() {
        for (agent, open, close) in [
            (crate::AgentRuntime::ClaudeCode, "────\n❯ ", "\n────"),
            (crate::AgentRuntime::Codex, "› ", "\n\n"),
            (
                crate::AgentRuntime::Antigravity,
                "────\n> ",
                "\n────\n? for shortcuts",
            ),
        ] {
            for (held, expected) in [
                ("Namedrop message nonce", true),
                ("Namedrop\n  message nonce", true),
                ("[Pasted text #12]", false),
                ("[Pasted text #1 +19 lines]", false),
                ("[Pasted Content 2870 chars]", false),
                ("[Pasted text #]", false),
                ("draft [Pasted text #12]", false),
                ("draft Namedrop message nonce", false),
                ("Namedrop message other", false),
                ("", false),
            ] {
                assert_eq!(
                    box_holds_pointer(
                        &format!("{open}{held}{close}"),
                        agent,
                        "Namedrop message nonce"
                    ),
                    expected,
                    "{agent:?}: {held}"
                );
            }
        }
    }
}
