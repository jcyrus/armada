//! Draws the cockpit, and says what is under the mouse.
//!
//! Every screen is worked out from the state of [`App`] each time. Nothing is
//! remembered between frames, so what was clicked is found by asking the same
//! functions that drew it.

mod details;
mod files;
mod fleet;
pub mod layout;
mod overlay;
mod pie;
mod terminal;
mod text;
pub mod theme;
mod timeline;
mod usage;
pub mod wall;

#[cfg(test)]
mod tests;

use armada_adapter::short_duration;
use armada_pty::SharedGrid;
use ratatui::Frame;
use ratatui::layout::{Alignment, Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};

use crate::app::{App, Mode};
use crate::fleet::{Row, Selection, Standing};
use crate::marked::{Source, Stage};
use crate::palette::Command;
use layout::{Areas, areas, inside};
pub use overlay::spawn_hit;
pub use terminal::cell_at;
pub use text::home_relative;
use text::{clip, compact};
use theme::Theme;

/// Something on screen that can be clicked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hit {
    Session(Selection),
    /// The selected session's own screen.
    Terminal,
    /// The operator's shell.
    Shell,
    /// A line of the timeline, counted from the latest.
    Event(usize),
    /// A changed file, by its place in the list.
    File(usize),
    /// The list of changed files, but none of them.
    Diff,
    /// Where a session can be started.
    New,
    /// What takes the finished sessions off the list.
    Ended,
}

/// Something in the question of what to start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnHit {
    Agent(usize),
    Resume,
    Worktree,
    Field(crate::spawn::Field),
    Directory(usize),
}

pub fn draw(frame: &mut Frame, app: &App) {
    let theme = app.theme();
    let area = frame.area();
    frame.render_widget(Block::new().style(theme.base()), area);

    if app.zoomed() {
        draw_zoomed(frame, app);
        return;
    }

    let at = areas(area, app.shell_beside());
    draw_header(frame, at.header, app);
    match app.mode() {
        Mode::Files(files) => files::draw(frame, at.body, app, files),
        Mode::Timeline(selected) => timeline::draw(frame, at.body, app, Some(*selected)),
        _ if app.in_wall() => wall::draw(frame, at.body, app),
        _ => draw_cockpit(frame, &at, app),
    }
    if let Some(strip) = at.timeline {
        match app.mode() {
            Mode::Timeline(_) => {
                let whole = at.usage.map_or(strip, |usage| strip.union(usage));
                draw_hint(frame, whole, app);
            }
            _ => {
                timeline::draw(frame, strip, app, None);
                if let Some(area) = at.usage {
                    usage::draw(frame, area, app);
                }
            }
        }
    }
    draw_footer(frame, at.footer, app);
    overlay::draw(frame, area, app);
}

fn draw_cockpit(frame: &mut Frame, at: &Areas, app: &App) {
    fleet::draw(frame, at.fleet, app);
    if let Some(area) = at.terminal {
        draw_selected(frame, area, app);
    }
    if let Some(area) = at.shell {
        draw_shell(frame, area, app);
    }
    if let Some(area) = at.details {
        let row = app.fleet().selected_row();
        let told = row.is_some_and(|row| fleet::tells_all(at.fleet, app, &row));
        details::draw(frame, area, app, told);
    }
}

/// How many lines of a diff a screen this size shows.
pub fn files_page(screen: Rect) -> usize {
    files::page(areas(screen, false).body)
}

/// What is at this place on a screen this size.
pub fn hit(app: &App, screen: Rect, place: Position) -> Option<Hit> {
    if app.zoomed() {
        return Some(match app.mode() {
            Mode::Shell => Hit::Shell,
            _ => Hit::Terminal,
        });
    }
    let at = areas(screen, app.shell_beside());
    let on_strip = at.timeline.is_some_and(|strip| strip.contains(place));
    match app.mode() {
        Mode::Files(files) => files::hit(at.body, app, files, place),
        Mode::Timeline(selected) => timeline::hit(at.body, app, Some(*selected), place),
        _ if at.usage.is_some_and(|u| u.contains(place)) => None,
        _ if on_strip => timeline::hit(at.timeline?, app, None, place),
        _ if app.in_wall() => wall::hit(at.body, app, place).map(Hit::Session),
        _ if at.shell.is_some_and(|s| s.contains(place)) => Some(Hit::Shell),
        _ if at.terminal.is_some_and(|t| t.contains(place)) => Some(Hit::Terminal),
        _ if at.details.is_some_and(|d| d.contains(place)) => {
            details::hit(at.details?, app, place).map(Hit::File)
        }
        _ => fleet::hit(at.fleet, app, place),
    }
}

/// Where the shell's screen, or the selected session's, is drawn, if it is.
pub fn screen_area(app: &App, screen: Rect, source: &Source) -> Option<Rect> {
    let shell = *source == Source::Shell;
    if app.zoomed() {
        let shown = shell == matches!(app.mode(), Mode::Shell);
        return shown.then(|| below_bar(screen));
    }
    let at = areas(screen, app.shell_beside());
    match app.mode() {
        Mode::Files(_) | Mode::Timeline(_) => None,
        _ if app.in_wall() => None,
        _ if shell => at.shell.map(inside),
        _ => at.terminal.map(inside),
    }
}

/// The whole screen but for the line that says how to get back.
fn below_bar(area: Rect) -> Rect {
    Rect {
        y: area.y + area.height.min(1),
        height: area.height.saturating_sub(1),
        ..area
    }
}

/// A rule with a name on it, over what it names. Only terminals and dialogs
/// have a whole border, so that they stand out from what is said about them.
///
/// Its text starts where it would inside a border.
fn ruled<'a>(theme: &Theme, mut title: Line<'a>, lit: bool) -> Block<'a> {
    let style = if lit { theme.accent() } else { theme.line() };
    title.spans.insert(0, Span::styled("─", style));
    Block::new()
        .borders(Borders::TOP)
        .border_style(style)
        .title(title)
}

/// A pane with a name. The one that the keyboard is in is lit.
fn pane<'a>(theme: &Theme, title: impl Into<Line<'a>>, lit: bool) -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(if lit { theme.accent() } else { theme.line() })
        .title(title)
}

/// The name of a pane that is not a session's.
fn heading(theme: &Theme, name: &str, lit: bool) -> Line<'static> {
    let style = if lit { theme.accent() } else { theme.faint() };
    Line::from(Span::styled(format!(" {name} "), style))
}

/// The mark of something at work.
fn turning(app: &App) -> &'static str {
    const TURNING: [&str; 4] = ["◐", "◓", "◑", "◒"];
    TURNING[app.beat() % TURNING.len()]
}

/// The mark for what a session is doing. It turns while the session works.
fn mark(app: &App, row: &Row) -> Span<'static> {
    let theme = app.theme();
    let turning = turning(app);
    match row.standing {
        Standing::NeedsYou => Span::styled("●", theme.alert()),
        Standing::Working if row.observed => Span::styled(turning, theme.text()),
        Standing::Working => Span::styled(turning, theme.faint()),
        Standing::Idle => Span::styled("○", theme.faint()),
        Standing::Ended => Span::styled("×", theme.faint()),
    }
}

/// In a few words: what it asks, runs, or last said, or else its state.
fn summary(row: &Row) -> String {
    match (row.standing, row.note) {
        (_, None) if row.standing == Standing::NeedsYou && row.state == "WAITING" => {
            "finished".into()
        }
        (_, None) => row.state.clone(),
        (Standing::NeedsYou, Some(note)) if !row.observed => format!("seems to ask: {note}"),
        (Standing::Working, Some(note)) => {
            let tool = row.state.strip_prefix("running ").unwrap_or(&row.state);
            format!("{tool}: {note}")
        }
        (_, Some(note)) => note.to_string(),
    }
}

/// A line that is `left`, then space, then as much of `right` as there is room
/// for whole.
fn spread<'a>(left: Vec<Span<'a>>, right: Vec<Vec<Span<'a>>>, width: u16) -> Line<'a> {
    let long = |spans: &[Span]| spans.iter().map(Span::width).sum::<usize>();
    let mut room = usize::from(width).saturating_sub(long(&left));
    let mut kept = Vec::new();
    for part in right.into_iter().rev() {
        if long(&part) > room {
            break;
        }
        room -= long(&part);
        kept.push(part);
    }
    let mut spans = left;
    spans.push(Span::raw(" ".repeat(room)));
    spans.extend(kept.into_iter().rev().flatten());
    Line::from(spans)
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let fleet = app.fleet();
    let mut left = vec![Span::styled(" ARMADA ", theme.badge())];
    let mut say = |text: String, style| left.push(Span::styled(format!("   {text}"), style));

    // The number that matters when you are supervising rather than watching.
    match fleet.count(Standing::NeedsYou) {
        0 => {}
        1 => say("● 1 needs you".into(), theme.alert()),
        n => say(format!("● {n} need you"), theme.alert()),
    }
    match fleet.count(Standing::Working) {
        0 => {}
        n => say(format!("{n} working"), theme.text()),
    }
    match fleet.total() {
        0 => say("no agents".into(), theme.faint()),
        1 => say("1 agent".into(), theme.faint()),
        n => say(format!("{n} agents"), theme.faint()),
    }
    match fleet.running_subagents(app.now()) {
        0 => {}
        1 => say("1 subagent".into(), theme.faint()),
        n => say(format!("{n} subagents"), theme.faint()),
    }

    // Each of these means the cockpit is less than it appears to be. Saying
    // nothing would leave you trusting something that is not there.
    if let crate::risk::Source::Broken { .. } = app.rules().source() {
        say("rules.toml unreadable, using defaults".into(), theme.bad());
    }
    if let crate::risk::Source::Broken { .. } = app.config().source() {
        say("config.toml has a mistake".into(), theme.bad());
    }
    if fleet.server().is_none() {
        say("no tmux, agents stop when Armada quits".into(), theme.bad());
    }
    if !app.owns_hooks() {
        say("a newer cockpit has the hooks".into(), theme.bad());
    }

    let hours = fleet.tokens_by_hour(app.now());
    let total: u64 = hours.iter().sum();
    let mut right = Vec::new();
    if total > 0 {
        right.push(vec![Span::styled(text::sparkline(&hours), theme.faint())]);
        right.push(vec![
            Span::styled(format!("  {}", compact(total)), theme.strong()),
            Span::styled(" tokens written in 24h ", theme.faint()),
        ]);
    }
    frame.render_widget(spread(left, right, area.width), area);
}

fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    if let Some(status) = app.status() {
        let line = Line::from(Span::styled(format!(" {status}"), theme.strong()));
        frame.render_widget(line, area);
        return;
    }

    let key = |command| app.keys().hint(&command);
    let mut fleet_keys;
    let keys: &[(&str, &str)] = match app.mode() {
        Mode::Spawn(_) => &[
            ("type", "to filter"),
            ("⏎", "start"),
            ("Esc", "cancel"),
            ("↑↓", "directory"),
            ("←→", "agent"),
            ("Tab", "complete a path, edit command"),
            ("^W", "worktree"),
            ("^R", "continue last session"),
        ],
        Mode::Confirm(crate::app::Confirm::Dismiss(_)) => &[
            ("y", "dismiss and remove"),
            ("n", "dismiss only"),
            ("any other key", "neither"),
        ],
        Mode::Confirm(_) => &[("y", "yes"), ("any other key", "no")],
        Mode::Focus(_) => &[
            ("^]", "back to the fleet"),
            ("^\\", "next that needs you"),
            ("⇧PgUp ⇧PgDn", "scroll"),
            ("drag", "copy"),
            ("everything else", "goes to the agent"),
        ],
        Mode::Shell => &[
            ("^]", "back to the fleet"),
            ("^\\", "next that needs you"),
            ("⇧PgUp ⇧PgDn", "scroll"),
            ("drag", "copy"),
            ("everything else", "goes to your shell"),
        ],
        Mode::Filter => &[("type", "to filter"), ("⏎", "keep"), ("Esc", "clear")],
        Mode::Palette(_) => &[("↑↓", "choose"), ("⏎", "go"), ("Esc", "cancel")],
        Mode::Files(_) => &[
            ("j k", "file"),
            ("PgUp PgDn", "scroll"),
            ("Esc", "back to the fleet"),
        ],
        Mode::Timeline(_) => &[
            ("j k", "event"),
            ("⏎", "go to its session"),
            ("Esc", "back to the fleet"),
        ],
        Mode::Transcript(_) | Mode::Help | Mode::Details => &[("Esc", "close")],
        Mode::Fleet if app.in_wall() => {
            fleet_keys = vec![
                ("↑↓←→", "select"),
                (key(Command::Type), "type"),
                (key(Command::Zoom), "zoom"),
                (key(Command::NextWaiting), "needs you"),
                (key(Command::Wall), "back to the fleet"),
            ];
            &fleet_keys
        }
        Mode::Fleet => {
            fleet_keys = vec![
                (key(Command::Type), "type"),
                (key(Command::Zoom), "zoom"),
                (key(Command::New), "new"),
                (key(Command::NextWaiting), "needs you"),
                (key(Command::Help), "help"),
                (key(Command::Quit), "quit"),
                (key(Command::Wall), "wall"),
                (key(Command::Files), "files"),
                (key(Command::Shell), "shell"),
                (key(Command::Timeline), "timeline"),
                (key(Command::Filter), "filter"),
                (key(Command::Palette), "find"),
            ];
            // There is nothing to type into.
            let ended = app.fleet().selected_row().map(|row| row.standing);
            if ended == Some(Standing::Ended) {
                fleet_keys.splice(..2, [(key(Command::Dismiss), "dismiss")]);
            }
            &fleet_keys
        }
    };
    let mut spans = Vec::new();
    let mut room = usize::from(area.width);
    for (key, label) in keys {
        let hint = [
            Span::styled(format!(" {key}"), theme.accent()),
            Span::styled(format!(" {label}  "), theme.faint()),
        ];
        let width: usize = hint.iter().map(Span::width).sum();
        if width > room {
            break;
        }
        room -= width;
        spans.extend(hint);
    }
    frame.render_widget(Line::from(spans), area);
}

/// What the selected event was, when the timeline itself has the space above.
fn draw_hint(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let Mode::Timeline(selected) = app.mode() else {
        return;
    };
    let block = ruled(theme, heading(theme, "EVENT", false), false);
    let text = app.timeline().latest().nth(*selected).map(|e| &*e.text);
    frame.render_widget(
        Paragraph::new(text.unwrap_or("Nothing has happened yet."))
            .style(theme.text())
            .wrap(Wrap { trim: true }),
        // In line with the heading.
        Rect {
            x: area.x + 2.min(area.width),
            width: area.width.saturating_sub(3),
            ..layout::strip_inside(area)
        },
    );
    frame.render_widget(block, area);
}

/// Who a screen belongs to: its mark, name and agent.
fn title(app: &App, row: &Row, room: usize) -> Line<'static> {
    let theme = app.theme();
    let name = match row.standing {
        Standing::NeedsYou => theme.alert(),
        _ => theme.strong(),
    };
    // The command for what Armada started, since that says more.
    let ran = match &row.key {
        Selection::Owned(id) => app.fleet().get(id).map(|s| s.command.as_str()),
        Selection::Discovered(_) => None,
    };
    Line::from(vec![
        Span::raw(" "),
        mark(app, row),
        Span::styled(format!(" {}", clip(row.label, room / 2)), name),
        Span::styled(" · ", theme.faint()),
        Span::styled(
            clip(ran.unwrap_or(row.agent), room / 3),
            theme.agent(row.agent),
        ),
        Span::raw(" "),
    ])
}

/// The selected session beside the fleet.
fn draw_selected(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let typing = matches!(app.mode(), Mode::Focus(_));
    let row = app.fleet().selected_row();
    let name = match &row {
        Some(row) => title(app, row, area.width.into()),
        None => heading(theme, "TERMINAL", false),
    };
    let mut block = pane(theme, name, typing);
    if let Some(state) = typing_state(theme, app.back(), typing) {
        block = block.title(state.right_aligned());
    }
    frame.render_widget(block, area);
    draw_screen(frame, inside(area), app, row.as_ref(), typing);
}

/// How far back a screen is, or that it has the keyboard.
fn typing_state(theme: &Theme, back: usize, typing: bool) -> Option<Line<'static>> {
    if back > 0 {
        let back = format!(" {back} lines back ");
        return Some(Line::styled(back, theme.strong()));
    }
    typing.then(|| Line::styled(" typing ", theme.badge()))
}

/// The operator's shell, below the selected session.
fn draw_shell(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let Some((grid, back)) = app.shell_screen() else {
        return;
    };
    let typing = matches!(app.mode(), Mode::Shell);
    let mut block = pane(theme, heading(theme, "SHELL", typing), typing);
    if let Some(state) = typing_state(theme, back, typing) {
        block = block.title(state.right_aligned());
    }
    frame.render_widget(block, area);
    draw_grid(
        frame,
        inside(area),
        app,
        &Source::Shell,
        &grid,
        typing && back == 0,
    );
}

/// One session, or the shell, and one line saying how to get back.
fn draw_zoomed(frame: &mut Frame, app: &App) {
    let theme = app.theme();
    let area = frame.area();
    let bar = Rect { height: 1, ..area };
    let shell = matches!(app.mode(), Mode::Shell);
    let row = app.fleet().selected_row().filter(|_| !shell);

    let mut left = vec![Span::styled(" ARMADA ", theme.badge())];
    if shell {
        left.push(Span::styled("  shell", theme.strong()));
    }
    if let Some(row) = &row {
        left.extend(title(app, row, area.width.into()).spans);
        if row.standing == Standing::Working {
            left.push(Span::styled(clip(&summary(row), 40), theme.faint()));
        }
    }
    if let Some(status) = app.status() {
        left.push(Span::styled(format!("  {status}"), theme.strong()));
    }
    let mut right = Vec::new();
    // One of them may be the session on screen, which can speak for itself.
    let here = usize::from(row.as_ref().map(|r| r.standing) == Some(Standing::NeedsYou));
    let others = app.fleet().count(Standing::NeedsYou) - here;
    let screen = app.shell_screen().filter(|_| shell);
    let lines_back = screen.as_ref().map_or(app.back(), |(_, back)| *back);
    if lines_back > 0 {
        let back = format!("  {lines_back} lines back");
        right.push(vec![Span::styled(back, theme.strong())]);
    }
    if others > 0 {
        let text = match (shell, others) {
            (true, 1) => "  ● 1 needs you".into(),
            (true, n) => format!("  ● {n} need you"),
            (false, n) => format!("  ● {n} more need you"),
        };
        right.push(vec![
            Span::styled(text, theme.alert()),
            Span::styled("  ^\\", theme.accent()),
            Span::styled(" next", theme.faint()),
        ]);
    }
    right.push(vec![
        Span::styled("  ^]", theme.accent()),
        Span::styled(" back ", theme.faint()),
    ]);
    frame.render_widget(spread(left, right, area.width), bar);

    match screen {
        Some((grid, back)) => {
            let area = below_bar(area);
            draw_grid(frame, area, app, &Source::Shell, &grid, back == 0);
        }
        None => draw_screen(frame, below_bar(area), app, row.as_ref(), true),
    }
}

/// A session's own screen, or why there is none to show.
fn draw_screen(frame: &mut Frame, area: Rect, app: &App, row: Option<&Row>, typing: bool) {
    let theme = app.theme();
    let message = match row {
        None if app.fleet().is_empty() => {
            let key = app.keys().hint(&Command::New);
            &format!("Press {key} to start an agent.")
        }
        None => "No session selected.",
        Some(row) if app.pane_lost(&row.key) => "This pane has closed.",
        Some(row) => {
            if let Some(grid) = app.screen(&row.key) {
                let source = Source::Session(row.key.clone());
                let live = typing && app.back() == 0;
                return draw_grid(frame, area, app, &source, &grid, live);
            }
            if row.place == "tmux" {
                "Opening its pane…"
            } else if row.place == "shell" {
                "This one runs in your shell. Press Enter to go there."
            } else {
                "This session is not running in tmux, so only its own terminal can show it. \
                 Start agents from Armada with n, or inside tmux, to see and use them here."
            }
        }
    };
    frame.render_widget(
        Paragraph::new(message)
            .style(theme.faint())
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true }),
        Rect {
            y: area.y + area.height / 3,
            height: area.height - area.height / 3,
            ..area
        },
    );
}

/// A terminal's screen with what is marked on it, and its cursor if `live`.
fn draw_grid(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    source: &Source,
    grid: &SharedGrid,
    live: bool,
) {
    // Drawn on the terminal's own background, which is what the program in it
    // chose its colours for.
    frame.render_widget(Clear, area);
    frame.render_widget(Block::new().style(Style::reset()), area);
    let marked = app
        .marked()
        .filter(|m| m.source == *source && m.stage != Stage::Pressed);
    let buf = frame.buffer_mut();
    let cursor = match marked {
        Some(m) if m.stage == Stage::Dragging => {
            terminal::draw(&m.screen, area, buf);
            terminal::mark(&m.screen, area, buf, m.span());
            None
        }
        marked => grid.read(|screen| {
            let cursor = terminal::draw(screen, area, buf);
            if let Some(m) = marked.filter(|m| m.holds(screen)) {
                terminal::mark(screen, area, buf, m.span());
            }
            cursor
        }),
    };
    if let Some(cursor) = cursor.filter(|_| live) {
        frame.set_cursor_position(cursor);
    }
}

/// How long ago, for something that has a time.
fn ago(app: &App, at: std::time::SystemTime) -> String {
    let age = app.now().duration_since(at).unwrap_or_default();
    match age.as_secs() {
        0..5 => "now".into(),
        _ => short_duration(age),
    }
}
