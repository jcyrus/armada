//! What has happened lately, across every agent.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::layout::{inside, scrolled_to};
use super::text::{clip, fit};
use super::{Hit, ago, heading, pane};
use crate::app::App;
use crate::timeline::{Entry, Kind};

/// Latest first. With `selected`, the whole of it, to move around in.
pub fn draw(frame: &mut Frame, area: Rect, app: &App, selected: Option<usize>) {
    let theme = app.theme();
    let lit = selected.is_some();
    frame.render_widget(pane(theme, heading(theme, "TIMELINE", lit), lit), area);
    let inner = inside(area);
    let timeline = app.timeline();
    if timeline.len() == 0 {
        let line = Line::styled(
            " When an agent asks, finishes, starts or stops, it is noted here.",
            theme.faint(),
        );
        return frame.render_widget(line, inner);
    }
    let height = usize::from(inner.height);
    let top = scrolled_to(selected.unwrap_or(0), timeline.len(), height);
    let lines: Vec<Line> = timeline
        .latest()
        .enumerate()
        .skip(top)
        .take(height)
        .map(|(i, entry)| line(app, entry, inner.width.into(), selected == Some(i)))
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn line<'a>(app: &App, entry: &'a Entry, width: usize, chosen: bool) -> Line<'a> {
    let theme = app.theme();
    let (mark, style) = match entry.kind {
        Kind::Asked => ("●", theme.alert()),
        Kind::Finished => ("✓", theme.good()),
        Kind::Working => ("▸", theme.accent()),
        Kind::Began => ("+", theme.accent()),
        Kind::Interrupted => ("■", theme.faint()),
        Kind::Risky => ("⚠", theme.bad()),
        Kind::Ended => ("×", theme.faint()),
    };
    let text = match entry.kind {
        Kind::Asked | Kind::Risky => style,
        Kind::Working => theme.faint(),
        _ => theme.text(),
    };
    let name = (width / 5).clamp(10, 28);
    let room = width.saturating_sub(name + 25);
    let line = Line::from(vec![
        Span::styled(if chosen { "▌" } else { " " }, theme.accent()),
        Span::styled(app.clock().time(entry.at), theme.text()),
        Span::styled(format!(" {:>4} ", ago(app, entry.at)), theme.faint()),
        Span::styled(format!("{mark} "), style),
        Span::styled(format!("{} ", fit(&entry.label, name)), theme.strong()),
        Span::styled(
            format!("{} ", fit(&entry.agent, 7)),
            theme.agent(&entry.agent),
        ),
        Span::styled(clip(&entry.text, room), text),
    ]);
    if chosen {
        line.style(theme.raised())
    } else {
        line
    }
}

pub fn hit(area: Rect, app: &App, selected: Option<usize>, place: Position) -> Option<Hit> {
    let inner = inside(area);
    let row = usize::from(inner.contains(place).then(|| place.y - inner.y)?);
    let n = app.timeline().len();
    let top = scrolled_to(selected.unwrap_or(0), n, inner.height.into());
    (top + row < n).then_some(Hit::Event(top + row))
}
