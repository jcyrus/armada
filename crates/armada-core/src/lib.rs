//! Core domain types for Armada.
//!
//! This crate is deliberately free of I/O dependencies. Everything that talks
//! to a socket, a PTY, or a terminal lives elsewhere and depends on this.
//! Keeping it that way is what stops `armada-proto` (and therefore the TUI and
//! the hook binary) from transitively pulling in `portable-pty`.

#![forbid(unsafe_code)]

mod exit;
mod frame;
mod geometry;
mod ids;

pub use exit::ExitReason;
pub use frame::{FrameKind, TermFrame};
pub use geometry::Geometry;
pub use ids::VesselId;
