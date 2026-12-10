//! Direct JSON-RPC adapter for the Herdr app's core.
mod act;
pub(crate) mod binding;
pub(crate) mod events;
mod input;
pub(crate) mod local;
mod paint;
pub(crate) mod popups;
mod read;
pub(crate) mod rpc;
pub(crate) mod wire;
use super::*;

use std::{
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};
pub(crate) struct HcMux {
    socket: rpc::Socket,
    endpoint: Endpoint,
}
pub(super) fn connect(
    _state: &Path,
    endpoint: &Endpoint,
    budget: Budget,
    cancelled: Arc<AtomicBool>,
    inherited_socket: Option<&Path>,
) -> Result<Arc<dyn Mux>, MuxError> {
    let path = match endpoint.unix_socket().or(inherited_socket) {
        Some(path) => path.to_owned(),
        None => {
            local::resolve_socket(|name| std::env::var_os(name)).map_err(MuxError::Unavailable)?
        }
    };
    let socket = rpc::Socket::new(path, budget, cancelled);
    let status = socket.server_status()?;
    if status.core.id.is_empty() {
        return Err(MuxError::Protocol("Herdr app core has no id".into()));
    }
    let canonical = Endpoint::parse(&format!("{HC_SCHEME}{}", status.core.id));
    if endpoint.unix_socket().is_none() && endpoint != &canonical {
        return Err(MuxError::Unavailable(
            "Herdr app core identity changed".into(),
        ));
    }
    Ok(Arc::new(HcMux {
        socket,
        endpoint: canonical,
    }))
}
impl MuxAct for HcMux {
    fn apply(&self, effect: &Effect) -> Result<Applied, MuxError> {
        if let Effect::OpenPopup(popup) = effect {
            crate::hc_bridge::ensure(Path::new(&popup.state_dir), self)
                .map_err(MuxError::Unavailable)?;
        }
        act::apply(self, effect)
    }
    fn open_space(&self, cwd: &str, label: &str) -> Result<NewSpace, MuxError> {
        act::open_space(self, cwd, label)
    }
    fn open_tab(&self, space: &crate::SpaceId, cwd: &str, label: &str) -> Result<NewTab, MuxError> {
        act::open_tab(self, space, cwd, label)
    }
    fn close(&self, closing: &Closing) -> Result<(), MuxError> {
        act::close(self, closing)
    }
}
impl MuxInput for HcMux {
    fn deliver(&self, input: PaneInput<'_>) -> InputOutcome {
        self.send_input(input.pane(), input.kind(), input.hc_note_owner())
    }
}
