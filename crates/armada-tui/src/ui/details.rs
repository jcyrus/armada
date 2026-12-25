//! Everything known about the selected session.

use std::path::Path;

use armada_adapter::short_duration;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use super::layout::padded;
use super::text::{clip, clip_path, compact, fit, home_relative, meter, sparkline};
use super::theme::Theme;
use super::{ago, heading, pane, ruled, summary, turning};
use crate::app::App;
use crate::fleet::{Row, Standing};
use crate::palette::Command;
use crate::repo::{Changes, FileChange};
use crate::subagents::{Pace, Subagent, in_order, running};

/// Labels are this wide, so that what they label lines up.
const LABEL: usize = 9;

/// Rows that a subagent takes. There is nothing more to say of one that is done.
fn rows_of(pace: Pace) -> u16 {
    match pace {
        Pace::Done(_) => 1,
        _ => 2,
    }
}

/// The session itself, its subagents if it has any, and changed files.
fn split(area: Rect, app: &App) -> [Rect; 3] {
    // As much as the files need, up to half.
    let files = app.changes().map_or(0, |c| c.files.len()) as u16 + 2;
    let files = files.clamp(5, (area.height / 2).max(5));
    let row = app.fleet().selected_row();
    let subagents = row.map_or(&[][..], |row| row.subagents);
    let crew: u16 = in_order(subagents, app.now())
        .iter()
        .map(|(_, pace)| rows_of(*pace))
        .sum();
    // A third at most, as the session itself comes first.
    let crew = match crew {
        0 => 0,
        n => (n + 2).min((area.height / 3).max(4)),
    };
    Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(crew),
        Constraint::Length(files),
    ])
    .areas(area)
}

/// `told` means that the fleet beside it already says what the session is doing.
pub fn draw(frame: &mut Frame, area: Rect, app: &App, told: bool) {
    let block = ruled(app.theme(), heading(app.theme(), "DETAILS", false), false);
    draw_in(frame, area, app, block, Some(told));
}

/// `told` is `None` when there is no fleet beside it, only itself.
fn draw_in(frame: &mut Frame, area: Rect, app: &App, block: Block, told: Option<bool>) {
    let theme = app.theme();
    let [about, crew, files] = split(area, app);
    frame.render_widget(block, about);
    let inner = padded(about);
    let lines = match app.fleet().selected_row() {
        Some(row) => describe(app, &row, inner.width.into(), told),
        None => vec![Line::styled(
            "Select a session to see what it is doing.",
            theme.faint(),
        )],
    };
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    if let Some(row) = app.fleet().selected_row().filter(|_| crew.height > 0) {
        draw_subagents(frame, crew, app, row.subagents, told.is_none());
    }
    draw_files(frame, files, app, told.is_none());
}

/// The same, by itself, for terminals too narrow to have it on screen.
pub fn draw_alone(frame: &mut Frame, area: Rect, app: &App) {
    frame.render_widget(ratatui::widgets::Clear, area);
    frame.render_widget(Block::new().style(app.theme().base()), area);
    let block = pane(app.theme(), heading(app.theme(), "DETAILS", false), false);
    draw_in(frame, area, app, block, None);
}

pub fn hit(area: Rect, app: &App, place: Position) -> Option<usize> {
    let inner = padded(split(area, app)[2]);
    let n = usize::from(inner.contains(place).then(|| place.y - inner.y)?);
    (n < app.changes()?.files.len()).then_some(n)
}

fn describe<'a>(app: &App, row: &Row<'a>, width: usize, told: Option<bool>) -> Vec<Line<'a>> {
    let theme = app.theme();
    let mut lines = Vec::new();
    // Its screen is right beside this, under its name.
    if told.is_none() {
        lines.push(Line::from(vec![
            Span::styled(clip(row.label, width.saturating_sub(10)), theme.strong()),
            Span::raw("  "),
            Span::styled(row.agent, theme.agent(row.agent)),
        ]));
    }
    if let Some(cwd) = row.cwd {
        lines.push(Line::styled(
            clip_path(&home_relative(cwd), width),
            theme.text(),
        ));
    }
    lines.push(Line::default());

    let before = lines.len();
    let (state, style) = match row.standing {
        Standing::NeedsYou => (summary(row), theme.alert()),
        _ if row.observed => (summary(row), theme.text()),
        _ => (row.state.clone(), theme.faint()),
    };
    if told != Some(true) {
        // Long enough for a question, but not for an essay.
        lines.push(Line::styled(clip(&state, width * 4), style));
    }
    if row.place == "elsewhere" {
        lines.push(Line::styled(
            "only its own terminal can show it",
            theme.faint(),
        ));
    }
    if lines.len() > before {
        lines.push(Line::default());
    }

    let Some(activity) = row.activity else {
        let why = match &*row.state {
            "ready" => "Nothing asked yet.",
            _ => "No transcript recognised.",
        };
        lines.push(Line::styled(why, theme.faint()));
        return lines;
    };
    let label = |name: &str| Span::styled(fit(name, LABEL), theme.faint());
    let room = width.saturating_sub(LABEL);

    if let Some(model) = &activity.model {
        let model = Span::styled(clip(model, room), theme.text());
        lines.push(Line::from(vec![label("model"), model]));
    }
    match activity.context {
        Some((used, Some(window))) if window > 0 => {
            let percent = (used * 100 / window).min(100);
            lines.push(gauge(theme, label("context"), percent, room));
        }
        Some((used, _)) => {
            let used = Span::styled(compact(used), theme.text());
            lines.push(Line::from(vec![label("context"), used]));
        }
        None => {}
    }
    for limit in &activity.limits {
        let hours = limit.window.as_secs() / 3600;
        let name = if hours < 48 {
            format!("{hours}h limit")
        } else {
            format!("{}d limit", hours / 24)
        };
        lines.push(gauge(theme, label(&name), limit.used_percent.into(), room));
    }
    lines.push(Line::from(vec![
        label("tokens"),
        Span::styled(compact(activity.usage.total_input()), theme.text()),
        Span::styled(" read  ", theme.faint()),
        Span::styled(compact(activity.usage.output_tokens), theme.text()),
        Span::styled(" written", theme.faint()),
    ]));
    let hours = activity.last_day(app.now());
    if hours.iter().any(|h| *h > 0) {
        lines.push(Line::from(vec![
            label("24 hours"),
            Span::styled(sparkline(&hours), theme.faint()),
        ]));
    }

    let tools = activity.top_tools(6);
    if let Some((_, most)) = tools.first().copied() {
        lines.push(Line::default());
        // Room for the count is kept, so that a line never runs on.
        let name = 13.min(room / 2);
        let bar = room.saturating_sub(name + 7).min(14);
        for (i, (tool, n)) in tools.into_iter().enumerate() {
            let short = tool.rsplit("__").next().unwrap_or(tool);
            lines.push(Line::from(vec![
                label(if i == 0 { "tools" } else { "" }),
                Span::styled(format!("{} ", fit(short, name)), theme.text()),
                Span::styled(meter(n, most, bar).0, theme.faint()),
                Span::styled(format!(" {n}"), theme.faint()),
            ]));
        }
    }
    let mut listed = |name: &str, all: Vec<String>, style: Style| {
        if !all.is_empty() {
            let all = Span::styled(clip(&all.join(", "), room), style);
            lines.push(Line::from(vec![label(name), all]));
        }
    };
    listed(
        "skills",
        activity.skills.keys().cloned().collect(),
        theme.text(),
    );
    let servers = activity.mcp_servers.iter();
    listed(
        "mcp",
        servers.map(|(s, n)| format!("{s} {n}")).collect(),
        theme.text(),
    );
    lines
}

/// How much of something is used up. It warns when there is little left, but
/// not in the colour that means somebody is waiting.
fn gauge<'a>(theme: &Theme, label: Span<'a>, percent: u64, room: usize) -> Line<'a> {
    let (full, rest) = meter(percent, 100, room.saturating_sub(5).min(24));
    let style = if percent >= 90 {
        theme.bad()
    } else {
        theme.text()
    };
    Line::from(vec![
        label,
        Span::styled(full, style),
        Span::styled(rest, theme.line()),
        Span::styled(format!(" {percent}%"), style),
    ])
}

fn draw_subagents(frame: &mut Frame, area: Rect, app: &App, all: &[Subagent], boxed: bool) {
    let theme = app.theme();
    let name = heading(theme, "SUBAGENTS", false);
    let mut block = if boxed {
        pane(theme, name, false)
    } else {
        ruled(theme, name, false)
    };
    let n = running(all, app.now());
    if n > 0 {
        let mut count = Line::styled(format!(" {n} running "), theme.text());
        if !boxed {
            count.push_span(Span::styled("─", theme.line()));
        }
        block = block.title(count.right_aligned());
    }
    let inner = padded(area);
    let listed = in_order(all, app.now());
    let mut lines = Vec::new();
    for (i, (subagent, pace)) in listed.iter().enumerate() {
        let left = usize::from(inner.height).saturating_sub(lines.len());
        // The last row is kept for saying how many there was no room for.
        let last = i + 1 == listed.len();
        if usize::from(rows_of(*pace)) + usize::from(!last) > left {
            let more = format!("  and {} more", listed.len() - i);
            lines.push(Line::styled(more, theme.faint()));
            break;
        }
        lines.extend(subagent_lines(app, subagent, *pace, inner.width.into()));
    }
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(lines), inner);
}

/// What one was asked to do and for how long it has been at it, and under that
/// what it is doing now and the tokens it has written.
fn subagent_lines(app: &App, of: &Subagent, pace: Pace, width: usize) -> Vec<Line<'static>> {
    let theme = app.theme();
    let (mark, style, time) = match pace {
        Pace::Running(time) => (turning(app), theme.text(), short_duration(time)),
        Pace::Quiet(time) => (
            "○",
            theme.faint(),
            format!("quiet {}", short_duration(time)),
        ),
        Pace::Done(_) => {
            let time = match ago(app, of.written) {
                now if now == "now" => now,
                time => format!("{time} ago"),
            };
            ("✓", theme.faint(), time)
        }
    };
    let line = |mark: &str, text: &str, style: Style, end: String| {
        let room = width.saturating_sub(3 + end.width());
        Line::from(vec![
            Span::styled(format!("{mark} "), theme.faint()),
            Span::styled(format!("{} ", fit(text, room)), style),
            Span::styled(end, theme.faint()),
        ])
    };
    let mut lines = vec![line(mark, &of.name, style, time)];
    if rows_of(pace) > 1 {
        let doing = match (&of.tool, &of.doing) {
            (Some(tool), doing) => {
                let tool = tool.rsplit("__").next().unwrap_or(tool);
                match doing {
                    Some(doing) => format!("{tool}: {}", in_brief(doing)),
                    None => tool.to_string(),
                }
            }
            (None, _) => "starting".into(),
        };
        lines.push(line(" ", &doing, theme.faint(), compact(of.tokens)));
    }
    lines
}

/// The name of a file, if that is what it is, as its folders would take all the
/// room there is.
fn in_brief(target: &str) -> &str {
    let path = target.starts_with('/') && !target.contains(char::is_whitespace);
    let name = target.rsplit('/').next().filter(|name| !name.is_empty());
    name.filter(|_| path).unwrap_or(target)
}

fn draw_files(frame: &mut Frame, area: Rect, app: &App, boxed: bool) {
    let theme = app.theme();
    let name = heading(theme, "CHANGED FILES", false);
    let mut block = if boxed {
        pane(theme, name, false)
    } else {
        ruled(theme, name, false)
    };
    let inner = padded(area);
    let lines = match app.changes() {
        None => vec![Line::styled("Looking…", theme.faint())],
        Some(changes) => {
            let mut branch = branch(theme, changes, 16);
            if !boxed {
                branch.push_span(Span::styled("─", theme.line()));
            }
            block = block.title(branch.right_aligned());
            let room = usize::from(inner.height);
            let mut lines: Vec<Line> = changes
                .files
                .iter()
                .map(|file| file_line(app, changes, file, inner.width.into()))
                .collect();
            if lines.len() > room && room > 0 {
                let more = lines.len() + 1 - room;
                lines.truncate(room - 1);
                let key = app.keys().hint(&Command::Files);
                let more = format!("  and {more} more, {key}");
                lines.push(Line::styled(more, theme.faint()));
            }
            if lines.is_empty() {
                lines.push(Line::styled(nothing(changes), theme.faint()));
            }
            lines
        }
    };
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(lines), inner);
}

pub fn branch(theme: &Theme, changes: &Changes, room: usize) -> Line<'static> {
    let name = clip(&changes.branch, room);
    if name.is_empty() {
        return Line::default();
    }
    Line::styled(format!(" {name} "), theme.text())
}

pub fn nothing(changes: &Changes) -> &'static str {
    match changes.root {
        Some(_) => "Nothing since the last commit.",
        None => "Not a Git repository.",
    }
}

/// Whether the selected session changed this file itself, rather than you, a
/// command it ran, or another agent.
fn is_its_own(app: &App, root: &Path, file: &FileChange) -> bool {
    let path = root.join(&file.path);
    let row = app.fleet().selected_row();
    row.and_then(|r| r.activity).is_some_and(|a| {
        if file.path.ends_with('/') {
            a.edited.iter().any(|e| e.starts_with(&path))
        } else {
            a.edited.contains(&path)
        }
    })
}

pub fn file_line<'a>(app: &App, all: &Changes, file: &'a FileChange, width: usize) -> Line<'a> {
    let theme = app.theme();
    let own = all.root.as_ref().is_some_and(|r| is_its_own(app, r, file));
    let counts = match file.lines {
        Some((added, removed)) => [format!(" +{added}"), format!(" -{removed}")],
        None => [String::new(), String::new()],
    };
    let room = width.saturating_sub(4 + counts[0].len() + counts[1].len());
    let style = match file.status {
        '?' | 'A' => theme.good(),
        'D' | 'U' => theme.bad(),
        _ => theme.text(),
    };
    let [added, removed] = counts;
    let path = clip_path(&file.path, room);
    let gap = " ".repeat(room.saturating_sub(path.width()));
    Line::from(vec![
        Span::styled(format!("{} ", file.status), style),
        Span::styled(if own { "◆ " } else { "  " }, theme.strong()),
        Span::styled(path, if own { theme.strong() } else { theme.text() }),
        Span::raw(gap),
        Span::styled(added, theme.good()),
        Span::styled(removed, theme.bad()),
    ])
}
