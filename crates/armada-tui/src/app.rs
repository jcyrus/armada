use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use armada_core::{Geometry, VesselId};
use crossterm::ExecutableCommand;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen};

use crate::fleet::Fleet;
use crate::input::{InputReader, Key, KeyDecoder};
use crate::spawn::{Outcome, SpawnPrompt};
use crate::terminal::Tui;
use crate::ui;

/// Render/poll cadence. 20 Hz reads as smooth for terminal output while leaving
/// the machine to the agents, who need it more than the cockpit does.
const TICK: Duration = Duration::from_millis(50);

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
    input: InputReader,
    decoder: KeyDecoder,
    should_quit: bool,
    status: Option<String>,
    project_roots: Vec<PathBuf>,
    /// Terminal size as of the last poll, so a resize is noticed without
    /// depending on a `SIGWINCH` handler.
    terminal_size: (u16, u16),
    started: Instant,
}

impl App {
    pub fn new(terminal_size: (u16, u16)) -> Self {
        let roots = std::env::var_os("HOME")
            .map(|home| vec![PathBuf::from(home).join("Projects")])
            .unwrap_or_default();

        Self {
            fleet: Fleet::new(preview_geometry(terminal_size)),
            mode: Mode::Fleet,
            input: InputReader::spawn(),
            decoder: KeyDecoder::new(),
            should_quit: false,
            status: None,
            project_roots: roots,
            terminal_size,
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

    pub fn run(mut self, terminal: &mut Tui) -> io::Result<()> {
        let mut last_tick = Instant::now();

        while !self.should_quit {
            let bytes = self.input.drain();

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
            self.fleet.tick();

            if matches!(self.mode, Mode::Attached(_)) {
                self.render_attached()?;
            } else {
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

        io::stdout().execute(EnterAlternateScreen)?;
        io::stdout().execute(crossterm::cursor::Hide)?;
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
            Key::Char('x') => match self.fleet.kill_selected() {
                Some(id) => self.status = Some(format!("killed {}", short_id(&id))),
                None => self.status = Some("no vessel selected".into()),
            },
            Key::Char('d') => match self.fleet.dismiss_selected() {
                Some(_) => {}
                None => self.status = Some("only finished vessels can be dismissed".into()),
            },
            Key::Enter => {
                if let Err(e) = self.attach() {
                    self.status = Some(format!("attach failed: {e}"));
                }
            }
            Key::Char('?') => {
                self.status = Some(
                    "n new · j/k select · ⏎ attach (Ctrl-] detaches) · x kill · d dismiss · q quit"
                        .into(),
                );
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
                terminal.resize(ratatui::layout::Rect::new(0, 0, size.0, size.1))?;
            }
        }
        Ok(())
    }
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
