//! Draws an agent's terminal into a pane, in its own colours.

use armada_pty::vt100;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};

use crate::marked::Cell;

/// Draw as much of `screen` as fits, and return where its cursor landed.
///
/// A screen Armada sized fits exactly. One belonging to someone else's tmux may
/// not, and then the bottom is shown, because that is where agents write.
pub fn draw(screen: &vt100::Screen, area: Rect, buf: &mut Buffer) -> Option<Position> {
    let (rows, cols) = screen.size();
    let top = first_row(screen, area.height);

    for y in 0..area.height.min(rows) {
        for x in 0..area.width.min(cols) {
            let Some(cell) = screen.cell(top + y, x) else {
                continue;
            };
            // The second half of a wide character is drawn by the first.
            if cell.is_wide_continuation() {
                continue;
            }
            let target = &mut buf[(area.x + x, area.y + y)];
            // Half a wide character at the edge would spill over the border.
            let spills = cell.is_wide() && x + 1 >= area.width;
            target.set_symbol(if cell.has_contents() && !spills {
                cell.contents()
            } else {
                " "
            });
            target.set_style(style(cell));
        }
    }

    let (row, col) = cursor(screen)?;
    let y = row.checked_sub(top)?;
    (y < area.height && col < area.width).then(|| Position::new(area.x + col, area.y + y))
}

/// Show the cells from the first to the last as marked.
pub fn mark(
    screen: &vt100::Screen,
    area: Rect,
    buf: &mut Buffer,
    ((first, left), (last, right)): (Cell, Cell),
) {
    let (rows, cols) = screen.size();
    let top = first_row(screen, area.height);
    for y in 0..area.height.min(rows) {
        let row = top + y;
        for x in 0..area.width.min(cols) {
            if (row, x) >= (first, left) && (row, x) <= (last, right) {
                // What is reversed already stands out by being so no longer.
                buf[(area.x + x, area.y + y)]
                    .modifier
                    .toggle(Modifier::REVERSED);
            }
        }
    }
}

/// The cell of `screen` drawn at `place`, or the nearest one that is drawn.
pub fn cell_at(screen: &vt100::Screen, area: Rect, place: Position) -> Cell {
    let (rows, cols) = screen.size();
    let nearest =
        |at: u16, start: u16, shown: u16| at.saturating_sub(start).min(shown.saturating_sub(1));
    let y = nearest(place.y, area.y, area.height.min(rows));
    let x = nearest(place.x, area.x, area.width.min(cols));
    (first_row(screen, area.height) + y, x)
}

fn cursor(screen: &vt100::Screen) -> Option<Cell> {
    (!screen.hide_cursor()).then(|| screen.cursor_position())
}

/// The first row of `screen` drawn in a space this high.
fn first_row(screen: &vt100::Screen, height: u16) -> u16 {
    let bottom = screen.size().0.saturating_sub(height);
    cursor(screen).map_or(bottom, |(row, _)| bottom.min(row))
}

fn style(cell: &vt100::Cell) -> Style {
    let mut style = Style::new()
        .fg(colour(cell.fgcolor()))
        .bg(colour(cell.bgcolor()));
    for (on, modifier) in [
        (cell.bold(), Modifier::BOLD),
        (cell.dim(), Modifier::DIM),
        (cell.italic(), Modifier::ITALIC),
        (cell.underline(), Modifier::UNDERLINED),
        (cell.inverse(), Modifier::REVERSED),
    ] {
        if on {
            style = style.add_modifier(modifier);
        }
    }
    style
}

fn colour(colour: vt100::Color) -> Color {
    match colour {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(i) => Color::Indexed(i),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use armada_pty::{Geometry, SharedGrid};

    fn render(grid: (u16, u16), bytes: &str, area: (u16, u16)) -> (Buffer, Option<Position>) {
        let g = SharedGrid::with_scrollback(Geometry::new(grid.0, grid.1), 0);
        g.sink_bytes(bytes.as_bytes());
        let area = Rect::new(0, 0, area.0, area.1);
        let mut buf = Buffer::empty(area);
        let cursor = g.read(|screen| draw(screen, area, &mut buf));
        (buf, cursor)
    }

    #[test]
    fn colours_and_attributes_come_through() {
        let (buf, cursor) = render((10, 2), "\x1b[1;38;2;1;2;3;44mA\x1b[0;7mB", (10, 2));
        assert_eq!(buf[(0, 0)].symbol(), "A");
        assert_eq!(buf[(0, 0)].fg, Color::Rgb(1, 2, 3));
        assert_eq!(buf[(0, 0)].bg, Color::Indexed(4));
        assert!(buf[(0, 0)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(1, 0)].modifier, Modifier::REVERSED);
        assert_eq!(cursor, Some(Position::new(2, 0)));
    }

    #[test]
    fn a_wide_character_never_spills_over_the_edge() {
        let (buf, _) = render((10, 2), "a你b", (3, 2));
        assert_eq!(buf[(1, 0)].symbol(), "你");
        let (buf, _) = render((10, 2), "a你b", (2, 2));
        assert_eq!(buf[(1, 0)].symbol(), " ");
    }

    #[test]
    fn a_screen_taller_than_the_pane_shows_its_end_but_keeps_the_cursor() {
        let lines = "1\r\n2\r\n3\r\n4";
        let (buf, cursor) = render((5, 4), lines, (5, 2));
        assert_eq!((buf[(0, 0)].symbol(), buf[(0, 1)].symbol()), ("3", "4"));
        assert_eq!(cursor, Some(Position::new(1, 1)));

        let (buf, cursor) = render((5, 4), &format!("{lines}\x1b[1;1H"), (5, 2));
        assert_eq!(buf[(0, 0)].symbol(), "1");
        assert_eq!(cursor, Some(Position::new(0, 0)));
    }

    #[test]
    fn a_place_leads_to_the_cell_drawn_there() {
        let g = SharedGrid::with_scrollback(Geometry::new(5, 4), 0);
        g.sink_bytes(b"1\r\n2\r\n3\r\n\x1b[7m4");
        // Only the last two rows have a place, one in from the corner.
        let area = Rect::new(1, 1, 5, 2);
        g.read(|screen| {
            for (x, y, cell) in [
                (1, 1, (2, 0)),
                (3, 2, (3, 2)),
                (0, 0, (2, 0)),
                (9, 9, (3, 4)),
            ] {
                assert_eq!(cell_at(screen, area, Position::new(x, y)), cell);
            }
            let mut buf = Buffer::empty(Rect::new(0, 0, 7, 4));
            draw(screen, area, &mut buf);
            mark(screen, area, &mut buf, ((2, 3), (3, 0)));
            let lit = |x, y| buf[(x, y)].modifier.contains(Modifier::REVERSED);
            assert_eq!([lit(3, 1), lit(4, 1), lit(5, 1)], [false, true, true]);
            assert_eq!([lit(1, 2), lit(2, 2)], [false, false]);
        });
    }

    #[test]
    fn a_hidden_cursor_is_not_placed() {
        assert_eq!(render((5, 2), "x\x1b[?25l", (5, 2)).1, None);
    }
}
