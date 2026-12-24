//! What has happened lately, across every agent.

use std::collections::VecDeque;
use std::time::SystemTime;

use crate::fleet::{Change, Selection, Standing};

/// How much is remembered. It is not kept once the cockpit closes.
const KEPT: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Began,
    Working,
    /// It asked for something.
    Asked,
    /// It finished its turn.
    Finished,
    Interrupted,
    /// It was about to run something a risk rule matches.
    Risky,
    Ended,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub at: SystemTime,
    pub kind: Kind,
    /// The session, if the cockpit knew it at the time.
    pub key: Option<Selection>,
    pub label: String,
    pub agent: String,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct Timeline {
    entries: VecDeque<Entry>,
}

impl Timeline {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The most recent first.
    pub fn latest(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().rev()
    }

    pub fn add(&mut self, entry: Entry) {
        if self.entries.len() == KEPT {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    /// Record a change of standing, if it is worth telling.
    pub fn record(&mut self, change: Change, at: SystemTime) {
        let Some((kind, text)) = describe(&change) else {
            return;
        };
        self.add(Entry {
            at,
            kind,
            text: change
                .note
                .as_deref()
                .and_then(|n| n.lines().find(|l| !l.trim().is_empty()))
                .map_or_else(|| text.to_string(), |line| line.trim().to_string()),
            key: Some(change.key),
            label: change.label,
            agent: change.agent,
        });
    }
}

pub fn describe(change: &Change) -> Option<(Kind, &'static str)> {
    Some(match (change.from, change.to) {
        (_, None) => (Kind::Ended, "closed"),
        (_, Some(Standing::Ended)) => (Kind::Ended, "ended"),
        (_, Some(Standing::NeedsYou)) if change.asked => (Kind::Asked, "needs you"),
        (_, Some(Standing::NeedsYou)) => (Kind::Finished, "finished"),
        (None, Some(_)) => (Kind::Began, "started"),
        (_, Some(Standing::Working)) => (Kind::Working, "working"),
        (Some(Standing::Working), Some(Standing::Idle)) if change.interrupted => {
            (Kind::Interrupted, "interrupted")
        }
        (Some(Standing::Working), Some(Standing::Idle)) => (Kind::Finished, "finished"),
        // You looked at it, which is not news to you.
        (Some(_), Some(Standing::Idle)) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(from: Option<Standing>, to: Option<Standing>) -> Change {
        Change {
            key: Selection::Discovered("a".into()),
            label: "a".into(),
            agent: "claude".into(),
            from,
            to,
            asked: false,
            interrupted: false,
            observed: true,
            evident: true,
            note: None,
        }
    }

    #[test]
    fn changes_are_told_as_what_they_mean() {
        use Standing::*;
        let mut line = Timeline::default();
        let now = SystemTime::UNIX_EPOCH;
        for (from, to) in [
            (None, Some(Idle)),
            (Some(Idle), Some(Working)),
            (Some(Working), Some(NeedsYou)),
            (Some(NeedsYou), Some(Idle)),
            (Some(Idle), None),
        ] {
            line.record(change(from, to), now);
        }
        line.record(
            Change {
                asked: true,
                note: Some("\n wants to use Bash \nmore".into()),
                ..change(Some(Working), Some(NeedsYou))
            },
            now,
        );
        let told: Vec<_> = line.latest().map(|e| (e.kind, e.text.as_str())).collect();
        assert_eq!(
            told,
            [
                (Kind::Asked, "wants to use Bash"),
                (Kind::Ended, "closed"),
                (Kind::Finished, "finished"),
                (Kind::Working, "working"),
                (Kind::Began, "started"),
            ]
        );
    }

    #[test]
    fn only_so_much_is_remembered() {
        let mut line = Timeline::default();
        for _ in 0..KEPT + 5 {
            line.record(change(None, None), SystemTime::UNIX_EPOCH);
        }
        assert_eq!(line.len(), KEPT);
    }
}
