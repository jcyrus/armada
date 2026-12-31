//! Agent adapters for Armada.
//!
//! An adapter is how Armada learns what an agent is doing: which sessions are
//! running, and what each has done. They all answer in the same terms, so
//! nothing above this crate has to know that one agent keeps a registry,
//! another a lock file, and a third neither.
//!
//! What they *can* say differs, and is reported as missing rather than guessed.

#![forbid(unsafe_code)]

pub mod activity;
pub mod antigravity;
pub mod claude_code;
pub mod codex;
pub mod limits;
pub mod system;
pub mod time;
pub mod transcript;

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use transcript::TranscriptReader;

/// A coding agent Armada knows how to observe.
pub trait Agent: Send {
    /// How it is named on screen, which is also the command that starts it.
    fn name(&self) -> &'static str;

    /// Every session open on this machine now. Called every few seconds.
    fn discover(&mut self) -> Vec<Found>;

    /// Follows what one session does.
    fn transcript(&self, session: &str) -> TranscriptReader;

    /// The subagents a session has had lately. Called after `discover`, and as
    /// often. Empty for agents that Armada cannot tell this of.
    fn subagents(&mut self, _session: &str) -> Vec<Subagent> {
        Vec::new()
    }

    /// Follows what one of those does.
    fn subagent_transcript(&self, _session: &str, id: &str) -> TranscriptReader {
        self.transcript(id)
    }
}

/// How long after it last did something a subagent is still of interest.
pub const SUBAGENT_RECENT: Duration = Duration::from_secs(30 * 60);

/// An agent that a session has set to work on something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subagent {
    pub id: String,
    /// What it was asked to do, in a few words.
    pub name: Option<String>,
    /// What sort of agent it is.
    pub kind: Option<String>,
    pub started: SystemTime,
    /// The agent says that it is done. Not every one gets this said of it, so
    /// its transcript has to be asked as well.
    pub finished: bool,
}

/// Every agent Armada supports.
pub fn agents() -> Vec<Box<dyn Agent>> {
    vec![
        Box::new(claude_code::ClaudeCode),
        Box::<codex::Codex>::default(),
        Box::<antigravity::Antigravity>::default(),
    ]
}

/// A session some agent has open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The agent's [`Agent::name`].
    pub agent: &'static str,
    /// Identifies the row for as long as it lasts, unlike `session`, which
    /// some agents replace when a conversation is cleared.
    pub key: String,
    /// The agent's id for the conversation, which hooks and transcripts use.
    /// `None` when it has not started one, or it cannot be told which it is.
    pub session: Option<String>,
    pub label: String,
    pub pid: Option<i32>,
    pub cwd: Option<PathBuf>,
    /// What the agent itself says it is doing, if it publishes that.
    pub status: Option<String>,
    pub needs_you: bool,
    /// When the agent last said that it was busy, if it does.
    pub busy_since: Option<SystemTime>,
}

/// The user's home directory, or the current one if there is none to be had.
fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// Compact durations for a table: `4s`, `12m`, `3h`.
pub fn short_duration(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else {
        format!("{}h", secs / 3600)
    }
}
