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
const DETAILS_COLS: u16 = 42;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Areas {
    pub header: Rect,
    pub body: Rect,
    pub footer: Rect,
    pub fleet: Rect,
    /// `None` when a session is only ever shown on the whole screen.
    pub terminal: Option<Rect>,
    pub details: Option<Rect>,
    pub timeline: Option<Rect>,
}

pub fn areas(area: Rect) -> Areas {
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
        details: None,
        timeline: (timeline_rows > 0).then_some(timeline),
    };
    if area.width < TWO_PANES {
        return areas;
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

/// Columns and rows an agent's terminal has, beside the fleet or `zoomed`.
///
/// Armada sizes its own agents to this, so their screens are drawn one to one.
pub fn screen_size(cols: u16, rows: u16, zoomed: bool) -> (u16, u16) {
    let size = match areas(Rect::new(0, 0, cols, rows)).terminal {
        Some(pane) if !zoomed => {
            let inner = inside(pane);
            (inner.width, inner.height)
        }
        // All but the bar at the top.
        _ => (cols, rows.saturating_sub(1)),
    };
    (size.0.max(2), size.1.max(2))
}

/// Where the shell is drawn in the timeline's place, if there is room for that.
/// Otherwise it is only ever on the whole screen.
pub fn shell_strip(area: Rect) -> Option<Rect> {
    areas(area).timeline.filter(|_| area.width >= TWO_PANES)
}

/// Columns and rows the shell has, in the timeline's place or `zoomed`.
pub fn shell_size(cols: u16, rows: u16, zoomed: bool) -> (u16, u16) {
    let size = match shell_strip(Rect::new(0, 0, cols, rows)) {
        Some(strip) if !zoomed => {
            let inner = strip_inside(strip);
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
        areas(Rect::new(0, 0, cols, rows))
    }

    #[test]
    fn panes_appear_as_there_is_room_for_them() {
        let wide = at(233, 48);
        assert!(wide.details.is_some() && wide.timeline.is_some());
        let usual = at(114, 48);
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
                    let (c, r) = screen_size(cols, rows, zoomed);
                    assert!(c >= 2 && r >= 2, "{cols}x{rows} gave {c}x{r}");
                    let (c, r) = shell_size(cols, rows, zoomed);
                    assert!(c >= 2 && r >= 2, "{cols}x{rows} gave {c}x{r}");
                }
            }
        }
        assert_eq!(screen_size(114, 48, true), (114, 47));
        assert_eq!(screen_size(114, 48, false), (78, 37));
        assert_eq!(screen_size(80, 24, false), (80, 23));
        assert_eq!(shell_size(114, 48, false), (112, 6));
        assert_eq!(shell_size(114, 48, true), (114, 47));
        assert_eq!(shell_size(80, 48, false), (80, 47));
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
