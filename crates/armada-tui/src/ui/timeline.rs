//! What has happened lately, across every agent.

use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::layout::{scrolled_to, strip_inside};
use super::text::{clip, fit};
use super::{Hit, ago, heading, ruled};
use crate::app::App;
use crate::timeline::{Entry, Kind};

/// What is listed, latest first, each with its place among all events. Beside
/// the fleet, which says who is working, that is no news.
fn listed(app: &App, whole: bool) -> Vec<(usize, &Entry)> {
    let all = app.timeline().latest().enumerate();
    all.filter(|(_, entry)| whole || entry.kind != Kind::Working)
        .collect()
}

/// The latest of it. With `selected`, the whole of it, to move around in.
pub fn draw(frame: &mut Frame, area: Rect, app: &App, selected: Option<usize>) {
    let theme = app.theme();
    let lit = selected.is_some();
    frame.render_widget(ruled(theme, heading(theme, "TIMELINE", lit), lit), area);
    let inner = strip_inside(area);
    let listed = listed(app, lit);
    if listed.is_empty() {
        let line = Line::styled(
            " When an agent asks, finishes, starts or stops, it is noted here.",
            theme.faint(),
        );
        return frame.render_widget(line, inner);
    }
    let height = usize::from(inner.height);
    let top = scrolled_to(selected.unwrap_or(0), listed.len(), height);
    let lines: Vec<Line> = listed
        .into_iter()
        .skip(top)
        .take(height)
        .map(|(i, entry)| line(app, entry, inner.width.into(), selected.map(|s| s == i)))
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

/// One event. `chosen` is `None` where none can be, and there is less room.
fn line<'a>(app: &App, entry: &'a Entry, width: usize, chosen: Option<bool>) -> Line<'a> {
    let theme = app.theme();
    let (mark, style) = match entry.kind {
        Kind::Asked => ("●", theme.alert()),
        Kind::Finished => ("✓", theme.good()),
        Kind::Working => ("▸", theme.faint()),
        Kind::Began => ("+", theme.text()),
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
    let time = match chosen {
        Some(_) => app.clock().time(entry.at),
        None => String::new(),
    };
    let chosen = chosen == Some(true);
    let room = width.saturating_sub(name + 20 + time.len());
    let line = Line::from(vec![
        Span::styled(if chosen { "▌" } else { " " }, theme.accent()),
        Span::styled(time, theme.text()),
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
    let inner = strip_inside(area);
    let row = usize::from(inner.contains(place).then(|| place.y - inner.y)?);
    let listed = listed(app, selected.is_some());
    let top = scrolled_to(selected.unwrap_or(0), listed.len(), inner.height.into());
    listed.get(top + row).map(|(i, _)| Hit::Event(*i))
}
