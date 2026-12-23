use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use armada_core::{Geometry, VesselId};
use crossterm::ExecutableCommand;
use crossterm::terminal::{Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::fleet::Fleet;
use crate::hooks::{HookEvent, HookServer};
use crate::input::{Key, KeyDecoder, Stdin, read_stdin};
use crate::ledger::Ledger;
use crate::notify;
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
}

/// How long without a keystroke before we assume you have walked away, and a
/// desktop notification is worth sending.
///
/// Notifying while someone is watching the cockpit is just noise: the fleet
/// pane already says the same thing, louder.
const AWAY_AFTER: Duration = Duration::from_secs(30);

/// Detach from an attached vessel. Ctrl-] — the telnet escape.
///
/// Deliberately not Ctrl-C: while attached, Ctrl-C belongs to the agent. A
/// supervisor that swallowed it could not be used to interrupt anything.
const DETACH: u8 = 0x1d;

/// What the cockpit is doing.
pub enum Mode {
    /// The cockpit proper.
    Fleet,
    /// Choosing a directory and command for a new vessel.
    Spawn(Box<SpawnPrompt>),
    /// The terminal belongs to one vessel; keystrokes pass straight through.
    Attached(VesselId),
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
    /// Set when the screen no longer matches what the renderer believes is on
    /// it, so the next draw must repaint everything rather than a diff.
    needs_full_redraw: bool,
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

        let mut fleet = Fleet::new(preview_geometry(terminal_size));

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
        let survey = Survey::spawn(move |finding| drop(tx.send(Wake::Survey(finding)))).ok();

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
            needs_full_redraw: false,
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
                        self.on_key(&event.key);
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

            if dirty && last_frame.is_none_or(|t| t.elapsed() >= MIN_FRAME) {
                self.draw(terminal)?;
                last_frame = Some(Instant::now());
                dirty = false;
            }
        }
        Ok(())
    }

    fn draw(&mut self, terminal: &mut Tui) -> io::Result<()> {
        if matches!(self.mode, Mode::Attached(_)) {
            return self.render_attached();
        }
        // While attached, the vessel wrote all over the screen without the
        // renderer's knowledge. Drawing a diff against that stale belief would
        // leave the agent's output behind the cockpit, so discard it and
        // repaint in full.
        if self.needs_full_redraw {
            force_repaint(terminal)?;
            self.needs_full_redraw = false;
        }
        terminal.draw(|frame| ui::draw(frame, self))?;
        Ok(())
    }

    /// Handle one wake-up. Returns whether the screen may have changed.
    fn on_wake(&mut self, wake: Wake) -> io::Result<bool> {
        match wake {
            Wake::Stdin(Stdin::Bytes(bytes)) => {
                // Typing into an attached agent is being here just as much as
                // moving around the fleet is.
                self.last_interaction = Instant::now();
                self.on_input(&bytes)?;
            }
            // Nobody can reach us any more. Exiting stops the vessels too,
            // which is right: they were only reachable through this process.
            Wake::Stdin(Stdin::Closed) => self.should_quit = true,
            // Cleared before the output is read, so none can go unannounced.
            // `Fleet::tick` decides whether it changed anything.
            Wake::Output => {
                self.output_pending.store(false, Ordering::Release);
                return Ok(false);
            }
            Wake::Hook(event) => self.on_hook(&event),
            Wake::Survey(Finding::Sessions(found)) => self.fleet.set_discovered(found),
            Wake::Survey(Finding::Activity {
                session_id,
                activity,
            }) => self.fleet.set_activity(session_id, activity),
        }
        Ok(true)
    }

    fn on_input(&mut self, bytes: &[u8]) -> io::Result<()> {
        if let Mode::Attached(id) = &self.mode {
            let id = id.clone();
            return self.pump_attached(&id, bytes);
        }
        for event in self.decoder.feed(bytes) {
            self.on_key(&event.key);
        }
        Ok(())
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
            HookEvent::Notification { message, .. } => (
                "Armada — agent needs you",
                message.clone().unwrap_or_default(),
            ),
            _ => return,
        };
        notify::send(title, &notify::summarise(&body, 120));
    }

    /// Forward keystrokes to the attached vessel and paint its screen.
    fn pump_attached(&mut self, id: &VesselId, bytes: &[u8]) -> io::Result<()> {
        // Raw bytes go through untouched. Re-encoding a decoded keystroke would
        // lose exactly what a full-screen agent cares about.
        match bytes.iter().position(|b| *b == DETACH) {
            Some(at) => {
                if at > 0 {
                    self.fleet.write_input(id, &bytes[..at]);
                }
                self.detach()?;
            }
            None => {
                if !bytes.is_empty() {
                    self.fleet.write_input(id, bytes);
                }
            }
        }
        Ok(())
    }

    fn render_attached(&mut self) -> io::Result<()> {
        let Mode::Attached(id) = &self.mode else {
            return Ok(());
        };
        let Some(session) = self.fleet.get(id) else {
            return Ok(());
        };

        let mut out = io::stdout();
        let mut wrote = false;
        while let Some(frame) = session.grid.next_frame() {
            out.write_all(&frame.payload)?;
            wrote = true;
        }
        if wrote {
            out.flush()?;
        }
        Ok(())
    }

    fn attach(&mut self) -> io::Result<()> {
        // A discovered session's terminal belongs to whoever started it, so this
        // is a jump, not an attach: it moves your tmux client away from Armada
        // and Ctrl-] will not bring you back, because Armada stops receiving
        // your keystrokes the moment you leave. Say so, in the pane you land
        // in, since that is the only place you will still be looking.
        if let Some(external) = self.fleet.selected_external() {
            let label = external.label.clone();
            self.status = Some(match (&external.tmux, tmux_pane()) {
                (Some(pane), Some(home)) => {
                    if jump_to_tmux_pane(pane, &home) {
                        format!("jumped to {label} — tmux switch-client -t {home} to come back")
                    } else {
                        format!("could not switch to {label}")
                    }
                }
                // Switching a tmux client we are not part of would move
                // somebody else's view with no way for us to signpost a return.
                (Some(_), None) => format!(
                    "{label} is in tmux but Armada is not — run armada inside tmux to jump to it"
                ),
                (None, _) => format!(
                    "{label} is not in tmux; Armada cannot reach a terminal it did not start"
                ),
            });
            return Ok(());
        }

        let Some(id) = self.fleet.selected_id() else {
            self.status = Some("no vessel selected".into());
            return Ok(());
        };

        // Leave the cockpit's alternate screen before handing the terminal
        // over. The vessel manages its own buffer, and nesting the two would
        // leave whichever exits second in the wrong one.
        io::stdout().execute(LeaveAlternateScreen)?;
        io::stdout().execute(crossterm::cursor::Show)?;

        // The vessel has been living at preview size; give it the whole
        // terminal now that it owns it.
        let full = Geometry::new(self.terminal_size.0, self.terminal_size.1);
        self.fleet.resize_one(&id, full);

        // A resize forces a keyframe, so the first paint is a full screen.
        self.mode = Mode::Attached(id);
        self.render_attached()?;
        Ok(())
    }

    fn detach(&mut self) -> io::Result<()> {
        if let Mode::Attached(id) = &self.mode {
            let id = id.clone();
            self.fleet.resize_one(&id, self.fleet.geometry());
            self.status = Some(format!("detached from {}", short_id(&id)));
        }
        self.mode = Mode::Fleet;

        // The vessel may have selected the alternate buffer itself — any
        // full-screen agent does — in which case entering it again is a no-op.
        // Leaving first means the cockpit's buffer is entered from a known
        // state rather than inherited from whatever the agent left behind.
        //
        // This is belt-and-braces, not the fix: mutation testing shows the
        // forced repaint below is what actually restores the cockpit, and
        // removing these two lines alone breaks nothing observable.
        io::stdout().execute(LeaveAlternateScreen)?;
        io::stdout().execute(EnterAlternateScreen)?;
        io::stdout().execute(crossterm::cursor::Hide)?;
        self.needs_full_redraw = true;
        Ok(())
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
            Mode::Attached(_) => {}
            Mode::Fleet => self.on_fleet_key(key),
        }
    }

    fn on_fleet_key(&mut self, key: &Key) {
        self.status = None;

        match key {
            Key::Char('q') | Key::Ctrl('c') => self.should_quit = true,
            Key::Char('n') => {
                let candidates = SpawnPrompt::discover(&self.project_roots);
                self.mode = Mode::Spawn(Box::new(SpawnPrompt::new(candidates, "claude")));
            }
            Key::Char('j') | Key::Down => self.fleet.select_next(),
            Key::Char('k') | Key::Up => self.fleet.select_prev(),
            Key::Char('g') => {
                if !self.fleet.select_next_needing_attention() {
                    self.status = Some("no vessel is waiting on you".into());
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
                } else {
                    match self.fleet.kill_selected() {
                        Some(id) => self.status = Some(format!("killed {}", short_id(&id))),
                        None => self.status = Some("no vessel selected".into()),
                    }
                }
            }
            Key::Char('d') => {
                if self.fleet.selected_external().is_some() {
                    self.status =
                        Some("discovered sessions disappear on their own when they exit".into());
                } else if self.fleet.dismiss_selected().is_none() {
                    self.status = Some("only finished vessels can be dismissed".into());
                }
            }
            Key::Enter => {
                if let Err(e) = self.attach() {
                    self.status = Some(format!("attach failed: {e}"));
                }
            }
            Key::Char('?') => {
                let log = self
                    .ledger
                    .as_ref()
                    .map(|l| l.path().display().to_string())
                    .unwrap_or_else(|| "not available".into());
                self.status = Some(format!(
                    "n new · j/k select · g waiting · ⏎ attach (^] back) · x kill · d dismiss · q quit  ·  risky commands logged to {log}"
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

        match &self.mode {
            // An attached vessel owns the whole terminal.
            Mode::Attached(id) => {
                let id = id.clone();
                self.fleet.resize_one(&id, Geometry::new(size.0, size.1));
            }
            _ => {
                let geometry = preview_geometry(size);
                self.fleet.resize_all(geometry);
                // Not `Terminal::resize`: it calls `clear`, which queries the
                // cursor position and waits for the reply on stdin — which our
                // own reader owns. See `force_repaint`.
                force_repaint(terminal)?;
            }
        }
        Ok(true)
    }
}

fn bind_hooks(waker: &Sender<Wake>) -> Option<HookServer> {
    let tx = waker.clone();
    let dir = crate::hooks::socket_dir().ok()?;
    HookServer::bind(&dir, move |event| drop(tx.send(Wake::Hook(event)))).ok()
}

/// Armada's own tmux pane, if it is running inside tmux.
fn tmux_pane() -> Option<String> {
    std::env::var("TMUX_PANE").ok().filter(|s| !s.is_empty())
}

/// Move the user's tmux client to a pane, leaving a note on how to return.
///
/// The registry records a pane as `session:@window.%pane`; the `%pane` id is
/// globally unique in tmux, so it is the only part needed and the only part
/// that stays valid if the window is moved.
///
/// The message matters as much as the switch. Once the client moves, Armada
/// receives no further input — there is no key it can offer to bring you back,
/// so the way back has to be written where you will be looking.
fn jump_to_tmux_pane(target: &str, home_pane: &str) -> bool {
    let pane = target.rsplit('.').next().unwrap_or(target);
    let switched = tmux(&["switch-client", "-t", pane]);
    if switched {
        let note = format!("armada: switch-client -t {home_pane} to return");
        tmux(&["display-message", "-d", "4000", &note]);
    }
    switched
}

fn tmux(args: &[&str]) -> bool {
    std::process::Command::new("tmux")
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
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

/// The last six characters of a vessel id: enough to tell them apart on screen.
pub fn short_id(id: &VesselId) -> String {
    let s = id.as_str();
    s.chars()
        .skip(s.chars().count().saturating_sub(6))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_ids_are_the_tail_of_the_full_id() {
        let id = VesselId::from_raw("vsl_01M1H3HSMS00042");
        assert_eq!(short_id(&id), "S00042");
    }

    #[test]
    fn short_ids_survive_an_unexpectedly_short_id() {
        assert_eq!(short_id(&VesselId::from_raw("ab")), "ab");
    }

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
