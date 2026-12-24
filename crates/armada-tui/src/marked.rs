//! Text marked in a terminal with the mouse, to be copied.

use armada_pty::vt100::Screen;

use crate::fleet::Selection;

/// A row and a column of an agent's screen.
pub type Cell = (u16, u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// The button is down, which may yet be only a click.
    Pressed,
    Dragging,
    Copied,
}

/// Whose screen something is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Session(Selection),
    Shell,
}

pub struct Marked {
    pub source: Source,
    /// The screen as it was when the button went down. It is what is shown
    /// while dragging, so that output cannot move the text meanwhile.
    pub screen: Screen,
    pub stage: Stage,
    from: Cell,
    to: Cell,
}

impl Marked {
    pub fn new(source: Source, screen: Screen, at: Cell) -> Self {
        Self {
            source,
            screen,
            stage: Stage::Pressed,
            from: at,
            to: at,
        }
    }

    pub fn drag(&mut self, to: Cell) {
        if self.stage == Stage::Dragging || to != self.from {
            self.stage = Stage::Dragging;
            self.to = to;
        }
    }

    /// The first and last cell, both included.
    pub fn span(&self) -> (Cell, Cell) {
        let (from, mut to) = (self.from.min(self.to), self.from.max(self.to));
        let is = |(row, col): Cell, what: fn(&armada_pty::vt100::Cell) -> bool| {
            self.screen.cell(row, col).is_some_and(what)
        };
        // Either half of a wide character stands for all of it.
        let first = if is(from, |c| c.is_wide_continuation()) {
            (from.0, from.1.saturating_sub(1))
        } else {
            from
        };
        if is(to, |c| c.is_wide()) {
            to.1 += 1;
        }
        (first, to)
    }

    pub fn text(&self) -> String {
        self.read(&self.screen)
    }

    /// Whether `live` still has the same text in the same place.
    pub fn holds(&self, live: &Screen) -> bool {
        live.size() == self.screen.size() && self.read(live) == self.text()
    }

    fn read(&self, screen: &Screen) -> String {
        let ((top, left), (bottom, right)) = self.span();
        let text = screen.contents_between(top, left, bottom, right + 1);
        let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
        lines.join("\n").trim_end().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use armada_pty::{Geometry, SharedGrid};

    fn marked(output: &str, from: Cell, to: Cell) -> Marked {
        let grid = SharedGrid::with_scrollback(Geometry::new(10, 4), 0);
        grid.sink_bytes(output.as_bytes());
        let screen = grid.read(Screen::clone);
        let mut marked = Marked::new(Source::Shell, screen, from);
        marked.drag(to);
        marked
    }

    #[test]
    fn what_is_marked_is_what_is_read() {
        let lines = "one two\r\n  three\r\n\r\nfour";
        for (output, from, to, text) in [
            (lines, (0, 4), (0, 6), "two"),
            (lines, (0, 6), (0, 4), "two"),
            (lines, (0, 4), (0, 9), "two"),
            (lines, (0, 4), (1, 4), "two\n  thr"),
            (lines, (3, 1), (0, 0), "one two\n  three\n\nfo"),
            (lines, (2, 0), (2, 9), ""),
            // One line that the terminal broke is still one line.
            ("abcdefghijklm", (0, 8), (1, 1), "ijkl"),
            ("a你b", (0, 0), (0, 1), "a你"),
            ("a你b", (0, 2), (0, 3), "你b"),
            ("a你b", (0, 3), (0, 2), "你b"),
        ] {
            let seen = marked(output, from, to).text();
            assert_eq!(seen, text, "{output:?} {from:?} {to:?}");
        }
    }

    #[test]
    fn it_holds_only_while_the_text_is_there() {
        let m = marked("one\r\ntwo", (0, 0), (0, 2));
        let live = |output: &str, cols| {
            let grid = SharedGrid::with_scrollback(Geometry::new(cols, 4), 0);
            grid.sink_bytes(output.as_bytes());
            grid.read(Screen::clone)
        };
        assert!(m.holds(&live("one\r\nelse", 10)));
        assert!(!m.holds(&live("two\r\none", 10)));
        assert!(!m.holds(&live("one\r\ntwo", 2)));
    }

    #[test]
    fn a_hand_that_does_not_move_has_only_clicked() {
        let mut m = marked("one", (0, 1), (0, 1));
        assert_eq!(m.stage, Stage::Pressed);
        m.drag((0, 2));
        m.drag((0, 1));
        assert_eq!((m.stage, m.text().as_str()), (Stage::Dragging, "n"));
    }
}
