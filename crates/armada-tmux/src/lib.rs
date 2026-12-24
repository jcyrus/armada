//! What Armada needs from tmux, in two parts.
//!
//! - [`Server`] on a **private socket** hosts the agents Armada starts. They
//!   outlive the cockpit, which attaches to them like any other client. The
//!   user's own tmux server and configuration are not involved.
//! - [`Server::users`] with a [`Lens`] is a window onto panes in the **user's**
//!   server: it can show one and type into it, and changes nothing else. In
//!   particular it never resizes a pane, which may be open somewhere else.
//!
//! Everything goes through the `tmux` command. Arguments are passed as an
//! argument vector, never through a shell.

#![forbid(unsafe_code)]

mod keys;
mod lens;
mod server;

pub use keys::KeyInput;
pub use lens::{Lens, LensEvent, Target};
pub use server::{Hosted, NewSession, Pane, Server};
