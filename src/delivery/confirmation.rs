use super::*;

const POLL_MS: u64 = 100;
const WAIT_MS: u64 = 2_500;
pub(super) const WINDOW_MS: u64 = WAIT_MS * 2;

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
    let Ok(effects) = crate::pane_effects::PaneEffects::acquire(
        runtime.state_directory,
        runtime.session_socket_id,
        &candidate.pane_id,
    ) else {
        return;
    };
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
    if opening(pane, || {
        crate::turn_phase::read(
            runtime.state_directory,
            runtime.session_socket_id,
            candidate.agent_session_id.as_str(),
        )
    }) == Opening::Closed
    {
        return;
    }
    let Some(agent) = crate::integration::pane_agent_runtime(pane) else {
        return;
    };
    if let Ok(screen) = read_screen(runtime, &candidate.pane_id)
        && box_holds_pointer(&screen, agent, prompt)
        && finished() == Ok(false)
    {
        let _ = effects.submit_prompt(runtime.mux);
        drop(effects);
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
    fn recorded_paste_placeholders_do_not_identify_a_pointer() {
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
            assert!(!box_holds_pointer(screen, agent, &prompt));
            assert!(!box_holds_pointer(screen, agent, "Namedrop message nonce"));
        }
    }

    #[test]
    fn only_the_visible_pointer_allows_enter() {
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
