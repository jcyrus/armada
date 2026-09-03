use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::terminal::Tui;
use crate::ui;

/// How often state is refreshed when no input arrives.
///
/// The live preview pane makes this a render rate, not just a poll rate. 20 Hz
/// reads as smooth for terminal output while leaving the machine alone — the
/// agents are the ones who need the CPU.
const TICK: Duration = Duration::from_millis(50);

/// Which pane has focus. Keys are dispatched against this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Fleet,
    Preview,
}

/// Cockpit state.
///
/// At this stage it holds only what the shell needs. Vessels, activity and
/// artifacts land here as their panes are built, which is why the panes already
/// have their places in the layout.
pub struct App {
    should_quit: bool,
    focus: Focus,
    ticks: u64,
    started: Instant,
    pub status: Option<String>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        Self {
            should_quit: false,
            focus: Focus::Fleet,
            ticks: 0,
            started: Instant::now(),
            status: None,
        }
    }

    pub fn focus(&self) -> Focus {
        self.focus
    }

    pub fn ticks(&self) -> u64 {
        self.ticks
    }

    pub fn uptime(&self) -> Duration {
        self.started.elapsed()
    }

    /// Run until the operator quits.
    pub fn run(mut self, terminal: &mut Tui) -> std::io::Result<()> {
        let mut last_tick = Instant::now();

        while !self.should_quit {
            terminal.draw(|frame| ui::draw(frame, &self))?;

            // Wait only for the remainder of the tick, so input is handled
            // immediately rather than at the next tick boundary. A cockpit that
            // lags 50ms behind every keystroke feels broken.
            let timeout = TICK.saturating_sub(last_tick.elapsed());
            if event::poll(timeout)? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => self.on_key(key),
                    // Resize is handled by redrawing, which happens anyway.
                    Event::Resize(_, _) => {}
                    _ => {}
                }
            }

            if last_tick.elapsed() >= TICK {
                self.on_tick();
                last_tick = Instant::now();
            }
        }
        Ok(())
    }

    fn on_key(&mut self, key: KeyEvent) {
        // Ctrl-C quits the cockpit. It is *not* forwarded to any vessel: an
        // agent's own Ctrl-C belongs to it, and reaches it only while attached.
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        match key.code {
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Fleet => Focus::Preview,
                    Focus::Preview => Focus::Fleet,
                };
            }
            other => {
                self.status = Some(format!("unbound key: {other:?}"));
            }
        }
    }

    fn on_tick(&mut self) {
        self.ticks += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn q_quits() {
        let mut app = App::new();
        assert!(!app.should_quit);
        app.on_key(press(KeyCode::Char('q')));
        assert!(app.should_quit);
    }

    #[test]
    fn ctrl_c_quits() {
        let mut app = App::new();
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit);
    }

    #[test]
    fn a_bare_c_does_not_quit() {
        // Guard against binding the unmodified key by accident.
        let mut app = App::new();
        app.on_key(press(KeyCode::Char('c')));
        assert!(!app.should_quit);
    }

    #[test]
    fn tab_cycles_focus() {
        let mut app = App::new();
        assert_eq!(app.focus(), Focus::Fleet);
        app.on_key(press(KeyCode::Tab));
        assert_eq!(app.focus(), Focus::Preview);
        app.on_key(press(KeyCode::Tab));
        assert_eq!(app.focus(), Focus::Fleet);
    }

    #[test]
    fn unbound_keys_report_rather_than_being_swallowed() {
        let mut app = App::new();
        app.on_key(press(KeyCode::Char('z')));
        assert!(app.status.is_some());
    }

    #[test]
    fn ticks_advance() {
        let mut app = App::new();
        app.on_tick();
        app.on_tick();
        assert_eq!(app.ticks(), 2);
    }
}
