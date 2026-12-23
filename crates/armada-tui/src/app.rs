use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use armada_core::Geometry;
use armada_pty::SharedGrid;
use armada_tmux::{KeyInput, Lens, LensEvent, Server, Target};
use crossterm::ExecutableCommand;
use crossterm::terminal::{Clear, ClearType};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::fleet::{Fleet, Selection};
use crate::hooks::{HookEvent, HookServer};
use crate::input::{Input, Key, KeyDecoder, Stdin, read_stdin};
use crate::ledger::Ledger;
use crate::locate::Place;
use crate::notify;
use crate::recent;
use crate::spawn::{Outcome, SpawnPrompt};
use crate::survey::{Finding, Survey};
use crate::terminal::Tui;
use crate::ui;

/// The shortest gap between two frames. A flood of agent output is drawn at
/// this rate however fast it arrives.
const MIN_FRAME: Duration = Duration::from_millis(33);

/// How long to sleep when nothing is happening. Only the terminal size is
/// polled, and this is how stale it may get.
const IDLE: Duration = Duration::from_millis(200);

/// How long a lone ESC may be the start of a longer sequence.
const ESCAPE_WAIT: Duration = Duration::from_millis(50);

/// How often things that age on screen, such as uptimes, are redrawn, and how
/// often `rules.toml` and the hook socket are looked at.
const SECOND: Duration = Duration::from_secs(1);

/// Anything that can wake the cockpit.
enum Wake {
    Stdin(Stdin),
    /// Some vessel has new output. Sent once until it has been looked at.
    Output,
    Hook(HookEvent),
    Survey(Finding),
    Lens(LensEvent),
}

/// How long without a keystroke before we assume you have walked away, and a
/// desktop notification is worth sending.
///
/// Notifying while someone is watching the cockpit is just noise: the fleet
/// pane already says the same thing, louder.
const AWAY_AFTER: Duration = Duration::from_secs(30);

/// Step back out of an agent's terminal. Ctrl-] — the telnet escape.
///
/// Deliberately not Ctrl-C: that belongs to the agent. A supervisor that
/// swallowed it could not be used to interrupt anything.
const STEP_OUT: u8 = 0x1d;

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
}

/// Something worth a second keystroke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirm {
    /// Stop the selected session.
    Kill,
    /// Stop everything Armada started, and quit.
    StopAll,
    /// Quit, which ends sessions that run directly under the cockpit.
    Quit,
}

pub struct App {
    fleet: Fleet,
    mode: Mode,
    wakes: Receiver<Wake>,
    waker: Sender<Wake>,
    /// Whether an [`Wake::Output`] is already on its way.
    output_pending: Arc<AtomicBool>,
    survey: Option<Survey>,
    decoder: KeyDecoder,
    should_quit: bool,
    status: Option<String>,
    project_roots: Vec<PathBuf>,
    /// Terminal size as of the last poll, so a resize is noticed without
    /// depending on a `SIGWINCH` handler.
    terminal_size: (u16, u16),
    /// Shows and reaches panes in the user's own tmux, and the history of any
    /// tmux session. `None` only if its thread could not be started.
    lens: Option<Lens>,
    /// What the lens last managed to show.
    lens_shows: Option<Target>,
    /// A pane that turned out to be gone.
    lens_lost: Option<Target>,
    /// Whether the focused session has the whole screen.
    zoomed: bool,
    /// Lines scrolled back from the live screen of the selected session.
    back: usize,
    /// What `back` applies to. Moving on to another session starts it afresh.
    back_of: Option<Selection>,
    /// The hook endpoint supervised sessions report to. `None` if it could not
    /// be bound — the cockpit still works, with inferred states only.
    hooks: Option<HookServer>,
    ledger: Option<Ledger>,
    rules: crate::risk::Rules,
    last_interaction: Instant,
    started: Instant,
}

impl App {
    pub fn new(terminal_size: (u16, u16)) -> Self {
        let (waker, wakes) = mpsc::channel();
        let roots = std::env::var_os("HOME")
            .map(|home| vec![PathBuf::from(home).join("Projects")])
            .unwrap_or_default();

        let server = private_server();
        let mut fleet = Fleet::new(preview_geometry(terminal_size), server.clone());

        // Hooks are what turn guessed states into observed ones. If the
        // endpoint cannot be bound the cockpit still runs — it just goes back
        // to inferring, and says so by rendering everything dim.
        let hooks = bind_hooks(&waker);
        if let (Some(server), Some(binary)) = (&hooks, hook_binary()) {
            fleet.set_hook_endpoint(binary, server.socket_path().to_path_buf());
        }

        let output_pending = Arc::new(AtomicBool::new(false));
        let (pending, tx) = (Arc::clone(&output_pending), waker.clone());
        fleet.on_output(move || {
            if !pending.swap(true, Ordering::AcqRel) {
                let _ = tx.send(Wake::Output);
            }
        });

        let tx = waker.clone();
        let survey = Survey::spawn(server, move |finding| {
            drop(tx.send(Wake::Survey(finding)));
        })
        .ok();
        let tx = waker.clone();
        let lens = Lens::spawn(move |event| drop(tx.send(Wake::Lens(event)))).ok();

        Self {
            fleet,
            mode: Mode::Fleet,
            wakes,
            waker,
            output_pending,
            survey,
            decoder: KeyDecoder::new(),
            should_quit: false,
            status: None,
            project_roots: roots,
            terminal_size,
            lens,
            lens_shows: None,
            lens_lost: None,
            zoomed: false,
            back: 0,
            back_of: None,
            hooks,
            ledger: Ledger::open(),
            rules: crate::risk::Rules::load(),
            last_interaction: Instant::now(),
            started: Instant::now(),
        }
    }

    pub fn fleet(&self) -> &Fleet {
        &self.fleet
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

    /// The screen of the selected session, if Armada can show one.
    pub fn screen(&self) -> Option<&SharedGrid> {
        let live = self.fleet.selected().map(|s| &s.grid);
        let Some(wanted) = self.lens_target() else {
            return live;
        };
        // Whatever the lens showed before may have been a different session.
        let ready = self
            .lens_shows
            .as_ref()
            .is_some_and(|t| t.pane == wanted.pane && t.server == wanted.server);
        self.lens
            .as_ref()
            .filter(|_| ready)
            .map(Lens::grid)
            .or(live)
    }

    /// Whether the selected session's pane has gone since it was found.
    pub fn pane_lost(&self) -> bool {
        self.lens_lost.is_some() && self.lens_lost == self.lens_target()
    }

    /// What the lens should be looking at: a pane Armada has no client on, or
    /// the past of one it does.
    fn lens_target(&self) -> Option<Target> {
        if let Some(session) = self.fleet.selected() {
            let name = session.hosted.as_ref().filter(|_| self.back > 0)?;
            return Some(Target {
                server: self.fleet.server()?.clone(),
                pane: format!("={name}:"),
                back: self.back,
            });
        }
        match &self.fleet.selected_external()?.place {
            Place::Pane(pane) => Some(Target {
                server: Server::users(),
                pane: pane.clone(),
                back: self.back,
            }),
            _ => None,
        }
    }

    pub fn uptime(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn rules(&self) -> &crate::risk::Rules {
        &self.rules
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

        let mut last_frame: Option<Instant> = None;
        let mut last_second = Instant::now();
        let mut dirty = true;

        while !self.should_quit {
            let wait = if dirty {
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
            dirty |= self.fleet.tick();
            if last_second.elapsed() >= SECOND {
                last_second = Instant::now();
                self.reload_rules();
                self.reclaim_hooks();
                dirty = true;
            }

            self.follow_selection();

            if dirty && last_frame.is_none_or(|t| t.elapsed() >= MIN_FRAME) {
                self.draw(terminal)?;
                last_frame = Some(Instant::now());
                dirty = false;
            }
        }
        Ok(())
    }

    fn draw(&mut self, terminal: &mut Tui) -> io::Result<()> {
        terminal.draw(|frame| ui::draw(frame, self))?;
        Ok(())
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
                Some("that session is gone")
            } else if self.pane_lost() {
                Some("that pane has closed")
            } else {
                let exited = |s: &crate::fleet::Session| {
                    matches!(s.state(), crate::fleet::SessionState::Exited(_))
                };
                self.fleet
                    .selected()
                    .is_some_and(exited)
                    .then_some("the agent has exited")
            };
            if let Some(why) = over {
                self.step_out();
                self.status = Some(why.into());
            }
        }

        let target = self.lens_target();
        if let Some(lens) = &mut self.lens {
            lens.look(target);
        }
    }

    fn on_lens(&mut self, event: LensEvent) {
        match event {
            LensEvent::Shown { target, oldest } => {
                let current = self.lens_target().is_some_and(|t| t.pane == target.pane);
                if oldest && current && target.back < self.back {
                    self.back = target.back;
                    if target.back == 0 {
                        self.status =
                            Some("nothing to scroll: this agent keeps its own history".into());
                    }
                }
                self.lens_shows = Some(target);
                self.lens_lost = None;
            }
            LensEvent::Lost(target) => self.lens_lost = Some(target),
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
            Wake::Hook(event) => self.on_hook(&event),
            Wake::Lens(event) => self.on_lens(event),
            Wake::Survey(Finding::Hosted(listed)) => self.fleet.set_hosted(listed),
            Wake::Survey(Finding::Sessions(found)) => self.fleet.set_discovered(found),
            Wake::Survey(Finding::Activity {
                session_id,
                activity,
            }) => self.fleet.set_activity(session_id, *activity),
        }
        Ok(true)
    }

    fn on_input(&mut self, bytes: &[u8]) {
        for event in self.decoder.feed(bytes) {
            self.on_event(&event);
        }
    }

    /// Handle one keystroke, in whichever mode the one before it left us.
    fn on_event(&mut self, event: &Input) {
        if !matches!(self.mode, Mode::Focus(_)) {
            return self.on_key(&event.key);
        }
        match &event.key {
            _ if event.bytes == [STEP_OUT] => self.step_out(),
            Key::ShiftPageUp => self.scroll(true),
            Key::ShiftPageDown => self.scroll(false),
            _ => {
                // Typing is about the live screen, so return to it.
                self.back = 0;
                self.type_into_selected(event);
            }
        }
    }

    fn type_into_selected(&mut self, event: &Input) {
        // Moving around in a question is not yet answering it.
        if matches!(event.key, Key::Enter | Key::Esc | Key::Char(_)) {
            self.fleet.answered();
        }
        if let Some(id) = self.fleet.selected_id() {
            // As it arrived. Re-encoding a decoded keystroke would lose exactly
            // what a full-screen agent cares about.
            self.fleet.write_input(&id, &event.bytes);
        } else if let (Some(target), Some(lens)) = (self.lens_target(), &self.lens) {
            lens.send(&target.server, &target.pane, vec![for_pane(event)]);
        }
    }

    /// Scroll the selected session by half a screen.
    fn scroll(&mut self, up: bool) {
        let direct = self.fleet.selected().is_some_and(|s| s.hosted.is_none());
        if direct {
            self.status = Some("scrolling back needs tmux".into());
            return;
        }
        let step = usize::from(self.view().rows / 2).max(1);
        self.back = if up {
            self.back + step
        } else {
            self.back.saturating_sub(step)
        };
    }

    /// The space the selected session's screen is drawn in.
    fn view(&self) -> Geometry {
        if self.zoomed {
            let (cols, rows) = self.terminal_size;
            Geometry::new(cols, rows.saturating_sub(1))
        } else {
            preview_geometry(self.terminal_size)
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
        let label = known
            .clone()
            .unwrap_or_else(|| format!("session {}", short_session(event.session_id())));
        self.notice_risk(event, &label);

        // Notifications do depend on it: interrupting you about a session the
        // cockpit cannot name or show you is not actionable.
        if known.is_some() {
            self.maybe_notify(event);
        }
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
    }

    /// Notify only when you are not already looking.
    fn maybe_notify(&self, event: &HookEvent) {
        if self.last_interaction.elapsed() < AWAY_AFTER {
            return;
        }
        let (title, body) = match event {
            HookEvent::Stop { last_message, .. } => (
                "Armada — agent waiting",
                last_message.clone().unwrap_or_default(),
            ),
            HookEvent::Permission {
                tool_name, summary, ..
            } => (
                "Armada — agent needs you",
                format!(
                    "{tool_name}: {}",
                    summary.as_deref().unwrap_or("permission")
                ),
            ),
            HookEvent::Notification { message, .. } => (
                "Armada — agent needs you",
                message.clone().unwrap_or_default(),
            ),
            _ => return,
        };
        notify::send(title, &notify::summarise(&body, 120));
    }

    /// Start typing into the selected session.
    fn focus(&mut self, zoomed: bool) {
        let Some(selection) = self.fleet.selection().cloned() else {
            self.status = Some("no session selected".into());
            return;
        };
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
        self.zoomed = zoomed;
        self.fit_selected();
    }

    fn step_out(&mut self) {
        self.mode = Mode::Fleet;
        self.back = 0;
        if self.zoomed {
            self.zoomed = false;
            self.fit_selected();
        }
    }

    /// Size the selected session to where it is drawn. Panes in somebody else's
    /// tmux are never resized: they may be open there too.
    fn fit_selected(&mut self) {
        if let Some(id) = self.fleet.selected_id() {
            let view = self.view();
            self.fleet.resize_one(&id, view);
        }
    }

    fn quit(&mut self) {
        if self.fleet.bound_to_cockpit() > 0 {
            self.mode = Mode::Confirm(Confirm::Quit);
        } else {
            self.should_quit = true;
        }
    }

    fn confirmed(&mut self, what: Confirm) {
        match what {
            Confirm::Kill => {
                if let Some(id) = self.fleet.kill_selected() {
                    let label = self.fleet.get(&id).map(|s| s.label.clone());
                    self.status = Some(format!("stopped {}", label.unwrap_or_default()));
                }
            }
            Confirm::StopAll => {
                self.fleet.stop_all();
                self.should_quit = true;
            }
            Confirm::Quit => self.should_quit = true,
        }
    }

    fn on_key(&mut self, key: &Key) {
        match &mut self.mode {
            Mode::Spawn(prompt) => match prompt.on_key(key) {
                Outcome::Pending => {}
                Outcome::Cancelled => {
                    self.mode = Mode::Fleet;
                    self.status = None;
                }
                Outcome::Launch { cwd, command } => {
                    self.mode = Mode::Fleet;
                    match self.fleet.spawn(&cwd, &command) {
                        Ok(id) => {
                            recent::remember(&cwd);
                            self.status = Some(format!("started {command} in {}", cwd.display()));
                            let started = self.fleet.get(&id).and_then(|s| s.session_id.as_deref());
                            if let (Some(survey), Some(id)) = (&self.survey, started) {
                                survey.watch(id);
                            }
                        }
                        Err(e) => self.status = Some(format!("spawn failed: {e}")),
                    }
                }
            },
            Mode::Confirm(what) => {
                let what = *what;
                self.mode = Mode::Fleet;
                if matches!(key, Key::Char('y' | 'Y')) {
                    self.confirmed(what);
                }
            }
            // Handled before decoding got this far.
            Mode::Focus(_) => {}
            Mode::Fleet => self.on_fleet_key(key),
        }
    }

    fn on_fleet_key(&mut self, key: &Key) {
        self.status = None;

        match key {
            Key::Char('q') | Key::Ctrl('c') => self.quit(),
            Key::Char('Q') => {
                if self.fleet.running() > 0 {
                    self.mode = Mode::Confirm(Confirm::StopAll);
                } else {
                    self.should_quit = true;
                }
            }
            Key::Char('n') => {
                let candidates = SpawnPrompt::discover(&recent::read(), &self.project_roots);
                let prompt = SpawnPrompt::new(candidates, crate::spawn::installed_agents());
                self.mode = Mode::Spawn(Box::new(prompt));
            }
            Key::Char('j') | Key::Down => self.fleet.select_next(),
            Key::Char('k') | Key::Up => self.fleet.select_prev(),
            Key::Char('g') => {
                if !self.fleet.select_next_needing_attention() {
                    self.status = Some("nothing is waiting on you".into());
                }
            }
            Key::Char('x') => {
                // Killing somebody else's session from a list is not something
                // that should be one keystroke away.
                if let Some(external) = self.fleet.selected_external() {
                    self.status = Some(format!(
                        "{} was not started by Armada — stop it in its own terminal{}",
                        external.label,
                        external
                            .pid
                            .map(|p| format!(" (pid {p})"))
                            .unwrap_or_default()
                    ));
                } else if self.fleet.selected_id().is_some() {
                    self.mode = Mode::Confirm(Confirm::Kill);
                } else {
                    self.status = Some("no session selected".into());
                }
            }
            Key::Char('d') => {
                if self.fleet.selected_external().is_some() {
                    self.status =
                        Some("discovered sessions disappear on their own when they exit".into());
                } else if self.fleet.dismiss_selected().is_none() {
                    self.status = Some("only finished sessions can be dismissed".into());
                }
            }
            Key::Enter => self.focus(false),
            Key::Char('z') => self.focus(true),
            Key::PageUp | Key::ShiftPageUp => self.scroll(true),
            Key::PageDown | Key::ShiftPageDown => self.scroll(false),
            Key::Char('?') => {
                let log = self
                    .ledger
                    .as_ref()
                    .map(|l| l.path().display().to_string())
                    .unwrap_or_else(|| "not available".into());
                self.status = Some(format!(
                    "n new · j/k select · g waiting · ⏎ type · z zoom · ^] back · PgUp scroll · x stop · d dismiss · q quit · Q stop all  ·  risk log {log}"
                ));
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

        self.fleet.resize_all(preview_geometry(size));
        if self.zoomed {
            self.fit_selected();
        }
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
    HookServer::bind(&dir, move |event| drop(tx.send(Wake::Hook(event)))).ok()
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

/// The hook shim, which lives beside the cockpit binary.
fn hook_binary() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let candidate = exe.parent()?.join("armada-hook");
    candidate.is_file().then_some(candidate)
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
pub fn preview_geometry(terminal: (u16, u16)) -> Geometry {
    let (cols, rows) = terminal;
    let area = ui::preview_area(cols, rows);
    Geometry::new(area.0, area.1)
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
        let g = preview_geometry((200, 50));
        assert!(g.cols < 200, "preview is narrower than the terminal");
        assert!(g.rows < 50, "preview is shorter than the terminal");
        assert!(g.cols >= Geometry::MIN_AXIS && g.rows >= Geometry::MIN_AXIS);
    }

    #[test]
    fn preview_geometry_stays_valid_on_a_tiny_terminal() {
        // vt100 panics below 2x2, so this must never produce a degenerate grid.
        for size in [(1, 1), (2, 2), (10, 3), (0, 0)] {
            let g = preview_geometry(size);
            assert!(
                g.cols >= Geometry::MIN_AXIS && g.rows >= Geometry::MIN_AXIS,
                "{size:?}"
            );
        }
    }
}
