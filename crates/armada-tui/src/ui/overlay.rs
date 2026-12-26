//! What is drawn over everything else: questions, and things to choose from.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::layout::{centred, inside, scrolled_to};
use super::text::{clip, clip_path, fit, home_relative};
use super::{SpawnHit, details, heading, pane};
use crate::app::{App, Confirm, Mode, Parting};
use crate::palette::{Command, Palette};
use crate::spawn::{Field, SpawnPrompt};

pub fn draw(frame: &mut Frame, area: Rect, app: &App) {
    match app.mode() {
        Mode::Spawn(prompt) => spawn(frame, area, app, prompt),
        Mode::Confirm(what) => confirm(frame, area, app, what),
        Mode::Palette(palette) => find(frame, area, app, palette),
        Mode::Help => help(frame, area, app),
        Mode::Transcript(view) => {
            use crate::conversation::Row;
            let theme = app.theme();
            let title = format!("CODEX MESSAGES · {}", view.label);
            let inner = open(frame, app, area, &title);
            let [body, footer] =
                Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(inner);
            let lines: Vec<_> = view
                .visible()
                .iter()
                .map(|row| match row {
                    Row::Speaker(name) => Line::styled(*name, theme.accent()),
                    Row::Text(text) => Line::styled(text.as_str(), theme.text()),
                })
                .collect();
            frame.render_widget(Paragraph::new(lines), body);
            frame.render_widget(
                Line::styled(
                    "Esc close   ↑↓ scroll   PgUp PgDn page   Home End jump   Reopen to refresh",
                    theme.faint(),
                ),
                footer,
            );
        }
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
    within(at)
}

/// The space for words inside a box.
fn within(at: Rect) -> Rect {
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
        Confirm::Dismiss(parting) => return part(frame, area, app, parting),
        Confirm::Kill(key) => format!(
            "Stop {}?",
            fleet.row(key).map_or("this session", |row| row.label)
        ),
        Confirm::End(ending) => format!("Stop {} ({})?", ending.label, ending.agent),
        Confirm::StopAll { shell } => match (fleet.running(), shell) {
            (0, _) => "Stop the shell and quit?".into(),
            (n, true) => format!("Stop all {n} running, and the shell, and quit?"),
            (n, false) => format!("Stop all {n} running and quit?"),
        },
        Confirm::Quit => "Quit Armada?".into(),
    };
    let bound = app.bound_to_cockpit();
    let caution = match what {
        // Somebody may be looking at that one in a window of its own.
        Confirm::End(ending) if ending.working => {
            "Not started by Armada, and it is working right now.".into()
        }
        Confirm::End(_) => "Not started by Armada. It closes in its own terminal.".into(),
        Confirm::Quit if bound > 0 => format!("{bound} running without tmux will stop."),
        Confirm::Quit => match fleet.running() {
            0 => "Nothing will stop.".into(),
            1 => "Your session keeps running.".into(),
            n => format!("Your {n} sessions keep running."),
        },
        _ => String::new(),
    };
    let alarming = *what == Confirm::Quit && bound > 0;
    let width = question.width().max(caution.width()) as u16 + 6;
    let inner = open(frame, app, centred(area, width.max(36), 5), "SURE?");
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled(question, theme.strong()),
            Line::styled(
                caution,
                if alarming {
                    theme.alert()
                } else {
                    theme.text()
                },
            ),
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

/// Whether a session's worktree should go with it, and what that means.
fn part(frame: &mut Frame, area: Rect, app: &App, parting: &Parting) {
    let theme = app.theme();
    let worktree = &parting.worktree;
    let mut goes = home_relative(&worktree.dir);
    if let Some(branch) = &worktree.branch {
        goes.push_str(&format!(", and the branch {branch}"));
    }
    let mut lines = vec![
        Line::styled(
            format!("Remove the worktree of {} too?", parting.label),
            theme.strong(),
        ),
        Line::styled(goes, theme.text()),
        Line::styled(
            "All of it is committed, and the commits are kept elsewhere.",
            theme.text(),
        ),
    ];
    // Git knows nothing of these, so nobody else is going to mention them.
    if !worktree.ignored.is_empty() {
        const NAMED: usize = 3;
        let mut names = worktree
            .ignored
            .iter()
            .take(NAMED)
            .cloned()
            .collect::<Vec<_>>();
        if worktree.ignored.len() > NAMED {
            names.push(format!("{} more", worktree.ignored.len() - NAMED));
        }
        lines.push(Line::styled(
            format!("Ignored files go as well: {}", names.join(", ")),
            theme.alert(),
        ));
    }
    let mut keys = Vec::new();
    for (key, what) in [
        ("y", "remove"),
        ("n", "keep it"),
        ("any other key", "do nothing"),
    ] {
        keys.push(Span::styled(key, theme.accent()));
        keys.push(Span::styled(format!(" {what}     "), theme.faint()));
    }
    lines.push(Line::from(keys));
    let width = lines.iter().map(Line::width).max().unwrap_or(0) as u16 + 4;
    let at = centred(area, width, lines.len() as u16 + 2);
    let inner = open(frame, app, at, "DISMISS");
    frame.render_widget(Paragraph::new(lines), inner);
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
    let wide = area.width >= 90;
    // There the shell always has the whole screen, and there is less room. The
    // list itself says how to clear what has ended.
    let needless = |c: &Command| {
        use Command::{DismissEnded, Help, HideShell, Transcript, ZoomShell};
        matches!(c, HideShell | ZoomShell | DismissEnded | Help | Transcript)
    };
    let mut lines: Vec<Line> = app
        .keys()
        .listed()
        .filter(|(_, a)| wide || !needless(&a.command))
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
        about("^\\", theme.accent(), "while typing: next that needs you"),
        about("click", theme.accent(), "select, or type into a terminal"),
        about("drag", theme.accent(), "copy text from a terminal"),
        about("^T", theme.accent(), "inside Codex: open transcript"),
        about("PgUp", theme.accent(), "in Codex transcript: page up"),
        Line::default(),
        about("●", theme.alert(), "asks for something, or finished"),
        about("◐", theme.text(), "working, as it reports"),
        about("◐", theme.faint(), "working, as far as can be told"),
        about("○", theme.faint(), "idle"),
        about("◆", theme.strong(), "file the agent edited itself"),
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

    let (width, height) = if wide {
        (88, lines.len().max(more.len()) as u16 + 2)
    } else {
        // The way back out matters most, and the rest can be read elsewhere.
        more.truncate(1);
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

/// Where the parts of the question of what to start go.
struct SpawnAreas {
    all: Rect,
    /// One for each agent offered, then the choice to continue.
    agents: Vec<Rect>,
    resume: Rect,
    run: Rect,
    dir: Rect,
    worktree: Rect,
    branch: Rect,
    list: Rect,
    /// The first directory shown.
    top: usize,
}

const WITH: &str = "with ";
const RESUME: &str = "[ ] continue last session";
const GIT: &str = "git  ";
const WORKTREE: &str = "[ ] new worktree";

fn spawn_areas(area: Rect, prompt: &SpawnPrompt) -> SpawnAreas {
    let all = centred(area, 84, area.height * 6 / 10);
    let [with, run, dir, git, _, list] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .areas(within(all));

    let mut x = with.x.saturating_add(WITH.width() as u16);
    let mut next = |width: usize| {
        let width = width as u16;
        let at = Rect { x, width, ..with }.intersection(with);
        x = x.saturating_add(width + 1);
        at
    };
    let agents = prompt
        .agents()
        .iter()
        .map(|a| next(a.width() + 2))
        .collect();
    let resume = next(if prompt.can_resume() {
        RESUME.width()
    } else {
        0
    });
    let [_, worktree, branch] = Layout::horizontal([
        Constraint::Length(GIT.width() as u16),
        Constraint::Length(WORKTREE.width() as u16),
        Constraint::Min(0),
    ])
    .areas(git);
    let n = prompt.visible().len();
    SpawnAreas {
        all,
        agents,
        resume,
        run,
        dir,
        worktree,
        branch,
        list,
        top: scrolled_to(prompt.selected_index(), n, list.height.into()),
    }
}

/// What is at this place while choosing what to start.
pub fn spawn_hit(area: Rect, prompt: &SpawnPrompt, place: Position) -> Option<SpawnHit> {
    let at = spawn_areas(area, prompt);
    if let Some(i) = at.agents.iter().position(|a| a.contains(place)) {
        return Some(SpawnHit::Agent(i));
    }
    if at.list.contains(place) {
        let i = at.top + usize::from(place.y - at.list.y);
        return (i < prompt.visible().len()).then_some(SpawnHit::Directory(i));
    }
    if at.branch.contains(place) && prompt.worktree().is_none() {
        return None;
    }
    [
        (at.resume, SpawnHit::Resume),
        (at.run, SpawnHit::Field(Field::Command)),
        (at.dir, SpawnHit::Field(Field::Directory)),
        (at.worktree, SpawnHit::Worktree),
        (at.branch, SpawnHit::Field(Field::Branch)),
    ]
    .into_iter()
    .find_map(|(at, hit)| at.contains(place).then_some(hit))
}

fn spawn(frame: &mut Frame, area: Rect, app: &App, prompt: &SpawnPrompt) {
    let theme = app.theme();
    let at = spawn_areas(area, prompt);
    let inner = open(frame, app, at.all, "START A SESSION");
    let (run, dir, list, top) = (at.run, at.dir, at.list, at.top);

    let with = Rect {
        height: inner.height.min(1),
        ..inner
    };
    frame.render_widget(Line::styled(WITH, theme.faint()), with);
    for (agent, at) in prompt.agents().iter().zip(at.agents) {
        let style = if prompt.agent() == Some(agent) {
            theme.badge()
        } else {
            theme.agent(agent)
        };
        frame.render_widget(Line::styled(format!(" {agent} "), style), at);
    }
    let choice = |text: &str, on: bool| {
        if on {
            Line::styled(text.replace("[ ]", "[x]"), theme.strong())
        } else {
            Line::styled(text.to_string(), theme.faint())
        }
    };
    frame.render_widget(choice(RESUME, prompt.resumes()), at.resume);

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
    let mut typed = field("dir  ", prompt.filter(), Field::Directory);
    if prompt.filter().is_empty() {
        typed.push_span(Span::styled(
            " part of a name, or a path from / or ~",
            theme.faint(),
        ));
    }
    frame.render_widget(typed, dir);

    let label = Rect {
        x: inner.x,
        width: at.worktree.x.saturating_sub(inner.x),
        ..at.worktree
    };
    frame.render_widget(Line::styled(GIT, theme.faint()), label);
    let branch = match prompt.worktree() {
        Some(name) => {
            let mut line = field(" on branch ", name, Field::Branch);
            if name.is_empty() {
                let hint = " a new name, or empty for one like claude-1";
                line.push_span(Span::styled(hint, theme.faint()));
            }
            line
        }
        None if prompt.can_branch() => {
            Line::styled(" ^W, apart from other agents' edits", theme.faint())
        }
        None => Line::styled(", only in a Git repository", theme.faint()),
    };
    frame.render_widget(choice(WORKTREE, prompt.worktree().is_some()), at.worktree);
    frame.render_widget(branch, at.branch);

    let visible = prompt.visible();
    let (width, height) = (usize::from(list.width), usize::from(list.height));
    let selected = prompt.selected_index();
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
