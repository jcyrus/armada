//! Finding the terminal an agent is running in.
//!
//! A process has a controlling terminal and so does a tmux pane, so the two are
//! matched on that. It needs no cooperation from the agent, which matters
//! because only Claude Code records where it is.
//!
//! It does not change while a process lives, so each is looked up once.

use std::collections::{HashMap, HashSet};

use armada_adapter::system;
use armada_tmux::Server;

/// Where an agent's terminal is, and so what Armada can do with it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Place {
    /// In a session of this name on Armada's own server.
    Hosted(String),
    /// In the operator's shell, below the fleet.
    Shell,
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
}

impl Locator {
    pub fn new(own: Option<Server>) -> Self {
        Self {
            own,
            users: Server::users(),
            places: HashMap::new(),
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

        let ttys = system::ttys(&new);
        let mut by_tty: HashMap<String, Place> = HashMap::new();
        for pane in self.users.panes() {
            by_tty.insert(pane.tty, Place::Pane(pane.id));
        }
        for session in self.own.iter().flat_map(Server::hosted) {
            by_tty.insert(session.tty, Place::Hosted(session.name));
        }
        let shell = self
            .own
            .as_ref()
            .and_then(|own| own.tty(crate::shell::NAME));
        by_tty.extend(shell.map(|tty| (tty, Place::Shell)));
        for pid in new {
            let place = ttys.get(&pid).and_then(|tty| by_tty.get(tty));
            self.places.insert(pid, place.cloned().unwrap_or_default());
        }
        &self.places
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_that_does_not_exist_is_elsewhere() {
        let mut locator = Locator::new(None);
        let places = locator.places([i32::MAX].into_iter());
        assert_eq!(places[&i32::MAX], Place::Elsewhere);
    }
}
