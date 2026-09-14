use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use armada_core::{Geometry, VesselId};
use crossterm::ExecutableCommand;
use crossterm::terminal::{Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::fleet::{Fleet, HookTarget};
use crate::gate::{Decision, GateRegistry};
use crate::hooks::{HookEvent, HookServer};
use crate::input::{InputReader, Key, KeyDecoder};
use crate::ledger::Ledger;
use crate::notify;
use crate::spawn::{Outcome, SpawnPrompt};
use crate::terminal::Tui;
use crate::ui;

/// Render/poll cadence. 20 Hz reads as smooth for terminal output while leaving
/// the machine to the agents, who need it more than the cockpit does.
const TICK: Duration = Duration::from_millis(50);

/// How long without a keystroke before we assume you have walked away, and a
/// desktop notification is worth sending.
///
/// Notifying while someone is watching the cockpit is just noise: the fleet
/// pane already says the same thing, louder.
const AWAY_AFTER: Duration = Duration::from_secs(30);

/// How long a cockpit goes untouched before it stops gating.
///
/// A gate is a question put to a human. If nobody has pressed a key here in
/// this long, there is no human to ask, and holding an agent's tool call to ask
/// them anyway just stalls it for the full timeout. Deliberately much longer
/// than `AWAY_AFTER`: being away from the keyboard for a minute is normal, and
/// a desktop notification will fetch you. Abandoning the window is different.
const ABANDONED_AFTER: Duration = Duration::from_secs(10 * 60);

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
    /// Typing a message to send back to a blocked agent.
    Steer(String),
    /// The terminal belongs to one vessel; keystrokes pass straight through.
    Attached(VesselId),
}

pub struct App {
    fleet: Fleet,
    mode: Mode,
    input: InputReader,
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
    gates: GateRegistry,
    ledger: Option<Ledger>,
    last_interaction: Instant,
    started: Instant,
}

impl App {
    pub fn new(terminal_size: (u16, u16)) -> Self {
        let roots = std::env::var_os("HOME")
            .map(|home| vec![PathBuf::from(home).join("Projects")])
            .unwrap_or_default();

        let mut fleet = Fleet::new(preview_geometry(terminal_size));

        // Hooks are what turn guessed states into observed ones. If the
        // endpoint cannot be bound the cockpit still runs — it just goes back
        // to inferring, and says so by rendering everything dim.
        let hooks = HookServer::bind().ok();
        if let (Some(server), Some(binary)) = (&hooks, hook_binary()) {
            fleet.set_hook_endpoint(binary, server.socket_path().to_path_buf());
        }

        Self {
            fleet,
            mode: Mode::Fleet,
            input: InputReader::spawn(),
            decoder: KeyDecoder::new(),
            should_quit: false,
            status: None,
            project_roots: roots,
            terminal_size,
            needs_full_redraw: false,
            hooks,
            gates: GateRegistry::new(),
            ledger: Ledger::open(),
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

    pub fn gates(&self) -> &GateRegistry {
        &self.gates
    }

    pub fn status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    pub fn uptime(&self) -> Duration {
        self.started.elapsed()
    }

    /// Whether globally installed hooks reach this cockpit. `false` means
    /// another cockpit owns them and this one only sees what it spawned.
    pub fn owns_hooks(&self) -> bool {
        self.hooks.as_ref().is_none_or(HookServer::owns_well_known)
    }

    pub fn run(mut self, terminal: &mut Tui) -> io::Result<()> {
        let mut last_tick = Instant::now();

        while !self.should_quit {
            let bytes = self.input.drain();

            // Nobody can reach us any more — the terminal is gone. Exiting
            // stops the vessels too, which is the right outcome: they were
            // only ever reachable through this process.
            if self.input.is_closed() {
                break;
            }

            match &self.mode {
                Mode::Attached(id) => {
                    let id = id.clone();
                    self.pump_attached(&id, &bytes)?;
                }
                _ => {
                    for event in self.decoder.feed(&bytes) {
                        self.on_key(&event.key);
                    }
                    // A lone ESC is only distinguishable from the start of an
                    // escape sequence by the input going quiet.
                    if bytes.is_empty()
                        && self.decoder.is_pending()
                        && let Some(event) = self.decoder.flush_pending_escape()
                    {
                        self.on_key(&event.key);
                    }
                }
            }

            self.poll_resize(terminal)?;
            self.pump_hooks();
            self.fleet.tick();

            if matches!(self.mode, Mode::Attached(_)) {
                self.render_attached()?;
            } else {
                // While attached, the vessel wrote all over the screen without
                // the renderer's knowledge. Drawing a diff against that stale
                // belief would leave the agent's output behind the cockpit, so
                // discard it and repaint in full.
                if self.needs_full_redraw {
                    force_repaint(terminal)?;
                    self.needs_full_redraw = false;
                }
                terminal.draw(|frame| ui::draw(frame, &self))?;
            }

            let elapsed = last_tick.elapsed();
            if elapsed < TICK {
                std::thread::sleep(TICK - elapsed);
            }
            last_tick = Instant::now();
        }
        Ok(())
    }

    /// Apply hook events and answer every one of them.
    ///
    /// Answering is not optional: an unanswered hook leaves the agent blocked
    /// until its timeout. Requests answer themselves with "allow" when dropped,
    /// so this cannot strand an agent by forgetting a branch.
    fn pump_hooks(&mut self) {
        let Some(server) = &self.hooks else { return };
        let requests = server.drain();

        for request in requests {
            let event = request.event.clone();
            let target = self.fleet.apply_hook(&event);

            // Gates apply to every session that reports, not only the ones
            // Armada started — that is the whole point of installing the hook
            // globally. A risky call is held; everything else is answered now.
            let subject = match &target {
                HookTarget::Owned { id, label } => Some((id.to_string(), label.clone())),
                HookTarget::Discovered { id, label } => Some((id.clone(), label.clone())),
                HookTarget::Unknown => None,
            };

            let unheld = match (&event, subject) {
                (
                    HookEvent::PreToolUse {
                        tool_name, summary, ..
                    },
                    Some((vessel, label)),
                ) => self.gates.open(
                    vessel,
                    label,
                    tool_name.clone(),
                    summary.clone(),
                    self.is_attended(),
                    request,
                ),
                _ => Some(request),
            };
            if let Some(request) = unheld {
                request.allow();
            }

            if matches!(target, HookTarget::Unknown) {
                continue;
            }
            if let HookEvent::PreToolUse { .. } = event
                && !self.gates.is_empty()
            {
                self.notify_gate();
            }
            self.maybe_notify(&event);
        }

        // Anything nobody answered in time is released, and says so. It is
        // recorded as `expired` rather than as a decision, because it is not
        // one.
        for resolved in self.gates.expire() {
            self.log_gate("", &resolved);
            self.status = Some(format!(
                "gate on {} expired unanswered and was let through",
                resolved.label
            ));
        }
    }

    fn notify_gate(&self) {
        let Some(gate) = self.gates.current() else {
            return;
        };
        // A gate is worth interrupting for even if you are at the keyboard:
        // an agent is blocked until you answer.
        notify::send(
            &format!("Armada — {} needs approval", gate.label),
            &notify::summarise(&gate.summary, 120),
        );
    }

    fn log_gate(&self, vessel: &str, resolved: &crate::gate::ResolvedGate) {
        if let Some(ledger) = &self.ledger {
            ledger.record(vessel, resolved);
        }
    }

    fn decide_gate(&mut self, decision: Decision) {
        let vessel = self
            .gates
            .current()
            .map(|g| g.vessel.clone())
            .unwrap_or_default();
        let Some(resolved) = self.gates.resolve_current(decision) else {
            return;
        };
        self.log_gate(&vessel, &resolved);
        self.status = Some(format!(
            "{} {} on {}",
            resolved.verb(),
            resolved.tool,
            resolved.label
        ));
    }

    /// Whether a human is plausibly here to answer a gate.
    ///
    /// Keystrokes are the only evidence available: a terminal cannot tell us
    /// whether its window is visible, focused, or on a monitor that has been
    /// switched off since Friday.
    pub fn is_attended(&self) -> bool {
        self.last_interaction.elapsed() < ABANDONED_AFTER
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
                            let _ = id;
                        }
                        Err(e) => self.status = Some(format!("spawn failed: {e}")),
                    }
                }
            },
            Mode::Steer(buffer) => match key {
                Key::Esc => {
                    self.mode = Mode::Fleet;
                    self.status = Some("steer cancelled; the gate is still open".into());
                }
                Key::Enter => {
                    let message = buffer.trim().to_string();
                    self.mode = Mode::Fleet;
                    if message.is_empty() {
                        self.status = Some("steer needs a message".into());
                    } else {
                        self.decide_gate(Decision::Steer(message));
                    }
                }
                Key::Backspace => {
                    buffer.pop();
                }
                Key::Char(c) => buffer.push(*c),
                _ => {}
            },
            Mode::Attached(_) => {}
            Mode::Fleet => self.on_fleet_key(key),
        }
    }

    fn on_fleet_key(&mut self, key: &Key) {
        self.status = None;
        self.last_interaction = Instant::now();
        // A pending gate takes the keys it needs; everything else still works,
        // so you are never trapped by one.
        if !self.gates.is_empty() {
            match key {
                Key::Char('a') => return self.decide_gate(Decision::Approve),
                Key::Char('A') => return self.decide_gate(Decision::ApproveAlways),
                Key::Char('r') => return self.decide_gate(Decision::Reject),
                Key::Char('s') => {
                    self.mode = Mode::Steer(String::new());
                    return;
                }
                _ => {}
            }
        }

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
                    "n new · j/k select · g waiting · ⏎ attach (^] back) · x kill · d dismiss · q quit  ·  gates logged to {log}"
                ));
            }
            _ => {}
        }
    }

    /// Notice a terminal resize by polling, rather than installing a signal
    /// handler. One `ioctl` per tick is cheaper than the machinery, and the
    /// cockpit already has a tick.
    fn poll_resize(&mut self, terminal: &mut Tui) -> io::Result<()> {
        let Ok(size) = crossterm::terminal::size() else {
            return Ok(());
        };
        if size == self.terminal_size || size.0 == 0 || size.1 == 0 {
            return Ok(());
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
        Ok(())
    }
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
