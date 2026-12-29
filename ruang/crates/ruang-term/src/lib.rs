//! Terminal emulation shared by the daemon and the app.
//!
//! The daemon keeps one [`Emulator`] per session, so programs get answers to
//! their queries while no window is open. When an app attaches it is sent a
//! [`Emulator::snapshot`], and from then on the program's raw output.

mod emulator;
mod keys;
mod snapshot;

pub use alacritty_terminal;
pub use emulator::{Emulator, TermEvent};
pub use keys::{KeyMods, MouseAction, encode_key, encode_mouse, encode_paste};
