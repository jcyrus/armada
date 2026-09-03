use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Wrap};

use crate::app::{App, Focus};

/// Dim, for anything the cockpit inferred rather than observed.
///
/// Armada must never present a guess in the same register as a fact. This style
/// is the visual half of that rule; the other half is the adapter declaring its
/// fidelity. Placeholder panes use it too, because "not built yet" is also not
/// something to state confidently.
const INFERRED: Style = Style::new().fg(Color::DarkGray);

pub fn draw(frame: &mut Frame, app: &App) {
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // header
            Constraint::Min(0),    // body
            Constraint::Length(1), // keybindings
        ])
        .split(frame.area());

    draw_header(frame, root[0], app);
    draw_body(frame, root[1], app);
    draw_footer(frame, root[2], app);
}

/// Braille spinner frames. Purely a liveness cue: a cockpit that has wedged
/// looks identical to an idle one without it.
const SPINNER: [&str; 8] = [
    "\u{280b}", "\u{2819}", "\u{2839}", "\u{2838}", "\u{283c}", "\u{2834}", "\u{2826}", "\u{2807}",
];

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let uptime = app.uptime().as_secs();
    // Advance every fourth tick so it reads as a pulse rather than a blur.
    let spin = SPINNER[(app.ticks() / 4) as usize % SPINNER.len()];
    let line = Line::from(vec![
        Span::styled(
            " ARMADA ",
            Style::new()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(spin, Style::new().fg(Color::Cyan)),
        Span::raw(" "),
        Span::styled("0 vessels", INFERRED),
        Span::styled("  ·  ", INFERRED),
        Span::styled("no agents running", INFERRED),
        Span::styled(format!("  ·  up {uptime}s"), INFERRED),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn draw_body(frame: &mut Frame, area: Rect, app: &App) {
    // Left column carries the fleet and its supporting detail; the right is one
    // tall pane for the selected vessel's live screen.
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(area);

    let left = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(40), // fleet
            Constraint::Percentage(30), // activity
            Constraint::Percentage(30), // artifacts
        ])
        .split(columns[0]);

    placeholder(
        frame,
        left[0],
        "FLEET",
        app.focus() == Focus::Fleet,
        &["No vessels yet.", "", "Press n to start one."],
    );
    placeholder(
        frame,
        left[1],
        "ACTIVITY",
        false,
        &[
            "Tools, skills, MCP servers and token spend",
            "appear here once a vessel is running.",
        ],
    );
    placeholder(
        frame,
        left[2],
        "ARTIFACTS",
        false,
        &["Files the selected agent has changed."],
    );
    placeholder(
        frame,
        columns[1],
        "PREVIEW",
        app.focus() == Focus::Preview,
        &["The selected vessel's live screen."],
    );
}

/// A bordered pane with dimmed body text.
///
/// Every pane is drawn from the start, empty, rather than appearing as it is
/// implemented. Seeing the whole shape makes it obvious what is missing and
/// keeps the layout honest about the space each part will need.
fn placeholder(frame: &mut Frame, area: Rect, title: &str, focused: bool, body: &[&str]) {
    let border = if focused {
        Style::new().fg(Color::Cyan)
    } else {
        Style::new().fg(Color::DarkGray)
    };
    let title_style = if focused {
        Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(Color::Gray).add_modifier(Modifier::BOLD)
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title(Span::styled(format!(" {title} "), title_style));

    let text: Vec<Line> = body
        .iter()
        .map(|l| Line::from(Span::styled(*l, INFERRED)))
        .collect();

    // Wrap rather than clip: panes are narrow at 80 columns and a truncated
    // word reads as a rendering bug.
    frame.render_widget(
        Paragraph::new(text).block(block).wrap(Wrap { trim: true }),
        area,
    );
}

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    if let Some(status) = &app.status {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" {status}"),
                Style::new().fg(Color::Yellow),
            ))),
            area,
        );
        return;
    }

    let mut spans = Vec::new();
    for (key, label) in [
        ("n", "new"),
        ("⏎", "attach"),
        ("k", "kill"),
        ("Tab", "focus"),
        ("q", "quit"),
    ] {
        spans.push(Span::styled(
            format!(" {key}"),
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(format!(" {label} "), INFERRED));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}
