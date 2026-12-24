use super::{AgentIdentity, Key};

#[derive(Clone, Copy, Debug)]
pub struct PromptRequest<'a> {
    /// The agent the caller verified under the pane lock.
    pub expect: &'a AgentIdentity,
    pub text: &'a str,
    /// The agent's own record of its turns, when it reports `working` only
    /// because work it left in the background runs on. `None` for an agent
    /// that must report a status that takes a prompt.
    pub between_turns: Option<&'a dyn TurnRecord>,
}

/// What an agent's hooks recorded about its turns. Its status stays `working`
/// from one turn to the next while its background work runs, so the status can
/// neither admit a prompt nor confirm one.
pub trait TurnRecord: std::fmt::Debug {
    /// The turn the caller saw end is still the last one.
    fn ended(&self) -> bool;
    /// A prompt has started a turn since.
    fn started(&self) -> bool;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Recipient {
    /// The agent's prompt box.
    Agent,
    /// The raw terminal.
    Pane,
}

#[derive(Clone, Copy, Debug)]
pub enum InputKind<'a> {
    Prompt(PromptRequest<'a>),
    /// A line typed and submitted into a shell.
    Line(&'a str),
    Keys {
        recipient: Recipient,
        keys: &'a [Key],
    },
}

/// Each failure keeps the multiplexer's own words, so a caller that reports
/// one says what it said before.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InputOutcome {
    Delivered,
    /// Nothing was typed, so the input can be queued again.
    Declined(Retry, String),
    /// Nothing was typed, and the same input cannot succeed later.
    Refused(String),
    /// The input may have reached the pane. It is never sent again.
    Ambiguous(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Retry {
    /// A status event will wake the drain.
    OnEvent,
    /// No event will come, so retry on a timer.
    AfterDelay,
}
