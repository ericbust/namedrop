use super::*;

const POLL_MS: u64 = 100;
const WAIT_MS: u64 = 2_500;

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
) -> Result<(), String>
where
    M: crate::mux::Mux,
    C: Clock,
{
    let mut store = StateStore::open_read_only(runtime.state_directory)
        .map_err(|error| error.to_string())?
        .ok_or("delivery state is unavailable")?;
    let mut finished = || {
        store
            .transaction(|tx| {
                Ok(tx.delivery_attempt_state(namespace, attempt)? != DeliveryState::Submitted)
            })
            .map_err(|error| error.to_string())
    };
    if wait_for_hook(runtime.clock, &mut finished)? {
        return Ok(());
    }
    let discovered = discover(runtime)?;
    let Some(pane) = discovered.panes.iter().find(|pane| {
        discovered.workspace_id == namespace.space_id.as_str()
            && pane.pane_id == candidate.pane_id
            && pane.agent_session_id() == Some(&candidate.agent_session_id)
    }) else {
        return Ok(());
    };
    let Some(agent) = crate::integration::pane_agent_runtime(pane) else {
        return Ok(());
    };
    if let Ok(screen) = read_screen(runtime, &candidate.pane_id)
        && box_holds_pointer(&screen, agent, prompt)
        && !finished()?
    {
        let _ = effects.submit_prompt(runtime.mux);
        wait_for_hook(runtime.clock, finished)?;
    }
    Ok(())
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
        || paste_placeholder(&text)
}

fn paste_placeholder(text: &str) -> bool {
    let digits = |value: &str| !value.is_empty() && value.bytes().all(|ch| ch.is_ascii_digit());
    let Some(inner) = text
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return false;
    };
    if let Some(rest) = inner.strip_prefix("Pastedtext#") {
        let (number, lines) = rest
            .split_once('+')
            .map_or((rest, None), |(number, lines)| (number, Some(lines)));
        return digits(number)
            && lines.is_none_or(|lines| lines.strip_suffix("lines").is_some_and(digits));
    }
    inner
        .strip_prefix("PastedContent")
        .and_then(|rest| rest.strip_suffix("chars"))
        .is_some_and(digits)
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
            assert!(box_holds_pointer(screen, agent, "Namedrop message nonce"));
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
                ("[Pasted text #12]", true),
                ("[Pasted text #1 +19 lines]", true),
                ("[Pasted Content 2870 chars]", true),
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
