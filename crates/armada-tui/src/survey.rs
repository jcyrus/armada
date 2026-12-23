//! Everything the cockpit learns by reading files, on a thread of its own.
//!
//! Discovery opens hundreds of small files and a first read of a transcript can
//! be tens of megabytes. Neither belongs on the thread that draws the screen
//! and forwards keystrokes.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use armada_adapter::antigravity;
use armada_adapter::claude_code::{self, Activity, TranscriptReader};

use armada_tmux::{Hosted, Server};

use crate::fleet::{Discovered, short_duration};
use crate::locate::{Locator, Place};

/// How often to look for sessions started or stopped elsewhere.
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(3);

/// How often to read what has been appended to transcripts.
const TRANSCRIPT_INTERVAL: Duration = Duration::from_secs(1);

/// What a pass over the machine found.
pub enum Finding {
    /// Every agent session running, including those Armada started.
    Sessions(Vec<Discovered>),
    /// Every session on Armada's own tmux server.
    Hosted(Vec<Hosted>),
    /// New totals for one Claude Code session.
    Activity {
        session_id: String,
        activity: Activity,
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
                let mut agy = antigravity::Discoverer::default();
                let mut transcripts: HashMap<String, (TranscriptReader, Activity)> = HashMap::new();
                // Sessions Armada started, followed until the cockpit exits:
                // they may not have registered themselves yet.
                let mut started: HashSet<String> = HashSet::new();
                let mut locator = Locator::new(server.clone());
                // Whether Armada's server had anything on it when last asked. An
                // empty one is only looked at as often as everything else.
                let mut hosting = false;
                let mut last_discovery: Option<Instant> = None;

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
                        let found = discover(&mut agy, &mut locator);
                        let claude: HashSet<&str> = found
                            .iter()
                            .filter(|d| d.agent == "claude")
                            .map(|d| d.id.as_str())
                            .collect();
                        transcripts
                            .retain(|id, _| claude.contains(id.as_str()) || started.contains(id));
                        for id in claude {
                            follow(&mut transcripts, id);
                        }
                        report(Finding::Sessions(found));
                    }

                    for (id, (reader, activity)) in &mut transcripts {
                        let events = reader.poll();
                        if !events.is_empty() {
                            activity.apply_all(&events);
                            report(Finding::Activity {
                                session_id: id.clone(),
                                activity: activity.clone(),
                            });
                        }
                    }

                    match watched.recv_timeout(TRANSCRIPT_INTERVAL) {
                        Ok(id) => {
                            hosting = true;
                            follow(&mut transcripts, &id);
                            started.insert(id);
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })?;
        Ok(Self { watch })
    }

    /// Follow the transcript of a session Armada just started.
    pub fn watch(&self, session_id: &str) {
        let _ = self.watch.send(session_id.to_string());
    }
}

fn follow(transcripts: &mut HashMap<String, (TranscriptReader, Activity)>, id: &str) {
    if !transcripts.contains_key(id) {
        let reader = TranscriptReader::for_session(id);
        transcripts.insert(id.to_string(), (reader, Activity::default()));
    }
}

fn discover(agy: &mut antigravity::Discoverer, locator: &mut Locator) -> Vec<Discovered> {
    let mut found: Vec<Discovered> = claude_code::discover(armada_pty::is_alive)
        .into_iter()
        .map(|e| Discovered {
            agent: "claude",
            label: e.label(),
            // The status is a report, not a heartbeat, so it always carries
            // its age; discovery drops it entirely once stale.
            status: match &e.status {
                Some((s, age)) => format!("{} {}", s.label(), short_duration(*age)),
                None => "no recent status".into(),
            },
            status_needs_you: e.needs_you(),
            reported: None,
            place: Place::default(),
            pid: Some(e.pid),
            cwd: Some(e.cwd),
            id: e.session_id,
        })
        .collect();

    let conversations = agy.discover();
    let pids = locator.agy_pids(conversations.iter().map(|a| a.conversation_id.as_str()));
    found.extend(conversations.into_iter().map(|a| Discovered {
        agent: "agy",
        label: a.label(),
        // agy publishes no status at all, so the honest signal is when it was
        // last asked to do something.
        status: match a.idle_for() {
            Some(d) => format!("last ask {}", short_duration(d)),
            None => "no recent activity".into(),
        },
        status_needs_you: false,
        reported: None,
        place: Place::default(),
        pid: pids.get(&a.conversation_id).copied(),
        cwd: a.workspace,
        id: a.conversation_id,
    }));

    let places = locator.places(found.iter().filter_map(|d| d.pid));
    for row in &mut found {
        if let Some(place) = row.pid.and_then(|pid| places.get(&pid)) {
            row.place = place.clone();
        }
    }
    found
}
