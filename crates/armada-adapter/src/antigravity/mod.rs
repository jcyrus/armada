//! Antigravity (`agy`) adapter.
//!
//! `agy` publishes no list of its sessions, but holds a lock per conversation
//! for as long as one is open, and writes down every step of each.

mod sessions;
mod transcript;

use std::collections::{HashMap, HashSet};

pub use sessions::{AgySession, Discoverer, agy_root, default_history_path, default_presence_dir};
pub use transcript::transcript_in;

use crate::transcript::TranscriptReader;
use crate::{Agent, Found, system};

#[derive(Default)]
pub struct Antigravity {
    conversations: Discoverer,
    /// Which process has each conversation open.
    pids: HashMap<String, i32>,
    /// Conversations already asked about, so that one which cannot be matched
    /// is not asked about again every few seconds.
    asked: HashSet<String>,
}

impl Antigravity {
    fn find_pids(&mut self, open: &[AgySession]) {
        let open: HashSet<&str> = open.iter().map(|s| s.conversation_id.as_str()).collect();
        self.pids.retain(|id, _| open.contains(id.as_str()));
        self.asked.retain(|id| open.contains(id.as_str()));

        let new: Vec<&str> = open
            .into_iter()
            .filter(|id| !self.asked.contains(*id))
            .collect();
        let dir = default_presence_dir();
        let files: Vec<_> = new
            .iter()
            .map(|id| dir.join(format!("{id}.lock")))
            .collect();
        for (file, pid) in system::holders(&files) {
            if let Some(id) = file.file_stem() {
                self.pids.insert(id.to_string_lossy().into_owned(), pid);
            }
        }
        self.asked.extend(new.into_iter().map(String::from));
    }
}

impl Agent for Antigravity {
    fn name(&self) -> &'static str {
        "agy"
    }

    fn discover(&mut self) -> Vec<Found> {
        let open = self.conversations.discover();
        self.find_pids(&open);
        open.into_iter()
            .map(|session| Found {
                agent: self.name(),
                key: session.conversation_id.clone(),
                label: session.label(),
                pid: self.pids.get(&session.conversation_id).copied(),
                // Its transcript says more, once that has been read.
                status: None,
                needs_you: false,
                busy_since: None,
                cwd: session.workspace,
                session: Some(session.conversation_id),
            })
            .collect()
    }

    fn transcript(&self, session: &str) -> TranscriptReader {
        transcript_in(session, agy_root().join("brain"))
    }
}
