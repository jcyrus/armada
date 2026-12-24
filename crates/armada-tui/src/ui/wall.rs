//! Every terminal at once.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};

use super::layout::inside;
use super::{draw_screen, pane, title};
use crate::app::App;
use crate::fleet::{Selection, Standing};

/// The least that is worth looking at.
const TILE: (u16, u16) = (44, 10);

/// Divide `area` among `n` sessions, or as many as fit around the selected one:
/// which session each tile is for, and where it goes.
pub fn tiles(area: Rect, n: usize, selected: usize) -> Vec<(usize, Rect)> {
    if n == 0 || area.is_empty() {
        return Vec::new();
    }
    let most = |have: u16, need: u16| usize::from(have / need).max(1);
    let square = (1..).find(|c| c * c >= n).unwrap_or(1);
    let columns = square.min(most(area.width, TILE.0));
    let rows = n.div_ceil(columns).min(most(area.height, TILE.1));

    let page = columns * rows;
    let first = selected.min(n - 1) / page * page;
    let shown = page.min(n - first);
    let rows = shown.div_ceil(columns);
    // Shares of a length that add up to it exactly.
    let share = |length: u16, i: usize, of: usize| (usize::from(length) * i / of) as u16;
    (0..shown)
        .map(|i| {
            let (row, column) = (i / columns, i % columns);
            // The last row spreads out over what it would leave empty.
            let columns = columns.min(shown - row * columns);
            let (left, right) = (
                share(area.width, column, columns),
                share(area.width, column + 1, columns),
            );
            let (top, bottom) = (
                share(area.height, row, rows),
                share(area.height, row + 1, rows),
            );
            let tile = Rect::new(area.x + left, area.y + top, right - left, bottom - top);
            (first + i, tile)
        })
        .collect()
}

/// The sessions on the wall now, and where.
pub fn shown(app: &App, area: Rect) -> Vec<(Selection, Rect)> {
    let rows = app.fleet().rows();
    let selected = rows
        .iter()
        .position(|r| Some(&r.key) == app.fleet().selection());
    tiles(area, rows.len(), selected.unwrap_or(0))
        .into_iter()
        .map(|(i, tile)| (rows[i].key.clone(), tile))
        .collect()
}

/// How far to move through the sessions to go one row down.
pub fn row_length(app: &App, area: Rect) -> usize {
    let tiles = shown(app, area);
    let first = tiles.first().map(|(_, tile)| tile.y);
    let in_first = tiles.iter().filter(|(_, tile)| Some(tile.y) == first);
    in_first.count().max(1)
}

pub fn draw(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    for (key, tile) in shown(app, area) {
        let Some(row) = app.fleet().row(&key) else {
            continue;
        };
        let chosen = app.fleet().selection() == Some(&key);
        let mut block = pane(theme, title(app, &row, tile.width.into()), chosen);
        if row.standing == Standing::NeedsYou && !chosen {
            block = block.border_style(theme.alert());
        }
        frame.render_widget(block, tile);
        draw_screen(frame, inside(tile), app, Some(&row), false);
    }
}

pub fn hit(area: Rect, app: &App, place: Position) -> Option<Selection> {
    shown(app, area)
        .into_iter()
        .find(|(_, tile)| tile.contains(place))
        .map(|(key, _)| key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_cover_the_wall_without_overlapping() {
        let area = Rect::new(2, 1, 233, 46);
        for n in 1..=16 {
            let tiles = tiles(area, n, 0);
            assert_eq!(tiles.len(), n, "all of {n} fit here");
            let covered: u32 = tiles.iter().map(|(_, t)| t.area()).sum();
            assert_eq!(covered, area.area(), "{n}");
            for (i, (_, a)) in tiles.iter().enumerate() {
                assert_eq!(a.intersection(area), *a);
                for (_, b) in &tiles[i + 1..] {
                    assert!(a.intersection(*b).is_empty(), "{n}");
                }
            }
        }
    }

    #[test]
    fn the_selected_session_is_always_on_the_wall() {
        for area in [Rect::new(0, 0, 100, 25), Rect::new(0, 0, 10, 3)] {
            for selected in 0..9 {
                let tiles = tiles(area, 9, selected);
                assert!(tiles.iter().any(|(i, _)| *i == selected));
            }
        }
        assert!(tiles(Rect::new(0, 0, 0, 0), 3, 0).is_empty());
        assert!(tiles(Rect::new(0, 0, 9, 9), 0, 0).is_empty());
    }
}
