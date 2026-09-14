use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};

use crate::app::{App, Mode, short_id};
use crate::fleet::short_duration as dur;
use crate::fleet::{FleetItem, Session, SessionState, short_duration};
use crate::spawn::{Field, SpawnPrompt};

/// Dim, for anything the cockpit inferred rather than observed.
///
/// Armada must never present a guess in the same register as a fact. This is
/// the visual half of that rule; the other half is the adapter declaring its
/// fidelity. Without hooks every state except "exited" is inferred from PTY
/// quiescence, and every one of them renders in this style.
const INFERRED: Style = Style::new().fg(Color::DarkGray);
const OBSERVED: Style = Style::new().fg(Color::Gray);
const ACCENT: Color = Color::Cyan;

const LEFT_COLUMN_PERCENT: u16 = 45;
const FLEET_PERCENT: u16 = 40;
const ACTIVITY_PERCENT: u16 = 30;
const ARTIFACTS_PERCENT: u16 = 30;

/// Inner dimensions of the preview pane for a terminal of this size.
///
/// Shared with `App`, which sizes vessels to it: a vessel renders 1:1 in the
/// preview rather than cropped, so the two must agree exactly.
pub fn preview_area(cols: u16, rows: u16) -> (u16, u16) {
    let body_rows = rows.saturating_sub(2); // header + footer
    let right_cols = cols.saturating_sub(cols * LEFT_COLUMN_PERCENT / 100);
    // Both axes lose two cells to the pane border.
    (
        right_cols.saturating_sub(2).max(2),
        body_rows.saturating_sub(2).max(2),
    )
}

pub fn draw(frame: &mut Frame, app: &App) {
    // The gate bar is two rows and only exists while something is blocked, so
    // it cannot be missed and costs nothing when there is nothing to decide.
    let gate_rows = if app.gates().is_empty() { 0 } else { 2 };
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(gate_rows),
            Constraint::Length(1),
        ])
        .split(frame.area());

    draw_header(frame, root[0], app);
    draw_body(frame, root[1], app);
    if gate_rows > 0 {
        draw_gate_bar(frame, root[2], app);
    }
    draw_footer(frame, root[3], app);

    match app.mode() {
        Mode::Spawn(prompt) => draw_spawn_modal(frame, frame.area(), prompt),
        Mode::Steer(buffer) => draw_steer_modal(frame, frame.area(), buffer),
        _ => {}
    }
}

/// The blocked command, why it stopped, and how long you have to decide.
fn draw_gate_bar(frame: &mut Frame, area: Rect, app: &App) {
    let Some(gate) = app.gates().current() else {
        return;
    };
    let danger = Style::new().fg(Color::Black).bg(Color::Yellow);

    let extra = app.gates().len().saturating_sub(1);
    let queued = if extra > 0 {
        format!("  (+{extra} more)")
    } else {
        String::new()
    };

    let first = Line::from(vec![
        Span::styled(" GATE ", danger.add_modifier(Modifier::BOLD)),
        Span::raw(" "),
        Span::styled(
            gate.label.clone(),
            Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" wants to run  ", INFERRED),
        Span::styled(
            truncate(&gate.summary, area.width.saturating_sub(34) as usize),
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ),
        Span::styled(queued, INFERRED),
    ]);

    let second = Line::from(vec![
        Span::styled("       ", INFERRED),
        Span::styled(gate.risk.reason, INFERRED),
        Span::styled("  ·  ", INFERRED),
        Span::styled(
            format!("{} left", dur(gate.remaining())),
            Style::new().fg(Color::Yellow),
        ),
        Span::styled("  ·  ", INFERRED),
        Span::styled("a", key_style()),
        Span::styled(" approve  ", INFERRED),
        Span::styled("A", key_style()),
        Span::styled(" always  ", INFERRED),
        Span::styled("r", key_style()),
        Span::styled(" reject  ", INFERRED),
        Span::styled("s", key_style()),
        Span::styled(" steer", INFERRED),
    ]);

    frame.render_widget(Paragraph::new(vec![first, second]), area);
}

fn key_style() -> Style {
    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
}

/// Where you type what the agent should do instead.
fn draw_steer_modal(frame: &mut Frame, area: Rect, buffer: &str) {
    let modal = centred(area, 70, 30);
    frame.render_widget(Clear, modal);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(Color::Yellow))
        .title(Span::styled(
            " STEER ",
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(modal);
    frame.render_widget(block, modal);

    let lines = vec![
        Line::from(Span::styled(
            "The command is denied. What should it do instead?",
            INFERRED,
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("> ", Style::new().fg(Color::Yellow)),
            Span::styled(
                buffer.to_string(),
                Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
            ),
            Span::styled("▏", Style::new().fg(ACCENT)),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "This text is sent to the agent verbatim.  ⏎ send · Esc cancel",
            INFERRED,
        )),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let fleet = app.fleet();
    let total = fleet.len();

    let mut spans = vec![
        Span::styled(
            " ARMADA ",
            Style::new()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
    ];

    let discovered = fleet.items().len() - total;

    if total == 0 && discovered == 0 {
        spans.push(Span::styled("no agents", INFERRED));
    } else if total == 0 {
        spans.push(Span::styled(format!("{discovered} discovered"), OBSERVED));
    } else {
        spans.push(Span::styled(
            format!("{total} vessel{}", if total == 1 { "" } else { "s" }),
            OBSERVED,
        ));
        spans.push(Span::styled("  ·  ", INFERRED));
        spans.push(Span::styled(
            format!("{} running", fleet.running()),
            Style::new().fg(Color::Green),
        ));
        if discovered > 0 {
            spans.push(Span::styled("  ·  ", INFERRED));
            spans.push(Span::styled(format!("{discovered} discovered"), OBSERVED));
        }
    }

    if !app.owns_hooks() {
        // Another cockpit holds the socket a global hook install reports to,
        // so this one is blind to every session it did not spawn. Silence here
        // is what made a forgotten window on another tty so hard to find.
        spans.push(Span::styled("  ·  ", INFERRED));
        spans.push(Span::styled(
            "another cockpit owns hooks",
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
    }

    {
        // The number that matters when you are supervising rather than
        // watching: how many are actually waiting on you.
        let waiting = fleet.needing_attention();
        if waiting > 0 {
            spans.push(Span::styled("  ·  ", INFERRED));
            spans.push(Span::styled(
                format!("{waiting} need you"),
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ));
        }
    }

    // If you have silenced a class of gate, say so. A safety feature that has
    // been quietly turned off is worse than one that was never there.
    let always = app.gates().always_rules();
    if always > 0 {
        spans.push(Span::styled("  ·  ", INFERRED));
        spans.push(Span::styled(
            format!(
                "{always} rule{} auto-approved",
                if always == 1 { "" } else { "s" }
            ),
            Style::new().fg(Color::Magenta),
        ));
    }

    spans.push(Span::styled(
        format!("  ·  up {}", short_duration(app.uptime())),
        INFERRED,
    ));

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_body(frame: &mut Frame, area: Rect, app: &App) {
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(LEFT_COLUMN_PERCENT),
            Constraint::Percentage(100 - LEFT_COLUMN_PERCENT),
        ])
        .split(area);

    let left = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(FLEET_PERCENT),
            Constraint::Percentage(ACTIVITY_PERCENT),
            Constraint::Percentage(ARTIFACTS_PERCENT),
        ])
        .split(columns[0]);

    draw_fleet(frame, left[0], app);
    draw_activity(frame, left[1], app);
    draw_artifacts(frame, left[2], app);
    draw_preview(frame, columns[1], app);
}

fn pane(title: &str, focused: bool) -> Block<'static> {
    let style = if focused {
        Style::new().fg(ACCENT)
    } else {
        INFERRED
    };
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(style)
        .title(Span::styled(
            format!(" {title} "),
            Style::new()
                .fg(if focused { ACCENT } else { Color::Gray })
                .add_modifier(Modifier::BOLD),
        ))
}

/// Marker and colour for a session's state. The only observed one is exit.
fn state_style(state: &SessionState) -> (&'static str, Style) {
    match state {
        SessionState::Working => ("●", Style::new().fg(Color::Green)),
        SessionState::Starting => ("◌", Style::new().fg(Color::Yellow)),
        SessionState::Quiet(_) => ("○", INFERRED),
        SessionState::Running { .. } => ("▶", Style::new().fg(ACCENT)),
        SessionState::Waiting { .. } => (
            "!",
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ),
        SessionState::Attention { .. } => (
            "!",
            Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD),
        ),
        SessionState::Exited(r) if r.is_clean() => ("✓", OBSERVED),
        SessionState::Exited(_) => ("✕", Style::new().fg(Color::Red)),
    }
}

fn draw_fleet(frame: &mut Frame, area: Rect, app: &App) {
    let fleet = app.fleet();
    let block = pane("FLEET", true);

    if fleet.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled("No vessels yet.", INFERRED)),
                Line::from(""),
                Line::from(vec![
                    Span::styled("Press ", INFERRED),
                    Span::styled("n", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)),
                    Span::styled(" to start one.", INFERRED),
                ]),
            ])
            .block(block)
            .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let mut rows: Vec<Line> = Vec::new();
    let owned_count = fleet.ids().len();

    for (i, item) in fleet.items().into_iter().enumerate() {
        // A visual break before the sessions Armada does not control, so the
        // two are never mistaken for one another.
        if i == owned_count && !fleet.owned_is_empty() {
            rows.push(Line::from(Span::styled(
                "── elsewhere on this machine ──",
                INFERRED,
            )));
        }
        let selected = i == fleet.selected_index();
        rows.push(match item {
            FleetItem::Owned(session) => fleet_row(session, selected),
            FleetItem::External(session) => external_row(session, selected),
        });
    }

    frame.render_widget(Paragraph::new(rows).block(block), area);
}

fn fleet_row(session: &Session, selected: bool) -> Line<'static> {
    let state = session.state();
    let (marker, marker_style) = state_style(&state);

    let label_style = if selected {
        Style::new().fg(Color::White).add_modifier(Modifier::BOLD)
    } else {
        OBSERVED
    };

    Line::from(vec![
        Span::styled(if selected { "▸" } else { " " }, Style::new().fg(ACCENT)),
        Span::styled(format!("{marker} "), marker_style),
        Span::styled(
            format!("{:<15} ", truncate(&session.label, 15)),
            label_style,
        ),
        // The state is inferred, so it stays dim regardless of selection.
        Span::styled(
            format!("{:<12}", state.label()),
            if state.is_observed() {
                OBSERVED
            } else {
                INFERRED
            },
        ),
        Span::styled(short_duration(session.uptime()), INFERRED),
    ])
}

/// A session Armada did not start.
///
/// Rendered dim throughout, including when selected. These cannot be attached
/// to or killed — Armada does not own their terminal — and looking as
/// controllable as an owned vessel would invite exactly that mistake.
///
/// They *can* be gated, once `armada hooks install` has run: a gate travels
/// over the hook socket and needs no terminal at all.
fn external_row(session: &crate::fleet::Discovered, selected: bool) -> Line<'static> {
    let (marker, marker_style) = if session.needs_you() {
        (
            "!",
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        )
    } else {
        ("\u{25c7}", INFERRED)
    };

    Line::from(vec![
        Span::styled(
            if selected { "\u{25b8}" } else { " " },
            Style::new().fg(ACCENT),
        ),
        Span::styled(format!("{marker} "), marker_style),
        // The agent is named on every row: Claude and agy expose different
        // things, and a row that hid which was which would invite the wrong
        // expectations about what the cockpit can do with it.
        Span::styled(
            format!("{:<7}", session.agent),
            Style::new().fg(Color::Blue),
        ),
        Span::styled(
            format!("{:<15} ", truncate(&session.label, 15)),
            if selected { OBSERVED } else { INFERRED },
        ),
        Span::styled(session.detail(), INFERRED),
        Span::styled(if session.tmux.is_some() { "  tmux" } else { "" }, INFERRED),
    ])
}

fn draw_activity(frame: &mut Frame, area: Rect, app: &App) {
    let block = pane("ACTIVITY", false);
    let Some(session) = app.fleet().selected() else {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "Tools, skills, MCP servers and token spend appear here.",
                INFERRED,
            ))
            .block(block)
            .wrap(Wrap { trim: true }),
            area,
        );
        return;
    };

    let activity = &session.activity;
    let mut lines = Vec::new();

    if activity.total_tool_calls() == 0 {
        // Three genuinely different situations, and saying the wrong one is a
        // quiet lie: a plain shell has no transcript at all; a Claude vessel
        // that has not started writing one yet is not the same thing; and a
        // live session with nothing to show yet is different again.
        let msg = if session.session_id.is_some() {
            "No tool calls yet."
        } else {
            "Not a Claude Code vessel — no tool activity to show."
        };
        lines.push(Line::from(Span::styled(msg, INFERRED)));
    } else {
        for (name, count) in activity.top_tools(4) {
            lines.push(Line::from(vec![
                Span::styled(format!("{:<22}", truncate(name, 22)), OBSERVED),
                Span::styled(format!("{count:>5}"), Style::new().fg(ACCENT)),
            ]));
        }
        if !activity.skills.is_empty() {
            let names: Vec<_> = activity.skills.keys().cloned().collect();
            lines.push(Line::from(vec![
                Span::styled("skills  ", INFERRED),
                Span::styled(names.join(", "), Style::new().fg(Color::Magenta)),
            ]));
        }
        if !activity.mcp_servers.is_empty() {
            let names: Vec<_> = activity
                .mcp_servers
                .iter()
                .map(|(s, n)| format!("{s}×{n}"))
                .collect();
            lines.push(Line::from(vec![
                Span::styled("mcp     ", INFERRED),
                Span::styled(names.join(", "), Style::new().fg(Color::Blue)),
            ]));
        }
        // Only the transcript carries token usage, and an interactive session
        // writes none. Saying "0 tokens" would be a confident lie; saying
        // nothing at all would look like the feature is broken.
        lines.push(Line::from(vec![
            Span::styled("tokens  ", INFERRED),
            if session.has_transcript() {
                Span::styled(
                    format!(
                        "{} in / {} out",
                        compact(activity.usage.total_input()),
                        compact(activity.usage.output_tokens)
                    ),
                    Style::new().fg(Color::Yellow),
                )
            } else {
                Span::styled("not reported by interactive sessions", INFERRED)
            },
        ]));
    }

    frame.render_widget(
        Paragraph::new(lines).block(block).wrap(Wrap { trim: true }),
        area,
    );
}

fn draw_artifacts(frame: &mut Frame, area: Rect, app: &App) {
    let lines = match app.fleet().selected() {
        Some(session) => vec![
            Line::from(vec![
                Span::styled("watching ", INFERRED),
                Span::styled(home_relative(&session.cwd), OBSERVED),
            ]),
            Line::from(Span::styled(
                "Changed files appear here once artifact tracking lands.",
                INFERRED,
            )),
        ],
        None => vec![Line::from(Span::styled(
            "Changed files appear here once a vessel is selected.",
            INFERRED,
        ))],
    };

    frame.render_widget(
        Paragraph::new(lines)
            .block(pane("ARTIFACTS", false))
            .wrap(Wrap { trim: true }),
        area,
    );
}

fn draw_preview(frame: &mut Frame, area: Rect, app: &App) {
    let Some(session) = app.fleet().selected() else {
        frame.render_widget(
            Paragraph::new(Span::styled("No vessel selected.", INFERRED))
                .block(pane("PREVIEW", false))
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    };

    let title = format!(
        "{} · {} · {}",
        session.label,
        truncate(&session.command, 20),
        short_id(&session.id)
    );

    // The vessel is sized to this pane, so its rows map 1:1. Only the tail is
    // shown if the pane is shorter than the grid: the interesting output is
    // always the most recent.
    let inner_rows = area.height.saturating_sub(2) as usize;
    let rows = session.grid.rows();
    let start = rows.len().saturating_sub(inner_rows);

    let lines: Vec<Line> = rows[start..]
        .iter()
        .map(|r| Line::from(Span::styled(r.clone(), OBSERVED)))
        .collect();

    frame.render_widget(Paragraph::new(lines).block(pane(&title, true)), area);
}

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    if let Some(status) = app.status() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                format!(" {status}"),
                Style::new().fg(Color::Yellow),
            )),
            area,
        );
        return;
    }

    let bindings: &[(&str, &str)] = match app.mode() {
        Mode::Spawn(_) => &[
            ("type", "filter"),
            ("↑↓", "select"),
            ("Tab", "command"),
            ("⏎", "start"),
            ("Esc", "cancel"),
        ],
        _ if app.fleet().selected_external().is_some() => &[
            ("n", "new"),
            ("j/k", "select"),
            // Not "attach": this leaves Armada, and Ctrl-] cannot bring you
            // back from a session Armada does not own.
            ("⏎", "jump (leaves armada)"),
            ("g", "go to waiting"),
            ("q", "quit"),
        ],
        _ => &[
            ("n", "new"),
            ("j/k", "select"),
            ("⏎", "attach (^] back)"),
            ("g", "go to waiting"),
            ("x", "kill"),
            ("q", "quit"),
        ],
    };

    let mut spans = Vec::new();
    for (key, label) in bindings {
        spans.push(Span::styled(
            format!(" {key}"),
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(format!(" {label} "), INFERRED));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_spawn_modal(frame: &mut Frame, area: Rect, prompt: &SpawnPrompt) {
    let modal = centred(area, 70, 60);
    frame.render_widget(Clear, modal);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACCENT))
        .title(Span::styled(
            " START A VESSEL ",
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        ));

    let inner = block.inner(modal);
    frame.render_widget(block, modal);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .split(inner);

    let field_style = |active: bool| {
        if active {
            Style::new().fg(Color::White).add_modifier(Modifier::BOLD)
        } else {
            INFERRED
        }
    };
    let caret = |active: bool| if active { "▏" } else { "" };

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("dir  ", INFERRED),
            Span::styled(
                prompt.filter().to_string(),
                field_style(prompt.field() == Field::Directory),
            ),
            Span::styled(
                caret(prompt.field() == Field::Directory),
                Style::new().fg(ACCENT),
            ),
        ])),
        rows[0],
    );

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("run  ", INFERRED),
            Span::styled(
                prompt.command().to_string(),
                field_style(prompt.field() == Field::Command),
            ),
            Span::styled(
                caret(prompt.field() == Field::Command),
                Style::new().fg(ACCENT),
            ),
        ])),
        rows[1],
    );

    let visible = prompt.visible();
    let capacity = rows[3].height as usize;
    // Keep the selection on screen when the list outgrows the pane.
    let offset = prompt
        .selected_index()
        .saturating_sub(capacity.saturating_sub(1));

    let lines: Vec<Line> = if visible.is_empty() {
        vec![Line::from(Span::styled(
            "no matching directories",
            INFERRED,
        ))]
    } else {
        visible
            .iter()
            .enumerate()
            .skip(offset)
            .take(capacity)
            .map(|(i, path)| {
                let selected = i == prompt.selected_index();
                Line::from(vec![
                    Span::styled(if selected { "▸ " } else { "  " }, Style::new().fg(ACCENT)),
                    Span::styled(
                        home_relative(path),
                        if selected {
                            Style::new().fg(Color::White).add_modifier(Modifier::BOLD)
                        } else {
                            OBSERVED
                        },
                    ),
                ])
            })
            .collect()
    };

    frame.render_widget(Paragraph::new(lines), rows[3]);
}

/// A rectangle centred in `area`, sized as a percentage of it.
fn centred(area: Rect, percent_x: u16, percent_y: u16) -> Rect {
    let w = area.width * percent_x / 100;
    let h = area.height * percent_y / 100;
    Rect {
        x: area.x + (area.width.saturating_sub(w)) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    }
}

/// `~/Projects/armada` rather than `/Users/someone/Projects/armada`.
fn home_relative(path: &std::path::Path) -> String {
    let s = path.to_string_lossy().into_owned();
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && s.starts_with(&home) => s.replacen(&home, "~", 1),
        _ => s,
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let kept: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{kept}…")
}

/// Large counts as `1.2k` / `4.8M`: a token total is nine digits wide and
/// nobody reads the last six.
fn compact(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}k", n as f64 / 1_000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_is_smaller_than_the_terminal_but_never_degenerate() {
        let (c, r) = preview_area(200, 50);
        assert!(c < 200 && r < 50);
        // vt100 panics below 2x2, so this must never produce a degenerate grid.
        for (cols, rows) in [(0, 0), (1, 1), (4, 3), (10, 4)] {
            let (c, r) = preview_area(cols, rows);
            assert!(c >= 2 && r >= 2, "{cols}x{rows} gave {c}x{r}");
        }
    }

    #[test]
    fn truncation_keeps_within_the_limit() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("abcdefghij", 5), "abcd…");
        assert_eq!(truncate("你好世界你好", 3), "你好…");
    }

    #[test]
    fn counts_compact_predictably() {
        assert_eq!(compact(0), "0");
        assert_eq!(compact(999), "999");
        assert_eq!(compact(1_500), "1.5k");
        assert_eq!(compact(4_952_152_924), "4952.2M");
    }

    #[test]
    fn centring_stays_inside_the_area() {
        let area = Rect::new(0, 0, 100, 40);
        let c = centred(area, 70, 60);
        assert!(c.x + c.width <= area.width);
        assert!(c.y + c.height <= area.height);
    }

    #[test]
    fn centring_survives_a_tiny_area() {
        let c = centred(Rect::new(0, 0, 1, 1), 70, 60);
        assert!(c.width <= 1 && c.height <= 1);
    }
}
