//! Antigravity (`agy`) adapter.
//!
//! Currently discovery only: which conversations are running, where, and what
//! was last asked of them. `agy` has a hook system of its own — richer than
//! Claude Code's, with `deny`/`ask`/`force_ask` and an `overwrite` that can
//! rewrite a command's arguments — but no way to inject hook config per
//! session, so gating it would mean writing to shared config. That is a
//! separate decision and has not been taken.

mod sessions;

pub use sessions::{AgySession, default_history_path, default_presence_dir, discover, discover_in};
