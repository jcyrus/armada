//! What is drawn over everything else: questions, and things to choose from.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::layout::{centred, inside, scrolled_to};
use super::text::{clip, clip_path, fit, home_relative};
use super::{details, heading, pane};
use crate::app::{App, Confirm, Mode};
use crate::palette::{Command, Palette};
use crate::spawn::{Field, SpawnPrompt};

pub fn draw(frame: &mut Frame, area: Rect, app: &App) {
    match app.mode() {
        Mode::Spawn(prompt) => spawn(frame, area, app, prompt),
        Mode::Confirm(what) => confirm(frame, area, app, what),
        Mode::Palette(palette) => find(frame, area, app, palette),
        Mode::Help => help(frame, area, app),
        Mode::Details => details::draw_alone(frame, centred(area, 62, 32), app),
        _ => {}
    }
}

/// Clear a space for a box, and return what is inside it.
fn open(frame: &mut Frame, app: &App, at: Rect, name: &str) -> Rect {
    let theme = app.theme();
    frame.render_widget(Clear, at);
    frame.render_widget(Block::new().style(theme.base()), at);
    frame.render_widget(pane(theme, heading(theme, name, true), true), at);
    let inner = inside(at);
    Rect {
        x: inner.x + 1,
        width: inner.width.saturating_sub(2),
        ..inner
    }
}

fn confirm(frame: &mut Frame, area: Rect, app: &App, what: &Confirm) {
    let theme = app.theme();
    let fleet = app.fleet();
    let question = match what {
        Confirm::Kill(key) => format!(
            "Stop {}?",
            fleet.row(key).map_or("this session", |row| row.label)
        ),
        Confirm::End(ending) => format!("Stop {} ({})?", ending.label, ending.agent),
        Confirm::StopAll => format!("Stop all {} running and quit?", fleet.running()),
        Confirm::Quit => format!(
            "Quit? {} running without tmux will stop.",
            fleet.bound_to_cockpit()
        ),
    };
    // Somebody may be looking at that one in a window of its own.
    let caution = match what {
        Confirm::End(ending) if ending.working => {
            "Not started by Armada, and it is working right now."
        }
        Confirm::End(_) => "Not started by Armada. It closes in its own terminal.",
        _ => "",
    };
    let width = question.width().max(caution.width()) as u16 + 6;
    let inner = open(frame, app, centred(area, width.max(36), 5), "SURE?");
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled(question, theme.strong()),
            Line::styled(caution, theme.text()),
            Line::from(vec![
                Span::styled("y", theme.accent()),
                Span::styled(" yes     ", theme.faint()),
                Span::styled("any other key", theme.accent()),
                Span::styled(" no", theme.faint()),
            ]),
        ]),
        inner,
    );
}

fn find(frame: &mut Frame, area: Rect, app: &App, palette: &Palette) {
    let theme = app.theme();
    let inner = open(frame, app, centred(area, 64, 20), "FIND");
    let [query, _, list] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .areas(inner);
    let typed = Line::from(vec![
        Span::styled("› ", theme.accent()),
        Span::styled(palette.query().to_string(), theme.strong()),
        Span::styled("▏", theme.accent()),
    ]);
    frame.render_widget(typed, query);

    let (width, height) = (usize::from(list.width), usize::from(list.height));
    let selected = palette.selected_index();
    let top = scrolled_to(selected, palette.matches().count(), height);
    let mut lines: Vec<Line> = palette
        .matches()
        .enumerate()
        .skip(top)
        .take(height)
        .map(|(i, item)| {
            let hint = match item.command {
                Command::Go(_) => theme.agent(&item.hint),
                _ => theme.accent(),
            };
            let room = width.saturating_sub(3 + item.hint.width());
            let line = Line::from(vec![
                Span::styled(if i == selected { "▌ " } else { "  " }, theme.accent()),
                Span::styled(fit(&item.title, room), theme.text()),
                Span::styled(item.hint.clone(), hint),
                Span::raw(" "),
            ]);
            if i == selected {
                line.style(theme.raised())
            } else {
                line
            }
        })
        .collect();
    if lines.is_empty() {
        lines.push(Line::styled("Nothing by that name.", theme.faint()));
    }
    frame.render_widget(Paragraph::new(lines), list);
}

fn help(frame: &mut Frame, area: Rect, app: &App) {
    let theme = app.theme();
    let mut lines: Vec<Line> = app
        .keys()
        .listed()
        .map(|(key, a)| {
            Line::from(vec![
                Span::styled(fit(&key, 7), theme.accent()),
                Span::styled(a.title, theme.text()),
            ])
        })
        .collect();
    let about = |mark: &'static str, style, text: &'static str| {
        Line::from(vec![
            Span::styled(fit(mark, 7), style),
            Span::styled(text, theme.text()),
        ])
    };
    let log = app.ledger_path().map(|p| home_relative(&p));
    let mut more = vec![
        about("^]", theme.accent(), "while typing: back to the fleet"),
        about("⇧PgUp", theme.accent(), "while typing: scroll back"),
        about("click", theme.accent(), "select, or type into a terminal"),
        Line::default(),
        about("●", theme.alert(), "asks for something, or finished"),
        about("⠋", theme.accent(), "working, as it reports"),
        about("⠋", theme.faint(), "working, as far as can be told"),
        about("○", theme.faint(), "idle"),
        about("◆", theme.accent(), "file the agent edited itself"),
        Line::default(),
        Line::styled("Armada only watches. Agents ask for", theme.faint()),
        Line::styled("permission themselves, and you answer", theme.faint()),
        Line::styled("them in their own terminal.", theme.faint()),
        Line::default(),
        Line::styled("Risky commands are logged in", theme.faint()),
        Line::styled(
            log.unwrap_or_else(|| "no file, as it cannot be opened".into()),
            theme.text(),
        ),
    ];

    let wide = area.width >= 90;
    let (width, height) = if wide {
        (88, lines.len().max(more.len()) as u16 + 2)
    } else {
        // The way back out matters most, and the rest can be read elsewhere.
        more.truncate(2);
        lines.splice(0..0, more.drain(..));
        (48, lines.len() as u16 + 2)
    };
    let inner = open(frame, app, centred(area, width, height), "HELP");
    let halves = Layout::horizontal([Constraint::Fill(1); 2]).spacing(2);
    if wide {
        let [left, right] = halves.areas(inner);
        frame.render_widget(Paragraph::new(lines), left);
        frame.render_widget(Paragraph::new(more), right);
    } else {
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

fn spawn(frame: &mut Frame, area: Rect, app: &App, prompt: &SpawnPrompt) {
    let theme = app.theme();
    let at = centred(area, 84, area.height * 6 / 10);
    let inner = open(frame, app, at, "START A SESSION");
    let [with, run, dir, _, list] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .areas(inner);

    let mut agents = vec![Span::styled("with ", theme.faint())];
    for agent in prompt.agents() {
        let name = format!(" {agent} ");
        agents.push(if prompt.agent() == Some(agent) {
            Span::styled(name, theme.badge())
        } else {
            Span::styled(name, theme.agent(agent))
        });
        agents.push(Span::raw(" "));
    }
    if prompt.resumes() {
        agents.push(Span::styled(" continuing its last session", theme.text()));
    }
    frame.render_widget(Line::from(agents), with);

    let field = |name, text: &str, which| {
        let active = prompt.field() == which;
        let style = if active { theme.strong() } else { theme.text() };
        Line::from(vec![
            Span::styled(name, theme.faint()),
            Span::styled(text.to_string(), style),
            Span::styled(if active { "▏" } else { "" }, theme.accent()),
        ])
    };
    frame.render_widget(field("run  ", prompt.command(), Field::Command), run);
    frame.render_widget(field("dir  ", prompt.filter(), Field::Directory), dir);

    let visible = prompt.visible();
    let (width, height) = (usize::from(list.width), usize::from(list.height));
    let selected = prompt.selected_index();
    let top = scrolled_to(selected, visible.len(), height);
    let mut lines: Vec<Line> = visible
        .iter()
        .enumerate()
        .skip(top)
        .take(height)
        .map(|(i, path)| {
            let text = clip_path(&home_relative(path), width.saturating_sub(2));
            let (bar, style) = if i == selected {
                ("▌ ", theme.strong())
            } else {
                ("  ", theme.text())
            };
            let line = Line::from(vec![
                Span::styled(bar, theme.accent()),
                Span::styled(text, style),
            ]);
            if i == selected {
                line.style(theme.raised())
            } else {
                line
            }
        })
        .collect();
    if lines.is_empty() {
        let none = clip("No directory matches.", width);
        lines.push(Line::styled(none, theme.faint()));
    }
    frame.render_widget(Paragraph::new(lines), list);
}
