use std::io::{self, Stdout, Write};

use crossterm::ExecutableCommand;
use crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

pub type Tui = Terminal<CrosstermBackend<Stdout>>;

/// Owns the terminal's raw mode and alternate screen, and guarantees they are
/// given back.
///
/// Three exits have to be covered, and only covering two is how people end up
/// with a shell that has no cursor and no echo:
///
/// - normal return — `Drop`
/// - an early `?` — also `Drop`
/// - a panic — the hook, because unwinding past `Drop` still runs it, but a
///   panic inside `draw` leaves the screen mid-render and the backtrace itself
///   is unreadable in raw mode
///
/// Restoration is idempotent so all three can fire without harm.
pub struct TerminalGuard;

impl TerminalGuard {
    pub fn enter() -> io::Result<(Self, Tui)> {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore();
            previous(info);
        }));

        enable_raw_mode()?;
        let mut stdout = io::stdout();
        stdout.execute(EnterAlternateScreen)?;
        stdout.execute(crossterm::cursor::Hide)?;
        // Pastes arrive marked, so a pasted newline is not taken for Enter.
        stdout.execute(EnableBracketedPaste)?;

        let terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
        Ok((Self, terminal))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore();
    }
}

/// Put the terminal back the way we found it. Safe to call more than once.
fn restore() {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = stdout.execute(DisableBracketedPaste);
    let _ = stdout.execute(LeaveAlternateScreen);
    let _ = stdout.execute(crossterm::cursor::Show);
    let _ = stdout.flush();
}
