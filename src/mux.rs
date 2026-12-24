//! The terminal multiplexer port: what Namedrop asks of Herdr or Rex, in
//! panes, spaces, and prompts rather than command arguments.

mod effect;
mod event;
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod fake;
pub mod gate;
pub(crate) mod hc;
pub mod herdr;
pub mod home;
mod input;
mod model;
mod ports;
pub(crate) mod processes;
pub(crate) mod rex;

pub use effect::*;
pub use event::*;
pub use input::*;
pub use model::*;
pub use ports::*;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

/// The one way to reach the multiplexer an endpoint names. Each command keeps
/// to `budget` and stops once `cancelled` is set. A Rex connection reads its
/// session bindings from the state directory `state`.
pub fn connect(
    state: &Path,
    endpoint: &Endpoint,
    budget: Budget,
    cancelled: Arc<AtomicBool>,
) -> Result<Arc<dyn Mux>, MuxError> {
    match endpoint.kind {
        MuxKind::Herdr => Ok(herdr::connect(Some(&endpoint.key), budget, cancelled)),
        MuxKind::Rex => rex::connect(state, endpoint, budget, cancelled),
        MuxKind::Hc => hc::connect(state, endpoint, budget, cancelled, None),
    }
}

/// A foreground connection, with socket configuration from its inherited
/// environment. Explicit socket endpoints take precedence over that context.
pub fn connect_inherited(
    state: &Path,
    endpoint: &Endpoint,
    budget: Budget,
    cancelled: Arc<AtomicBool>,
    inherited: &dyn home::Inherited,
) -> Result<Arc<dyn Mux>, MuxError> {
    match endpoint.kind {
        MuxKind::Hc => {
            let socket = match endpoint.unix_socket() {
                Some(socket) => socket.to_owned(),
                None => home::hc_socket(inherited).map_err(MuxError::Unavailable)?,
            };
            hc::connect(state, endpoint, budget, cancelled, Some(&socket))
        }
        MuxKind::Herdr | MuxKind::Rex => connect(state, endpoint, budget, cancelled),
    }
}

/// `connect` for code that is handed a `MuxConnector`, such as the dashboard,
/// for the state directory it serves.
pub struct Connector {
    state: PathBuf,
}

impl Connector {
    pub fn new(state: &Path) -> Self {
        Self {
            state: state.to_owned(),
        }
    }
}

impl MuxConnector for Connector {
    fn connect(
        &self,
        endpoint: &str,
        budget: Budget,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Arc<dyn Mux>, MuxError> {
        connect(&self.state, &Endpoint::parse(endpoint), budget, cancelled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "only with the private hosts started by tests/herdr_windows_live.py"]
    fn windows_live_herdr() {
        use crate::pane_effects::{InputOwner, PaneEffects};
        use std::{
            env,
            time::{Duration, Instant},
        };
        let state = std::path::PathBuf::from(env::var_os("NAMEDROP_STATE_DIR").unwrap());
        let pane = PaneId::new(env::var("ND_TEST_PANE").unwrap());
        let endpoint = Endpoint::parse(&env::var("ND_TEST_ENDPOINT").unwrap());
        let host = connect(&state, &endpoint, Budget::ADAPTER_DEFAULT, Arc::default()).unwrap();
        let pid: u32 = env::var("ND_TEST_PID").unwrap().parse().unwrap();
        let timeout = Duration::from_secs(1);
        let path = endpoint.unix_socket().unwrap();
        match endpoint.kind {
            MuxKind::Hc => {
                assert_eq!(hc::local::peer_within(path, timeout).unwrap(), pid);
                assert_eq!(host.endpoint().key, env::var("ND_TEST_CORE").unwrap());
                if env::var_os("ND_TEST_WINDOW").is_some() {
                    let cwd = state.to_str().unwrap();
                    let space = host.open_space(cwd, "private-space").unwrap();
                    let tab = host.open_tab(&space.space, cwd, "private-tab").unwrap();
                    assert_ne!(space.pane.id, tab.pane.id);
                    let survey = host.survey(Scope::All, Depth::Panes).unwrap();
                    assert!(survey.spaces.iter().any(
                        |s| s.id == space.space && s.panes.iter().any(|p| p.id == tab.pane.id)
                    ));
                    host.close(&Closing::Tab(tab.tab)).unwrap();
                    host.close(&Closing::Space(space.space)).unwrap();
                }
                let bad = Endpoint::parse("hc:wrong-identity");
                assert!(connect(&state, &bad, Budget::ADAPTER_DEFAULT, Arc::default()).is_err());
            }
            MuxKind::Herdr => {
                assert_eq!(
                    crate::platform::net::LocalStream::connect_herdr(path, timeout)
                        .unwrap()
                        .server_pid()
                        .unwrap(),
                    pid
                );
                let survey = host.survey(Scope::All, Depth::Panes).unwrap();
                let target = survey
                    .spaces
                    .iter()
                    .flat_map(|s| &s.panes)
                    .find(|p| p.id == pane)
                    .unwrap();
                let namespace =
                    crate::StateNamespace::for_space(&endpoint.key, target.space.as_str());
                let attribution =
                    crate::MutationAttribution::new(crate::ActorKind::Plugin, "test", 10);
                let peek = state.join("peek-fixture");
                crate::StateStore::open(&peek)
                    .unwrap()
                    .transaction(|tx| {
                        tx.activate_worktree(&namespace, &attribution)?;
                        let address = crate::PaneAddressDraft {
                            id: crate::PaneAddressId::new("address-a"),
                            role_id: crate::PaneRoleId::new("role-a"),
                            role_name: "observer".into(),
                            role_description: "private observer".into(),
                            alias: "observer".into(),
                        };
                        tx.create_pane_address(&namespace, &address, &attribution)?;
                        tx.bind_pane(
                            &namespace,
                            &crate::PaneBindingId::new("binding-a"),
                            &address.id,
                            pane.as_str(),
                            &attribution,
                        )?;
                        Ok(())
                    })
                    .unwrap();
                std::fs::write(
                    peek.join("space-key"),
                    crate::dashboard::snapshot::SpaceKey::of(&namespace).as_str(),
                )
                .unwrap();
            }
            MuxKind::Rex => unreachable!(),
        }
        if let Ok(runtime) = env::var("ND_TEST_RUNTIME") {
            let effects =
                PaneEffects::acquire(&state, &host.endpoint().key, pane.as_str()).unwrap();
            let send = |session: &str, text: &str| {
                let expected = AgentIdentity {
                    kind: AgentKind::Known(crate::AgentRuntime::parse(&runtime).unwrap()),
                    label: None,
                    session: SessionClaim::Reported(crate::AgentSessionId::new(session)),
                };
                effects.prompt(
                    &host,
                    &InputOwner::Other,
                    PromptRequest {
                        expect: &expected,
                        text,
                        between_turns: None,
                    },
                )
            };
            assert!(matches!(
                send("wrong", "unexpected"),
                InputOutcome::Declined(..)
            ));
            assert_eq!(send("private", "accepted"), InputOutcome::Delivered);
            return;
        }
        let process = host.process(&pane).unwrap();
        assert!(
            process.shell_pid.is_some() || !process.foreground_pids.is_empty(),
            "{process:?}"
        );
        let effects = PaneEffects::acquire(&state, &host.endpoint().key, pane.as_str()).unwrap();
        assert_eq!(
            effects.run_terminal(&host, &InputOwner::Other, "echo namedrop-herdr-ok"),
            InputOutcome::Delivered
        );
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let screen = host
                .screen(
                    &pane,
                    ScreenRequest {
                        lines: 80,
                        wrap: Wrap::AsDrawn,
                        style: Style::Plain,
                    },
                )
                .unwrap();
            if screen
                .text
                .lines()
                .any(|line| line.trim() == "namedrop-herdr-ok")
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "no output from the private shell"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    #[cfg_attr(windows, ignore = "its fixtures are Unix absolute paths")]
    fn each_endpoint_connects_to_the_multiplexer_its_kind_names() {
        let state = Path::new("/nonexistent-state");
        let connector = Connector::new(state);
        for endpoint in ["/tmp/h.sock", "rex:/tmp/r.sock"] {
            for connected in [
                connect(
                    state,
                    &Endpoint::parse(endpoint),
                    Budget::ADAPTER_DEFAULT,
                    Arc::default(),
                ),
                connector.connect(endpoint, Budget::ADAPTER_DEFAULT, Arc::default()),
            ] {
                assert_eq!(
                    connected.map(|mux| mux.endpoint().clone()).ok(),
                    Some(Endpoint::parse(endpoint))
                );
            }
        }
        assert_eq!(
            connect(
                state,
                &Endpoint::parse("rex:r.sock"),
                Budget::ADAPTER_DEFAULT,
                Arc::default()
            )
            .map(|_| ()),
            Err(MuxError::Unavailable(
                "rex:r.sock names no Rex server's Unix socket".into()
            ))
        );
    }

    /// Nothing is dialed until a port call, and a call to a socket nothing
    /// serves fails without a Herdr command.
    #[test]
    #[cfg_attr(windows, ignore = "its fixtures are Unix absolute paths")]
    fn a_rex_connection_reaches_rex_and_never_herdr() {
        let state = Path::new("/nonexistent-state");
        let rex = connect(
            state,
            &Endpoint::parse("rex:/nonexistent-namedrop-rex.sock"),
            Budget::ADAPTER_DEFAULT,
            Arc::default(),
        )
        .unwrap();
        assert!(matches!(
            rex.survey(Scope::All, Depth::Spaces),
            Err(MuxError::Unavailable(why)) if why.starts_with("could not reach Rex at /nonexistent-namedrop-rex.sock")
        ));
    }
}
