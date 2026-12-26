//! Codex adapter.
//!
//! Codex records a session ("thread") as a *rollout* file and locks its id
//! while it is open. What it does not record is which terminal has it open, and
//! the lock does not settle that either: sessions normally run in a background
//! server they all share, and only some hold their own. So a terminal is looked
//! for first, and matched to a thread afterwards.

mod messages;
mod rollout;
mod threads;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub use messages::Message;
pub use rollout::{Rollouts, transcript_in};
pub use threads::{Terminal, Thread, assign};

use crate::system::{self, Process};
use crate::transcript::TranscriptReader;
use crate::{Agent, Found, Subagent};

pub fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .filter(|d| !d.is_empty())
        .map_or_else(|| crate::home().join(".codex"), PathBuf::from)
}

/// A thread that a session opened for a subagent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Helper {
    /// The sessions it is working for: the first, and the one that asked.
    pub of: Vec<String>,
    pub subagent: Subagent,
}

pub struct Codex {
    home: PathBuf,
    /// When Codex last opened or closed something, as of the last look.
    stamp: Option<[Option<SystemTime>; 2]>,
    /// The processes below are looked for once more after a change, as one can
    /// be seen before it is ready.
    settle: bool,
    terminals: Vec<Terminal>,
    /// Which process holds each open thread.
    holders: HashMap<String, i32>,
    /// Open threads that have been written to, by id.
    threads: HashMap<String, Thread>,
    /// Those opened for subagents. Kept apart, as no terminal shows one.
    helpers: HashMap<String, Helper>,
    /// The thread last matched to each terminal, by process.
    matched: HashMap<i32, String>,
}

impl Default for Codex {
    fn default() -> Self {
        Self {
            home: codex_home(),
            stamp: None,
            settle: false,
            terminals: Vec::new(),
            holders: HashMap::new(),
            threads: HashMap::new(),
            helpers: HashMap::new(),
            matched: HashMap::new(),
        }
    }
}

impl Codex {
    fn locks(&self) -> PathBuf {
        self.home.join("thread-writer-locks")
    }

    /// Look at what is running, but only after Codex has touched the
    /// directories where it notes a terminal or a thread coming and going.
    /// Listing processes is far too expensive to do every few seconds.
    fn look(&mut self) {
        let modified = |p: PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let stamp = [modified(self.locks()), modified(self.home.join("log/tui"))];
        let changed = self.stamp != Some(stamp);
        if !changed && !self.settle {
            self.terminals.retain(|t| system::is_alive(t.pid));
            return;
        }
        self.stamp = Some(stamp);
        self.settle = changed && stamp != [None, None];
        if stamp == [None, None] {
            self.terminals.clear();
            return;
        }

        let running: Vec<Process> = system::in_terminals("codex")
            .into_iter()
            .filter(|p| is_session(&p.args))
            .collect();
        let pids: Vec<i32> = running.iter().map(|p| p.pid).collect();
        let dirs = system::working_dirs(&pids);
        let now = SystemTime::now();
        self.terminals = running
            .into_iter()
            .map(|p| Terminal {
                pid: p.pid,
                cwd: dirs.get(&p.pid).cloned(),
                started: now.checked_sub(p.age).unwrap_or(now),
            })
            .collect();
        self.terminals.sort_by_key(|t| (t.started, t.pid));

        let locks = self.locks();
        let files: Vec<PathBuf> = system::held_locks(&locks)
            .iter()
            .map(|id| locks.join(format!("{id}.lock")))
            .collect();
        self.holders = system::holders(&files)
            .into_iter()
            .filter_map(|(file, pid)| Some((file.file_stem()?.to_str()?.to_string(), pid)))
            .collect();
    }

    /// Read what each open thread is. A thread has no file until it is first
    /// spoken to, so those without one are looked for again.
    fn read_threads(&mut self) {
        let holders = &self.holders;
        self.threads.retain(|id, _| holders.contains_key(id));
        self.helpers.retain(|id, _| holders.contains_key(id));
        let rollouts = Rollouts::new(self.home.join("sessions"));
        for (id, holder) in holders {
            if self.threads.contains_key(id) || self.helpers.contains_key(id) {
                continue;
            }
            if let Some(thread) = rollouts.thread(id, *holder) {
                self.threads.insert(id.clone(), thread);
            } else if let Some(helper) = rollouts.helper(id) {
                self.helpers.insert(id.clone(), helper);
            }
        }
    }
}

impl Agent for Codex {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn discover(&mut self) -> Vec<Found> {
        self.look();
        if self.terminals.is_empty() {
            return Vec::new();
        }
        self.read_threads();
        let threads: Vec<&Thread> = self.threads.values().collect();
        self.matched = assign(&self.terminals, &threads, &self.matched);

        let wanted: HashSet<&str> = self.matched.values().map(String::as_str).collect();
        let names = thread_names(&self.home.join("session_index.jsonl"), &wanted);
        self.terminals
            .iter()
            .map(|terminal| {
                let session = self.matched.get(&terminal.pid);
                let named = session.and_then(|id| names.get(id)).cloned();
                let dir = terminal.cwd.as_deref().and_then(Path::file_name);
                Found {
                    agent: self.name(),
                    key: terminal.pid.to_string(),
                    session: session.cloned(),
                    label: named
                        .or_else(|| Some(dir?.to_string_lossy().into_owned()))
                        .unwrap_or_else(|| "codex".into()),
                    pid: Some(terminal.pid),
                    cwd: terminal.cwd.clone(),
                    status: None,
                    needs_you: false,
                    busy_since: None,
                }
            })
            .collect()
    }

    fn transcript(&self, session: &str) -> TranscriptReader {
        transcript_in(session, self.home.join("sessions"))
    }

    fn subagents(&mut self, session: &str) -> Vec<Subagent> {
        self.helpers
            .values()
            .filter(|h| h.of.iter().any(|id| id == session))
            .map(|h| h.subagent.clone())
            .collect()
    }
}

/// Whether a command line is one that opens a session, rather than one of the
/// subcommands that only happen to run in a terminal.
///
/// `ps` does not show quoting, so `codex "update the docs"` looks like the
/// `update` subcommand with arguments. Of the subcommands that take any, only
/// those that run for long are listed, and none reads like a request.
fn is_session(args: &[String]) -> bool {
    match args.get(1).map(String::as_str) {
        Some("app-server" | "exec-server" | "login" | "mcp" | "mcp-server" | "sandbox") => false,
        Some("app" | "doctor" | "features" | "help" | "logout" | "plugin" | "update") => {
            args.len() > 2
        }
        _ => true,
    }
}

/// The names Codex has given threads. The last line for each is the current one.
fn thread_names(index: &Path, wanted: &HashSet<&str>) -> HashMap<String, String> {
    if wanted.is_empty() {
        return HashMap::new();
    }
    let text = std::fs::read_to_string(index).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).ok()?;
            let id = v.get("id")?.as_str().filter(|id| wanted.contains(id))?;
            let name = v.get("thread_name")?.as_str()?.trim();
            (!name.is_empty()).then(|| (id.to_string(), name.to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subcommands_that_are_not_sessions_are_left_out() {
        let args = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        for yes in [
            "codex",
            "codex resume --last",
            "codex -m x",
            "codex update the docs",
        ] {
            assert!(is_session(&args(yes)), "{yes}");
        }
        for no in ["codex login", "codex update", "codex app-server --listen x"] {
            assert!(!is_session(&args(no)), "{no}");
        }
    }
}
