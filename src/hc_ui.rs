//! Herdr app installation. No installer operation starts a core or app.
pub mod install;
pub use install::run_install;
pub mod dock;
