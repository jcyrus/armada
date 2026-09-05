//! Agent adapters for Armada.
//!
//! An adapter is how Armada learns what an agent is doing. Each one declares
//! its *fidelity*, and the UI must render that distinction honestly: a vessel
//! whose state is inferred from scraped output can never be presented the same
//! way as one whose state came from a tool-use hook.

#![forbid(unsafe_code)]

pub mod antigravity;
pub mod claude_code;
