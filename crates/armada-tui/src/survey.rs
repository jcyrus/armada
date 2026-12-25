//! Everything the cockpit learns by reading files, on a thread of its own.
//!
//! Discovery opens hundreds of small files and a first read of a transcript can
//! be tens of megabytes. Neither belongs on the thread that draws the screen
//! and forwards keystrokes.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use armada_adapter::activity::{Activity, Phase};
use armada_adapter::transcript::TranscriptReader;
use armada_adapter::{Agent, Found, agents};

use armada_tmux::{Hosted, Server};

use crate::asking::question;
use crate::fleet::Discovered;
use crate::locate::{Locator, Place};
use crate::subagents::{Crew, Subagent};

/// How often to look for sessions started or stopped elsewhere.
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(3);

/// How often to read what has been appended to transcripts.
const TRANSCRIPT_INTERVAL: Duration = Duration::from_secs(1);

/// How long an agent must have written nothing before its screen is looked at
/// for a question.
const SILENCE: Duration = Duration::from_secs(3);

/// What a pass over the machine found.
pub enum Finding {
    /// Every agent session running, including those Armada started.
    Sessions(Vec<Discovered>),
    /// Every session on Armada's own tmux server.
    Hosted(Vec<Hosted>),
    /// Every session that seems to be asking something, going by its screen,
    /// and what.
    Asking(HashMap<String, String>),
    /// New totals for one session.
    Activity {
        session_id: String,
        activity: Box<Activity>,
    },
    /// The subagents one session has had lately.
    Subagents {
        session_id: String,
        subagents: Vec<Subagent>,
    },
}

/// A handle to the survey thread, which stops when this is dropped.
pub struct Survey {
    watch: Sender<String>,
}

impl Survey {
    /// `server` is where Armada's own sessions live, if tmux is available.
    pub fn spawn(
        server: Option<Server>,
        report: impl Fn(Finding) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (watch, watched) = mpsc::channel::<String>();
        std::thread::Builder::new()
            .name("armada:survey".into())
            .spawn(move || {
                let mut agents = agents();
                let mut transcripts: HashMap<String, (TranscriptReader, Activity)> = HashMap::new();
                // The subagents of each session, by its id.
                let mut crews: HashMap<String, Crew> = HashMap::new();
                // Sessions Armada started, followed until the cockpit exits:
                // they may not have registered themselves yet.
                let mut started: HashSet<String> = HashSet::new();
                let mut locator = Locator::new(server.clone());
                // Whether Armada's server had anything on it when last asked. An
                // empty one is only looked at as often as everything else.
                let mut hosting = false;
                let mut last_discovery: Option<Instant> = None;
                // Panes of sessions that do not say what they are doing.
                let mut silent: Vec<(String, Place)> = Vec::new();

                loop {
                    let due = last_discovery.is_none_or(|t| t.elapsed() >= DISCOVERY_INTERVAL);
                    // First, so that sessions Armada owns are known as such
                    // before discovery comes across the agents inside them.
                    if let Some(server) = server.as_ref().filter(|_| due || hosting) {
                        let hosted = server.hosted();
                        if hosting || !hosted.is_empty() {
                            hosting = !hosted.is_empty();
                            report(Finding::Hosted(hosted));
                        }
                    }
                    if due {
                        last_discovery = Some(Instant::now());
                        let found: Vec<Found> =
                            agents.iter_mut().flat_map(|a| a.discover()).collect();
                        let open: HashSet<&str> =
                            found.iter().filter_map(|f| f.session.as_deref()).collect();
                        transcripts
                            .retain(|id, _| open.contains(id.as_str()) || started.contains(id));
                        for f in &found {
                            if let Some(id) = &f.session {
                                follow(&mut transcripts, &agents, f.agent, id);
                            }
                        }
                        crews.retain(|id, _| open.contains(id.as_str()));
                        for f in &found {
                            if let Some(id) = &f.session
                                && let Some(agent) = agents.iter_mut().find(|a| a.name() == f.agent)
                            {
                                let crew = crews.entry(id.clone()).or_default();
                                crew.look(agent.as_mut(), id);
                            }
                        }
                        let found = locate(found, &mut locator);
                        silent = found
                            .iter()
                            .filter(|d| d.status.is_none())
                            .filter_map(|d| Some((d.session.clone()?, d.place.clone())))
                            .collect();
                        report(Finding::Sessions(found));
                    }

                    for (id, (reader, activity)) in &mut transcripts {
                        let events = reader.poll();
                        if !events.is_empty() {
                            activity.apply_all(&events);
                            activity.changed = reader.changed();
                            report(Finding::Activity {
                                session_id: id.clone(),
                                activity: Box::new(activity.clone()),
                            });
                        }
                    }

                    for (id, crew) in &mut crews {
                        if let Some(subagents) = crew.news() {
                            report(Finding::Subagents {
                                session_id: id.clone(),
                                subagents,
                            });
                        }
                    }

                    if due {
                        let stuck = silent.iter().filter(|(id, _)| {
                            let activity = transcripts.get(id).map(|(_, a)| a);
                            activity.is_some_and(is_silent)
                        });
                        let asking = stuck.filter_map(|(id, place)| {
                            Some((id.clone(), question(&screen(place, server.as_ref())?)?))
                        });
                        report(Finding::Asking(asking.collect()));
                    }

                    match watched.recv_timeout(TRANSCRIPT_INTERVAL) {
                        Ok(id) => {
                            hosting = true;
                            follow(&mut transcripts, &agents, "claude", &id);
                            started.insert(id);
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })?;
        Ok(Self { watch })
    }

    /// Follow the transcript of a Claude Code session Armada just started, which
    /// is the one agent whose session id is known that early.
    pub fn watch(&self, session_id: &str) {
        let _ = self.watch.send(session_id.to_string());
    }
}

/// Whether it should be working, but nothing has come of it for a while.
fn is_silent(activity: &Activity) -> bool {
    let quiet = activity.changed.and_then(|at| at.elapsed().ok());
    activity.phase == Some(Phase::Working) && quiet.is_some_and(|q| q > SILENCE)
}

fn screen(place: &Place, own: Option<&Server>) -> Option<String> {
    match place {
        Place::Hosted(name) => own?.text(&format!("={name}:")),
        Place::Shell => own?.text(&format!("={}:", crate::shell::NAME)),
        Place::Pane(pane) => Server::users().text(pane),
        Place::Elsewhere => None,
    }
}

fn follow(
    transcripts: &mut HashMap<String, (TranscriptReader, Activity)>,
    agents: &[Box<dyn Agent>],
    agent: &str,
    id: &str,
) {
    if !transcripts.contains_key(id)
        && let Some(agent) = agents.iter().find(|a| a.name() == agent)
    {
        transcripts.insert(id.into(), (agent.transcript(id), Activity::default()));
    }
}

fn locate(found: Vec<Found>, locator: &mut Locator) -> Vec<Discovered> {
    let places = locator.places(found.iter().filter_map(|f| f.pid));
    found
        .into_iter()
        .map(|f| {
            let place = f.pid.and_then(|pid| places.get(&pid)).cloned();
            Discovered::new(f, place.unwrap_or_default())
        })
        .collect()
}
