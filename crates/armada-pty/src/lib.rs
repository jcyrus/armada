//! PTY vessel management for Armada.
//!
//! # The invariant this crate exists to protect
//!
//! The PTY reader path is hard-realtime. If anything downstream of `read()` can
//! block, the kernel PTY buffer fills, the child blocks in `write()`, and the
//! supervised agent freezes mid-tool-call. The reader therefore drains
//! unconditionally and never waits on a consumer — see [`OutputSink`].
//!
//! That splits the stream into two halves with different loss rules:
//!
//! | path | lossy? | why |
//! |---|---|---|
//! | PTY read → terminal emulator | **never** | byte loss corrupts grid state irrecoverably |
//! | grid → frame emission | yes | a dropped delta is repaired by the next keyframe |
//! | raw ring buffer | yes, at the tail | discarding *old* bytes is fine |
//!
//! Because the parse path must be lossless, the emulator runs inline on the
//! reader thread — it cannot be decoupled behind a lossy queue. Parser
//! throughput therefore gates read throughput directly, which is why `vt100`'s
//! speed was measured before it was adopted.
//!
//! # Platform notes
//!
//! - Child exit surfaces as `Ok(0)` on macOS but `EIO` on Linux. Both mean gone.
//! - Signals go to the process *group*, never a bare pid, so that grandchildren
//!   (an agent's `npm run dev`) do not outlive the vessel.
//! - Exit status comes from `waitpid`, not `portable_pty::Child::wait`, because
//!   the latter reports signals only as a locale-dependent name string.

#![forbid(unsafe_code)]

mod error;
mod grid;
mod proc;
mod registry;
mod ring;
mod shared;
mod sink;
mod vessel;

pub use error::{Result, VesselError};
pub use grid::{DEFAULT_SCROLLBACK, Grid};
pub use proc::is_alive;
pub use registry::VesselRegistry;
pub use ring::{DEFAULT_CAPACITY, RingBuffer};
pub use shared::{GridSink, SharedGrid};
pub use sink::{NullSink, OutputSink};
pub use vessel::{Vessel, VesselSpec};

pub use armada_core::{ExitReason, FrameKind, Geometry, TermFrame, VesselId};

/// The terminal emulator, for reading cells through [`SharedGrid::read`].
pub use vt100;
