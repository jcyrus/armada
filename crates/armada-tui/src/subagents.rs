//! The agents that a session has set to work on something.
//!
//! They have no terminal, so they are told of beside their session rather than
//! listed among the fleet.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use armada_adapter::activity::{Activity, Phase};
use armada_adapter::transcript::TranscriptReader;
use armada_adapter::{Agent, SUBAGENT_RECENT, Subagent as Found};

/// How long one may write nothing before it is no longer taken to be running.
/// One that dies with its session never says that it has stopped.
const QUIET: Duration = Duration::from_secs(5 * 60);

/// One subagent, as far as its transcript tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subagent {
    pub id: String,
    /// What it was asked to do, or else what sort of agent it is.
    pub name: String,
    pub started: SystemTime,
    /// When it last wrote anything.
    pub written: SystemTime,
    pub done: bool,
    /// The tool it last used, and what on.
    pub tool: Option<String>,
    pub doing: Option<String>,
    /// Tokens it has written.
    pub tokens: u64,
}

/// How a subagent is getting on. They are listed in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pace {
    /// For this long.
    Running(Duration),
    /// Not known to be done, but it has written nothing for this long.
    Quiet(Duration),
    /// Done, this long ago.
    Done(Duration),
}

impl Subagent {
    pub fn pace(&self, now: SystemTime) -> Pace {
        let since = |at| now.duration_since(at).unwrap_or_default();
        let silence = since(self.written);
        if self.done {
            Pace::Done(silence)
        } else if silence >= QUIET {
            Pace::Quiet(silence)
        } else {
            Pace::Running(since(self.started))
        }
    }
}

/// How many of these are running.
pub fn running(all: &[Subagent], now: SystemTime) -> usize {
    all.iter()
        .filter(|s| matches!(s.pace(now), Pace::Running(_)))
        .count()
}

/// These in the order they are shown: running, quiet, then done. Those running
/// keep their places, and of the rest the latest comes first.
pub fn in_order(all: &[Subagent], now: SystemTime) -> Vec<(&Subagent, Pace)> {
    let mut all: Vec<_> = all.iter().map(|s| (s, s.pace(now))).collect();
    all.sort_by_key(|(s, pace)| match pace {
        Pace::Running(_) => (0, since_epoch(s.started), &s.id),
        Pace::Quiet(silence) => (1, *silence, &s.id),
        Pace::Done(ago) => (2, *ago, &s.id),
    });
    all
}

fn since_epoch(at: SystemTime) -> Duration {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
}

/// Follows the subagents of one session.
#[derive(Default)]
pub struct Crew {
    followed: HashMap<String, (Found, TranscriptReader, Activity)>,
    /// What was last reported.
    told: Vec<Subagent>,
}

impl Crew {
    /// Look for subagents that have come or gone.
    pub fn look(&mut self, agent: &mut dyn Agent, session: &str) {
        let found = agent.subagents(session);
        self.followed
            .retain(|id, _| found.iter().any(|f| f.id == *id));
        for f in found {
            if let Some((known, _, _)) = self.followed.get_mut(&f.id) {
                *known = f;
            } else {
                let reader = agent.subagent_transcript(session, &f.id);
                let entry = (f, reader, Activity::default());
                self.followed.insert(entry.0.id.clone(), entry);
            }
        }
    }

    /// Read what they have done since. `None` if there is nothing new to say.
    pub fn news(&mut self) -> Option<Vec<Subagent>> {
        let mut now: Vec<Subagent> = self
            .followed
            .values_mut()
            .filter_map(|(found, reader, activity)| {
                activity.apply_all(&reader.poll());
                let written = reader.changed().unwrap_or(found.started);
                let recent = !written.elapsed().is_ok_and(|age| age > SUBAGENT_RECENT);
                recent.then(|| describe(found, activity, written))
            })
            .collect();
        now.sort_by(|a, b| a.id.cmp(&b.id));
        if now == self.told {
            return None;
        }
        self.told.clone_from(&now);
        Some(now)
    }
}

fn describe(found: &Found, activity: &Activity, written: SystemTime) -> Subagent {
    let name = found.name.as_ref().or(found.kind.as_ref());
    Subagent {
        id: found.id.clone(),
        name: name.map_or_else(|| "subagent".into(), String::clone),
        started: found.started,
        written,
        done: found.finished || matches!(activity.phase, Some(Phase::Idle | Phase::Interrupted)),
        tool: activity.last_tool.clone(),
        doing: activity.doing.clone(),
        tokens: activity.usage.output_tokens,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn found(finished: bool) -> Found {
        Found {
            id: "a".into(),
            name: None,
            kind: Some("Explore".into()),
            started: at(0),
            finished,
        }
    }

    #[test]
    fn one_is_done_if_either_the_agent_or_its_transcript_says_so() {
        for (finished, phase, done) in [
            (false, None, false),
            (false, Some(Phase::Working), false),
            (true, Some(Phase::Working), true),
            (false, Some(Phase::Idle), true),
            (false, Some(Phase::Interrupted), true),
        ] {
            let mut activity = Activity::default();
            activity.phase = phase;
            let seen = describe(&found(finished), &activity, at(9));
            assert_eq!(seen.done, done, "{finished} {phase:?}");
            assert_eq!(seen.name, "Explore");
        }
    }

    #[test]
    fn one_that_falls_silent_is_not_taken_to_be_running() {
        let one = |id: &str, started, written, done| Subagent {
            id: id.into(),
            started: at(started),
            done,
            ..describe(&found(false), &Activity::default(), at(written))
        };
        let all = [
            one("old", 0, 100, true),
            one("killed", 0, 600, false),
            one("late", 900, 990, false),
            one("new", 0, 950, true),
            one("early", 500, 980, false),
        ];
        let now = at(1000);
        assert_eq!(running(&all, now), 2);
        let order: Vec<_> = in_order(&all, now)
            .into_iter()
            .map(|(s, _)| &*s.id)
            .collect();
        assert_eq!(order, ["early", "late", "killed", "new", "old"]);
        assert_eq!(all[1].pace(now), Pace::Quiet(Duration::from_secs(400)));
    }
}
