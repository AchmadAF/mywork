//! Holds the sessions of a host, so that they outlive the app.

pub mod agents;
pub mod files;
pub mod git;
pub mod hook;
pub mod server;
pub mod service;
pub mod session;
pub mod transcript;
pub mod watch;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
