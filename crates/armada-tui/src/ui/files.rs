//! What has changed in a project, one file at a time.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::details::{branch, file_line, nothing};
use super::layout::{inside, padded, scrolled_to};
use super::text::clip_path;
use super::{Hit, heading, pane, ruled};
use crate::app::{App, Files};

/// The list, when there is room for it, and the diff.
fn split(area: Rect) -> (Option<Rect>, Rect) {
    if area.width < 90 {
        return (None, area);
    }
    let list = (area.width / 3).min(60);
    let [list, diff] =
        Layout::horizontal([Constraint::Length(list), Constraint::Min(0)]).areas(area);
    (Some(list), diff)
}

/// How many lines of the diff are on screen.
pub fn page(area: Rect) -> usize {
    inside(split(area).1).height.into()
}

pub fn draw(frame: &mut Frame, area: Rect, app: &App, files: &Files) {
    let theme = app.theme();
    let (list, diff) = split(area);
    let changes = app.changes();
    let chosen = changes.and_then(|c| c.files.get(files.selected));

    if let (Some(list), Some(changes)) = (list, changes) {
        let mut branch = branch(theme, changes, 20);
        branch.push_span(Span::styled("─", theme.accent()));
        let block =
            ruled(theme, heading(theme, "CHANGED FILES", true), true).title(branch.right_aligned());
        frame.render_widget(block, list);
        let inner = inside(list);
        let height = usize::from(inner.height);
        let top = scrolled_to(files.selected, changes.files.len(), height);
        let lines: Vec<Line> = changes
            .files
            .iter()
            .enumerate()
            .skip(top)
            .take(height)
            .map(|(i, file)| {
                let bar = if i == files.selected { "▌" } else { " " };
                let room = usize::from(inner.width).saturating_sub(1);
                let mut line = file_line(app, changes, file, room);
                line.spans.insert(0, Span::styled(bar, theme.accent()));
                if i == files.selected {
                    line = line.style(theme.raised());
                }
                line
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
    }

    let name = match (chosen, changes) {
        (Some(file), Some(all)) => format!(
            " {}  {} of {} ",
            clip_path(&file.path, usize::from(diff.width / 2)),
            files.selected + 1,
            all.files.len()
        ),
        _ => " DIFF ".into(),
    };
    let block = pane(theme, Line::styled(name, theme.strong()), list.is_none());
    frame.render_widget(block, diff);
    let inner = padded(diff);

    let shown = files.diff.as_ref();
    let shown = shown.filter(|(path, _)| chosen.is_some_and(|c| c.path == *path));
    let lines = match (shown, changes) {
        (Some((_, lines)), _) => lines
            .iter()
            .skip(files.scroll)
            .take(inner.height.into())
            .map(|line| diff_line(app, line))
            .collect(),
        (None, Some(changes)) if changes.files.is_empty() => {
            vec![Line::styled(nothing(changes), theme.faint())]
        }
        _ => vec![Line::styled("Looking…", theme.faint())],
    };
    frame.render_widget(Paragraph::new(lines), inner);
}

fn diff_line<'a>(app: &App, line: &'a str) -> Line<'a> {
    let theme = app.theme();
    const PREAMBLE: [&str; 5] = ["diff ", "index ", "--- ", "+++ ", "new file"];
    let style = match line.chars().next() {
        _ if PREAMBLE.iter().any(|p| line.starts_with(p)) => theme.faint(),
        Some('+') => theme.good(),
        Some('-') => theme.bad(),
        Some('@') => theme.strong(),
        _ => theme.text(),
    };
    Line::styled(line, style)
}

pub fn hit(area: Rect, app: &App, files: &Files, place: Position) -> Option<Hit> {
    let (list, _) = split(area);
    let Some(list) = list.filter(|l| l.contains(place)) else {
        return Some(Hit::Diff);
    };
    let inner = inside(list);
    let row = usize::from(inner.contains(place).then(|| place.y - inner.y)?);
    let n = app.changes()?.files.len();
    let i = scrolled_to(files.selected, n, inner.height.into()) + row;
    (i < n).then_some(Hit::File(i))
}
