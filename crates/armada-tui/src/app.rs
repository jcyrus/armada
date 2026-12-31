use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime};

use crate::conversation::Conversation;
use armada_adapter::codex::{Message, Rollouts, codex_home};
use armada_adapter::system::Running;
use armada_core::Geometry;
use armada_pty::SharedGrid;
use armada_tmux::{KeyInput, Lens, LensEvent, Server, Target};
use crossterm::ExecutableCommand;
use crossterm::terminal::{Clear, ClearType};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Position, Rect};

use crate::clipboard;
use crate::clock::Clock;
use crate::config::Loaded;
use crate::fleet::{Change, Fleet, Selection, Standing};
use crate::hooks::{HookEvent, HookServer, Report};
use crate::input::{
    self, ASK_BACKGROUND, Input, Key, KeyDecoder, Mouse, MouseAction, Stdin, read_stdin,
};
use crate::ledger::Ledger;
use crate::limits::Limits;
use crate::locate::Place;
use crate::marked::{Marked, Source, Stage};
use crate::notify::{self, News, Notifier};
use crate::palette::{self, Command, Keys, Palette};
use crate::recent;
use crate::repo::{Changes, FileChange, Repo, RepoEvent, Watch};
use crate::shell::{self, Shell};
use crate::spawn::{Outcome, SpawnPrompt};
use crate::survey::{Finding, Survey};
use crate::terminal::{Tui, set_mouse};
use crate::timeline::{Entry, Kind, Timeline, describe};
use crate::ui::{self, Hit, SpawnHit, layout, theme::Theme};
use crate::worktree::{self, Spent};

/// The shortest gap between two frames. A flood of agent output is drawn at
/// this rate however fast it arrives.
const MIN_FRAME: Duration = Duration::from_millis(33);

/// How long to sleep when nothing is happening. Only the terminal size is
/// polled, and this is how stale it may get.
const IDLE: Duration = Duration::from_millis(200);

/// How often the mark of a working session turns.
const BEAT: Duration = Duration::from_millis(330);

/// How often the diff on screen is read again.
const DIFF_AGE: Duration = Duration::from_secs(3);

/// How far one notch of the wheel moves.
const NOTCH: isize = 3;

/// How long an agent may take to exit once asked.
const ENDING: Duration = Duration::from_secs(8);

/// How long a lone ESC may be the start of a longer sequence.
const ESCAPE_WAIT: Duration = Duration::from_millis(50);

/// How long the first frame waits for the terminal to say what its background
/// is, so as not to change colour, and how long an answer is looked out for.
const ANSWER_WAIT: Duration = Duration::from_millis(100);
const ANSWER_LIMIT: Duration = Duration::from_secs(2);

/// How often things that age on screen, such as uptimes, are redrawn, and how
/// often the settings and the hook socket are looked at.
const SECOND: Duration = Duration::from_secs(1);

/// Anything that can wake the cockpit.
enum Wake {
    Stdin(Stdin),
    /// Some vessel has new output. Sent once until it has been looked at.
    Output,
    Report(Report),
    Survey(Finding),
    Lens(LensEvent),
    Repo(RepoEvent),
    /// How asking a session to stop went.
    Ended(String),
    Transcript(String, io::Result<(Vec<Message>, bool)>),
    /// Text was to be copied, and whether a program here took it.
    Copied(String, bool),
    /// A worktree was to be made, for a session to start in.
    Worktree {
        made: Result<PathBuf, String>,
        /// The directory it was asked for from.
        from: PathBuf,
        command: String,
    },
    /// What a session to be dismissed leaves in its worktree: nothing, or else
    /// what would be lost.
    Inspected {
        key: Selection,
        label: String,
        found: Result<Spent, String>,
    },
}

/// Step back out of an agent's terminal. Ctrl-] — the telnet escape.
///
/// Deliberately not Ctrl-C: that belongs to the agent. A supervisor that
/// swallowed it could not be used to interrupt anything.
const STEP_OUT: u8 = 0x1d;

/// Go on typing into the next session that needs you. Ctrl-\, beside it.
const SWITCH: u8 = 0x1c;

/// Names Armada's own tmux server, so that a test or a second setup can have
/// one apart. `off` runs agents directly under the cockpit instead.
const TMUX_ENV: &str = "ARMADA_TMUX";

/// What the keyboard is doing.
pub enum Mode {
    /// Moving around the fleet.
    Fleet,
    /// Choosing a directory and command for a new session.
    Spawn(Box<SpawnPrompt>),
    /// Asking before something that cannot be undone.
    Confirm(Confirm),
    /// Typing into this session.
    Focus(Selection),
    /// Typing into the operator's own shell.
    Shell,
    /// Typing what the fleet is to be narrowed down to.
    Filter,
    /// Finding a session or command by name.
    Palette(Box<Palette>),
    /// Reading what has changed in the selected session's project.
    Files(Files),
    /// Moving through the timeline. Counted from the latest event.
    Timeline(usize),
    /// Reading about the selected session.
    Details,
    Transcript(Box<Conversation>),
    Help,
}

/// Where somebody is in the changed files.
#[derive(Debug, Default)]
pub struct Files {
    pub selected: usize,
    /// Lines of the diff above the ones on screen.
    pub scroll: usize,
    /// The diff last read, and which file it is of.
    pub diff: Option<(String, Vec<String>)>,
    /// What was last asked for, and when.
    asked: Option<(FileChange, Instant)>,
}

/// Something worth a second keystroke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirm {
    /// Stop a session that Armada started.
    Kill(Selection),
    /// Stop a session that somebody started elsewhere.
    End(Box<Ending>),
    /// Stop everything Armada started, and quit. The shell is part of that, if
    /// there is one.
    StopAll { shell: bool },
    /// Quit. That ends only what runs directly under the cockpit, but one key
    /// is easily pressed by mistake.
    Quit,
    /// Dismiss a session, and remove the worktree made for it.
    Dismiss(Box<Parting>),
}

/// A finished session whose worktree can go with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parting {
    pub key: Selection,
    pub label: String,
    pub worktree: Spent,
}

/// Which session is to end. All of it is settled before asking, so that a yes
/// can only be to what the question said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ending {
    pub label: String,
    pub agent: &'static str,
    pub working: bool,
    process: Running,
}

pub struct App {
    fleet: Fleet,
    mode: Mode,
    wakes: Receiver<Wake>,
    waker: Sender<Wake>,
    /// Whether an [`Wake::Output`] is already on its way.
    output_pending: Arc<AtomicBool>,
    /// Called when any terminal has output, from a thread of its own.
    on_output: Arc<dyn Fn() + Send + Sync>,
    /// How much of each subscription is used.
    limits: Limits,
    /// The operator's own shell, once opened from here.
    shell: Option<Shell>,
    survey: Option<Survey>,
    decoder: KeyDecoder,
    /// When the terminal was asked for its background, until it answers.
    asked: Option<Instant>,
    should_quit: bool,
    status: Option<String>,
    config: Loaded,
    notifier: Notifier,
    /// Terminal size as of the last poll, so a resize is noticed without
    /// depending on a `SIGWINCH` handler.
    terminal_size: (u16, u16),
    /// Shows and reaches panes in the user's own tmux, and the history of any
    /// tmux session. `None` only if its thread could not be started.
    lens: Option<Lens>,
    /// What the lens has shown of the panes it is looking at.
    pictures: Vec<(Target, SharedGrid)>,
    /// Panes that turned out to be gone.
    lost: Vec<Target>,
    /// Whether every terminal is on screen at once, instead of the fleet.
    wall: bool,
    timeline: Timeline,
    /// Asks Git what has changed. `None` if its thread could not be started.
    repo: Option<Repo>,
    changes: Option<Changes>,
    theme: Theme,
    clock: Clock,
    /// Turns the mark of a working session.
    beat: usize,
    /// Whether clicks come here, rather than selecting text.
    mouse: bool,
    /// Whether the focused session has the whole screen.
    zoomed: bool,
    /// Lines scrolled back from the live screen of the selected session.
    back: usize,
    /// What `back` applies to. Moving on to another session starts it afresh.
    back_of: Option<Selection>,
    /// Text of the selected session marked with the mouse.
    marked: Option<Marked>,
    /// Whether what is copied goes to the clipboard.
    clipboard: bool,
    /// The hook endpoint supervised sessions report to. `None` if it could not
    /// be bound — the cockpit still works, with inferred states only.
    hooks: Option<HookServer>,
    ledger: Option<Ledger>,
    rules: crate::risk::Rules,
    last_interaction: Instant,
    /// Holds the time still, so that a test sees the same screen every time.
    #[cfg(test)]
    pub stopped_at: Option<SystemTime>,
}

impl App {
    pub fn new(terminal_size: (u16, u16)) -> Self {
        let server = private_server();
        let mut app = Self::alone(terminal_size, server.clone());
        app.config = Loaded::load();
        app.theme = Theme::detect().coloured(app.config.config.colours);
        app.clock = Clock::new(SystemTime::now());
        app.rules = crate::risk::Rules::load();
        app.ledger = Ledger::open();
        app.limits = Limits::open();
        app.clipboard = true;

        // Hooks are what turn guessed states into observed ones. If the
        // endpoint cannot be bound the cockpit still runs — it just goes back
        // to inferring, and says so by rendering everything dim.
        app.hooks = bind_hooks(&app.waker);
        if let (Some(server), Some(binary)) = (&app.hooks, crate::install::hook_binary_path().ok())
        {
            app.fleet
                .set_hook_endpoint(binary, server.socket_path().to_path_buf());
        }

        let tx = app.waker.clone();
        let report = move |finding| drop(tx.send(Wake::Survey(finding)));
        app.survey = Survey::spawn(server, report).ok();
        let tx = app.waker.clone();
        app.lens = Lens::spawn(move |event| drop(tx.send(Wake::Lens(event)))).ok();
        let tx = app.waker.clone();
        app.repo = Repo::spawn(move |event| drop(tx.send(Wake::Repo(event)))).ok();
        app
    }

    /// A cockpit that looks at nothing outside itself.
    pub fn alone(terminal_size: (u16, u16), server: Option<Server>) -> Self {
        let (waker, wakes) = mpsc::channel();
        let mut fleet = Fleet::new(preview_geometry(terminal_size, false), server);
        let output_pending = Arc::new(AtomicBool::new(false));
        let (pending, tx) = (Arc::clone(&output_pending), waker.clone());
        let on_output: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if !pending.swap(true, Ordering::AcqRel) {
                let _ = tx.send(Wake::Output);
            }
        });
        let notify = Arc::clone(&on_output);
        fleet.on_output(move || notify());
        Self {
            fleet,
            mode: Mode::Fleet,
            wakes,
            waker,
            output_pending,
            on_output,
            shell: None,
            survey: None,
            decoder: KeyDecoder::new(),
            asked: None,
            should_quit: false,
            status: None,
            config: Loaded::defaults(),
            notifier: Notifier::default(),
            terminal_size,
            lens: None,
            pictures: Vec::new(),
            lost: Vec::new(),
            wall: false,
            timeline: Timeline::default(),
            repo: None,
            changes: None,
            theme: Theme::new(ui::theme::Depth::True),
            clock: Clock::utc(),
            beat: 0,
            mouse: true,
            zoomed: false,
            back: 0,
            back_of: None,
            marked: None,
            clipboard: false,
            hooks: None,
            ledger: None,
            limits: Limits::default(),
            rules: crate::risk::Rules::defaults(),
            last_interaction: Instant::now(),
            #[cfg(test)]
            stopped_at: None,
        }
    }

    pub fn fleet(&self) -> &Fleet {
        &self.fleet
    }

    #[cfg(test)]
    pub fn fleet_mut(&mut self) -> &mut Fleet {
        &mut self.fleet
    }

    #[cfg(test)]
    pub fn timeline_mut(&mut self) -> &mut Timeline {
        &mut self.timeline
    }

    #[cfg(test)]
    pub fn ask_to_confirm(&mut self, what: Confirm) {
        self.mode = Mode::Confirm(what);
    }

    #[cfg(test)]
    pub fn ask(&mut self, prompt: SpawnPrompt) {
        self.mode = Mode::Spawn(Box::new(prompt));
    }

    #[cfg(test)]
    pub fn set_shell(&mut self, shell: Shell) {
        self.shell = Some(shell);
    }

    #[cfg(test)]
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    pub fn mode(&self) -> &Mode {
        &self.mode
    }

    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    pub fn zoomed(&self) -> bool {
        self.zoomed
    }

    /// Lines scrolled back from the selected session's live screen.
    pub fn back(&self) -> usize {
        self.back
    }

    pub fn marked(&self) -> Option<&Marked> {
        self.marked.as_ref()
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    pub fn now(&self) -> SystemTime {
        #[cfg(test)]
        if let Some(at) = self.stopped_at {
            return at;
        }
        SystemTime::now()
    }

    pub fn beat(&self) -> usize {
        self.beat
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    #[cfg(test)]
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    pub fn timeline(&self) -> &Timeline {
        &self.timeline
    }

    /// Whether every terminal is on screen at once.
    pub fn in_wall(&self) -> bool {
        self.wall
    }

    /// What has changed where the selected session works, once that is known.
    pub fn changes(&self) -> Option<&Changes> {
        let row = self.fleet.selected_row()?;
        let changes = self.changes.as_ref()?;
        (row.cwd == Some(&changes.cwd)).then_some(changes)
    }

    pub fn ledger_path(&self) -> Option<PathBuf> {
        self.ledger.as_ref().map(|l| l.path().to_path_buf())
    }

    /// A session's screen, if Armada can show it.
    pub fn screen(&self, key: &Selection) -> Option<SharedGrid> {
        let live = match key {
            Selection::Owned(id) => self.fleet.get(id).map(|s| s.grid.clone()),
            Selection::Discovered(_) => None,
        };
        let Some(wanted) = self.lens_target(key) else {
            return live;
        };
        let picture = self.pictures.iter().find(|(t, _)| t.same_pane(&wanted));
        picture.map(|(_, grid)| grid.clone()).or(live)
    }

    /// The shell's screen and how far back that is, once it has been opened.
    pub fn shell_screen(&self) -> Option<(SharedGrid, usize)> {
        let shell = self.shell.as_ref()?;
        let past = shell.past().and_then(|wanted| {
            let picture = self.pictures.iter().find(|(t, _)| t.same_pane(&wanted));
            picture.map(|(_, grid)| grid.clone())
        });
        Some((past.unwrap_or_else(|| shell.grid.clone()), shell.back))
    }

    /// Whether the shell shares the selected session's place.
    pub fn shell_beside(&self) -> bool {
        !self.wall
            && self.shell.as_ref().is_some_and(|s| s.visible)
            && layout::shell_pane(self.area()).is_some()
    }

    /// Whether the keyboard is in a terminal.
    pub fn is_typing(&self) -> bool {
        matches!(self.mode, Mode::Focus(_) | Mode::Shell)
    }

    /// How much of what is running would end if the cockpit did.
    pub fn bound_to_cockpit(&self) -> usize {
        let shell = self.shell.as_ref().is_some_and(Shell::is_bound);
        self.fleet.bound_to_cockpit() + usize::from(shell)
    }

    /// Whether a session's pane has gone since it was found.
    pub fn pane_lost(&self, key: &Selection) -> bool {
        let target = self.lens_target(key);
        target.is_some_and(|t| self.lost.iter().any(|l| l.same_pane(&t)))
    }

    /// What the lens should look at to show a session: a pane Armada has no
    /// client on, or the past of one it does.
    fn lens_target(&self, key: &Selection) -> Option<Target> {
        let selected = self.fleet.selection() == Some(key);
        let back = if selected { self.back } else { 0 };
        match key {
            Selection::Owned(id) => {
                let name = self.fleet.get(id)?.hosted.as_ref().filter(|_| back > 0)?;
                Some(Target {
                    server: self.fleet.server()?.clone(),
                    pane: format!("={name}:"),
                    back,
                })
            }
            Selection::Discovered(_) => match self.fleet.place(key)? {
                Place::Pane(pane) => Some(Target {
                    server: Server::users(),
                    pane: pane.clone(),
                    back,
                }),
                _ => None,
            },
        }
    }

    /// Every pane with a place on screen now.
    fn lens_targets(&self) -> Vec<Target> {
        let shown: Vec<Selection> = if self.wall && !self.zoomed {
            let body = layout::areas(self.area(), false).body;
            let tiles = ui::wall::shown(self, body);
            tiles.into_iter().map(|(key, _)| key).collect()
        } else {
            self.fleet.selection().cloned().into_iter().collect()
        };
        let shell = self.shell.as_ref().and_then(Shell::past);
        let sessions = shown.iter().filter_map(|k| self.lens_target(k));
        sessions.chain(shell).collect()
    }

    fn area(&self) -> Rect {
        Rect::new(0, 0, self.terminal_size.0, self.terminal_size.1)
    }

    pub fn rules(&self) -> &crate::risk::Rules {
        &self.rules
    }

    pub fn config(&self) -> &Loaded {
        &self.config
    }

    pub fn keys(&self) -> &Keys {
        &self.config.config.keys
    }

    /// Pick up an edit to `config.toml` without a restart.
    fn reload_config(&mut self) {
        if !self.config.reload_if_changed() {
            return;
        }
        self.theme = self.theme.coloured(self.config.config.colours);
        self.status = Some(match self.config.source() {
            crate::risk::Source::Broken { error, .. } => {
                format!("config.toml not applied: {error}")
            }
            crate::risk::Source::File(_) => "settings reloaded".into(),
            crate::risk::Source::Defaults => "config.toml is gone; using the defaults".into(),
        });
    }

    /// Pick up an edit to `rules.toml` without a restart.
    fn reload_rules(&mut self) {
        if !self.rules.reload_if_changed() {
            return;
        }
        self.status = Some(match self.rules.source() {
            crate::risk::Source::Broken { error, .. } => {
                format!("rules.toml is unusable ({error}); defaults are in force")
            }
            crate::risk::Source::File(_) => {
                format!(
                    "reloaded {} rule(s) from rules.toml",
                    self.rules.rules().len()
                )
            }
            crate::risk::Source::Defaults => "rules.toml is gone; using the defaults".into(),
        });
    }

    /// Whether hooks reach this cockpit. `false` means a newer one took over.
    pub fn owns_hooks(&self) -> bool {
        self.hooks.as_ref().is_none_or(HookServer::owns_well_known)
    }

    pub fn run(mut self, terminal: &mut Tui) -> io::Result<()> {
        let tx = self.waker.clone();
        read_stdin(move |s| drop(tx.send(Wake::Stdin(s))))?;
        self.ask_background()?;

        let mut last_frame: Option<Instant> = None;
        let mut last_second = Instant::now();
        let mut last_beat = Instant::now();
        let mut dirty = true;

        while !self.should_quit {
            let held = self
                .asked
                .filter(|_| last_frame.is_none())
                .map(|at| ANSWER_WAIT.saturating_sub(at.elapsed()))
                .filter(|left| !left.is_zero());
            let wait = if let Some(left) = held {
                left
            } else if dirty {
                last_frame.map_or(Duration::ZERO, |t| MIN_FRAME.saturating_sub(t.elapsed()))
            } else if self.decoder.is_pending() {
                ESCAPE_WAIT
            } else {
                IDLE
            };
            match self.wakes.recv_timeout(wait) {
                Ok(wake) => {
                    dirty |= self.on_wake(wake)?;
                    // Take what else has arrived, so a burst costs one frame.
                    while let Ok(wake) = self.wakes.try_recv() {
                        dirty |= self.on_wake(wake)?;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    // A lone ESC is only distinguishable from the start of an
                    // escape sequence by the input going quiet.
                    if !dirty && let Some(event) = self.decoder.flush_pending_escape() {
                        self.on_event(&event);
                        dirty = true;
                    }
                }
                // Unreachable while `self.waker` lives, but never spin on it.
                Err(RecvTimeoutError::Disconnected) => break,
            }

            dirty |= self.poll_resize(terminal)?;
            dirty |= self.tick();
            if last_beat.elapsed() >= BEAT && !self.zoomed {
                last_beat = Instant::now();
                if self.fleet.count(Standing::Working) > 0 {
                    self.beat = self.beat.wrapping_add(1);
                    dirty = true;
                }
            }
            if self.asked.is_some_and(|at| at.elapsed() > ANSWER_LIMIT) {
                self.asked = None;
                self.decoder.await_answer(false);
            }
            if last_second.elapsed() >= SECOND {
                last_second = Instant::now();
                self.reload_rules();
                self.reload_config();
                self.reclaim_hooks();
                self.clock.refresh(SystemTime::now());
                dirty = true;
            }

            self.follow_selection();

            let held =
                last_frame.is_none() && self.asked.is_some_and(|at| at.elapsed() < ANSWER_WAIT);
            if dirty && !held && last_frame.is_none_or(|t| t.elapsed() >= MIN_FRAME) {
                self.draw(terminal)?;
                last_frame = Some(Instant::now());
                dirty = false;
            }
        }
        Ok(())
    }

    /// Ask the terminal for its background. It answers on stdin, if at all.
    fn ask_background(&mut self) -> io::Result<()> {
        let mut stdout = io::stdout();
        stdout.write_all(ASK_BACKGROUND)?;
        stdout.flush()?;
        self.decoder.await_answer(true);
        self.asked = Some(Instant::now());
        Ok(())
    }

    fn draw(&mut self, terminal: &mut Tui) -> io::Result<()> {
        terminal.draw(|frame| ui::draw(frame, self))?;
        Ok(())
    }

    /// Bring the fleet up to date, and note what has changed in it. Returns
    /// whether the screen may have.
    pub fn tick(&mut self) -> bool {
        let changed = self.fleet.tick();
        let now = self.now();
        for change in self.fleet.take_changes() {
            self.maybe_notify(&change);
            self.note(|line| line.record(change, now));
        }
        changed | self.check_shell() | self.check_marked()
    }

    /// Notice what the shell has written, and that it has ended. Returns whether
    /// that shows.
    fn check_shell(&mut self) -> bool {
        let shown = self.shell_beside() || matches!(self.mode, Mode::Shell);
        let Some(shell) = &mut self.shell else {
            return false;
        };
        if !shell.has_ended() {
            return shell.has_news() && shown;
        }
        if matches!(self.mode, Mode::Shell) {
            self.step_out();
        }
        self.shell = None;
        self.fit_all();
        self.status = Some("the shell has ended".into());
        true
    }

    /// Forget marked text that is not on screen any more. Returns whether it was.
    fn check_marked(&mut self) -> bool {
        let Some(marked) = &self.marked else {
            return false;
        };
        let holds = self.grid_of(&marked.source).is_some_and(|grid| {
            marked.stage != Stage::Copied || grid.read(|live| marked.holds(live))
        });
        if !holds {
            self.marked = None;
        }
        !holds
    }

    /// The screen of the shell, or of a session while that is selected.
    fn grid_of(&self, source: &Source) -> Option<SharedGrid> {
        match source {
            Source::Session(key) if self.fleet.selection() == Some(key) => self.screen(key),
            Source::Session(_) => None,
            Source::Shell => self.shell_screen().map(|(grid, _)| grid),
        }
    }

    /// Add to the timeline, without what somebody is reading moving under them.
    fn note(&mut self, add: impl FnOnce(&mut Timeline)) {
        let before = self.timeline.len();
        add(&mut self.timeline);
        let added = self.timeline.len() - before;
        if let Mode::Timeline(selected) = &mut self.mode
            && *selected > 0
        {
            *selected += added;
        }
    }

    /// Keep everything that depends on the selection in step with it.
    fn follow_selection(&mut self) {
        let selection = self.fleet.selection().cloned();
        if self.back_of != selection {
            self.back_of = selection.clone();
            self.back = 0;
        }

        if let Mode::Focus(target) = &self.mode {
            let over = if Some(target) != selection.as_ref() {
                // Never let keystrokes meant for one agent reach another.
                Some("that session is gone".to_string())
            } else if self.pane_lost(target) {
                Some("that pane has closed".into())
            } else {
                let exited = |s: &crate::fleet::Session| {
                    matches!(s.state(), crate::fleet::SessionState::Exited(_))
                };
                let dismiss = self.keys().hint(&Command::Dismiss);
                self.fleet
                    .selected()
                    .is_some_and(exited)
                    .then(|| format!("the agent has exited; {dismiss} takes it off the list"))
            };
            if let Some(why) = over {
                self.step_out();
                self.status = Some(why);
            }
        }

        let targets = self.lens_targets();
        let wanted = |t: &Target| targets.iter().any(|w| w.same_pane(t));
        self.pictures.retain(|(t, _)| wanted(t));
        self.lost.retain(wanted);
        if let Some(lens) = &mut self.lens {
            lens.look(targets);
        }
        self.follow_repo();
    }

    /// Have Git asked about the selected project while anything shows it.
    fn follow_repo(&mut self) {
        let open = matches!(self.mode, Mode::Files(_) | Mode::Details);
        let on_screen =
            layout::areas(self.area(), false).details.is_some() && !self.wall && !self.zoomed;
        let row = self.fleet.selected_row().filter(|_| open || on_screen);
        let watch = row.and_then(|r| {
            let edited = r.activity.and_then(|a| a.last_edited.as_deref());
            Some(Watch {
                cwd: r.cwd?.to_path_buf(),
                fallback: edited.and_then(|file| file.parent()).map(Into::into),
                lively: r.standing == Standing::Working,
            })
        });
        let Some(repo) = &mut self.repo else { return };
        repo.watch(watch);

        let selected = self.fleet.selected_row().and_then(|r| r.cwd);
        let Some(changes) = self.changes.as_ref().filter(|c| Some(&*c.cwd) == selected) else {
            return;
        };
        let (Mode::Files(files), Some(root)) = (&mut self.mode, &changes.root) else {
            return;
        };
        files.selected = files.selected.min(changes.files.len().saturating_sub(1));
        let Some(file) = changes.files.get(files.selected) else {
            return;
        };
        let asked = files.asked.as_ref();
        if asked.is_none_or(|(what, at)| what != file || at.elapsed() > DIFF_AGE) {
            repo.diff(root, file);
            files.asked = Some((file.clone(), Instant::now()));
        }
    }

    pub fn on_repo(&mut self, event: RepoEvent) {
        match event {
            RepoEvent::Changes(changes) => {
                // Stay on the same file, wherever in the list it is now.
                if let Mode::Files(files) = &mut self.mode
                    && let Some((asked, _)) = &files.asked
                    && let Some(i) = changes.files.iter().position(|f| f.path == asked.path)
                {
                    files.selected = i;
                }
                self.changes = Some(changes);
            }
            RepoEvent::Diff { path, lines } => {
                if let Mode::Files(files) = &mut self.mode {
                    files.scroll = files.scroll.min(lines.len().saturating_sub(1));
                    files.diff = Some((path, lines));
                }
            }
        }
    }

    pub fn on_lens(&mut self, event: LensEvent) {
        match event {
            LensEvent::Shown {
                target,
                grid,
                oldest,
            } => {
                if let Some(shell) = &mut self.shell
                    && oldest
                    && shell.past().is_some_and(|t| t.same_pane(&target))
                {
                    shell.back = shell.back.min(target.back);
                }
                let selected = self.fleet.selection().and_then(|k| self.lens_target(k));
                let current = selected.is_some_and(|t| t.same_pane(&target));
                if oldest && current && target.back < self.back {
                    self.back = target.back;
                    if target.back == 0 {
                        let hint = if self
                            .fleet
                            .selected_row()
                            .is_some_and(|r| r.agent == "codex")
                        {
                            "In Codex, press Ctrl-T for the transcript, then PgUp/PgDn"
                        } else {
                            "nothing to scroll: this agent keeps its own history"
                        };
                        self.status = Some(hint.into());
                    }
                }
                self.lost.retain(|t| !t.same_pane(&target));
                self.pictures.retain(|(t, _)| !t.same_pane(&target));
                self.pictures.push((target, grid));
            }
            LensEvent::Lost(target) => self.lost.push(target),
        }
    }

    /// Handle one wake-up. Returns whether the screen may have changed.
    fn on_wake(&mut self, wake: Wake) -> io::Result<bool> {
        match wake {
            Wake::Stdin(Stdin::Bytes(bytes)) => {
                // Typing into an attached agent is being here just as much as
                // moving around the fleet is.
                self.last_interaction = Instant::now();
                self.on_input(&bytes);
                // Whatever it has said, you are looking at it.
                if !(self.zoomed && matches!(self.mode, Mode::Shell)) {
                    self.fleet.saw_selected();
                }
            }
            // Nobody can reach us any more. Agents on the tmux server carry on;
            // any running directly under the cockpit end with it, which is
            // right, since nothing else could reach them.
            Wake::Stdin(Stdin::Closed) => self.should_quit = true,
            // Cleared before the output is read, so none can go unannounced.
            // `Fleet::tick` decides whether it changed anything.
            Wake::Output => {
                self.output_pending.store(false, Ordering::Release);
                return Ok(false);
            }
            Wake::Report(Report::Hook(event)) => self.on_hook(&event),
            Wake::Report(Report::Limits { agent, limits }) => {
                return Ok(self.limits.update(&agent, limits));
            }
            Wake::Lens(event) => self.on_lens(event),
            Wake::Repo(RepoEvent::Changes(new)) if self.changes.as_ref() == Some(&new) => {
                return Ok(false);
            }
            Wake::Repo(event) => self.on_repo(event),
            Wake::Transcript(id, result) => {
                if let Mode::Transcript(view) = &mut self.mode
                    && view.id == id
                {
                    view.loaded(result);
                    view.resize(self.terminal_size);
                }
            }
            Wake::Ended(message) => self.status = Some(message),
            Wake::Copied(text, taken) => self.copied(&text, taken)?,
            Wake::Worktree {
                made: Ok(dir),
                from,
                command,
            } => {
                self.launch(&dir, &command);
                // Offered before the worktree, as it is where most begin.
                recent::remember(&from);
            }
            Wake::Inspected { key, label, found } => self.on_inspected(key, label, found),
            Wake::Worktree { made: Err(why), .. } => {
                self.status = Some(format!("no worktree made: {why}"));
            }
            // These come round every second or so, mostly with nothing new.
            // `Fleet::tick` sees what has changed its standing, and the rest
            // can wait for the next regular frame.
            Wake::Survey(Finding::Hosted(listed)) => {
                let before = self.fleet.total();
                self.fleet.set_hosted(listed);
                return Ok(self.fleet.total() != before);
            }
            Wake::Survey(Finding::Sessions(found)) => {
                let before = self.fleet.total();
                self.fleet.set_discovered(found);
                return Ok(self.fleet.total() != before);
            }
            Wake::Survey(Finding::Asking(asking)) => {
                self.fleet.set_asking(asking);
                return Ok(false);
            }
            Wake::Survey(Finding::Activity {
                session_id,
                activity,
            }) => {
                // Only Codex writes them down, and so are they its own.
                self.limits.update("codex", activity.limits.clone());
                self.fleet.set_activity(session_id, *activity);
            }
            Wake::Survey(Finding::Subagents {
                session_id,
                subagents,
            }) => self.fleet.set_subagents(session_id, subagents),
        }
        Ok(true)
    }

    fn on_input(&mut self, bytes: &[u8]) {
        for event in self.decoder.feed(bytes) {
            self.on_event(&event);
        }
    }

    /// Handle one keystroke, in whichever mode the one before it left us.
    pub fn on_event(&mut self, event: &Input) {
        match event.key {
            Key::Mouse(mouse) => return self.on_mouse(mouse),
            Key::Background(r, g, b) => {
                self.asked = None;
                self.decoder.await_answer(false);
                self.theme = self.theme.on((r, g, b));
                return;
            }
            _ => {}
        }
        self.marked = None;
        if !self.is_typing() {
            return self.on_key(&event.key);
        }
        match &event.key {
            _ if event.bytes == [STEP_OUT] => self.step_out(),
            _ if event.bytes == [SWITCH] => self.switch(),
            // A garbled mouse report. The agent never asked for one.
            Key::Other if event.bytes.starts_with(b"\x1b[<") => {}
            Key::ShiftPageUp => self.scroll_page(true),
            Key::ShiftPageDown => self.scroll_page(false),
            _ => {
                // Read by now, and it would hide the keys that lead out.
                self.status = None;
                // Typing is about the live screen, so return to it.
                if let (Mode::Shell, Some(shell)) = (&self.mode, &mut self.shell) {
                    shell.back = 0;
                    shell.write(&event.bytes);
                } else {
                    self.back = 0;
                    self.type_into_selected(event);
                }
            }
        }
    }

    fn type_into_selected(&mut self, event: &Input) {
        // Moving around in a question is not yet answering it.
        if matches!(event.key, Key::Enter | Key::Esc | Key::Char(_)) {
            self.fleet.answered();
        }
        let Some(key) = self.fleet.selection().cloned() else {
            return;
        };
        if let Selection::Owned(id) = key {
            // As it arrived. Re-encoding a decoded keystroke would lose exactly
            // what a full-screen agent cares about.
            self.fleet.write_input(&id, &event.bytes);
        } else if let (Some(target), Some(lens)) = (self.lens_target(&key), &self.lens) {
            lens.send(&target.server, &target.pane, vec![for_pane(event)]);
        }
    }

    /// Scroll by half a screen: the shell while typing into it, or else the
    /// selected session.
    fn scroll_page(&mut self, up: bool) {
        let shell = matches!(self.mode, Mode::Shell);
        let view = if shell {
            self.shell_view()
        } else {
            self.view()
        };
        let half = (view.rows / 2).max(1) as isize;
        let lines = if up { half } else { -half };
        if self.pass_wheel(shell, None, lines) {
            return;
        }
        if shell {
            self.scroll_shell(lines);
        } else {
            self.scroll(lines);
        }
    }

    /// Turn the wheel in the shell or the selected session, over `place` on
    /// screen or else in its middle, if the program there wants the mouse. Those
    /// that fill the screen keep their own history, and tmux has none of it.
    fn pass_wheel(&mut self, shell: bool, place: Option<Position>, lines: isize) -> bool {
        let source = match self.fleet.selection() {
            _ if shell => Source::Shell,
            Some(key) => Source::Session(key.clone()),
            None => return false,
        };
        let back = match &self.shell {
            Some(open) if shell => open.back,
            _ => self.back,
        };
        let Some(grid) = self.grid_of(&source).filter(|_| back == 0) else {
            return false;
        };
        let area = ui::screen_area(self, self.area(), &source);
        let turn = grid.read(|screen| {
            let at = match (area, place) {
                (Some(area), Some(place)) => ui::cell_at(screen, area, place),
                _ => (screen.size().0 / 2, screen.size().1 / 2),
            };
            input::wheel(screen, lines > 0, at)
        });
        let Some(turn) = turn else { return false };
        self.marked = None;
        let bytes = turn.repeat((lines.abs() / NOTCH).max(1) as usize);
        match source {
            Source::Shell => {
                if let Some(shell) = &mut self.shell {
                    shell.write(&bytes);
                }
            }
            Source::Session(Selection::Owned(id)) => self.fleet.write_input(&id, &bytes),
            Source::Session(key) => {
                if let (Some(target), Some(lens)) = (self.lens_target(&key), &self.lens) {
                    lens.send(&target.server, &target.pane, vec![KeyInput::Raw(bytes)]);
                }
            }
        }
        true
    }

    fn scroll_shell(&mut self, lines: isize) {
        let Some(shell) = &mut self.shell else { return };
        if shell.is_bound() {
            self.status = Some("scrolling back needs tmux".into());
            return;
        }
        self.marked = None;
        shell.back = shell.back.saturating_add_signed(lines);
    }

    /// Scroll the selected session back by this many lines, or forward.
    fn scroll(&mut self, lines: isize) {
        let direct = self.fleet.selected().is_some_and(|s| s.hosted.is_none());
        if direct {
            self.status = Some("scrolling back needs tmux".into());
            return;
        }
        self.marked = None;
        self.back = self.back.saturating_add_signed(lines);
    }

    /// The space the selected session's screen is drawn in.
    fn view(&self) -> Geometry {
        let (cols, rows) = self.terminal_size;
        let (cols, rows) = layout::screen_size(cols, rows, self.zoomed, self.shell_beside());
        Geometry::new(cols, rows)
    }

    /// The space the shell's screen is drawn in.
    fn shell_view(&self) -> Geometry {
        let (cols, rows) = self.terminal_size;
        let zoomed = self.zoomed && matches!(self.mode, Mode::Shell);
        let (cols, rows) = layout::shell_size(cols, rows, zoomed);
        Geometry::new(cols, rows)
    }

    /// Size everything to where it is drawn, once that has changed.
    fn fit_all(&mut self) {
        let view = preview_geometry(self.terminal_size, self.shell_beside());
        self.fleet.resize_all(view);
        if self.zoomed && !matches!(self.mode, Mode::Shell) {
            self.fit_selected();
        }
        self.fit_shell();
    }

    fn fit_shell(&mut self) {
        let view = self.shell_view();
        if let Some(shell) = &mut self.shell {
            shell.resize(view);
        }
    }

    /// Type into the shell, starting it if there is none.
    fn open_shell(&mut self, zoomed: bool) {
        // Nor is there a place for it among all the terminals.
        let zoomed = zoomed || self.wall || layout::shell_pane(self.area()).is_none();
        if self.shell.is_none() {
            let row = self.fleet.selected_row();
            let here = row.and_then(|r| r.cwd).filter(|cwd| cwd.is_dir());
            let cwd = match here {
                Some(cwd) => cwd.to_path_buf(),
                None => std::env::current_dir().unwrap_or_else(|_| "/".into()),
            };
            let (cols, rows) = self.terminal_size;
            let (cols, rows) = layout::shell_size(cols, rows, zoomed);
            let notify = Arc::clone(&self.on_output);
            let server = self.fleet.server().cloned();
            let opened = Shell::open(server, &cwd, Geometry::new(cols, rows), move || notify());
            match opened {
                Ok(shell) => self.shell = Some(shell),
                Err(e) => {
                    self.status = Some(format!("no shell started: {e}"));
                    return;
                }
            }
        }
        if let Some(shell) = &mut self.shell {
            // On the whole screen it leaves the agent as it is.
            shell.visible |= !zoomed;
        }
        self.mode = Mode::Shell;
        self.zoomed = zoomed;
        self.fit_all();
    }

    fn show_wall(&mut self, wall: bool) {
        self.wall = wall;
        self.fit_all();
    }

    fn hide_shell(&mut self) {
        match &mut self.shell {
            Some(shell) if shell.visible => {
                shell.visible = false;
                shell.back = 0;
                self.fit_all();
            }
            _ => self.status = Some("the shell is not on screen".into()),
        }
    }

    /// Take the hook socket back once the cockpit that took it has exited.
    fn reclaim_hooks(&mut self) {
        if self.hooks.as_ref().is_some_and(HookServer::is_vacant)
            && let Some(server) = bind_hooks(&self.waker)
        {
            self.hooks = Some(server);
            self.status = Some("the other cockpit closed; hooks report here again".into());
        }
    }

    fn on_hook(&mut self, event: &HookEvent) {
        let known = self.fleet.apply_hook(event);

        // Noticing does not depend on recognising the session: one can report a
        // risky command before discovery has found it, and the ledger is the
        // only place that command is recorded at all.
        let label =
            known.unwrap_or_else(|| format!("session {}", short_session(event.session_id())));
        self.notice_risk(event, &label);
    }

    /// Record and surface a risky command — after it has already been allowed.
    ///
    /// The ledger keeps answering "what destructive things ran this week",
    /// which was the point of decision 6 in ADR 001 and survives the gate's
    /// removal unchanged: it was always write-only.
    fn notice_risk(&mut self, event: &HookEvent, label: &str) {
        let HookEvent::PreToolUse {
            tool_name, summary, ..
        } = event
        else {
            return;
        };
        let Some(risk) = self.rules.classify(tool_name, summary.as_deref()) else {
            return;
        };
        let summary = summary.clone().unwrap_or_default();
        if let Some(ledger) = &self.ledger {
            ledger.record(label, tool_name, &summary, &risk.rule);
        }
        self.status = Some(format!("{label}: {} — {}", risk.rule, risk.reason));
        let key = self.fleet.find(event.session_id());
        let row = key.as_ref().and_then(|k| self.fleet.row(k));
        let entry = Entry {
            at: self.now(),
            kind: Kind::Risky,
            label: label.to_string(),
            agent: row.map(|r| r.agent.to_string()).unwrap_or_default(),
            text: format!("{}: {}", risk.rule, crate::redact::redact(&summary)),
            key,
        };
        self.note(|line| line.add(entry));
    }

    /// Say so on the desktop, if you are not looking and would want to know.
    fn maybe_notify(&mut self, change: &Change) {
        // Silence alone is not worth calling anybody back for.
        let Some((kind, _)) = describe(change).filter(|_| change.evident) else {
            return;
        };
        let row = self.fleet.row(&change.key);
        let project = row.as_ref().and_then(|r| r.cwd?.file_name()?.to_str());
        let news = News {
            kind,
            key: &change.key,
            label: &change.label,
            agent: &change.agent,
            project: project.filter(|p| *p != change.label),
            observed: change.observed,
            note: change.note.as_deref().unwrap_or_default(),
        };
        let quiet = self.last_interaction.elapsed();
        let on = &self.config.config.notify;
        if let Some(message) = self.notifier.message(on, &news, quiet) {
            notify::send(message);
        }
    }

    /// Start typing into the selected session.
    fn focus(&mut self, zoomed: bool) {
        let Some(selection) = self.fleet.selection().cloned() else {
            self.status = Some("no session selected".into());
            return;
        };
        if let Some(external) = self.fleet.selected_external()
            && external.place == Place::Shell
        {
            return self.open_shell(zoomed);
        }
        if let Some(external) = self.fleet.selected_external()
            && !matches!(external.place, Place::Pane(_))
        {
            self.status = Some(format!(
                "{} is not in tmux, so only its own terminal can reach it",
                external.label
            ));
            return;
        }
        self.mode = Mode::Focus(selection);
        // With no pane beside the fleet, the whole screen is the only place.
        self.zoomed = zoomed || self.wall || layout::areas(self.area(), false).terminal.is_none();
        self.fit_selected();
    }

    /// Stop typing, into a session or the shell.
    fn step_out(&mut self) {
        let from = std::mem::replace(&mut self.mode, Mode::Fleet);
        let zoomed = std::mem::take(&mut self.zoomed);
        if matches!(from, Mode::Shell) {
            if let Some(shell) = &mut self.shell {
                shell.back = 0;
            }
            self.fit_shell();
        } else {
            self.back = 0;
            if zoomed {
                self.fit_selected();
            }
        }
    }

    /// Go on typing, into the next session that needs you.
    fn switch(&mut self) {
        let here = self.fleet.selection().cloned();
        let asks = self.fleet.selected_row().map(|r| r.standing) == Some(Standing::NeedsYou);
        // From the shell, the selected session is as good a place as any.
        if asks && matches!(self.mode, Mode::Shell) {
            let zoomed = self.zoomed;
            self.step_out();
            return self.focus(zoomed);
        }
        if self.fleet.count(Standing::NeedsYou) == usize::from(asks) {
            self.status = Some("nothing else is waiting on you".into());
            return;
        }
        let zoomed = self.zoomed;
        self.step_out();
        self.fleet.select_next_needing_attention();
        if self.fleet.selection() == here.as_ref() {
            // The others are filtered out, but need you just as much.
            self.fleet.set_filter(String::new());
            self.fleet.select_next_needing_attention();
        }
        self.status = None;
        self.focus(zoomed);
    }

    /// Copy what has been marked.
    fn copy(&mut self) {
        let text = self.marked.as_ref().map(Marked::text);
        let Some(text) = text.filter(|t| !t.is_empty()) else {
            self.marked = None;
            return;
        };
        if !self.clipboard {
            return;
        }
        let tx = self.waker.clone();
        std::thread::spawn(move || {
            let taken = clipboard::copy(&text);
            drop(tx.send(Wake::Copied(text, taken)));
        });
    }

    /// Say what became of it, having asked the terminal if nothing here could
    /// help. That is asked from here so as not to land in the midst of a frame.
    fn copied(&mut self, text: &str, taken: bool) -> io::Result<()> {
        let lines = match text.lines().count() {
            1 => "1 line".into(),
            n => format!("{n} lines"),
        };
        self.status = Some(if taken {
            format!("copied {lines}")
        } else {
            let mut stdout = io::stdout();
            stdout.write_all(clipboard::request(text).as_bytes())?;
            stdout.flush()?;
            format!("sent {lines} to your terminal's clipboard")
        });
        Ok(())
    }

    /// Size the selected session to where it is drawn. Panes in somebody else's
    /// tmux are never resized: they may be open there too.
    fn fit_selected(&mut self) {
        if let Some(id) = self.fleet.selected_id() {
            let view = self.view();
            self.fleet.resize_one(&id, view);
        }
    }

    /// Ask a session Armada did not start to exit. It may take its time, so
    /// that is waited for elsewhere.
    fn end(&mut self, ending: Ending) {
        self.status = Some(format!("stopping {}…", ending.label));
        let tx = self.waker.clone();
        std::thread::spawn(move || {
            let Ending { label, agent, .. } = &ending;
            let stopped = ending.process.stop(agent, ENDING);
            drop(tx.send(Wake::Ended(if stopped {
                format!("stopped {label}")
            } else {
                format!("{label} did not stop; try in its own terminal")
            })));
        });
    }

    fn confirmed(&mut self, what: Confirm) {
        match what {
            // Another session may have taken its place while the question stood.
            Confirm::Kill(key) if !self.fleet.select(&key) => {
                self.status = Some("that session is gone".into());
            }
            Confirm::End(ending) => self.end(*ending),
            Confirm::Kill(_) => {
                if let Some(id) = self.fleet.kill_selected() {
                    let label = self.fleet.get(&id).map(|s| s.label.clone());
                    self.status = Some(format!("stopped {}", label.unwrap_or_default()));
                }
            }
            Confirm::StopAll { shell } => {
                self.fleet.stop_all();
                if let Some(server) = self.fleet.server().filter(|_| shell) {
                    let _ = server.kill(shell::NAME);
                }
                self.should_quit = true;
            }
            Confirm::Quit => self.should_quit = true,
            Confirm::Dismiss(parting) => self.part(*parting),
        }
    }

    /// Take a finished session off the list. One that had a worktree made for it
    /// has that looked at first, elsewhere, as a large one takes a while.
    fn dismiss(&mut self) {
        let ended = self
            .fleet
            .selected()
            .filter(|s| matches!(s.state(), crate::fleet::SessionState::Exited(_)));
        let Some(session) = ended else {
            self.status = Some("only finished sessions can be dismissed".into());
            return;
        };
        let key = Selection::Owned(session.id.clone());
        let label = session.label.clone();
        let tree = worktree::home().and_then(|home| worktree::around(&session.cwd, &home));
        let Some(tree) = tree else {
            self.fleet.dismiss_selected();
            return;
        };
        if self.fleet.others_in(&tree, &key) {
            self.fleet.dismiss_selected();
            self.status = Some(format!(
                "dismissed {label}; another session is in its worktree"
            ));
            return;
        }
        self.status = Some(format!("looking at the worktree of {label}…"));
        let tx = self.waker.clone();
        std::thread::spawn(move || {
            let found = worktree::inspect(&tree);
            drop(tx.send(Wake::Inspected { key, label, found }));
        });
    }

    /// Take every finished session off the list. Worktrees stay, as each would
    /// need a question of its own.
    fn dismiss_ended(&mut self) {
        let home = worktree::home();
        let dirs = self.fleet.dismiss_ended();
        let trees: std::collections::BTreeSet<_> = dirs
            .iter()
            .filter_map(|dir| worktree::around(dir, home.as_deref()?))
            .collect();
        let gone = match dirs.len() {
            0 => "no finished sessions to dismiss".into(),
            1 => "dismissed 1 session".into(),
            n => format!("dismissed {n} sessions"),
        };
        self.status = Some(match trees.len() {
            0 => gone,
            1 => format!("{gone}; its worktree stays in ~/.armada/worktrees"),
            n => format!("{gone}; {n} worktrees stay in ~/.armada/worktrees"),
        });
    }

    fn on_inspected(&mut self, key: Selection, label: String, found: Result<Spent, String>) {
        // A question must not come up under keys meant for something else.
        if !matches!(self.mode, Mode::Fleet) || self.fleet.selection() != Some(&key) {
            self.status = Some(format!("{label} was not dismissed, as you had moved on"));
            return;
        }
        self.status = None;
        match found {
            Ok(worktree) => {
                self.mode = Mode::Confirm(Confirm::Dismiss(Box::new(Parting {
                    key,
                    label,
                    worktree,
                })));
            }
            Err(lost) => {
                self.fleet.dismiss_selected();
                self.status = Some(format!("dismissed {label}; its worktree stays: {lost}"));
            }
        }
    }

    /// Dismiss a session and remove its worktree.
    fn part(&mut self, parting: Parting) {
        let Parting {
            key,
            label,
            worktree,
        } = parting;
        if !self.fleet.select(&key) || self.fleet.dismiss_selected().is_none() {
            self.status = Some("that session is gone".into());
            return;
        }
        if self.fleet.others_in(&worktree.dir, &key) {
            self.status = Some(format!(
                "dismissed {label}; another session is in its worktree"
            ));
            return;
        }
        self.status = Some(format!("removing the worktree of {label}…"));
        let tx = self.waker.clone();
        std::thread::spawn(move || {
            drop(tx.send(Wake::Ended(match worktree.remove() {
                Ok(()) => format!("removed the worktree of {label}"),
                Err(why) => format!("the worktree of {label} was not removed: {why}"),
            })));
        });
    }

    fn on_key(&mut self, key: &Key) {
        match &mut self.mode {
            Mode::Spawn(prompt) => {
                let outcome = prompt.on_key(key);
                self.on_spawn(outcome);
            }
            Mode::Confirm(what) => {
                let what = what.clone();
                self.mode = Mode::Fleet;
                match (key, what) {
                    (Key::Char('y' | 'Y'), what) => self.confirmed(what),
                    // Without what the question was about.
                    (Key::Char('n' | 'N'), Confirm::Dismiss(parting))
                        if self.fleet.select(&parting.key) =>
                    {
                        self.fleet.dismiss_selected();
                    }
                    _ => {}
                }
            }
            // Handled before decoding got this far.
            Mode::Focus(_) | Mode::Shell => {}
            Mode::Filter => self.on_filter_key(key),
            Mode::Palette(palette) => match palette.on_key(key) {
                palette::Outcome::Pending => {}
                palette::Outcome::Cancelled => self.mode = Mode::Fleet,
                palette::Outcome::Chosen(command) => {
                    self.mode = Mode::Fleet;
                    self.perform(command);
                }
            },
            Mode::Transcript(_) => {
                if self.closes(key, &Command::Transcript) {
                    self.mode = Mode::Fleet;
                } else if let Mode::Transcript(view) = &mut self.mode {
                    view.navigate(key);
                }
            }
            Mode::Files(_) => self.on_files_key(key),
            Mode::Timeline(selected) => {
                let last = self.timeline.len().saturating_sub(1);
                match key {
                    Key::Down | Key::Char('j') => *selected = (*selected + 1).min(last),
                    Key::Up | Key::Char('k') => *selected = selected.saturating_sub(1),
                    Key::PageDown => *selected = (*selected + 10).min(last),
                    Key::PageUp => *selected = selected.saturating_sub(10),
                    Key::Enter => {
                        let selected = *selected;
                        self.go_to_event(selected);
                    }
                    _ if self.closes(key, &Command::Timeline) => self.mode = Mode::Fleet,
                    _ => {}
                }
            }
            // Any key at all, so that nobody has to know which.
            Mode::Details | Mode::Help => self.mode = Mode::Fleet,
            Mode::Fleet => self.on_fleet_key(key),
        }
    }

    fn on_spawn(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Pending => {}
            Outcome::Cancelled => {
                self.mode = Mode::Fleet;
                self.status = None;
            }
            Outcome::Launch {
                cwd,
                command,
                worktree,
            } => {
                self.mode = Mode::Fleet;
                match worktree {
                    Some(branch) => self.launch_apart(cwd, command, branch),
                    None => self.launch(&cwd, &command),
                }
            }
        }
    }

    /// Ask what to start and where, offering `first` before anywhere else.
    fn ask_what_to_start(&mut self, first: Option<PathBuf>) {
        let mut likely = recent::read();
        for row in self.fleet.rows() {
            if let Some(cwd) = row.cwd.filter(|cwd| cwd.is_dir())
                && !likely.iter().any(|dir| dir == cwd)
            {
                likely.push(cwd.to_path_buf());
            }
        }
        let candidates = SpawnPrompt::discover(&likely, &self.config.config.projects);
        let prompt = SpawnPrompt::new(candidates, crate::spawn::installed())
            .starting_with(self.config.config.agent)
            .starting_in(first);
        self.status = None;
        self.mode = Mode::Spawn(Box::new(prompt));
    }

    /// Start a session in a worktree made for it. Checking out a large project
    /// takes a while, so that is waited for elsewhere.
    fn launch_apart(&mut self, from: PathBuf, command: String, branch: String) {
        let Some(home) = crate::worktree::home() else {
            self.status = Some("no worktree made: HOME is not set".into());
            return;
        };
        self.status = Some("making a worktree…".into());
        let tx = self.waker.clone();
        std::thread::spawn(move || {
            let program = command.split_whitespace().next().unwrap_or_default();
            let agent = program.rsplit('/').next().unwrap_or_default();
            let made = crate::worktree::make(&from, &branch, agent, &home);
            drop(tx.send(Wake::Worktree {
                made,
                from,
                command,
            }));
        });
    }

    /// Start a session and type into it, unless something else has the keyboard
    /// by now.
    fn launch(&mut self, cwd: &std::path::Path, command: &str) {
        let before = self.fleet.selection().cloned();
        match self.fleet.spawn(cwd, command) {
            Ok(id) => {
                recent::remember(cwd);
                let started = self.fleet.get(&id).and_then(|s| s.session_id.as_deref());
                if let (Some(survey), Some(id)) = (&self.survey, started) {
                    survey.watch(id);
                }
                if matches!(self.mode, Mode::Fleet) {
                    self.status = None;
                    self.focus(false);
                } else {
                    if let Some(before) = before {
                        self.fleet.select(&before);
                    }
                    self.status = Some(format!("started {command} in {}", cwd.display()));
                }
            }
            Err(e) => self.status = Some(format!("spawn failed: {e}")),
        }
    }

    fn on_filter_key(&mut self, key: &Key) {
        let mut filter = self.fleet.filter().to_string();
        match key {
            Key::Enter => {
                self.mode = Mode::Fleet;
                return;
            }
            Key::Esc | Key::Ctrl('c') => {
                self.mode = Mode::Fleet;
                filter.clear();
            }
            Key::Down => return self.fleet.select_next(),
            Key::Up => return self.fleet.select_prev(),
            Key::Backspace => drop(filter.pop()),
            Key::Char(c) => filter.push(*c),
            Key::Paste(text) => filter.push_str(text.lines().next().unwrap_or("")),
            _ => return,
        }
        self.fleet.set_filter(filter);
    }

    fn on_files_key(&mut self, key: &Key) {
        let half = (ui::files_page(self.area()) / 2).max(1) as isize;
        match key {
            Key::Down | Key::Char('j') => self.step_file(1),
            Key::Up | Key::Char('k') => self.step_file(-1),
            Key::PageDown | Key::Char(' ' | 'd') => self.scroll_diff(half),
            Key::PageUp | Key::Char('u') => self.scroll_diff(-half),
            _ if self.closes(key, &Command::Files) => self.mode = Mode::Fleet,
            _ => {}
        }
    }

    /// Whether a key leaves a screen: the one that opened it does, and so does
    /// the one that would quit.
    fn closes(&self, key: &Key, opened_by: &Command) -> bool {
        let command = self.keys().command_for(key);
        *key == Key::Esc || command.is_some_and(|c| c == *opened_by || c == Command::Quit)
    }

    fn step_file(&mut self, by: isize) {
        let n = self.changes().map_or(0, |c| c.files.len());
        if let Mode::Files(files) = &mut self.mode {
            files.selected = files
                .selected
                .saturating_add_signed(by)
                .min(n.saturating_sub(1));
            files.scroll = 0;
        }
    }

    fn scroll_diff(&mut self, by: isize) {
        let page = ui::files_page(self.area());
        if let Mode::Files(files) = &mut self.mode {
            let lines = files.diff.as_ref().map_or(0, |(_, lines)| lines.len());
            files.scroll = files
                .scroll
                .saturating_add_signed(by)
                .min(lines.saturating_sub(page));
        }
    }

    fn go_to_event(&mut self, i: usize) {
        self.mode = Mode::Fleet;
        let Some(entry) = self.timeline.latest().nth(i) else {
            return;
        };
        if !entry.key.as_ref().is_some_and(|k| self.fleet.select(k)) {
            self.status = Some(format!("{} is not there any more", entry.label));
        }
    }

    fn on_fleet_key(&mut self, key: &Key) {
        self.status = None;
        if self.wall {
            let body = layout::areas(self.area(), false).body;
            let row = ui::wall::row_length(self, body) as isize;
            match key {
                Key::Right => return self.fleet.select_step(1),
                Key::Left => return self.fleet.select_step(-1),
                Key::Down => return self.fleet.select_step(row),
                Key::Up => return self.fleet.select_step(-row),
                Key::Esc => {
                    self.show_wall(false);
                    return;
                }
                _ => {}
            }
        }
        if let Some(command) = self.keys().command_for(key) {
            self.perform(command);
        } else if *key == Key::Esc {
            self.fleet.set_filter(String::new());
        }
    }

    fn perform(&mut self, command: Command) {
        match command {
            Command::Quit => self.mode = Mode::Confirm(Confirm::Quit),
            Command::StopAll => {
                // Another cockpit may have started it.
                let shell =
                    self.shell.is_some() || self.fleet.server().is_some_and(shell::is_running);
                self.mode = Mode::Confirm(if self.fleet.running() > 0 || shell {
                    Confirm::StopAll { shell }
                } else {
                    Confirm::Quit
                });
            }
            Command::New => self.ask_what_to_start(None),
            Command::NewHere => {
                let row = self.fleet.selected_row();
                let here = row.and_then(|r| r.cwd).filter(|cwd| cwd.is_dir());
                self.ask_what_to_start(here.map(Into::into));
            }
            Command::Next => self.fleet.select_next(),
            Command::Previous => self.fleet.select_prev(),
            Command::NextWaiting => {
                if !self.fleet.select_next_needing_attention() {
                    self.status = Some("nothing is waiting on you".into());
                }
            }
            Command::Stop => {
                if let Some(external) = self.fleet.selected_external() {
                    let process = external
                        .pid
                        .and_then(|pid| Running::find(pid, external.agent));
                    let row = self.fleet.selected_row();
                    match process {
                        Some(process) => {
                            self.mode = Mode::Confirm(Confirm::End(Box::new(Ending {
                                label: external.label.clone(),
                                agent: external.agent,
                                working: row.is_some_and(|r| r.standing == Standing::Working),
                                process,
                            })));
                        }
                        None => {
                            self.status = Some(format!(
                                "cannot tell which process {} is; stop it in its own terminal",
                                external.label
                            ));
                        }
                    }
                } else if let Some(key @ Selection::Owned(_)) = self.fleet.selection().cloned() {
                    self.mode = Mode::Confirm(Confirm::Kill(key));
                } else {
                    self.status = Some("no session selected".into());
                }
            }
            Command::Dismiss => {
                if self.fleet.selected_external().is_some() {
                    self.status =
                        Some("discovered sessions disappear on their own when they exit".into());
                } else {
                    self.dismiss();
                }
            }
            Command::DismissEnded => self.dismiss_ended(),
            Command::Type => self.focus(false),
            Command::Zoom => self.focus(true),
            Command::Shell => self.open_shell(false),
            Command::HideShell => self.hide_shell(),
            Command::ZoomShell => self.open_shell(true),
            Command::ScrollUp => self.scroll_page(true),
            Command::ScrollDown => self.scroll_page(false),
            Command::Wall => self.show_wall(!self.wall),
            Command::Files => self.open_files(0),
            Command::Timeline => self.mode = Mode::Timeline(0),
            Command::Transcript => self.open_transcript(),
            Command::Details => self.mode = Mode::Details,
            Command::Filter => {
                self.show_wall(false);
                self.mode = Mode::Filter;
            }
            Command::Palette => {
                let palette = Palette::new(&self.fleet.rows(), self.keys());
                self.mode = Mode::Palette(Box::new(palette));
            }
            Command::Help => self.mode = Mode::Help,
            Command::Mouse => {
                self.mouse = !self.mouse;
                let _ = set_mouse(self.mouse);
                self.status = Some(if self.mouse {
                    "the mouse works in Armada again".into()
                } else {
                    format!(
                        "the mouse now selects text; {} gives it back to Armada",
                        self.keys().hint(&Command::Mouse)
                    )
                });
            }
            Command::Go(key) => {
                if !self.fleet.select(&key) {
                    self.status = Some("that session is gone".into());
                }
            }
        }
    }

    fn open_transcript(&mut self) {
        let Some(row) = self.fleet.selected_row().filter(|r| r.agent == "codex") else {
            self.status = Some("Select a Codex session to read its messages".into());
            return;
        };
        let Some(id) = self
            .fleet
            .selection()
            .and_then(|key| self.fleet.session_id(key))
            .map(str::to_owned)
        else {
            self.status = Some("No linked rollout yet. Try Ctrl-T inside Codex.".into());
            return;
        };
        let mut view = Conversation::loading(id.clone(), row.label.into());
        view.resize(self.terminal_size);
        self.mode = Mode::Transcript(Box::new(view));
        let tx = self.waker.clone();
        std::thread::spawn(move || {
            let result = Rollouts::new(codex_home().join("sessions")).messages(&id);
            drop(tx.send(Wake::Transcript(id, result)));
        });
    }

    fn open_files(&mut self, selected: usize) {
        if self.fleet.selection().is_none() {
            self.status = Some("no session selected".into());
            return;
        }
        self.mode = Mode::Files(Files {
            selected,
            ..Files::default()
        });
    }

    fn on_mouse(&mut self, mouse: Mouse) {
        let place = Position::new(mouse.column, mouse.row);
        let step: isize = match mouse.action {
            MouseAction::Other => return,
            MouseAction::Drag => return self.on_drag(place),
            MouseAction::Release => return self.on_release(),
            MouseAction::Click => 0,
            MouseAction::WheelUp => -1,
            MouseAction::WheelDown => 1,
        };
        if step == 0 {
            self.marked = None;
        } else if self
            .marked
            .as_ref()
            .is_some_and(|m| m.stage != Stage::Copied)
        {
            // What is being marked stays where it is.
            return;
        }
        let area = self.area();
        match &mut self.mode {
            Mode::Transcript(view) => {
                view.scroll(-step * NOTCH);
                return;
            }
            Mode::Spawn(prompt) if step == 0 => {
                let outcome = match ui::spawn_hit(area, prompt, place) {
                    Some(SpawnHit::Directory(i)) => prompt.pick_dir(i),
                    hit => {
                        match hit {
                            Some(SpawnHit::Agent(i)) => prompt.pick_agent(i),
                            Some(SpawnHit::Resume) => prompt.toggle_resume(),
                            Some(SpawnHit::Worktree) => prompt.toggle_worktree(),
                            Some(SpawnHit::Field(field)) => prompt.edit(field),
                            _ => {}
                        }
                        Outcome::Pending
                    }
                };
                return self.on_spawn(outcome);
            }
            Mode::Spawn(_) | Mode::Palette(_) if step != 0 => {
                return self.on_key(if step < 0 { &Key::Up } else { &Key::Down });
            }
            Mode::Details | Mode::Help if step == 0 => {
                self.mode = Mode::Fleet;
                return;
            }
            Mode::Spawn(_) | Mode::Palette(_) | Mode::Confirm(_) | Mode::Details | Mode::Help => {
                return;
            }
            _ => {}
        }
        let Some(hit) = ui::hit(self, self.area(), place) else {
            return;
        };
        self.status = None;
        if step != 0 {
            return match hit {
                Hit::Terminal | Hit::Shell
                    if self.pass_wheel(hit == Hit::Shell, Some(place), -step * NOTCH) => {}
                Hit::Terminal => self.scroll(-step * NOTCH),
                Hit::Shell => self.scroll_shell(-step * NOTCH),
                Hit::Diff => self.scroll_diff(step * NOTCH),
                Hit::File(_) if matches!(self.mode, Mode::Files(_)) => self.step_file(step),
                Hit::Event(_) if matches!(self.mode, Mode::Timeline(_)) => {
                    self.on_key(if step < 0 { &Key::Up } else { &Key::Down });
                }
                Hit::Session(_) if matches!(self.mode, Mode::Fleet) && !self.wall => {
                    self.fleet.select_step(step);
                }
                _ => {}
            };
        }
        match hit {
            Hit::Session(key) => {
                let again = self.fleet.selection() == Some(&key);
                let typing = self.is_typing();
                if matches!(self.mode, Mode::Shell) || typing && !again {
                    self.step_out();
                }
                self.fleet.select(&key);
                if again && !typing {
                    self.focus(false);
                }
            }
            Hit::Terminal => {
                if let Some(key) = self.fleet.selection().cloned() {
                    self.press(Source::Session(key), place);
                }
            }
            Hit::Shell => self.press(Source::Shell, place),
            Hit::New => {
                if self.is_typing() {
                    self.step_out();
                }
                self.ask_what_to_start(None);
            }
            Hit::Ended => {
                if self.is_typing() {
                    self.step_out();
                }
                self.dismiss_ended();
            }
            Hit::Event(i) => {
                if self.is_typing() {
                    self.step_out();
                }
                self.go_to_event(i);
            }
            Hit::File(i) if matches!(self.mode, Mode::Files(_)) => {
                let Mode::Files(files) = &self.mode else {
                    return;
                };
                self.step_file(i as isize - files.selected as isize);
            }
            Hit::File(i) => {
                if self.is_typing() {
                    self.step_out();
                }
                self.open_files(i);
            }
            Hit::Diff => {}
        }
    }

    /// The button went down on a terminal's screen. Whether that is a click or
    /// the start of marking text shows when it moves or comes up.
    fn press(&mut self, source: Source, place: Position) {
        let area = ui::screen_area(self, self.area(), &source).filter(|a| a.contains(place));
        let (Some(area), Some(grid)) = (area, self.grid_of(&source)) else {
            return self.click_terminal(&source);
        };
        let screen = grid.read(|screen| screen.clone());
        let at = ui::cell_at(&screen, area, place);
        self.marked = Some(Marked::new(source, screen, at));
    }

    fn click_terminal(&mut self, source: &Source) {
        let there = match source {
            Source::Session(_) => matches!(self.mode, Mode::Focus(_)),
            Source::Shell => matches!(self.mode, Mode::Shell),
        };
        if there {
            return;
        }
        if self.is_typing() {
            self.step_out();
        }
        match source {
            Source::Session(_) => self.focus(false),
            Source::Shell => self.open_shell(false),
        }
    }

    fn on_drag(&mut self, place: Position) {
        let source = self.marked.as_ref().map(|m| &m.source);
        let area = source.and_then(|s| ui::screen_area(self, self.area(), s));
        if let (Some(area), Some(marked)) = (area, &mut self.marked)
            && marked.stage != Stage::Copied
        {
            let to = ui::cell_at(&marked.screen, area, place);
            marked.drag(to);
        }
    }

    fn on_release(&mut self) {
        match self.marked.as_mut() {
            Some(marked) if marked.stage == Stage::Dragging => {
                marked.stage = Stage::Copied;
                self.copy();
            }
            Some(marked) if marked.stage == Stage::Pressed => {
                let source = marked.source.clone();
                self.marked = None;
                self.click_terminal(&source);
            }
            _ => {}
        }
    }

    /// Notice a terminal resize by polling, rather than installing a signal
    /// handler. One `ioctl` per tick is cheaper than the machinery, and the
    /// cockpit already has a tick.
    ///
    /// Returns whether the size changed.
    fn poll_resize(&mut self, terminal: &mut Tui) -> io::Result<bool> {
        let Ok(size) = crossterm::terminal::size() else {
            return Ok(false);
        };
        if size == self.terminal_size || size.0 == 0 || size.1 == 0 {
            return Ok(false);
        }
        self.terminal_size = size;
        if let Mode::Transcript(view) = &mut self.mode {
            view.resize(size);
        }

        // The pane being typed into may have no room beside the fleet now.
        if matches!(self.mode, Mode::Focus(_))
            && layout::areas(self.area(), false).terminal.is_none()
        {
            self.zoomed = true;
        }
        if matches!(self.mode, Mode::Shell) && layout::shell_pane(self.area()).is_none() {
            self.zoomed = true;
        }
        self.fit_all();
        // Not `Terminal::resize`: it calls `clear`, which queries the cursor
        // position and waits for the reply on stdin — which our own reader
        // owns. See `force_repaint`.
        force_repaint(terminal)?;
        Ok(true)
    }
}

fn bind_hooks(waker: &Sender<Wake>) -> Option<HookServer> {
    let tx = waker.clone();
    let dir = crate::hooks::socket_dir().ok()?;
    HookServer::bind(&dir, move |report| drop(tx.send(Wake::Report(report)))).ok()
}

/// Armada's own tmux server, unless tmux is missing or was declined.
fn private_server() -> Option<Server> {
    let name = std::env::var(TMUX_ENV).unwrap_or_else(|_| "armada".into());
    if name == "off" {
        return None;
    }
    let home = std::env::var_os("HOME")?;
    Server::private(&name, &PathBuf::from(home).join(".armada")).ok()
}

/// A keystroke in the form a pane in somebody else's tmux needs it.
fn for_pane(event: &Input) -> KeyInput {
    KeyInput::Named(match &event.key {
        Key::Up => "Up",
        Key::Down => "Down",
        Key::Left => "Left",
        Key::Right => "Right",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "PPage",
        Key::PageDown => "NPage",
        Key::BackTab => "BTab",
        Key::Paste(text) => return KeyInput::Paste(text.clone()),
        _ => return KeyInput::Raw(event.bytes.clone()),
    })
}

/// Discard the renderer's idea of what is on screen and repaint everything.
///
/// Neither `Terminal::clear` nor `Terminal::resize` can be used here. Both call
/// `get_cursor_position`, which emits a Device Status Report and blocks waiting
/// for the terminal's reply **on stdin** — and the cockpit's own reader thread
/// owns stdin, so the reply is consumed by us and the call times out with
/// "the cursor position could not be read within a normal duration".
///
/// Rebuilding the terminal sizes itself with an `ioctl` instead, and starts
/// with empty buffers so the next draw is a full repaint rather than a diff
/// against a screen some agent has since overwritten.
fn force_repaint(terminal: &mut Tui) -> io::Result<()> {
    io::stdout().execute(Clear(ClearType::All))?;
    *terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    Ok(())
}

/// The size a vessel runs at while it is only being previewed.
///
/// Vessels are sized to the preview pane rather than to the whole terminal.
/// Cropping a wider screen into a narrower pane would be unreadable — agents
/// wrap their output to their own width — so the preview would be useless all
/// the time in order to avoid a repaint on the occasional deliberate attach.
pub fn preview_geometry(terminal: (u16, u16), shell: bool) -> Geometry {
    let (cols, rows) = terminal;
    let (cols, rows) = layout::screen_size(cols, rows, false, shell);
    Geometry::new(cols, rows)
}

/// The last six characters of a session id, for a session with no better name.
fn short_session(id: &str) -> String {
    id.chars()
        .skip(id.chars().count().saturating_sub(6))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_geometry_is_smaller_than_the_terminal() {
        // The vessel lives in a pane, not the whole screen.
        let g = preview_geometry((200, 50), false);
        assert!(g.cols < 200, "preview is narrower than the terminal");
        assert!(g.rows < 50, "preview is shorter than the terminal");
        assert!(g.cols >= Geometry::MIN_AXIS && g.rows >= Geometry::MIN_AXIS);
    }

    #[test]
    fn preview_geometry_stays_valid_on_a_tiny_terminal() {
        // vt100 panics below 2x2, so this must never produce a degenerate grid.
        for size in [(1, 1), (2, 2), (10, 3), (0, 0)] {
            let g = preview_geometry(size, true);
            assert!(
                g.cols >= Geometry::MIN_AXIS && g.rows >= Geometry::MIN_AXIS,
                "{size:?}"
            );
        }
    }
}
