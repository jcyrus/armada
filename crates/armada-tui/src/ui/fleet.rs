//! The fleet: every session, filed under what it means to you.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use super::layout::{inside, padded, scrolled_to};
use super::text::{clip, fit};
use super::{Hit, heading, mark, ruled, summary};
use crate::app::{App, Mode};
use crate::fleet::{Row, Selection, Standing};
use crate::palette::Command;
use crate::subagents;

/// What starts a session when clicked. It sits on the last row, below the list.
const NEW: &str = " + new session ";

fn new_at(area: Rect, app: &App) -> Option<Rect> {
    let key = app.keys().hint(&Command::New);
    let width = (NEW.width() + key.width() + 1) as u16;
    (area.width >= width + 2 && area.height >= 2).then(|| Rect {
        x: area.x + 1,
        y: area.bottom() - 1,
        width,
        height: 1,
    })
}

/// What takes finished sessions off the list when clicked, at the end of their
/// heading.
const CLEAR: &str = "clear ";

fn clear_width(app: &App) -> usize {
    CLEAR.width() + app.keys().hint(&Command::DismissEnded).width() + 1
}

/// One line of the list.
enum Entry<'a> {
    Heading(Standing, usize),
    Name(&'a Row<'a>),
    Summary(&'a Row<'a>),
    Gap,
}

/// Whether every row can have two lines.
fn is_roomy(rows: &[Row], height: usize) -> bool {
    let groups = rows.chunk_by(|a, b| a.filed == b.filed).count();
    rows.len() * 2 + groups * 2 <= height + 1
}

/// Columns for what a row is doing, beside where it is.
fn summary_room(width: usize, place: &str) -> usize {
    width.saturating_sub(5 + place.width())
}

/// Where a session is, unless that goes without saying.
fn place_of<'a>(row: &Row<'a>) -> &'a str {
    match row.place {
        "armada" => "",
        place => place,
    }
}

/// Whether the list says all there is to say of what this session is doing.
pub fn tells_all(area: Rect, app: &App, row: &Row) -> bool {
    let inner = inside(area);
    let room = summary_room(inner.width.into(), place_of(row));
    is_roomy(&app.fleet().rows(), inner.height.into()) && summary(row).width() <= room
}

/// Lay the rows out, on two lines each if they all fit that way.
fn entries<'a>(rows: &'a [Row<'a>], height: usize) -> Vec<Entry<'a>> {
    let roomy = is_roomy(rows, height);
    let mut entries = Vec::new();
    for group in rows.chunk_by(|a, b| a.filed == b.filed) {
        if roomy && !entries.is_empty() {
            entries.push(Entry::Gap);
        }
        entries.push(Entry::Heading(group[0].filed, group.len()));
        for row in group {
            entries.push(Entry::Name(row));
            if roomy {
                entries.push(Entry::Summary(row));
            }
        }
    }
    entries
}

/// The first entry shown, so that the selected one is.
fn top(entries: &[Entry], selected: Option<&Selection>, height: usize) -> usize {
    let at = entries
        .iter()
        .position(|e| matches!(e, Entry::Name(row) if Some(&row.key) == selected));
    scrolled_to(at.unwrap_or(0), entries.len(), height)
}

pub fn draw(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let fleet = app.fleet();
    let filtering = matches!(app.mode(), Mode::Filter);
    let lit = !app.is_typing();
    let mut name = heading(theme, "FLEET", lit);
    if filtering || !fleet.filter().is_empty() {
        name.push_span(Span::styled(format!("/{}", fleet.filter()), theme.strong()));
        name.push_span(Span::styled(
            if filtering { "▏" } else { " " },
            theme.accent(),
        ));
    }
    let block = ruled(theme, name, lit);
    if let Some(at) = new_at(area, app) {
        let key = app.keys().hint(&Command::New);
        let new = Line::from(vec![
            Span::styled(NEW, theme.strong()),
            Span::styled(format!("{key} "), theme.accent()),
        ]);
        frame.render_widget(new, at);
    }
    let inner = inside(area);
    frame.render_widget(block, area);

    let rows = fleet.rows();
    if rows.is_empty() {
        let message = if fleet.is_empty() {
            vec![
                Line::styled("No agents yet.", theme.text()),
                Line::default(),
                Line::from(vec![
                    Span::styled("Press ", theme.faint()),
                    Span::styled(app.keys().hint(&Command::New), theme.accent()),
                    Span::styled(" to start one. Any you start elsewhere", theme.faint()),
                    Span::styled(" appear here by themselves.", theme.faint()),
                ]),
            ]
        } else {
            vec![Line::styled("Nothing matches.", theme.faint())]
        };
        let message = Paragraph::new(message).wrap(Wrap { trim: true });
        return frame.render_widget(message, padded(area));
    }

    let height = usize::from(inner.height);
    let entries = entries(&rows, height);
    let top = top(&entries, fleet.selection(), height);
    let width = usize::from(inner.width);
    let lines: Vec<Line> = entries
        .iter()
        .skip(top)
        .take(height)
        .map(|entry| line(app, entry, width))
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn line<'a>(app: &App, entry: &Entry<'a>, width: usize) -> Line<'a> {
    let theme = app.theme();
    let selected = |row: &Row| app.fleet().selection() == Some(&row.key);
    match entry {
        Entry::Gap => Line::default(),
        Entry::Heading(standing, n) => {
            let (name, style) = match standing {
                Standing::NeedsYou => ("NEEDS YOU", theme.alert()),
                Standing::Working => ("WORKING", theme.text()),
                Standing::Idle => ("IDLE", theme.faint()),
                Standing::Ended => ("ENDED", theme.faint()),
            };
            let mut line = Line::from(vec![
                Span::styled(format!(" {name} "), style),
                Span::styled(n.to_string(), theme.faint()),
            ]);
            let clear = clear_width(app);
            if *standing == Standing::Ended && line.width() + clear < width {
                let key = app.keys().hint(&Command::DismissEnded);
                line.push_span(" ".repeat(width - line.width() - clear));
                line.push_span(Span::styled(CLEAR, theme.faint()));
                line.push_span(Span::styled(format!("{key} "), theme.accent()));
            }
            line
        }
        Entry::Name(row) => {
            let chosen = selected(row);
            let name = match row.standing {
                Standing::NeedsYou => theme.alert(),
                _ if chosen || row.fresh => theme.strong(),
                _ => theme.text(),
            };
            let agent = clip(row.agent, 8);
            let helping = match subagents::running(row.subagents, app.now()) {
                0 => String::new(),
                n => format!("⑂{n} "),
            };
            let room = width.saturating_sub(5 + helping.width() + agent.width());
            let line = Line::from(vec![
                Span::styled(if chosen { "▌" } else { " " }, theme.accent()),
                mark(app, row),
                Span::styled(format!(" {} ", fit(row.label, room)), name),
                Span::styled(helping, theme.text()),
                Span::styled(agent, theme.agent(row.agent)),
                Span::raw(" "),
            ]);
            // Lit for a moment when something about it changes.
            if chosen || row.fresh {
                line.style(theme.raised())
            } else {
                line
            }
        }
        Entry::Summary(row) => {
            let chosen = selected(row);
            let place = place_of(row);
            let room = summary_room(width, place);
            let line = Line::from(vec![
                Span::styled(if chosen { "▌  " } else { "   " }, theme.accent()),
                Span::styled(
                    format!("{} ", fit(&summary(row), room)),
                    if row.observed {
                        theme.text()
                    } else {
                        theme.faint()
                    },
                ),
                Span::styled(format!("{place} "), theme.faint()),
            ]);
            if chosen {
                line.style(theme.raised())
            } else {
                line
            }
        }
    }
}

pub fn hit(area: Rect, app: &App, place: Position) -> Option<Hit> {
    if new_at(area, app).is_some_and(|at| at.contains(place)) {
        return Some(Hit::New);
    }
    let inner = inside(area);
    if !inner.contains(place) {
        return None;
    }
    let rows = app.fleet().rows();
    let height = usize::from(inner.height);
    let entries = entries(&rows, height);
    let top = top(&entries, app.fleet().selection(), height);
    match entries.get(top + usize::from(place.y - inner.y))? {
        Entry::Name(row) | Entry::Summary(row) => Some(Hit::Session(row.key.clone())),
        Entry::Heading(Standing::Ended, _)
            if usize::from(inner.right() - place.x) <= clear_width(app) =>
        {
            Some(Hit::Ended)
        }
        _ => None,
    }
}
