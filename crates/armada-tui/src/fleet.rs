use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use armada_adapter::activity::{Activity, Phase};
use armada_adapter::claude_code::mint_session_id;
use armada_adapter::{Found, short_duration};
use armada_core::{ExitReason, Geometry, VesselId};
use armada_pty::{SharedGrid, Vessel, VesselRegistry, VesselSpec};
use armada_tmux::{Hosted, NewSession, Server};

use crate::hooks::HookEvent;
use crate::locate::Place;

/// Output seen more recently than this counts as "working".
const WORKING_WINDOW: Duration = Duration::from_millis(750);

/// A vessel that has produced nothing at all for this long is still starting up
/// rather than idle.
const STARTUP_GRACE: Duration = Duration::from_millis(1500);

/// How long a new session may be missing from a listing before that means it has
/// ended.
const SETTLED: Duration = Duration::from_secs(4);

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
    /// Running a tool, reported by a hook. Observed.
    Running {
        tool: String,
        summary: Option<String>,
    },
    /// Finished its turn and is waiting for you, with what it last said.
    /// Observed.
    Waiting { message: Option<String> },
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
            Self::Exited(_) | Self::Running { .. } | Self::Waiting { .. } | Self::Attention { .. }
        )
    }

    /// Whether this vessel is waiting on a human.
    pub fn needs_you(&self) -> bool {
        matches!(self, Self::Waiting { .. } | Self::Attention { .. })
    }

    pub fn label(&self) -> String {
        match self {
            Self::Starting => "starting".into(),
            Self::Working => "working".into(),
            Self::Quiet(d) => format!("quiet {}", short_duration(*d)),
            Self::Running { tool, .. } => format!("running {tool}"),
            Self::Waiting { .. } => "WAITING".into(),
            Self::Attention { .. } => "NEEDS YOU".into(),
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
    /// The state last drawn, to notice when time alone has changed it.
    drawn: Option<SessionState>,
}

/// The last thing a hook reported about a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observed {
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
            Self::Running { tool, .. } => format!("running {tool}"),
            Self::Waiting { .. } => "WAITING".into(),
            Self::Attention { .. } => "NEEDS YOU".into(),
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
        // A hook is fact; prefer it over anything inferred from quiescence.
        match &self.observed {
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
            on_output: Arc::new(|| {}),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty() && self.external.is_empty()
    }

    pub fn owned_is_empty(&self) -> bool {
        self.order.is_empty()
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// Identities of every row, in display order.
    fn keys(&self) -> Vec<Selection> {
        self.order
            .iter()
            .cloned()
            .map(Selection::Owned)
            .chain(self.external.iter().map(|e| Selection::Discovered(e.key())))
            .collect()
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
        }
    }

    pub fn ids(&self) -> &[VesselId] {
        &self.order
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

    /// Total rows in the fleet list: owned vessels plus discovered sessions.
    fn row_count(&self) -> usize {
        self.order.len() + self.external.len()
    }

    pub fn select_next(&mut self) {
        let n = self.row_count();
        if n > 0 {
            self.select_index((self.selected_index() + 1) % n);
        }
    }

    pub fn select_prev(&mut self) {
        let n = self.row_count();
        if n > 0 {
            self.select_index((self.selected_index() + n - 1) % n);
        }
    }

    /// Start a vessel in `cwd` running `command`.
    ///
    /// Claude Code can be told its session id and given hooks for that session
    /// alone, so it reports from the first moment. Other agents are recognised
    /// by discovery shortly after, and report if their hooks are installed.
    pub fn spawn(&mut self, cwd: &Path, command: &str) -> armada_pty::Result<VesselId> {
        let mut parts = command.split_whitespace().map(str::to_string);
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
            drawn: None,
        });
        self.selection = Some(Selection::Owned(id.clone()));
        self.last_index = self.order.len() - 1;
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
        if activity.phase == Some(Phase::Interrupted) && activity.interruptions > before {
            self.set_observed(&session_id, None);
        }
        self.activity.insert(session_id, activity);
    }

    /// What the selected session has done, owned or discovered. `None` when
    /// there is no transcript to say.
    pub fn selected_activity(&self) -> Option<&Activity> {
        let id = match &self.selection {
            Some(Selection::Owned(id)) => self.get(id)?.session_id.as_deref()?,
            _ => self.selected_external()?.session.as_deref()?,
        };
        self.activity.get(id)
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

    /// The selected session was just typed into, so whatever it asked is being
    /// answered. No hook says so until the tool it asked about has finished,
    /// which can be a long time.
    pub fn answered(&mut self) {
        let sid = match &self.selection {
            Some(Selection::Owned(id)) => self.get(id).and_then(|s| s.session_id.clone()),
            _ => self.selected_external().and_then(|e| e.session.clone()),
        };
        if let Some(sid) = sid
            && matches!(self.observed(&sid), Some(Observed::Attention { .. }))
        {
            self.set_observed(&sid, None);
        }
    }

    /// How many things in the fleet are waiting on a human, owned or not.
    ///
    /// Discovered sessions count: a session waiting in another window is
    /// exactly as much your problem as one Armada started.
    pub fn needing_attention(&self) -> usize {
        let owned = self
            .order
            .iter()
            .filter(|id| {
                self.sessions
                    .get(*id)
                    .is_some_and(|s| s.state().needs_you())
            })
            .count();
        owned + self.external.iter().filter(|e| e.needs_you()).count()
    }

    /// Move the selection to the next vessel that wants something, wrapping.
    ///
    /// The list itself is deliberately never reordered: shuffling rows under
    /// the cursor while someone is reading them is worse than making them jump.
    pub fn select_next_needing_attention(&mut self) -> bool {
        let n = self.row_count();
        if n == 0 {
            return false;
        }
        for offset in 1..=n {
            let i = (self.selected_index() + offset) % n;
            let wants = match self.order.get(i) {
                Some(id) => self.sessions.get(id).is_some_and(|s| s.state().needs_you()),
                None => self
                    .external
                    .get(i - self.order.len())
                    .is_some_and(|e| e.needs_you()),
            };
            if wants {
                self.select_index(i);
                return true;
            }
        }
        false
    }

    /// Everything in the fleet, owned first, then discovered.
    pub fn items(&self) -> Vec<FleetItem<'_>> {
        let mut items: Vec<FleetItem> = self
            .order
            .iter()
            .filter_map(|id| self.sessions.get(id))
            .map(FleetItem::Owned)
            .collect();
        items.extend(self.external.iter().map(FleetItem::External));
        items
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
        self.asked.retain(|sid, _| live(sid));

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
            row.progress = sid.and_then(|s| self.activity.get(s)?.progress());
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

            let state = Some(session.state());
            if state != session.drawn {
                session.drawn = state;
                changed = true;
            }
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

    /// Remove finished sessions from the list.
    pub fn dismiss_selected(&mut self) -> Option<VesselId> {
        let id = self.selected_id()?;
        // Only a finished vessel can be dismissed; a running one must be
        // killed first, deliberately.
        self.sessions.get(&id)?.exit?;
        let session = self.sessions.remove(&id)?;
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
        self.order.retain(|x| x != &id);
        self.reconcile_selection();
        Some(id)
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
        // It is getting on with something, but what is not known: fall back to
        // inference rather than claim to know.
        HookEvent::PostToolUse { .. } | HookEvent::UserPrompt { .. } | HookEvent::Other { .. } => {
            None
        }
    }
}

/// A row in the fleet list. for a working directory: its last component.
fn label_for(cwd: &Path) -> String {
    cwd.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("/")
        .to_string()
}

/// A row in the fleet list.
///
/// The two are rendered differently and accept different actions, because one
/// is a process Armada controls and the other is somebody else's terminal.
pub enum FleetItem<'a> {
    Owned(&'a Session),
    External(&'a Discovered),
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
        match &self.reported {
            Some(o) => o.label(),
            None => self
                .status
                .clone()
                .or_else(|| self.progress.clone())
                .unwrap_or_else(|| "no recent status".into()),
        }
    }

    pub fn needs_you(&self) -> bool {
        match &self.reported {
            Some(o) => o.needs_you(),
            None => self.status_needs_you,
        }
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
            reported: None,
            place: Place::Elsewhere,
            pid: None,
            cwd: None,
        }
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
            row.needs_you(),
            "and it must count toward the attention tally"
        );
        assert_eq!(fleet.needing_attention(), 1);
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
            assert_eq!(fleet.needing_attention(), 0, "not until the next tick");
            fleet.tick();
            assert_eq!(fleet.needing_attention(), 1);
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
        fleet.set_activity(
            "a".into(),
            Activity {
                phase: Some(Phase::Working),
                ..Default::default()
            },
        );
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
        assert!(fleet.external[0].needs_you());

        fleet.apply_hook(&HookEvent::UserPrompt {
            session_id: "sid-1".into(),
        });
        fleet.apply_reports();
        assert!(!fleet.external[0].needs_you());
        assert_eq!(fleet.external[0].detail(), "no recent status");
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
            drawn: None,
        });

        // The hook can get here before discovery does.
        assert!(fleet.apply_hook(&stop_hook("new")).is_none());
        let mut found = discovered("claude", "new");
        found.place = Place::Hosted("name".into());
        fleet.set_discovered(vec![found]);

        assert!(fleet.external.is_empty(), "it must not be listed twice");
        assert!(fleet.get(&id).unwrap().state().needs_you());
        assert_eq!(
            fleet.apply_hook(&stop_hook("new")).as_deref(),
            Some("armada")
        );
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
        assert_eq!(fleet.len(), 0);
    }
}

/// A row's identity, so the cursor survives the list changing around it.
#[derive(Debug, Clone, PartialEq, Eq)]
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
