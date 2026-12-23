//! Finding the terminal an agent is running in.
//!
//! A process has a controlling terminal and so does a tmux pane, so the two are
//! matched on that. It needs no cooperation from the agent, which matters
//! because only Claude Code records where it is.
//!
//! None of it changes while a process lives, so each is looked up once.

use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};

use armada_adapter::antigravity;
use armada_tmux::Server;

/// Where an agent's terminal is, and so what Armada can do with it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Place {
    /// In a session of this name on Armada's own server.
    Hosted(String),
    /// In a pane of the user's tmux.
    Pane(String),
    /// Somewhere only its own terminal can reach.
    #[default]
    Elsewhere,
}

pub struct Locator {
    own: Option<Server>,
    users: Server,
    places: HashMap<i32, Place>,
    /// `agy` conversation to process.
    agy: HashMap<String, i32>,
    /// Conversations already asked about, so one that cannot be matched is not
    /// asked about again every few seconds.
    asked: HashSet<String>,
}

impl Locator {
    pub fn new(own: Option<Server>) -> Self {
        Self {
            own,
            users: Server::users(),
            places: HashMap::new(),
            agy: HashMap::new(),
            asked: HashSet::new(),
        }
    }

    pub fn places(&mut self, pids: impl Iterator<Item = i32>) -> &HashMap<i32, Place> {
        let live: HashSet<i32> = pids.collect();
        self.places.retain(|pid, _| live.contains(pid));
        let new: Vec<i32> = live
            .into_iter()
            .filter(|pid| !self.places.contains_key(pid))
            .collect();
        if new.is_empty() {
            return &self.places;
        }

        let ttys = ttys(&new);
        let mut by_tty: HashMap<String, Place> = HashMap::new();
        for pane in self.users.panes() {
            by_tty.insert(pane.tty, Place::Pane(pane.id));
        }
        for session in self.own.iter().flat_map(Server::hosted) {
            by_tty.insert(session.tty, Place::Hosted(session.name));
        }
        for pid in new {
            let place = ttys.get(&pid).and_then(|tty| by_tty.get(tty));
            self.places.insert(pid, place.cloned().unwrap_or_default());
        }
        &self.places
    }

    /// Which process holds each conversation. `agy` does not publish it, but
    /// does hold a lock file open per conversation.
    pub fn agy_pids<'a>(&mut self, ids: impl Iterator<Item = &'a str>) -> &HashMap<String, i32> {
        let live: HashSet<&str> = ids.collect();
        self.agy.retain(|id, _| live.contains(id.as_str()));
        self.asked.retain(|id| live.contains(id.as_str()));
        let new: Vec<&str> = live
            .into_iter()
            .filter(|id| !self.asked.contains(*id))
            .collect();
        if !new.is_empty() {
            let dir = antigravity::default_presence_dir();
            let files = new.iter().map(|id| dir.join(format!("{id}.lock")).into());
            let args = ["-Fpn".into(), "--".into()].into_iter().chain(files);
            self.agy.extend(parse_lsof(&output(
                Command::new("lsof").args::<_, std::ffi::OsString>(args),
            )));
            self.asked.extend(new.into_iter().map(String::from));
        }
        &self.agy
    }
}

/// The terminal device of each process, as tmux writes it.
fn ttys(pids: &[i32]) -> HashMap<i32, String> {
    let list = pids
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    parse_ps(&output(Command::new("ps").args([
        "-o",
        "pid=,tty=",
        "-p",
        &list,
    ])))
}

fn parse_ps(text: &str) -> HashMap<i32, String> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            // `?` and `??` mean it has none.
            let tty = fields.next().filter(|t| !t.starts_with('?'))?;
            Some((pid, format!("/dev/{tty}")))
        })
        .collect()
}

/// `lsof -F` prints a `p<pid>` line, then an `n<name>` line per file.
fn parse_lsof(text: &str) -> HashMap<String, i32> {
    let mut out = HashMap::new();
    let mut pid = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().ok();
        } else if let Some(name) = line.strip_prefix('n')
            && let Some(pid) = pid
            && let Some(id) = std::path::Path::new(name).file_stem()
        {
            out.insert(id.to_string_lossy().into_owned(), pid);
        }
    }
    out
}

/// What a command prints, or nothing if it cannot be run: not being able to
/// place an agent leaves it visible, only out of reach.
fn output(command: &mut Command) -> String {
    command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processes_without_a_terminal_have_no_tty() {
        let ttys = parse_ps("  101 ttys005\n  7 pts/3\n 102 ??\n 103 ?\n");
        assert_eq!(ttys.len(), 2);
        assert_eq!(ttys[&101], "/dev/ttys005");
        assert_eq!(ttys[&7], "/dev/pts/3");
    }

    #[test]
    fn conversations_are_matched_to_the_process_listed_above_them() {
        let pids = parse_lsof("p10\nf3\nn/x/presence/aaa.lock\np20\nf4\nn/x/presence/bbb.lock\n");
        assert_eq!(pids["aaa"], 10);
        assert_eq!(pids["bbb"], 20);
    }

    #[test]
    fn a_process_that_does_not_exist_is_elsewhere() {
        let mut locator = Locator::new(None);
        let places = locator.places([i32::MAX].into_iter());
        assert_eq!(places[&i32::MAX], Place::Elsewhere);
    }
}
