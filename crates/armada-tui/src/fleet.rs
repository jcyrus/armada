use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use armada_adapter::activity::{Activity, HOURS, Phase};
use armada_adapter::claude_code::mint_session_id;
use armada_adapter::{Found, short_duration};
use armada_core::{ExitReason, Geometry, VesselId};
use armada_pty::{SharedGrid, Vessel, VesselRegistry, VesselSpec};
use armada_tmux::{Hosted, NewSession, Server};

use crate::hooks::HookEvent;
use crate::locate::Place;
use crate::spawn::words;
use crate::subagents::{self, Subagent};

/// Output seen more recently than this counts as "working".
const WORKING_WINDOW: Duration = Duration::from_millis(750);

/// A vessel that has produced nothing at all for this long is still starting up
/// rather than idle.
const STARTUP_GRACE: Duration = Duration::from_millis(1500);

/// How long a new session may be missing from a listing before that means it has
/// ended.
const SETTLED: Duration = Duration::from_secs(4);

/// How long after the cursor last moved before rows may be filed afresh.
const HANDS_OFF: Duration = Duration::from_secs(4);

/// How long output may pause before a session known only by its output counts as
/// idle. Shorter pauses are ordinary, and would move its row back and forth.
const PAUSE: Duration = Duration::from_secs(5);

/// How long a change of standing is pointed out for.
const FRESH: Duration = Duration::from_millis(1500);

/// How long after the first survey sessions are still being taken stock of,
/// rather than seen to change.
const STOCKTAKING: Duration = Duration::from_secs(3);

/// What a session means to its operator, whichever agent it is and however that
/// is known. The fleet is filed under these, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Standing {
    NeedsYou,
    Working,
    Idle,
    Ended,
}

/// What a vessel appears to be doing.
///
/// Everything here except `Exited` is **inferred** from PTY quiescence, because
/// without hooks there is no observed signal. The cockpit renders inferred
/// states dimmed for exactly that reason — a guess must never be shown in the
/// same register as a fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    /// Spawned, nothing on the terminal yet. Inferred.
    Starting,
    /// Produced output very recently. Inferred.
    Working,
    /// Alive but quiet for this long. Inferred.
    Quiet(Duration),
    /// Open, but nothing has been asked of it yet. Inferred.
    Ready,
    /// Has nothing to do, for this long, going by its transcript.
    Idle(Option<Duration>),
    /// Getting on with it, reported by a hook. Observed.
    Busy,
    /// Running a tool, reported by a hook. Observed.
    Running {
        tool: String,
        summary: Option<String>,
    },
    /// Finished its turn and is waiting for you, with what it last said.
    /// Observed.
    Waiting { message: Option<String> },
    /// Its screen seems to ask something. Inferred.
    Asking(String),
    /// Asking for something. Observed.
    Attention { message: Option<String> },
    /// Observed.
    Exited(ExitReason),
}

impl SessionState {
    /// Whether this was observed rather than guessed.
    ///
    /// Everything derived from PTY quiescence is a guess; everything from a
    /// hook or an exit status is fact. The cockpit renders the two differently
    /// and must never blur them.
    pub fn is_observed(&self) -> bool {
        matches!(
            self,
            Self::Exited(_)
                | Self::Busy
                | Self::Running { .. }
                | Self::Waiting { .. }
                | Self::Attention { .. }
        )
    }

    pub fn label(&self) -> String {
        match self {
            Self::Starting => "starting".into(),
            Self::Working | Self::Busy => "working".into(),
            Self::Ready => "ready".into(),
            Self::Idle(None) => "idle".into(),
            Self::Idle(Some(d)) => format!("idle {}", short_duration(*d)),
            Self::Quiet(d) => format!("quiet {}", short_duration(*d)),
            Self::Running { tool, .. } => format!("running {tool}"),
            Self::Waiting { .. } => "WAITING".into(),
            Self::Attention { .. } | Self::Asking(_) => "NEEDS YOU".into(),
            Self::Exited(r) => match r {
                ExitReason::Code(0) => "done".into(),
                ExitReason::Code(c) => format!("exit {c}"),
                ExitReason::Signal(s) => format!("signal {s}"),
                ExitReason::Killed => "killed".into(),
                ExitReason::Eof => "closed".into(),
            },
        }
    }
}

/// One supervised agent session and everything the cockpit knows about it.
///
/// The `Vessel` itself lives in the registry, addressed by id. This is the
/// cockpit's view: what to call it, where it runs, and its screen.
pub struct Session {
    pub id: VesselId,
    /// The vessel drawing this session. Not the same as `id`: a hosted session
    /// outlives its client, and gets a new one if that dies.
    client: VesselId,
    /// The name of its session on Armada's tmux server. `None` means it runs
    /// directly under the cockpit and ends with it.
    pub hosted: Option<String>,
    /// The agent's own id for the session, once known. Hook events carry it,
    /// which is how they attribute themselves to a row.
    pub session_id: Option<String>,
    /// The most recent thing a hook told us. `None` means we have only
    /// inference to go on.
    observed: Option<Observed>,
    pub label: String,
    pub cwd: PathBuf,
    pub command: String,
    pub grid: SharedGrid,
    spawned: Instant,
    last_bytes: u64,
    last_output: Instant,
    exit: Option<ExitReason>,
    /// Whose turn it is and for how long, going by its transcript.
    phase: Option<(Phase, Option<Duration>)>,
    /// What its screen seems to ask.
    asking: Option<String>,
    /// Whether the operator has seen that it finished.
    seen: bool,
    /// The state last drawn, to notice when time alone has changed it.
    drawn: Option<String>,
}

/// The last thing a hook reported about a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observed {
    /// Getting on with something, though not a tool that has a name.
    Working,
    Running {
        tool: String,
        summary: Option<String>,
    },
    Waiting {
        message: Option<String>,
    },
    Attention {
        message: Option<String>,
    },
}

impl Observed {
    fn label(&self) -> String {
        match self {
            Self::Working => "working".into(),
            Self::Running { tool, .. } => format!("running {tool}"),
            Self::Waiting { .. } => "WAITING".into(),
            Self::Attention { .. } => "NEEDS YOU".into(),
        }
    }

    /// What it said, or what it is running.
    fn note(&self) -> Option<&str> {
        match self {
            Self::Working => None,
            Self::Running { summary, .. } => summary.as_deref(),
            Self::Waiting { message } | Self::Attention { message } => message.as_deref(),
        }
    }

    fn needs_you(&self) -> bool {
        matches!(self, Self::Waiting { .. } | Self::Attention { .. })
    }
}

impl Session {
    pub fn state(&self) -> SessionState {
        if let Some(reason) = self.exit {
            return SessionState::Exited(reason);
        }
        // No agent reports that it is stuck on a question it cannot report.
        if let Some(question) = &self.asking
            && !self.observed.as_ref().is_some_and(Observed::needs_you)
        {
            return SessionState::Asking(question.clone());
        }
        // A hook is fact; prefer it over anything inferred from quiescence.
        match &self.observed {
            Some(Observed::Working) => return SessionState::Busy,
            // Nothing is being waited for once it has been seen.
            Some(Observed::Waiting { .. }) if self.seen => {
                return SessionState::Idle(self.phase.and_then(|(_, since)| since));
            }
            Some(Observed::Running { tool, summary }) => {
                return SessionState::Running {
                    tool: tool.clone(),
                    summary: summary.clone(),
                };
            }
            Some(Observed::Waiting { message }) => {
                return SessionState::Waiting {
                    message: message.clone(),
                };
            }
            Some(Observed::Attention { message }) => {
                return SessionState::Attention {
                    message: message.clone(),
                };
            }
            None => {}
        }
        match self.phase {
            Some((Phase::Working, _)) => return SessionState::Working,
            Some((_, since)) => return SessionState::Idle(since),
            None => {}
        }
        // It would have said so itself, or its transcript would, had it been
        // given anything to do. What it prints meanwhile is its greeting.
        if self.session_id.is_some() {
            return SessionState::Ready;
        }
        let quiet_for = self.last_output.elapsed();
        if quiet_for < WORKING_WINDOW {
            return SessionState::Working;
        }
        if self.last_bytes == 0 && self.spawned.elapsed() < STARTUP_GRACE {
            return SessionState::Starting;
        }
        SessionState::Quiet(quiet_for)
    }

    pub fn uptime(&self) -> Duration {
        self.spawned.elapsed()
    }

    fn standing(&self) -> Standing {
        match self.state() {
            SessionState::Exited(_) => Standing::Ended,
            SessionState::Waiting { .. }
            | SessionState::Attention { .. }
            | SessionState::Asking(_) => Standing::NeedsYou,
            SessionState::Starting
            | SessionState::Working
            | SessionState::Busy
            | SessionState::Running { .. } => Standing::Working,
            SessionState::Quiet(d) if d < PAUSE => Standing::Working,
            SessionState::Ready | SessionState::Quiet(_) | SessionState::Idle(_) => Standing::Idle,
        }
    }

    /// The agent it runs, or whatever else was started.
    fn agent(&self) -> &str {
        let program = self.command.split_whitespace().next().unwrap_or("sh");
        program.rsplit('/').next().unwrap_or(program)
    }
}

/// The set of sessions the cockpit is supervising, and which one has focus.
///
/// Agents run on a private tmux server when there is one, and what the cockpit
/// holds is only a client of theirs. That is what lets it quit, crash or be
/// upgraded without taking them with it.
pub struct Fleet {
    registry: VesselRegistry,
    server: Option<Server>,
    /// Hosted sessions this cockpit has ended. A listing taken just before
    /// would otherwise bring them back.
    ended: HashSet<String>,
    sessions: HashMap<VesselId, Session>,
    order: Vec<VesselId>,
    /// Agent session id to vessel, so a hook event can find its vessel.
    by_session: HashMap<String, VesselId>,
    /// What the cursor points at, by identity.
    ///
    /// Not an index. The list changes underneath the operator on its own —
    /// discovered sessions come and go every few seconds — and with an index
    /// the cursor silently slides onto a different agent when a row above it
    /// disappears. In a tool whose whole job is acting on the right agent, that
    /// is the worst available bug.
    selection: Option<Selection>,
    /// Only used to pick a neighbour when the selected row is gone.
    last_index: usize,
    geometry: Geometry,
    hook_binary: Option<PathBuf>,
    hook_socket: Option<PathBuf>,
    /// Agent sessions running elsewhere on this machine, from every agent
    /// Armada can discover. Their terminals belong to whoever started them.
    external: Vec<Discovered>,
    /// Hook-reported state for sessions Armada did not start, by session id.
    ///
    /// A globally installed hook reports for every session on the machine, and
    /// this is what those reports become. Without it the events arrive and are
    /// thrown away, which is exactly what installing the hook is meant to fix.
    external_observed: HashMap<String, Observed>,
    /// When each session last asked for something, by session id. Compared with
    /// when an agent last said it was busy, to tell that it has been answered.
    asked: HashMap<String, SystemTime>,
    /// What each session has done, by session id, from transcripts.
    activity: HashMap<String, Activity>,
    /// The subagents each session has had lately, by session id.
    subagents: HashMap<String, Vec<Subagent>>,
    /// What sessions seem to ask, by session id, going by their screens.
    asking: HashMap<String, String>,
    /// Finished sessions the operator has seen, by session id.
    seen: HashSet<String>,
    /// The order rows were last filed in, and what each was filed under.
    filed: Vec<(Standing, Selection)>,
    /// When the cursor last moved.
    moved: Option<Instant>,
    /// Only rows that contain this are listed.
    filter: String,
    /// What each row was when last looked at, and since when. Kept in step with
    /// what exists, so that changes can be told from it.
    known: Vec<Known>,
    /// Changes not yet collected.
    changes: Vec<Change>,
    /// When the first survey of the machine came in.
    surveyed: Option<Instant>,
    /// Called from a reader thread when any vessel produces output.
    on_output: Arc<dyn Fn() + Send + Sync>,
}

impl Fleet {
    pub fn new(geometry: Geometry, server: Option<Server>) -> Self {
        Self {
            registry: VesselRegistry::new(),
            server,
            ended: HashSet::new(),
            sessions: HashMap::new(),
            order: Vec::new(),
            by_session: HashMap::new(),
            selection: None,
            last_index: 0,
            geometry,
            hook_binary: None,
            hook_socket: None,
            external: Vec::new(),
            external_observed: HashMap::new(),
            asked: HashMap::new(),
            activity: HashMap::new(),
            subagents: HashMap::new(),
            asking: HashMap::new(),
            seen: HashSet::new(),
            filed: Vec::new(),
            moved: None,
            filter: String::new(),
            known: Vec::new(),
            changes: Vec::new(),
            surveyed: None,
            on_output: Arc::new(|| {}),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty() && self.external.is_empty()
    }

    /// Every session, in the order they were found.
    fn all(&self) -> impl Iterator<Item = Selection> + '_ {
        let owned = self.order.iter().cloned().map(Selection::Owned);
        owned.chain(self.external.iter().map(|e| Selection::Discovered(e.key())))
    }

    /// Every row and what it is filed under, in the order shown.
    ///
    /// That is how they were last filed. Rows new since join the end of their
    /// own group, so nothing already on screen changes places.
    fn listing(&self) -> Vec<(Standing, Selection)> {
        let all: Vec<Selection> = self.all().collect();
        let mut rows: Vec<(Standing, Selection)> = self
            .filed
            .iter()
            .filter(|(_, key)| all.contains(key))
            .cloned()
            .collect();
        for key in all {
            if !rows.iter().any(|(_, k)| *k == key) {
                let standing = self.standing(&key);
                let at = rows.partition_point(|(s, _)| *s <= standing);
                rows.insert(at, (standing, key));
            }
        }
        if !self.filter.is_empty() {
            rows.retain(|(_, key)| self.matches_filter(key));
        }
        rows
    }

    /// Identities of every row listed, in display order.
    fn keys(&self) -> Vec<Selection> {
        self.listing().into_iter().map(|(_, key)| key).collect()
    }

    /// File every row under what it is now.
    fn file(&mut self) {
        let mut rows: Vec<(Standing, Selection)> =
            self.all().map(|key| (self.standing(&key), key)).collect();
        rows.sort_by_key(|(standing, _)| *standing);
        self.filed = rows;
    }

    fn standing(&self, key: &Selection) -> Standing {
        match key {
            Selection::Owned(id) => self.get(id).map(Session::standing),
            Selection::Discovered(key) => self.external(key).map(Discovered::standing),
        }
        .unwrap_or(Standing::Idle)
    }

    fn external(&self, key: &str) -> Option<&Discovered> {
        self.external.iter().find(|e| e.key() == key)
    }

    pub fn session_id(&self, key: &Selection) -> Option<&str> {
        match key {
            Selection::Owned(id) => self.get(id)?.session_id.as_deref(),
            Selection::Discovered(key) => self.external(key)?.session.as_deref(),
        }
    }

    /// Every row listed, ready to show.
    pub fn rows(&self) -> Vec<Row<'_>> {
        self.listing()
            .into_iter()
            .filter_map(|(filed, key)| {
                Some(Row {
                    filed,
                    ..self.row(&key)?
                })
            })
            .collect()
    }

    /// One session, ready to show.
    pub fn row(&self, key: &Selection) -> Option<Row<'_>> {
        let standing = self.standing(key);
        let known = self.known.iter().find(|k| k.key == *key);
        let subagents = self
            .session_id(key)
            .and_then(|s| self.subagents.get(s))
            .map_or(&[][..], Vec::as_slice);
        let row = match key {
            Selection::Owned(id) => {
                let session = self.get(id)?;
                let state = session.state();
                Row {
                    key: key.clone(),
                    filed: standing,
                    standing,
                    fresh: false,
                    label: &session.label,
                    agent: session.agent(),
                    place: "armada",
                    note: match &state {
                        SessionState::Exited(_) => None,
                        SessionState::Idle(_) => None,
                        SessionState::Asking(_) => session.asking.as_deref(),
                        _ => session.observed.as_ref().and_then(Observed::note),
                    },
                    observed: state.is_observed(),
                    state: state.label(),
                    cwd: Some(&session.cwd),
                    activity: session
                        .session_id
                        .as_ref()
                        .and_then(|s| self.activity.get(s)),
                    subagents,
                }
            }
            Selection::Discovered(key_) => {
                let session = self.external(key_)?;
                Row {
                    key: key.clone(),
                    filed: standing,
                    standing,
                    fresh: false,
                    label: &session.label,
                    agent: session.agent,
                    place: match session.place {
                        Place::Pane(_) => "tmux",
                        Place::Shell => "shell",
                        _ => "elsewhere",
                    },
                    note: match session.asks() {
                        Some(question) => Some(question),
                        None => session.current_report().and_then(Observed::note),
                    },
                    observed: session.asks().is_none() && session.current_report().is_some(),
                    state: session.detail(),
                    cwd: session.cwd.as_deref(),
                    activity: session.session.as_ref().and_then(|s| self.activity.get(s)),
                    subagents,
                }
            }
        };
        Some(Row {
            fresh: known.is_some_and(|k| k.changed.is_some_and(|at| at.elapsed() < FRESH)),
            ..row
        })
    }

    pub fn selected_row(&self) -> Option<Row<'_>> {
        self.row(self.selection.as_ref()?)
    }

    /// How many sessions there are of each standing, whether listed or not.
    pub fn count(&self, standing: Standing) -> usize {
        self.all().filter(|k| self.standing(k) == standing).count()
    }

    /// How many subagents are running, in every session.
    pub fn running_subagents(&self, now: SystemTime) -> usize {
        let all = self.subagents.values();
        all.map(|these| subagents::running(these, now)).sum()
    }

    pub fn total(&self) -> usize {
        self.order.len() + self.external.len()
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// List only rows that contain `filter`, in their name, agent, state or
    /// directory.
    pub fn set_filter(&mut self, filter: String) {
        self.filter = filter;
        self.reconcile_selection();
    }

    fn matches_filter(&self, key: &Selection) -> bool {
        let Some(row) = self.row(key) else {
            return false;
        };
        let cwd = row.cwd.map(|c| c.to_string_lossy()).unwrap_or_default();
        let text = format!("{} {} {} {cwd}", row.label, row.agent, row.state).to_lowercase();
        self.filter
            .to_lowercase()
            .split_whitespace()
            .all(|word| text.contains(word))
    }

    /// Tokens written on this machine in each of the last hours, by sessions
    /// that are open.
    pub fn tokens_by_hour(&self, now: SystemTime) -> [u64; HOURS] {
        let mut sum = [0; HOURS];
        for activity in self.activity.values() {
            for (total, hour) in sum.iter_mut().zip(activity.last_day(now)) {
                *total += hour;
            }
        }
        sum
    }

    /// The operator is looking at the selected session. If it had finished, that
    /// is now known, and it no longer needs anybody.
    pub fn saw_selected(&mut self) {
        let sid = self.selection.as_ref().and_then(|k| self.session_id(k));
        if let Some(sid) = sid.map(str::to_string)
            && matches!(self.observed(&sid), Some(Observed::Waiting { .. }))
        {
            self.seen.insert(sid);
            self.apply_reports();
        }
    }

    /// Changes of standing since this was last called.
    pub fn take_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes)
    }

    /// Compare every session with what it was before.
    fn note_changes(&mut self) {
        let settled = self.surveyed.is_some_and(|at| at.elapsed() > STOCKTAKING);
        let mut known = Vec::new();
        let mut changes = Vec::new();
        for key in self.all() {
            let Some(row) = self.row(&key) else { continue };
            let before = self.known.iter().find(|k| k.key == key);
            let from = before.map(|k| k.standing);
            let to = row.standing;
            let changed = if from == Some(to) || !settled {
                before.and_then(|k| k.changed)
            } else {
                Some(Instant::now())
            };
            if settled && from != Some(to) {
                let interrupted = row
                    .activity
                    .is_some_and(|a| a.phase == Some(Phase::Interrupted));
                changes.push(Change {
                    from,
                    to: Some(to),
                    label: row.label.to_string(),
                    agent: row.agent.to_string(),
                    asked: !matches!(self.observed_of(&key), Some(Observed::Waiting { .. })),
                    interrupted,
                    observed: row.observed,
                    evident: row.observed || row.activity.is_some() || row.note.is_some(),
                    note: match to {
                        Standing::Ended => Some(row.state.clone()),
                        _ => row.note.map(str::to_string),
                    },
                    key: key.clone(),
                });
            }
            known.push(Known {
                standing: to,
                changed,
                label: row.label.to_string(),
                agent: row.agent.to_string(),
                key,
            });
        }
        for gone in std::mem::replace(&mut self.known, known) {
            let ended = gone.standing == Standing::Ended;
            if settled && !ended && !self.known.iter().any(|k| k.key == gone.key) {
                changes.push(Change {
                    from: Some(gone.standing),
                    to: None,
                    key: gone.key,
                    label: gone.label,
                    agent: gone.agent,
                    asked: false,
                    interrupted: false,
                    observed: true,
                    evident: true,
                    note: None,
                });
            }
        }
        self.changes.append(&mut changes);
    }

    fn observed_of(&self, key: &Selection) -> Option<&Observed> {
        self.observed(self.session_id(key)?)
    }

    /// Where the cursor currently sits.
    pub fn selected_index(&self) -> usize {
        let keys = self.keys();
        match &self.selection {
            Some(sel) => keys
                .iter()
                .position(|k| k == sel)
                .unwrap_or_else(|| self.last_index.min(keys.len().saturating_sub(1))),
            None => 0,
        }
    }

    /// Re-anchor the cursor after the list has changed.
    ///
    /// If the selected row is still there, nothing moves — however much else
    /// appeared or vanished. Only when it is genuinely gone does the cursor
    /// fall back to whatever now occupies its place.
    fn reconcile_selection(&mut self) {
        let keys = self.keys();
        if keys.is_empty() {
            self.selection = None;
            self.last_index = 0;
            return;
        }
        if let Some(sel) = &self.selection
            && let Some(i) = keys.iter().position(|k| k == sel)
        {
            self.last_index = i;
            return;
        }
        let i = self.last_index.min(keys.len() - 1);
        self.selection = Some(keys[i].clone());
        self.last_index = i;
    }

    fn select_index(&mut self, i: usize) {
        let keys = self.keys();
        if let Some(k) = keys.get(i) {
            self.selection = Some(k.clone());
            self.last_index = i;
            self.moved = Some(Instant::now());
        }
    }

    /// Select this session, if it is still there. Returns whether it is.
    pub fn select(&mut self, key: &Selection) -> bool {
        if !self.all().any(|k| k == *key) {
            return false;
        }
        // Being sent to a row that is not listed must not lead nowhere.
        if !self.filter.is_empty() && !self.matches_filter(key) {
            self.filter.clear();
        }
        if let Some(i) = self.keys().iter().position(|k| k == key) {
            self.select_index(i);
        }
        true
    }

    pub fn get(&self, id: &VesselId) -> Option<&Session> {
        self.sessions.get(id)
    }

    /// The selected vessel, if the selection is on one Armada owns.
    ///
    /// Returns `None` when a discovered session is selected: those are not
    /// Armada's to resize or kill, and quietly acting on the wrong one would be
    /// worse than doing nothing.
    pub fn selected(&self) -> Option<&Session> {
        match &self.selection {
            Some(Selection::Owned(id)) => self.get(id),
            _ => None,
        }
    }

    pub fn selected_id(&self) -> Option<VesselId> {
        match &self.selection {
            Some(Selection::Owned(id)) => Some(id.clone()),
            _ => None,
        }
    }

    pub fn selection(&self) -> Option<&Selection> {
        self.selection.as_ref()
    }

    pub fn server(&self) -> Option<&Server> {
        self.server.as_ref()
    }

    /// The selected discovered session, if the selection is on one.
    pub fn selected_external(&self) -> Option<&Discovered> {
        match &self.selection {
            Some(Selection::Discovered(key)) => self.external.iter().find(|e| &e.key() == key),
            _ => None,
        }
    }

    pub fn select_next(&mut self) {
        let n = self.keys().len();
        if n > 0 {
            self.select_index((self.selected_index() + 1) % n);
        }
    }

    pub fn select_prev(&mut self) {
        let n = self.keys().len();
        if n > 0 {
            self.select_index((self.selected_index() + n - 1) % n);
        }
    }

    /// Move this many rows, stopping at either end.
    pub fn select_step(&mut self, by: isize) {
        let last = self.keys().len().saturating_sub(1);
        self.select_index(self.selected_index().saturating_add_signed(by).min(last));
    }

    /// Where a discovered session's terminal is.
    pub fn place(&self, key: &Selection) -> Option<&Place> {
        match key {
            Selection::Owned(_) => None,
            Selection::Discovered(key) => Some(&self.external(key)?.place),
        }
    }

    /// The row a session id belongs to.
    pub fn find(&self, sid: &str) -> Option<Selection> {
        self.all().find(|key| self.session_id(key) == Some(sid))
    }

    /// Start a vessel in `cwd` running `command`.
    ///
    /// Claude Code can be told its session id and given hooks for that session
    /// alone, so it reports from the first moment. Other agents are recognised
    /// by discovery shortly after, and report if their hooks are installed.
    pub fn spawn(&mut self, cwd: &Path, command: &str) -> armada_pty::Result<VesselId> {
        let mut parts = words(command).into_iter();
        let program = parts.next().unwrap_or_else(|| "sh".into());
        let mut args: Vec<String> = parts.collect();

        let is_claude = Path::new(&program)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "claude");

        let mut session_id = None;
        if is_claude {
            // Continuing a conversation keeps the id that it has.
            const KEEPS_ITS_OWN: &[&str] = &[
                "--session-id",
                "-c",
                "--continue",
                "-r",
                "--resume",
                "--from-pr",
            ];
            let named = |a: &String| {
                KEEPS_ITS_OWN.contains(&a.split_once('=').map_or(a.as_str(), |(flag, _)| flag))
            };
            if !args.iter().any(named) {
                let id = mint_session_id();
                args.push("--session-id".into());
                args.push(id.clone());
                session_id = Some(id);
            }
            // Passed inline so that nothing in the user's project is touched.
            if let (Some(binary), Some(socket)) = (&self.hook_binary, &self.hook_socket) {
                args.push("--settings".into());
                args.push(crate::install::claude_settings(binary, socket));
            }
        }

        let label = label_for(cwd);
        let id = VesselId::generate();
        let (client, grid, hosted) = match &self.server {
            Some(server) => {
                // The whole id, not its readable tail: names must not collide
                // with sessions another cockpit has started.
                let name = id.as_str().to_string();
                let argv: Vec<String> = std::iter::once(program).chain(args).collect();
                server.start(&NewSession {
                    name: &name,
                    label: &label,
                    command,
                    agent_session: session_id.as_deref(),
                    cwd,
                    argv: &argv,
                    geometry: self.geometry,
                    stays: true,
                })?;
                let (client, grid) = self.open(server.client(&name, self.geometry))?;
                (client, grid, Some(name))
            }
            None => {
                let spec = VesselSpec::new(&program)
                    .args(args)
                    .cwd(cwd)
                    .geometry(self.geometry);
                let (client, grid) = self.open(spec)?;
                (client, grid, None)
            }
        };

        self.insert(Session {
            id: id.clone(),
            client,
            hosted,
            session_id,
            observed: None,
            label,
            cwd: cwd.to_path_buf(),
            command: command.to_string(),
            grid,
            spawned: Instant::now(),
            last_bytes: 0,
            last_output: Instant::now(),
            exit: None,
            phase: None,
            asking: None,
            seen: false,
            drawn: None,
        });
        self.select(&Selection::Owned(id.clone()));
        Ok(id)
    }

    /// Start a vessel and wire up its output.
    fn open(&mut self, spec: VesselSpec) -> armada_pty::Result<(VesselId, SharedGrid)> {
        let (vessel, grid) = Vessel::spawn_with_grid(spec)?;
        let notify = Arc::clone(&self.on_output);
        grid.on_output(move || notify());
        Ok((self.registry.adopt(vessel), grid))
    }

    fn insert(&mut self, session: Session) {
        if let Some(sid) = &session.session_id {
            self.by_session.insert(sid.clone(), session.id.clone());
        }
        self.order.push(session.id.clone());
        self.sessions.insert(session.id.clone(), session);
    }

    /// Bring the fleet in line with what is on Armada's tmux server: sessions
    /// from before this cockpit started, ones another cockpit starts, and how
    /// any of them have ended.
    pub fn set_hosted(&mut self, listed: Vec<Hosted>) {
        for h in &listed {
            if self.ended.contains(&h.name) {
                continue;
            }
            match self.by_name(&h.name) {
                Some(id) => self.refresh_hosted(&id, h),
                None => self.adopt_hosted(h),
            }
        }
        self.ended.retain(|n| listed.iter().any(|h| &h.name == n));

        for session in self.sessions.values_mut() {
            let gone = session
                .hosted
                .as_ref()
                .is_some_and(|n| !listed.iter().any(|h| &h.name == n));
            // The listing may have been taken just before the session started.
            if gone && session.exit.is_none() && session.uptime() > SETTLED {
                session.exit = Some(ExitReason::Eof);
            }
        }
        self.reconcile_selection();
    }

    fn by_name(&self, name: &str) -> Option<VesselId> {
        self.sessions
            .values()
            .find(|s| s.hosted.as_deref() == Some(name))
            .map(|s| s.id.clone())
    }

    fn adopt_hosted(&mut self, h: &Hosted) {
        let Some(server) = &self.server else { return };
        let spec = server.client(&h.name, self.geometry);
        let Ok((client, grid)) = self.open(spec) else {
            return;
        };
        self.insert(Session {
            id: VesselId::generate(),
            client,
            hosted: Some(h.name.clone()),
            session_id: h.agent_session.clone(),
            observed: None,
            label: h.label.clone(),
            cwd: h.cwd.clone(),
            command: h.command.clone(),
            grid,
            spawned: Instant::now()
                .checked_sub(h.age)
                .unwrap_or_else(Instant::now),
            last_bytes: 0,
            last_output: Instant::now(),
            exit: h.exit,
            phase: None,
            asking: None,
            seen: false,
            drawn: None,
        });
    }

    fn refresh_hosted(&mut self, id: &VesselId, h: &Hosted) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        session.exit = h.exit;
        // The client died but the session did not: draw it with a new one.
        let lost = self
            .registry
            .get(&session.client)
            .is_none_or(|client| !client.is_running());
        if lost
            && let Some(server) = &self.server
            && let Ok((client, grid)) = self.open(server.client(&h.name, self.geometry))
            && let Some(session) = self.sessions.get_mut(id)
        {
            self.registry.remove(&session.client);
            session.client = client;
            session.grid = grid;
        }
    }

    /// Be told when any vessel started from now on produces output.
    pub fn on_output(&mut self, notify: impl Fn() + Send + Sync + 'static) {
        self.on_output = Arc::new(notify);
    }

    /// Record a session's totals so far.
    pub fn set_activity(&mut self, session_id: String, activity: Activity) {
        // Interrupting an agent is reported by no hook, so whatever it was last
        // said to be doing or asking would stand for ever.
        let before = self
            .activity
            .get(&session_id)
            .map_or(0, |a| a.interruptions);
        let interrupted =
            activity.phase == Some(Phase::Interrupted) && activity.interruptions > before;
        // A turn can also end without its hook, when an error ends it.
        let was = self.activity.get(&session_id).and_then(|a| a.phase);
        let finished = was == Some(Phase::Working) && activity.phase == Some(Phase::Idle);
        let busy = matches!(
            self.observed(&session_id),
            Some(Observed::Working | Observed::Running { .. })
        );
        if interrupted || (finished && busy) {
            self.set_observed(&session_id, None);
        }
        self.activity.insert(session_id, activity);
    }

    /// Record which subagents a session has had lately.
    pub fn set_subagents(&mut self, session_id: String, subagents: Vec<Subagent>) {
        if subagents.is_empty() {
            self.subagents.remove(&session_id);
        } else {
            self.subagents.insert(session_id, subagents);
        }
    }

    /// Point new vessels at the cockpit's hook endpoint.
    pub fn set_hook_endpoint(&mut self, binary: PathBuf, socket: PathBuf) {
        self.hook_binary = Some(binary);
        self.hook_socket = Some(socket);
    }

    /// Record what a hook says, and report which session it belonged to.
    ///
    /// The label is what the cockpit shows; `None` means no row matches yet.
    pub fn apply_hook(&mut self, event: &HookEvent) -> Option<String> {
        let sid = event.session_id();
        // The first notice of a request says what for. Those that follow it, or
        // follow the end of a turn, only repeat that it is waiting.
        let repeats = matches!(event, HookEvent::Notification { .. })
            && self.observed(sid).is_some_and(Observed::needs_you);
        if !repeats {
            let observed = observed_for(event);
            if matches!(observed, Some(Observed::Attention { .. })) {
                self.asked.insert(sid.to_string(), SystemTime::now());
            }
            self.seen.remove(sid);
            self.set_observed(sid, observed);
        }

        if let Some(id) = self.by_session.get(sid) {
            return self.get(id).map(|s| s.label.clone());
        }
        // `None` means it reported before discovery caught up with it. Its
        // state is stored all the same, for when that happens.
        self.external
            .iter()
            .find(|e| e.session.as_deref() == Some(sid))
            .map(|e| e.label.clone())
    }

    fn observed(&self, sid: &str) -> Option<&Observed> {
        match self.by_session.get(sid) {
            Some(id) => self.get(id)?.observed.as_ref(),
            None => self.external_observed.get(sid),
        }
    }

    /// Record what a session is known to be doing, or that it is not known.
    ///
    /// Kept for sessions Armada did not start as well: with hooks installed for
    /// the whole machine these are most of them.
    fn set_observed(&mut self, sid: &str, observed: Option<Observed>) {
        if let Some(id) = self.by_session.get(sid)
            && let Some(session) = self.sessions.get_mut(id)
        {
            session.observed = observed;
        } else if let Some(observed) = observed {
            self.external_observed.insert(sid.to_string(), observed);
        } else {
            self.external_observed.remove(sid);
        }
    }

    /// Replace what sessions seem to be asking.
    pub fn set_asking(&mut self, asking: HashMap<String, String>) {
        self.asking = asking;
    }

    /// The selected session was just typed into, so whatever it asked is being
    /// answered. No hook says so until the tool it asked about has finished,
    /// which can be a long time.
    pub fn answered(&mut self) {
        let sid = self.selection.as_ref().and_then(|k| self.session_id(k));
        let Some(sid) = sid.map(str::to_string) else {
            return;
        };
        self.asking.remove(&sid);
        if matches!(self.observed(&sid), Some(Observed::Attention { .. })) {
            self.set_observed(&sid, None);
        }
    }

    /// Move the selection to the next session that wants something, wrapping.
    pub fn select_next_needing_attention(&mut self) -> bool {
        if self.count(Standing::NeedsYou) == 0 {
            return false;
        }
        let wants = |fleet: &Self| {
            let keys = fleet.keys();
            let from = fleet.selected_index() + 1;
            (0..keys.len())
                .map(|offset| (from + offset) % keys.len())
                .find(|i| fleet.standing(&keys[*i]) == Standing::NeedsYou)
        };
        // One that is filtered out needs you just as much.
        let found = wants(self).or_else(|| {
            self.filter.clear();
            wants(self)
        });
        if let Some(i) = found {
            self.select_index(i);
        }
        found.is_some()
    }

    /// Replace the discovered rows with what a survey just found.
    pub fn set_discovered(&mut self, mut found: Vec<Discovered>) {
        // An agent found inside one of Armada's own sessions says which session
        // it is now. The id given at the start does not last: `/clear` and
        // `/resume` both change it, and agents other than Claude Code never
        // had one.
        for d in &found {
            if let (Place::Hosted(name), Some(sid)) = (&d.place, &d.session)
                && let Some(id) = self.by_name(name)
                && let Some(session) = self.sessions.get_mut(&id)
                && session.session_id.as_ref() != Some(sid)
            {
                if let Some(old) = session.session_id.replace(sid.clone()) {
                    self.by_session.remove(&old);
                }
                session.observed = self.external_observed.remove(sid);
                self.by_session.insert(sid.clone(), id);
            }
            // It says it is busy since it last asked for something, so it has
            // had its answer.
            if let (Some(sid), Some(busy)) = (&d.session, d.busy_since)
                && self.asked.get(sid).is_some_and(|asked| *asked < busy)
                && matches!(self.observed(sid), Some(Observed::Attention { .. }))
            {
                self.set_observed(sid, None);
            }
        }

        // What runs inside one of Armada's own sessions is that session, even
        // before it can be told which conversation it is having.
        found.retain(|d| match (&d.place, &d.session) {
            (Place::Hosted(name), _) if self.by_name(name).is_some() => false,
            (_, Some(sid)) => !self.by_session.contains_key(sid),
            _ => true,
        });

        let live = |sid: &String| {
            self.by_session.contains_key(sid)
                || found.iter().any(|d| d.session.as_ref() == Some(sid))
        };
        self.activity.retain(|sid, _| live(sid));
        self.subagents.retain(|sid, _| live(sid));
        self.asked.retain(|sid, _| live(sid));
        self.seen.retain(live);
        self.surveyed.get_or_insert_with(Instant::now);

        self.external = found;
        self.apply_reports();
        self.reconcile_selection();
    }

    /// Copy hook reports onto the rows they belong to.
    ///
    /// Runs every tick rather than only at discovery: a session that has just
    /// stopped to ask you a question should not go on claiming to be busy until
    /// the next survey.
    fn apply_reports(&mut self) {
        for row in &mut self.external {
            let sid = row.session.as_ref();
            row.reported = sid.and_then(|s| self.external_observed.get(s)).cloned();
            row.seen = sid.is_some_and(|s| self.seen.contains(s));
            row.asking = sid.and_then(|s| self.asking.get(s)).cloned();
            row.progress = sid.and_then(|s| self.activity.get(s)?.progress());
            row.phase = sid.and_then(|s| self.activity.get(s)?.phase);
        }
        for session in self.sessions.values_mut() {
            let sid = session.session_id.as_ref();
            session.seen = sid.is_some_and(|s| self.seen.contains(s));
            session.asking = sid.and_then(|s| self.asking.get(s)).cloned();
            session.phase = sid.and_then(|s| {
                let activity = self.activity.get(s)?;
                let since = activity.changed.and_then(|at| at.elapsed().ok());
                Some((activity.phase?, since))
            });
        }
    }

    /// Refresh derived state. Returns whether anything shown has changed.
    pub fn tick(&mut self) -> bool {
        self.apply_reports();
        let mut changed = false;
        for id in &self.order {
            let Some(session) = self.sessions.get_mut(id) else {
                continue;
            };

            let bytes = session.grid.bytes_processed();
            if bytes != session.last_bytes {
                session.last_bytes = bytes;
                session.last_output = Instant::now();
                changed = true;
            }

            // A client ending says nothing about a hosted session. Those are
            // reported on by the server, through `set_hosted`.
            if session.exit.is_none()
                && session.hosted.is_none()
                && let Some(vessel) = self.registry.get(&session.client)
            {
                session.exit = vessel.try_exit();
            }

            // As it reads, since a duration is never the same twice.
            let state = Some(session.state().label());
            if state != session.drawn {
                session.drawn = state;
                changed = true;
            }
        }

        let before = self.changes.len();
        self.note_changes();
        changed |= self.changes.len() > before;

        if self.moved.is_none_or(|at| at.elapsed() > HANDS_OFF) {
            let filed = std::mem::take(&mut self.filed);
            self.file();
            changed |= filed != self.filed;
        }
        changed
    }

    /// Stop the selected session and everything running in it. It stays in the
    /// list, showing how it ended.
    pub fn kill_selected(&mut self) -> Option<VesselId> {
        let id = self.selected_id()?;
        self.kill(&id);
        Some(id)
    }

    fn kill(&mut self, id: &VesselId) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        if session.exit.is_some() {
            return;
        }
        if let (Some(name), Some(server)) = (&session.hosted, &self.server) {
            let _ = server.kill(name);
            self.ended.insert(name.clone());
            session.exit = Some(ExitReason::Killed);
        } else if let Some(vessel) = self.registry.get_mut(&session.client) {
            session.exit = vessel.terminate().ok().or(Some(ExitReason::Killed));
        }
    }

    /// Stop every session Armada started.
    pub fn stop_all(&mut self) {
        for id in self.order.clone() {
            self.kill(&id);
        }
    }

    /// How many running sessions would end if the cockpit did.
    pub fn bound_to_cockpit(&self) -> usize {
        self.sessions
            .values()
            .filter(|s| s.hosted.is_none() && s.exit.is_none())
            .count()
    }

    /// Whether a session other than this one is at work somewhere in `dir`.
    pub fn others_in(&self, dir: &Path, this: &Selection) -> bool {
        // An agent reports where it is without any links on the way.
        let real = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        self.all().filter(|key| key != this).any(|key| {
            self.row(&key).is_some_and(|row| {
                row.standing != Standing::Ended
                    && row
                        .cwd
                        .is_some_and(|c| c.starts_with(dir) || c.starts_with(&real))
            })
        })
    }

    /// Remove the selected session from the list, if it has finished.
    pub fn dismiss_selected(&mut self) -> Option<VesselId> {
        let id = self.selected_id()?;
        self.dismiss(&id)?;
        Some(id)
    }

    /// Remove every finished session that is listed. Returns where they ran.
    pub fn dismiss_ended(&mut self) -> Vec<PathBuf> {
        let listed: Vec<_> = self.rows().into_iter().map(|row| row.key).collect();
        listed
            .into_iter()
            .filter_map(|key| match key {
                Selection::Owned(id) => self.dismiss(&id),
                _ => None,
            })
            .collect()
    }

    fn dismiss(&mut self, id: &VesselId) -> Option<PathBuf> {
        // Only a finished vessel can be dismissed; a running one must be
        // killed first, deliberately.
        self.sessions.get(id)?.exit?;
        let session = self.sessions.remove(id)?;
        self.registry.remove(&session.client);
        if let Some(sid) = session.session_id {
            self.by_session.remove(&sid);
        }
        // tmux keeps the session of an exited agent until told otherwise.
        if let (Some(name), Some(server)) = (session.hosted, &self.server)
            && self.ended.insert(name.clone())
        {
            let _ = server.kill(&name);
        }
        self.order.retain(|x| x != id);
        self.reconcile_selection();
        Some(session.cwd)
    }

    /// Resize every vessel. Called when the cockpit's layout changes, since
    /// vessels are sized to the preview pane rather than the whole terminal.
    pub fn resize_all(&mut self, geometry: Geometry) {
        if geometry == self.geometry {
            return;
        }
        self.geometry = geometry;
        for id in self.registry.ids() {
            if let Some(vessel) = self.registry.get_mut(&id) {
                let _ = vessel.resize(geometry);
            }
        }
    }

    /// Resize a single vessel, without changing the fleet's pane geometry.
    ///
    /// Used when one vessel is zoomed to the whole terminal while the rest stay
    /// at preview size.
    pub fn resize_one(&mut self, id: &VesselId, geometry: Geometry) {
        if let Some(session) = self.sessions.get(id)
            && let Some(vessel) = self.registry.get_mut(&session.client)
        {
            let _ = vessel.resize(geometry);
        }
    }

    /// Send bytes to a vessel's terminal input.
    pub fn write_input(&mut self, id: &VesselId, bytes: &[u8]) {
        if let Some(session) = self.sessions.get(id)
            && let Some(vessel) = self.registry.get_mut(&session.client)
        {
            // A vessel whose child just exited rejects writes with EIO. That is
            // a race we lose routinely, not an error worth surfacing.
            let _ = vessel.write_input(bytes);
        }
    }

    pub fn running(&self) -> usize {
        self.order
            .iter()
            .filter(|id| {
                self.sessions
                    .get(*id)
                    .is_some_and(|s| !matches!(s.state(), SessionState::Exited(_)))
            })
            .count()
    }
}

/// What a hook event says about a session's state.
fn observed_for(event: &HookEvent) -> Option<Observed> {
    match event {
        HookEvent::PreToolUse {
            tool_name, summary, ..
        } => Some(Observed::Running {
            tool: tool_name.clone(),
            summary: summary.clone(),
        }),
        HookEvent::Permission {
            tool_name, summary, ..
        } => Some(Observed::Attention {
            message: Some(match summary {
                Some(summary) => format!("wants to use {tool_name}: {summary}"),
                None => format!("wants to use {tool_name}"),
            }),
        }),
        HookEvent::Stop { last_message, .. } => Some(Observed::Waiting {
            message: last_message.clone(),
        }),
        HookEvent::Notification { message, .. } => Some(Observed::Attention {
            message: message.clone(),
        }),
        // It has the floor, between tools or before the first.
        HookEvent::PostToolUse { .. } | HookEvent::UserPrompt { .. } => Some(Observed::Working),
        // Something, but nothing that says what: fall back to inference.
        HookEvent::Other { .. } => None,
    }
}

/// What to call a session in this directory: the last component of its path.
fn label_for(cwd: &Path) -> String {
    cwd.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("/")
        .to_string()
}

/// One session as the screen shows it, whoever started it.
#[derive(Debug, Clone)]
pub struct Row<'a> {
    pub key: Selection,
    /// The group it is listed in, which may lag behind `standing`.
    pub filed: Standing,
    pub standing: Standing,
    /// Whether that changed a moment ago.
    pub fresh: bool,
    pub label: &'a str,
    pub agent: &'a str,
    /// Where it runs: `armada`, `tmux` or `elsewhere`.
    pub place: &'static str,
    pub state: String,
    /// Whether the state was reported rather than guessed.
    pub observed: bool,
    /// What it asks, said last, or is running.
    pub note: Option<&'a str>,
    pub cwd: Option<&'a Path>,
    pub activity: Option<&'a Activity>,
    /// Those it has had lately, whether running or not.
    pub subagents: &'a [Subagent],
}

/// A session as it was when last looked at.
struct Known {
    key: Selection,
    standing: Standing,
    /// When it was seen to become that. `None` if it was found that way.
    changed: Option<Instant>,
    label: String,
    agent: String,
}

/// A session that began, ended or changed its standing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub key: Selection,
    pub label: String,
    pub agent: String,
    /// `None` if it was not there before.
    pub from: Option<Standing>,
    /// `None` if it is not there any more.
    pub to: Option<Standing>,
    /// It needs you because it asked something, not because it finished.
    pub asked: bool,
    /// Its last turn was cut short.
    pub interrupted: bool,
    /// The agent said so, rather than it being guessed.
    pub observed: bool,
    /// There is more to go on than whether output has stopped.
    pub evident: bool,
    pub note: Option<String>,
}

/// An agent session Armada did not start, from any agent it can discover.
///
/// Deliberately flattened to what the fleet list needs: agents expose entirely
/// different things, and the cockpit should not make its operator care which.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    /// Which agent it is, shown so the two are never confused.
    pub agent: &'static str,
    /// Identifies the row for as long as it lasts, so that the cursor can point
    /// at it by identity rather than by position.
    pub key: String,
    /// The agent's id for the conversation, if it is known which it is having.
    pub session: Option<String>,
    pub label: String,
    /// What the agent says of itself, if anything. Read through
    /// [`Self::detail`], which prefers a hook report when there is one.
    pub status: Option<String>,
    pub status_needs_you: bool,
    /// When it last said that it was busy.
    pub busy_since: Option<SystemTime>,
    /// What its transcript suggests it is doing, for agents that say nothing.
    pub progress: Option<String>,
    pub phase: Option<Phase>,
    /// What its screen seems to ask.
    pub asking: Option<String>,
    /// Whether the operator has seen that it finished.
    pub seen: bool,
    /// The last thing a hook said about this session, if Armada's hook is
    /// installed globally and this session has run a tool since.
    pub reported: Option<Observed>,
    /// Where its terminal is, which decides whether Armada can show it.
    pub place: Place,
    pub pid: Option<i32>,
    pub cwd: Option<PathBuf>,
}

impl Discovered {
    pub fn new(found: Found, place: Place) -> Self {
        Self {
            agent: found.agent,
            key: found.key,
            session: found.session,
            label: found.label,
            status: found.status,
            status_needs_you: found.needs_you,
            busy_since: found.busy_since,
            progress: None,
            phase: None,
            asking: None,
            seen: false,
            reported: None,
            place,
            pid: found.pid,
            cwd: found.cwd,
        }
    }

    /// The best available answer to "what is this one doing".
    ///
    /// A hook report is first-hand and outranks the registry's status field,
    /// which is a leftover that nothing refreshes when a session goes quiet.
    pub fn detail(&self) -> String {
        if self.asks().is_some() {
            return "NEEDS YOU".into();
        }
        match self.current_report() {
            Some(o) => o.label(),
            None => self
                .status
                .clone()
                .or_else(|| self.progress.clone())
                .unwrap_or_else(|| "no recent status".into()),
        }
    }

    /// The last report, unless it is that it finished and you know.
    fn current_report(&self) -> Option<&Observed> {
        let known = |o: &&Observed| self.seen && matches!(o, Observed::Waiting { .. });
        self.reported.as_ref().filter(|o| !known(o))
    }

    /// What it seems to ask, unless it has said better itself.
    fn asks(&self) -> Option<&str> {
        let told = self.reported.as_ref().is_some_and(Observed::needs_you);
        self.asking.as_deref().filter(|_| !told)
    }

    fn standing(&self) -> Standing {
        if self.asks().is_some() {
            return Standing::NeedsYou;
        }
        match self.current_report() {
            Some(o) if o.needs_you() => Standing::NeedsYou,
            Some(_) => Standing::Working,
            None if self.status_needs_you => Standing::NeedsYou,
            None if self.busy_since.is_some() => Standing::Working,
            None if self.status.is_none() && self.phase == Some(Phase::Working) => {
                Standing::Working
            }
            None => Standing::Idle,
        }
    }
}

/// A row's identity, so the cursor survives the list changing around it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Selection {
    Owned(VesselId),
    Discovered(String),
}

impl Discovered {
    /// Stable across refreshes, and unique across agents.
    fn key(&self) -> String {
        format!("{}:{}", self.agent, self.key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_come_from_the_directory_name() {
        assert_eq!(label_for(Path::new("/Users/x/Projects/armada")), "armada");
        assert_eq!(label_for(Path::new("/")), "/");
    }

    #[test]
    fn only_exit_is_observed() {
        assert!(SessionState::Exited(ExitReason::Code(0)).is_observed());
        assert!(!SessionState::Working.is_observed());
        assert!(!SessionState::Starting.is_observed());
        assert!(!SessionState::Quiet(Duration::from_secs(9)).is_observed());
    }

    #[test]
    fn exit_reasons_read_plainly() {
        assert_eq!(SessionState::Exited(ExitReason::Code(0)).label(), "done");
        assert_eq!(SessionState::Exited(ExitReason::Code(7)).label(), "exit 7");
        assert_eq!(
            SessionState::Exited(ExitReason::Signal(15)).label(),
            "signal 15"
        );
    }

    #[test]
    fn selection_wraps_in_both_directions() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.order = vec![
            VesselId::from_raw("a"),
            VesselId::from_raw("b"),
            VesselId::from_raw("c"),
        ];
        assert_eq!(fleet.selected_index(), 0);
        fleet.select_prev();
        assert_eq!(fleet.selected_index(), 2, "wraps backwards from the top");
        fleet.select_next();
        assert_eq!(fleet.selected_index(), 0, "wraps forwards from the bottom");
    }

    fn discovered(agent: &'static str, id: &str) -> Discovered {
        Discovered {
            agent,
            key: id.into(),
            session: Some(id.into()),
            label: id.into(),
            status: None,
            status_needs_you: false,
            busy_since: None,
            progress: None,
            phase: None,
            asking: None,
            seen: false,
            reported: None,
            place: Place::Elsewhere,
            pid: None,
            cwd: None,
        }
    }

    fn working() -> Activity {
        let mut activity = Activity::default();
        activity.phase = Some(Phase::Working);
        activity
    }

    fn stop_hook(session_id: &str) -> HookEvent {
        HookEvent::Stop {
            session_id: session_id.into(),
            last_message: None,
        }
    }

    #[test]
    fn a_hook_from_a_session_armada_did_not_start_still_lands() {
        // The whole point of `armada hooks install`. Before this, `apply_hook`
        // looked the session up in `by_session` — which only ever holds what
        // Armada spawned — and returned None, so every event from every other
        // session on the machine was received and thrown away.
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.external = vec![discovered("claude", "sid-1")];

        assert_eq!(
            fleet.apply_hook(&stop_hook("sid-1")).as_deref(),
            Some("sid-1"),
            "a discovered session must be reported as the event's subject"
        );

        fleet.apply_reports();
        let row = &fleet.external[0];
        assert_eq!(row.detail(), "WAITING");
        assert!(
            row.standing() == Standing::NeedsYou,
            "and it must count toward the attention tally"
        );
        assert_eq!(fleet.count(Standing::NeedsYou), 1);
    }

    #[test]
    fn a_hook_report_outranks_the_registry_status() {
        // The registry `status` field is a leftover, not a heartbeat: a session
        // that stopped to ask a question still reads "busy 3s" there forever.
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        let mut row = discovered("claude", "sid-1");
        row.status = Some("busy 3s".into());
        fleet.external = vec![row];
        assert_eq!(fleet.external[0].detail(), "busy 3s");

        fleet.apply_hook(&stop_hook("sid-1"));
        fleet.apply_reports();
        assert_eq!(fleet.external[0].detail(), "WAITING");
    }

    fn permission_hook(session_id: &str) -> HookEvent {
        HookEvent::Permission {
            session_id: session_id.into(),
            tool_name: "Bash".into(),
            summary: Some("cargo test".into()),
        }
    }

    #[test]
    fn a_request_is_not_replaced_by_a_vaguer_reminder_of_it() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.apply_hook(&permission_hook("a"));
        let first = fleet.observed("a").cloned();
        fleet.apply_hook(&HookEvent::Notification {
            session_id: "a".into(),
            message: Some("Claude needs your permission".into()),
        });
        assert_eq!(fleet.observed("a").cloned(), first);
        assert!(matches!(
            first,
            Some(Observed::Attention { message: Some(m) }) if m.contains("cargo test")
        ));
    }

    #[test]
    fn a_request_stands_until_it_is_answered_one_way_or_another() {
        let ask = || {
            let mut fleet = Fleet::new(Geometry::new(80, 24), None);
            fleet.external = vec![discovered("claude", "a")];
            fleet.reconcile_selection();
            fleet.apply_hook(&permission_hook("a"));
            assert_eq!(
                fleet.count(Standing::NeedsYou),
                0,
                "not until the next tick"
            );
            fleet.tick();
            assert_eq!(fleet.count(Standing::NeedsYou), 1);
            fleet
        };

        // Typed into from here.
        let mut fleet = ask();
        fleet.answered();
        assert!(fleet.observed("a").is_none());

        // Answered in its own terminal: it says it is busy again.
        let mut fleet = ask();
        let mut row = discovered("claude", "a");
        row.busy_since = Some(SystemTime::now() - Duration::from_secs(60));
        fleet.set_discovered(vec![row.clone()]);
        assert!(fleet.observed("a").is_some(), "that was before it asked");
        row.busy_since = Some(SystemTime::now() + Duration::from_secs(1));
        fleet.set_discovered(vec![row]);
        assert!(fleet.observed("a").is_none());

        // Interrupted, which only its transcript mentions.
        let mut fleet = ask();
        let mut activity = Activity::default();
        fleet.set_activity("a".into(), activity.clone());
        assert!(fleet.observed("a").is_some());
        activity.phase = Some(Phase::Interrupted);
        activity.interruptions = 1;
        fleet.set_activity("a".into(), activity.clone());
        assert!(fleet.observed("a").is_none());
        // Having been interrupted once must not hide the next request.
        fleet.apply_hook(&permission_hook("a"));
        fleet.set_activity("a".into(), activity);
        assert!(fleet.observed("a").is_some());
    }

    #[test]
    fn an_agent_that_says_nothing_is_judged_by_its_transcript() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.external = vec![discovered("codex", "a")];
        fleet.tick();
        assert_eq!(fleet.external[0].detail(), "no recent status");
        fleet.set_activity("a".into(), working());
        fleet.tick();
        assert_eq!(fleet.external[0].detail(), "working");
    }

    #[test]
    fn answering_a_discovered_session_clears_its_report() {
        // Otherwise the row keeps claiming to need you after you have replied,
        // and the attention counter never comes back down.
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.external = vec![discovered("claude", "sid-1")];

        fleet.apply_hook(&stop_hook("sid-1"));
        fleet.apply_reports();
        assert!(fleet.external[0].standing() == Standing::NeedsYou);

        fleet.apply_hook(&HookEvent::UserPrompt {
            session_id: "sid-1".into(),
        });
        fleet.apply_reports();
        assert!(fleet.external[0].standing() != Standing::NeedsYou);
        assert_eq!(fleet.external[0].detail(), "working");
    }

    #[test]
    fn a_report_that_arrives_before_discovery_is_not_lost() {
        // Discovery runs every three seconds; a hook fires the instant a tool
        // does. Dropping the report because the row does not exist yet would
        // lose the first event of every new session on the machine.
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        assert!(fleet.apply_hook(&stop_hook("sid-1")).is_none());

        fleet.external = vec![discovered("claude", "sid-1")];
        fleet.apply_reports();
        assert_eq!(fleet.external[0].detail(), "WAITING");
    }

    #[test]
    fn reports_land_on_the_session_that_sent_them() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.external = vec![discovered("claude", "sid-1"), discovered("claude", "sid-2")];

        fleet.apply_hook(&HookEvent::PreToolUse {
            session_id: "sid-2".into(),
            tool_name: "Bash".into(),
            summary: Some("cargo test".into()),
        });
        fleet.apply_reports();

        assert_eq!(fleet.external[0].detail(), "no recent status");
        assert_eq!(fleet.external[1].detail(), "running Bash");
    }

    #[test]
    fn the_cursor_stays_on_the_same_session_when_another_disappears() {
        // The bug this replaced: rows are re-read every few seconds, and with
        // an index the cursor slid onto a different agent whenever a row above
        // it exited. Then `x` killed the wrong one.
        //
        // Four rows with the cursor in the middle, deliberately: with three and
        // the cursor at the end, clamping happens to land on the right row and
        // the test would pass either way.
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.external = vec![
            discovered("claude", "a"),
            discovered("claude", "b"),
            discovered("agy", "c"),
            discovered("agy", "d"),
        ];
        fleet.reconcile_selection();

        fleet.select_next();
        fleet.select_next();
        assert_eq!(fleet.selected_external().unwrap().label, "c");

        // "a" exits between refreshes; everything below it shifts up by one.
        // Index 2 now holds "d", so anything position-based lands on the wrong
        // agent.
        fleet.external = vec![
            discovered("claude", "b"),
            discovered("agy", "c"),
            discovered("agy", "d"),
        ];
        fleet.reconcile_selection();

        assert_eq!(
            fleet.selected_external().unwrap().label,
            "c",
            "the cursor must follow the session, not the position"
        );
    }

    #[test]
    fn the_cursor_falls_back_to_a_neighbour_when_its_own_row_disappears() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.external = vec![
            discovered("claude", "a"),
            discovered("claude", "b"),
            discovered("agy", "c"),
        ];
        fleet.reconcile_selection();
        fleet.select_next();
        assert_eq!(fleet.selected_external().unwrap().label, "b");

        // The selected session itself exits.
        fleet.external = vec![discovered("claude", "a"), discovered("agy", "c")];
        fleet.reconcile_selection();

        // Something sensible takes its place rather than the cursor vanishing.
        assert_eq!(fleet.selected_external().unwrap().label, "c");
    }

    #[test]
    fn the_same_id_from_two_agents_is_not_the_same_row() {
        // Claude session ids and agy conversation ids are both UUIDs; nothing
        // stops them colliding, and confusing the two would point the cursor at
        // the wrong agent entirely.
        let a = discovered("claude", "same-id");
        let b = discovered("agy", "same-id");
        assert_ne!(a.key(), b.key());
    }

    #[test]
    fn an_agent_found_inside_an_owned_session_is_that_session() {
        // `/clear` gives Claude Code a new session id. Without this the same
        // agent would be listed twice, and the owned row would never hear from
        // its hooks again.
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        let (client, grid) = fleet.open(VesselSpec::new("cat")).unwrap();
        let id = VesselId::from_raw("one");
        fleet.insert(Session {
            id: id.clone(),
            client,
            hosted: Some("name".into()),
            session_id: Some("old".into()),
            observed: None,
            label: "armada".into(),
            cwd: "/".into(),
            command: "claude".into(),
            grid,
            spawned: Instant::now(),
            last_bytes: 0,
            last_output: Instant::now(),
            exit: None,
            phase: None,
            asking: None,
            seen: false,
            drawn: None,
        });

        // The hook can get here before discovery does.
        assert!(fleet.apply_hook(&stop_hook("new")).is_none());
        let mut found = discovered("claude", "new");
        found.place = Place::Hosted("name".into());
        fleet.set_discovered(vec![found]);

        assert!(fleet.external.is_empty(), "it must not be listed twice");
        assert!(fleet.get(&id).unwrap().standing() == Standing::NeedsYou);
        assert_eq!(
            fleet.apply_hook(&stop_hook("new")).as_deref(),
            Some("armada")
        );
    }

    #[test]
    fn an_agent_is_not_at_work_before_it_is_asked_for_anything() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        let id = fleet.spawn(Path::new("/"), "/bin/cat").unwrap();
        assert!(fleet.get(&id).unwrap().standing() == Standing::Working);

        // Known by its id, it would have said so.
        fleet.sessions.get_mut(&id).unwrap().session_id = Some("new".into());
        fleet.by_session.insert("new".into(), id.clone());
        let session = fleet.get(&id).unwrap();
        assert_eq!(session.state(), SessionState::Ready);
        assert!(session.standing() == Standing::Idle && !session.state().is_observed());

        fleet.apply_hook(&HookEvent::UserPrompt {
            session_id: "new".into(),
        });
        assert!(fleet.get(&id).unwrap().standing() == Standing::Working);
    }

    fn labels(fleet: &Fleet) -> Vec<(Standing, String)> {
        let rows = fleet.rows();
        rows.iter()
            .map(|r| (r.filed, r.label.to_string()))
            .collect()
    }

    #[test]
    fn rows_are_filed_by_what_they_mean_but_not_under_your_hands() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.set_discovered(vec![
            discovered("codex", "a"),
            discovered("codex", "b"),
            discovered("codex", "c"),
        ]);
        fleet.set_activity("b".into(), working());
        fleet.apply_hook(&permission_hook("c"));
        fleet.tick();
        use Standing::*;
        let filed = |rows: &[(Standing, &str)]| -> Vec<_> {
            rows.iter().map(|(s, l)| (*s, l.to_string())).collect()
        };
        let before = filed(&[(NeedsYou, "c"), (Working, "b"), (Idle, "a")]);
        assert_eq!(labels(&fleet), before);
        assert_eq!(fleet.selected_row().unwrap().label, "a", "the cursor stays");

        // While you are moving about, what changes says so but stays put, and
        // what is new joins the end of its group.
        fleet.select_prev();
        fleet.apply_hook(&permission_hook("a"));
        fleet.set_discovered(vec![
            discovered("codex", "a"),
            discovered("codex", "b"),
            discovered("codex", "c"),
            discovered("codex", "d"),
        ]);
        fleet.apply_hook(&permission_hook("d"));
        fleet.tick();
        assert_eq!(
            labels(&fleet),
            filed(&[
                (NeedsYou, "c"),
                (NeedsYou, "d"),
                (Working, "b"),
                (Idle, "a")
            ])
        );
        assert_eq!(fleet.rows()[3].standing, NeedsYou);

        fleet.moved = Instant::now().checked_sub(HANDS_OFF * 2);
        fleet.tick();
        assert_eq!(
            labels(&fleet),
            filed(&[
                (NeedsYou, "a"),
                (NeedsYou, "c"),
                (NeedsYou, "d"),
                (Working, "b")
            ])
        );
        assert_eq!(fleet.selected_row().unwrap().label, "b");
    }

    #[test]
    fn a_filter_narrows_the_list_but_hides_nobody_who_needs_you() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        let mut far = discovered("agy", "far");
        far.cwd = Some("/x/Tidepool".into());
        fleet.set_discovered(vec![discovered("claude", "near"), far]);
        fleet.set_filter("agy tide".into());
        assert_eq!(fleet.selected_row().unwrap().label, "far");
        assert_eq!(fleet.rows().len(), 1);

        fleet.apply_hook(&permission_hook("near"));
        fleet.tick();
        assert_eq!(fleet.count(Standing::NeedsYou), 1, "counted all the same");
        assert!(fleet.select_next_needing_attention());
        assert_eq!(fleet.selected_row().unwrap().label, "near");
        assert_eq!(fleet.filter(), "");
    }

    #[test]
    fn a_finished_session_stops_asking_once_you_have_seen_it() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.set_discovered(vec![discovered("claude", "a"), discovered("claude", "b")]);
        for sid in ["a", "b"] {
            fleet.apply_hook(&stop_hook(sid));
        }
        fleet.tick();
        assert_eq!(fleet.count(Standing::NeedsYou), 2);
        fleet.saw_selected();
        assert_eq!(fleet.count(Standing::NeedsYou), 1);
        // Finishing again is news again.
        fleet.apply_hook(&stop_hook("a"));
        fleet.tick();
        assert_eq!(fleet.count(Standing::NeedsYou), 2);

        // A question is not settled by being looked at.
        fleet.apply_hook(&permission_hook("a"));
        fleet.tick();
        fleet.saw_selected();
        assert_eq!(fleet.count(Standing::NeedsYou), 2);
    }

    #[test]
    fn a_question_seen_on_screen_counts_but_is_not_called_a_fact() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.set_discovered(vec![discovered("agy", "a")]);
        // Its hooks report that it is working, right up to the question.
        fleet.apply_hook(&HookEvent::UserPrompt {
            session_id: "a".into(),
        });
        fleet.set_asking([("a".into(), "Run this?".into())].into());
        fleet.tick();
        let row = fleet.selected_row().unwrap();
        assert_eq!(
            (row.standing, row.note),
            (Standing::NeedsYou, Some("Run this?"))
        );
        assert!(!row.observed);

        fleet.answered();
        fleet.tick();
        assert_eq!(fleet.count(Standing::NeedsYou), 0);
    }

    #[test]
    fn a_turn_that_ends_without_its_hook_still_ends() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.set_discovered(vec![discovered("codex", "a")]);
        fleet.apply_hook(&HookEvent::UserPrompt {
            session_id: "a".into(),
        });
        fleet.set_activity("a".into(), working());
        fleet.tick();
        assert_eq!(fleet.count(Standing::Working), 1);
        let mut done = working();
        done.phase = Some(Phase::Idle);
        fleet.set_activity("a".into(), done);
        fleet.tick();
        assert_eq!(fleet.count(Standing::Working), 0);
    }

    #[test]
    fn changes_are_reported_once_and_not_while_taking_stock() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.set_discovered(vec![discovered("codex", "a"), discovered("codex", "b")]);
        fleet.set_activity("a".into(), working());
        fleet.tick();
        assert_eq!(fleet.take_changes(), []);

        fleet.surveyed = Instant::now().checked_sub(STOCKTAKING * 2);
        fleet.apply_hook(&permission_hook("a"));
        fleet.set_discovered(vec![discovered("codex", "a"), discovered("codex", "c")]);
        fleet.tick();
        let changes: Vec<_> = fleet
            .take_changes()
            .into_iter()
            .map(|c| (c.label, c.from, c.to, c.asked))
            .collect();
        use Standing::*;
        assert_eq!(
            changes,
            [
                ("a".into(), Some(Working), Some(NeedsYou), true),
                ("c".into(), None, Some(Idle), true),
                ("b".into(), Some(Idle), None, false),
            ]
        );
        assert!(fleet.rows()[0].fresh);
        fleet.tick();
        assert_eq!(fleet.take_changes(), []);
    }

    #[test]
    fn subagents_are_counted_and_go_with_their_session() {
        let now = SystemTime::now();
        let one = Subagent {
            id: "x".into(),
            name: "Explore".into(),
            started: now,
            written: now,
            done: false,
            tool: None,
            doing: None,
            tokens: 0,
        };
        let done = Subagent {
            done: true,
            ..one.clone()
        };
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.set_discovered(vec![discovered("claude", "a"), discovered("claude", "b")]);
        fleet.set_subagents("a".into(), vec![one.clone(), done]);
        fleet.set_subagents("b".into(), vec![one]);
        assert_eq!(fleet.running_subagents(now), 2);
        assert_eq!(fleet.rows()[0].subagents.len(), 2);

        fleet.set_subagents("b".into(), Vec::new());
        assert_eq!(fleet.running_subagents(now), 1);
        fleet.set_discovered(vec![discovered("claude", "b")]);
        assert_eq!(fleet.running_subagents(now), 0);
    }

    #[test]
    fn an_emptied_fleet_clears_the_cursor() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.external = vec![discovered("claude", "a")];
        fleet.reconcile_selection();
        assert!(fleet.selected_external().is_some());

        fleet.external.clear();
        fleet.reconcile_selection();
        assert!(fleet.selected_external().is_none());
        assert!(fleet.selected().is_none());
    }

    #[test]
    fn selection_on_an_empty_fleet_is_harmless() {
        let mut fleet = Fleet::new(Geometry::new(80, 24), None);
        fleet.select_next();
        fleet.select_prev();
        assert!(fleet.selected().is_none());
    }
}
