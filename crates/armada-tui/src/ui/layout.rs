//! Where everything goes, for a terminal of any size.
//!
//! Worked out from the size alone, so that drawing, sizing agents' terminals
//! and finding what was clicked all agree.

use ratatui::layout::{Constraint, Layout, Rect};

/// Below this there is room for one thing at a time.
const TWO_PANES: u16 = 90;
/// From this there is room for the details as well.
const THREE_PANES: u16 = 180;
/// From this names need not be cut short.
const ROOMY: u16 = 220;
/// From this many rows the timeline is always on screen.
const TIMELINE_FROM: u16 = 36;

const TIMELINE_ROWS: u16 = 7;
/// What the use of subscriptions takes of the timeline, with pies and without.
const PIES_COLS: u16 = 96;
const USAGE_COLS: u16 = 44;
/// From this many rows an agent's pane can spare some for the shell.
const SHARED_FROM: u16 = 20;
/// The fewest rows the shell is given, with its border.
const SHELL_ROWS: u16 = 8;
const DETAILS_COLS: u16 = 42;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Areas {
    pub header: Rect,
    pub body: Rect,
    pub footer: Rect,
    pub fleet: Rect,
    /// `None` when a session is only ever shown on the whole screen.
    pub terminal: Option<Rect>,
    /// The shell, below the agent, while it is wanted there and has the room.
    pub shell: Option<Rect>,
    pub details: Option<Rect>,
    pub timeline: Option<Rect>,
    /// How much of each subscription is used, beside the timeline.
    pub usage: Option<Rect>,
}

/// With `shell`, the selected agent shares its place with the shell.
pub fn areas(area: Rect, shell: bool) -> Areas {
    let timeline_rows = if area.height >= TIMELINE_FROM {
        TIMELINE_ROWS
    } else {
        0
    };
    let [header, body, timeline, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(timeline_rows),
        Constraint::Length(1),
    ])
    .areas(area);

    let mut areas = Areas {
        header,
        body,
        footer,
        fleet: body,
        terminal: None,
        shell: None,
        details: None,
        timeline: (timeline_rows > 0).then_some(timeline),
        usage: None,
    };
    if area.width < TWO_PANES {
        return areas;
    }
    if timeline_rows > 0 {
        let cols = match area.width {
            THREE_PANES.. => PIES_COLS,
            _ => USAGE_COLS,
        };
        let [left, right] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(cols)]).areas(timeline);
        areas.timeline = Some(left);
        areas.usage = Some(right);
    }
    let fleet_cols = match area.width {
        ROOMY.. => 48,
        THREE_PANES.. => 38,
        _ => 34,
    };
    let details_cols = if area.width >= THREE_PANES {
        DETAILS_COLS
    } else {
        0
    };
    let [fleet, terminal, details] = Layout::horizontal([
        Constraint::Length(fleet_cols),
        Constraint::Min(0),
        Constraint::Length(details_cols),
    ])
    .areas(body);
    areas.fleet = fleet;
    areas.terminal = Some(terminal);
    if shell && terminal.height >= SHARED_FROM {
        let rows = (terminal.height / 3).max(SHELL_ROWS);
        let [agent, below] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(rows)]).areas(terminal);
        areas.terminal = Some(agent);
        areas.shell = Some(below);
    }
    areas.details = (details_cols > 0).then_some(details);
    areas
}

/// The space inside a pane's border.
pub fn inside(pane: Rect) -> Rect {
    pane.inner(ratatui::layout::Margin::new(1, 1))
}

/// The space under a rule: what [`inside`] gives, and the row below, as there is
/// no border there.
pub fn strip_inside(strip: Rect) -> Rect {
    let inner = inside(strip);
    Rect {
        height: strip.height.saturating_sub(1),
        ..inner
    }
}

/// The same, a column in from either side, for words rather than a screen.
pub fn padded(pane: Rect) -> Rect {
    pane.inner(ratatui::layout::Margin::new(2, 1))
}

/// Columns and rows an agent's terminal has, beside the fleet or `zoomed`, and
/// with the `shell` below it or not.
///
/// Armada sizes its own agents to this, so their screens are drawn one to one.
pub fn screen_size(cols: u16, rows: u16, zoomed: bool, shell: bool) -> (u16, u16) {
    let size = match areas(Rect::new(0, 0, cols, rows), shell).terminal {
        Some(pane) if !zoomed => {
            let inner = inside(pane);
            (inner.width, inner.height)
        }
        // All but the bar at the top.
        _ => (cols, rows.saturating_sub(1)),
    };
    (size.0.max(2), size.1.max(2))
}

/// Where the shell is drawn below the agent, if there is room for that.
/// Otherwise it is only ever on the whole screen.
pub fn shell_pane(area: Rect) -> Option<Rect> {
    areas(area, true).shell
}

/// Columns and rows the shell has, below the agent or `zoomed`.
pub fn shell_size(cols: u16, rows: u16, zoomed: bool) -> (u16, u16) {
    let size = match shell_pane(Rect::new(0, 0, cols, rows)) {
        Some(pane) if !zoomed => {
            let inner = inside(pane);
            (inner.width, inner.height)
        }
        _ => (cols, rows.saturating_sub(1)),
    };
    (size.0.max(2), size.1.max(2))
}

/// A rectangle in the middle of `area`, or a little above it.
pub fn centred(area: Rect, width: u16, height: u16) -> Rect {
    let (width, height) = (width.min(area.width), height.min(area.height));
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 3,
        width,
        height,
    }
}

/// The part of `n` rows that shows `selected` in `height` rows: its first row.
pub fn scrolled_to(selected: usize, n: usize, height: usize) -> usize {
    selected
        .saturating_sub(height / 2)
        .min(n.saturating_sub(height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(cols: u16, rows: u16) -> Areas {
        areas(Rect::new(0, 0, cols, rows), false)
    }

    #[test]
    fn panes_appear_as_there_is_room_for_them() {
        let wide = at(233, 48);
        assert!(wide.details.is_some() && wide.timeline.is_some());
        assert_eq!(wide.usage.unwrap().width, PIES_COLS);
        let usual = at(114, 48);
        assert_eq!(usual.usage.unwrap().width, USAGE_COLS);
        assert!(at(89, 48).usage.is_none() && at(89, 48).timeline.is_some());
        assert!(at(233, 35).usage.is_none());
        assert!(usual.details.is_none() && usual.terminal.is_some());
        let small = at(80, 24);
        assert!(small.terminal.is_none() && small.timeline.is_none());
        assert_eq!(small.fleet, small.body);
    }

    #[test]
    fn a_terminal_is_never_too_small_to_exist() {
        // vt100 panics below 2x2.
        for cols in [0, 1, 4, 89, 90, 180, 400] {
            for rows in [0, 1, 3, 35, 36, 200] {
                for zoomed in [false, true] {
                    for shell in [false, true] {
                        let (c, r) = screen_size(cols, rows, zoomed, shell);
                        assert!(c >= 2 && r >= 2, "{cols}x{rows} gave {c}x{r}");
                    }
                    let (c, r) = shell_size(cols, rows, zoomed);
                    assert!(c >= 2 && r >= 2, "{cols}x{rows} gave {c}x{r}");
                }
            }
        }
        assert_eq!(screen_size(114, 48, true, true), (114, 47));
        assert_eq!(screen_size(114, 48, false, false), (78, 37));
        assert_eq!(screen_size(114, 48, false, true), (78, 24));
        assert_eq!(screen_size(80, 24, false, true), (80, 23));
        assert_eq!(shell_size(114, 48, false), (78, 11));
        assert_eq!(shell_size(114, 48, true), (114, 47));
        assert_eq!(shell_size(80, 48, false), (80, 47));
    }

    #[test]
    fn the_shell_only_takes_from_the_agent() {
        for (cols, rows) in [(90, 22), (114, 48), (233, 48), (400, 200)] {
            let (without, with) = (at(cols, rows), areas(Rect::new(0, 0, cols, rows), true));
            let (agent, shell) = (with.terminal.unwrap(), with.shell.unwrap());
            assert_eq!(agent.union(shell), without.terminal.unwrap());
            assert!(!agent.intersects(shell) && agent.height > shell.height);
            let rest = Areas {
                terminal: without.terminal,
                shell: None,
                ..with
            };
            assert_eq!(rest, without);
        }
        assert!(shell_pane(Rect::new(0, 0, 90, 21)).is_none());
        assert!(shell_pane(Rect::new(0, 0, 89, 48)).is_none());
    }

    #[test]
    fn centring_stays_inside_the_area() {
        let area = Rect::new(3, 2, 20, 6);
        for (w, h) in [(10, 4), (100, 100), (0, 0)] {
            assert_eq!(centred(area, w, h).intersection(area), centred(area, w, h));
        }
    }

    #[test]
    fn the_selection_stays_in_view() {
        for selected in 0..30 {
            let top = scrolled_to(selected, 30, 7);
            assert!((top..top + 7).contains(&selected) && top <= 23);
        }
        assert_eq!(scrolled_to(2, 3, 10), 0);
    }
}
