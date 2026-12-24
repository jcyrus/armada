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
        set_mouse(true)?;

        let terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
        Ok((Self, terminal))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore();
    }
}

/// Ask for clicks, drags and the wheel, or stop asking. While it is on, the
/// terminal's own selection takes Shift or Option, depending on the terminal.
///
/// Not crossterm's own command for it, which also asks to be told of every
/// movement, whether a button is held or not.
pub fn set_mouse(on: bool) -> io::Result<()> {
    let mut stdout = io::stdout();
    stdout.write_all(if on {
        b"\x1b[?1002h\x1b[?1006h"
    } else {
        b"\x1b[?1006l\x1b[?1002l"
    })?;
    stdout.flush()
}

/// Put the terminal back the way we found it. Safe to call more than once.
fn restore() {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = set_mouse(false);
    let _ = stdout.execute(DisableBracketedPaste);
    let _ = stdout.execute(LeaveAlternateScreen);
    let _ = stdout.execute(crossterm::cursor::Show);
    let _ = stdout.flush();
}
