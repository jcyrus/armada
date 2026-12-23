//! Antigravity (`agy`) adapter.
//!
//! Currently discovery only: which conversations are running, where, and what
//! was last asked of them. `agy` has a hook system of its own — richer than
//! Claude Code's, with `deny`/`ask`/`force_ask` and an `overwrite` that can
//! rewrite a command's arguments — but no way to inject hook config per
//! session. Armada does not gate (ADR 005), so only observing it is of interest.

mod sessions;

pub use sessions::{AgySession, Discoverer, default_history_path, default_presence_dir};
