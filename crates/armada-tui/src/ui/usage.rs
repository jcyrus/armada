//! How much of each subscription is used, beside the timeline.

use std::time::Duration;

use armada_adapter::short_duration;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::layout::strip_inside;
use super::pie::pie;
use super::text::{clip, fit};
use super::{heading, ruled};
use crate::app::App;
use crate::limits::Standing;

const PIE_COLS: u16 = 12;
/// A pie and what is said beside it.
const BLOCK_COLS: u16 = 31;

pub fn draw(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    frame.render_widget(ruled(theme, heading(theme, "USAGE", false), false), area);
    let inner = strip_inside(area);
    if app.limits().agents().is_empty() {
        let line = Line::styled(" No subscription found.", theme.faint());
        return frame.render_widget(line, inner);
    }
    // All of them have a pie, or none does.
    if inner.width >= BLOCK_COLS * 3 {
        for (i, (agent, why)) in (0u16..).zip(app.limits().agents()) {
            let block = Rect {
                x: inner.x + i * BLOCK_COLS,
                width: BLOCK_COLS,
                ..inner
            };
            draw_block(frame, block.intersection(inner), app, agent, why);
        }
    } else {
        let agents = app.limits().agents().iter();
        let lines: Vec<Line> = agents
            .map(|(agent, why)| line(app, agent, why, inner.width.into()))
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

/// A time to go, in days once that says enough.
fn brief(left: Duration) -> String {
    match left.as_secs() / 3600 {
        0..48 => short_duration(left),
        hours => format!("{}d", hours / 24),
    }
}

/// It warns when there is little left, as the details of a session do.
fn style(app: &App, agent: &str, limit: &Standing) -> Style {
    if limit.used_percent >= 90 {
        app.theme().bad()
    } else {
        app.theme().agent(agent)
    }
}

/// A pie of the limit nearest to being used up, and the first two in words.
fn draw_block(frame: &mut Frame, area: Rect, app: &App, agent: &str, why: &str) {
    let theme = app.theme();
    let limits = app.limits().of(agent, app.now());

    let slice = limits.first();
    let used = slice.map_or(theme.line(), |limit| style(app, agent, limit));
    let cells = pie(
        slice.map_or(0, |limit| limit.used_percent),
        PIE_COLS,
        area.height,
    );
    let drawn: Vec<Line> = cells
        .into_iter()
        .map(|row| {
            let span = |(dots, sliced): (char, bool)| {
                Span::styled(dots.to_string(), if sliced { used } else { theme.line() })
            };
            row.into_iter().map(span).collect()
        })
        .collect();
    frame.render_widget(Paragraph::new(drawn), area);

    let beside = Rect {
        x: area.x + PIE_COLS + 1,
        // And a column between this one and the next.
        width: area.width.saturating_sub(PIE_COLS + 2),
        ..area
    };
    let width = usize::from(beside.width);
    let mut lines = vec![Line::styled(agent.to_string(), theme.strong())];
    if limits.is_empty() {
        // Whole, as it may be a command.
        let words = Paragraph::new(why.to_string()).style(theme.faint());
        let below = Rect {
            y: beside.y + 1,
            height: beside.height.saturating_sub(1),
            ..beside
        };
        frame.render_widget(words.wrap(ratatui::widgets::Wrap { trim: true }), below);
    }
    for limit in limits.iter().take(2) {
        let percent = format!("{}%", limit.used_percent);
        lines.push(Line::from(vec![
            Span::styled(
                fit(limit.name, width.saturating_sub(percent.len())),
                theme.text(),
            ),
            Span::styled(percent, style(app, agent, limit)),
        ]));
        let left = limit.left.map(|left| format!("resets in {}", brief(left)));
        lines.push(Line::styled(left.unwrap_or_default(), theme.faint()));
    }
    frame.render_widget(Paragraph::new(lines), beside);
}

/// The same without a pie, with as many limits as there is room for.
fn line<'a>(app: &'a App, agent: &'a str, why: &'a str, width: usize) -> Line<'a> {
    let theme = app.theme();
    let mut line = Line::from(Span::styled(
        format!(" {}", fit(agent, 7)),
        theme.agent(agent),
    ));
    let limits = app.limits().of(agent, app.now());
    if limits.is_empty() {
        let why = clip(why, width.saturating_sub(line.width()));
        line.push_span(Span::styled(why, theme.faint()));
    }
    for limit in limits.iter().take(2) {
        let left = limit.left.map(|left| format!(" {}", brief(left)));
        let said = [
            Span::styled(format!("{} ", limit.name), theme.text()),
            Span::styled(format!("{}%", limit.used_percent), style(app, agent, limit)),
            Span::styled(left.unwrap_or_default(), theme.faint()),
            Span::raw("  "),
        ];
        if line.width() + said.iter().map(Span::width).sum::<usize>() > width + 2 {
            break;
        }
        line.extend(said);
    }
    line
}
