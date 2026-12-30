//! Holds the sessions of a host, so that they outlive the app.

pub mod agents;
pub mod files;
pub mod git;
pub mod hook;
pub mod live;
pub mod projects;
pub mod server;
pub mod service;
pub mod session;
pub mod transcript;
pub mod watch;

/// The version with the build it is from, which the app compares with the
/// daemon it brings along.
pub fn version() -> String {
    match option_env!("RUANG_BUILD") {
        Some(build) => format!("{}+{build}", env!("CARGO_PKG_VERSION")),
        None => env!("CARGO_PKG_VERSION").to_owned(),
    }
}
