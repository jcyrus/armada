//! The whole screen, drawn from made-up sessions and compared with what it
//! looked like last time.
//!
//! After an intended change, `ARMADA_BLESS=1 cargo test -p armada-tui` accepts
//! the new pictures. Read the difference before committing it.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use armada_adapter::Found;
use armada_adapter::activity::{Activity, Limit, Phase, ToolKind, TranscriptEvent, Usage};
use armada_pty::{Geometry, SharedGrid};
use armada_tmux::{LensEvent, Server, Target};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Position;
use ratatui::style::{Color, Modifier};

use super::theme::{Depth, Theme};
use crate::app::{App, Confirm, Mode, Parting};
use crate::fleet::{Discovered, Selection};
use crate::hooks::HookEvent;
use crate::input::KeyDecoder;
use crate::limits::Limits;
use crate::locate::Place;
use crate::repo::{Changes, FileChange, RepoEvent};
use crate::shell::Shell;
use crate::spawn::SpawnPrompt;
use crate::subagents::Subagent;
use crate::timeline::{Entry, Kind};
use crate::worktree::Spent;

const WIDE: (u16, u16) = (233, 48);
const USUAL: (u16, u16) = (114, 48);
const SMALL: (u16, u16) = (80, 24);

fn noon() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(20_000 * 86_400 + 12 * 3600)
}

fn session(agent: &'static str, name: &str, place: Place) -> Discovered {
    let found = Found {
        agent,
        key: name.into(),
        session: Some(name.into()),
        label: name.into(),
        pid: None,
        cwd: Some(PathBuf::from("/work").join(name)),
        status: None,
        needs_you: false,
        busy_since: None,
    };
    Discovered::new(found, place)
}

fn activity(phase: Phase) -> Activity {
    let mut activity = Activity::default();
    let tool = |name: &str| TranscriptEvent::ToolUse {
        name: name.into(),
        kind: ToolKind::classify(name, &serde_json::Value::Null),
    };
    for (name, n) in [("Bash", 40), ("Edit", 12), ("mcp__github__get_pr", 3)] {
        for _ in 0..n {
            activity.apply(&tool(name));
        }
    }
    for hours_ago in [0, 1, 2, 5, 9, 23] {
        activity.apply_all(&[
            TranscriptEvent::At(noon() - Duration::from_secs(hours_ago * 3600)),
            TranscriptEvent::Usage(Usage {
                input_tokens: 90_000,
                output_tokens: 1_000 * (hours_ago + 1),
                ..Default::default()
            }),
        ]);
    }
    activity.hourly.clear();
    for (i, n) in [(0u64, 6_000), (1, 9_000), (2, 1_000), (7, 4_000)] {
        activity.hourly.insert(20_000 * 24 + 12 - i, n);
    }
    activity.model = Some("model-x".into());
    activity.context = Some((90_000, Some(200_000)));
    activity.phase = Some(phase);
    activity.edited.insert("/work/reef/src/ui/mod.rs".into());
    activity
}

fn limit(name: &str, used_percent: u8, hours_left: u64) -> Limit {
    Limit {
        name: name.into(),
        used_percent,
        resets_at: Some(noon() + Duration::from_secs(hours_left * 3600)),
    }
}

/// A cockpit with something of everything in it.
fn staged(size: (u16, u16)) -> App {
    let mut app = App::alone(size, Some(Server::users()));
    app.stopped_at = Some(noon());

    let pane = |id: &str| Place::Pane(id.into());
    app.fleet_mut().set_discovered(vec![
        session("claude", "reef", pane("%1")),
        session("codex", "harbour", pane("%2")),
        session("agy", "lagoon", pane("%3")),
        session(
            "claude",
            "a-name-that-is-far-too-long-for-the-list",
            Place::Elsewhere,
        ),
        session("codex", "\u{6f6e}\u{6c50}", pane("%4")),
    ]);
    app.fleet_mut()
        .set_activity("reef".into(), activity(Phase::Working));
    let mut limited = activity(Phase::Working);
    limited.limits = vec![limit("5h", 16, 2), limit("7d", 91, 50)];
    let mut limits = Limits::staged(&[
        ("claude", "no limits yet"),
        ("codex", "no limits yet"),
        ("agy", "no limits yet"),
    ]);
    limits.update("claude", vec![limit("5h", 34, 4), limit("7d", 2, 158)]);
    limits.update("codex", limited.limits.clone());
    limits.update(
        "agy",
        vec![limit("gemini 5h", 0, 5), limit("gemini 7d", 25, 97)],
    );
    app.set_limits(limits);
    app.fleet_mut().set_activity("harbour".into(), limited);
    app.fleet_mut().apply_hook(&HookEvent::Permission {
        session_id: "reef".into(),
        tool_name: "Bash".into(),
        summary: Some("cargo test --workspace --all-features -- --nocapture".into()),
    });
    app.fleet_mut().apply_hook(&HookEvent::PreToolUse {
        session_id: "harbour".into(),
        tool_name: "Bash".into(),
        summary: Some("pnpm build".into()),
    });
    app.tick();

    for (id, text) in [
        (
            "%1",
            "\x1b[31mred\x1b[0m plain \x1b[44mblue ground\x1b[0m\r\nMay I run this?\r\n> ",
        ),
        ("%2", "building\u{2026}"),
    ] {
        let grid = SharedGrid::with_scrollback(Geometry::new(70, 20), 0);
        grid.sink_bytes(text.as_bytes());
        app.on_lens(LensEvent::Shown {
            target: Target {
                server: Server::users(),
                pane: id.into(),
                back: 0,
            },
            grid,
            oldest: false,
        });
    }
    let file = |path: &str, status, lines| FileChange {
        path: path.into(),
        status,
        lines,
    };
    app.on_repo(RepoEvent::Changes(Changes {
        cwd: "/work/reef".into(),
        root: Some("/work/reef".into()),
        branch: "cockpit".into(),
        files: vec![
            file("src/ui/mod.rs", 'M', Some((42, 7))),
            file("src/old.rs", 'D', Some((0, 90))),
            file("notes/", '?', None),
        ],
    }));
    for (minutes, kind, label, agent, text) in [
        (61, Kind::Began, "harbour", "codex", "started"),
        (12, Kind::Finished, "lagoon", "agy", "All 12 tests pass."),
        (
            3,
            Kind::Risky,
            "harbour",
            "codex",
            "force-push: git push --force",
        ),
        (1, Kind::Working, "harbour", "codex", "working"),
        (
            0,
            Kind::Asked,
            "reef",
            "claude",
            "wants to use Bash: cargo test",
        ),
    ] {
        app.timeline_mut().add(Entry {
            at: noon() - Duration::from_secs(minutes * 60),
            kind,
            key: Some(Selection::Discovered(format!("{agent}:{label}"))),
            label: label.into(),
            agent: agent.into(),
            text: text.into(),
        });
    }
    app
}

fn keys(app: &mut App, bytes: &[u8]) {
    for event in KeyDecoder::new().feed(bytes) {
        app.on_event(&event);
    }
}

fn drawn(app: &App, (cols, rows): (u16, u16)) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(cols, rows)).unwrap();
    terminal.draw(|frame| super::draw(frame, app)).unwrap();
    terminal.backend().buffer().clone()
}

fn text(buffer: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..buffer.area.height {
        let mut line = String::new();
        let mut skip = 0;
        for x in 0..buffer.area.width {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let symbol = buffer[(x, y)].symbol();
            skip = unicode_width::UnicodeWidthStr::width(symbol).saturating_sub(1);
            line.push_str(symbol);
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[track_caller]
fn matches(name: &str, app: &App, size: (u16, u16)) {
    let seen = text(&drawn(app, size));
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/ui/snapshots")
        .join(format!("{name}.txt"));
    if std::env::var_os("ARMADA_BLESS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &seen).unwrap();
    }
    let known = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(seen == known, "{name} looks different now:\n{seen}");
}

#[test]
fn the_cockpit_at_every_size() {
    for (name, size) in [("wide", WIDE), ("usual", USUAL), ("small", SMALL)] {
        matches(name, &staged(size), size);
    }
}

/// Give the selected session subagents: these many running, one that has gone
/// quiet and one that is done.
fn with_subagents(mut app: App, running: u64) -> App {
    let one = |id: String, name: &str, started: u64, written: u64| Subagent {
        id,
        name: name.into(),
        started: noon() - Duration::from_secs(started),
        written: noon() - Duration::from_secs(written),
        done: false,
        tool: Some("Bash".into()),
        doing: Some("cargo test --workspace --all-features".into()),
        tokens: 41_200,
    };
    let mut all: Vec<_> = (0..running)
        .map(|i| one(format!("r{i}"), "Review auth changes", 200 - i, 2))
        .collect();
    all[0].tool = Some("Read".into());
    all[0].doing = Some("/work/reef/src/a/long/way/down/app.rs".into());
    all.push(one("q".into(), "Explore", 900, 400));
    all.push(Subagent {
        done: true,
        ..one(
            "d".into(),
            "Verify the model ids against the documentation",
            900,
            130,
        )
    });
    app.fleet_mut().set_subagents("reef".into(), all);
    app
}

#[test]
fn subagents_are_shown_with_their_session() {
    matches("subagents", &with_subagents(staged(WIDE), 2), WIDE);
    matches("subagents-usual", &with_subagents(staged(USUAL), 2), USUAL);
    let mut app = with_subagents(staged(USUAL), 9);
    keys(&mut app, b"i");
    matches("subagents-many", &app, USUAL);

    // Files are still found under them.
    let app = with_subagents(staged(WIDE), 2);
    let shown = text(&drawn(&app, WIDE));
    let y = shown
        .lines()
        .position(|l| l.contains("src/old.rs"))
        .unwrap();
    let screen = ratatui::layout::Rect::new(0, 0, WIDE.0, WIDE.1);
    let hit = super::hit(&app, screen, Position::new(WIDE.0 - 10, y as u16));
    assert_eq!(hit, Some(super::Hit::File(1)));
}

#[test]
fn narrow_help_keeps_both_quit_commands_visible() {
    let mut app = staged(SMALL);
    keys(&mut app, b"?");
    let help = text(&drawn(&app, SMALL));
    assert!(help.contains("q      quit, leaving agents running"));
    assert!(help.contains("Q      stop every agent and quit"));
}

#[test]
fn every_other_screen() {
    for (name, size, typed) in [
        ("wall", WIDE, &b"w"[..]),
        ("files", USUAL, b"f"),
        ("files-small", SMALL, b"f"),
        ("timeline", USUAL, b"tj"),
        ("details", USUAL, b"i"),
        ("help", USUAL, b"?"),
        ("help-small", SMALL, b"?"),
        ("palette", USUAL, b"\x10ti"),
        ("filter", USUAL, b"/codex"),
        ("typing", USUAL, b"\r"),
        ("zoomed", SMALL, b"\r"),
    ] {
        let mut app = staged(size);
        keys(&mut app, typed);
        if let Mode::Files(_) = app.mode() {
            let lines = "diff --git a/x b/x\n@@ -1 +1,2 @@\n-old\n+new\n+more\n same";
            app.on_repo(RepoEvent::Diff {
                path: "src/ui/mod.rs".into(),
                lines: lines.lines().map(String::from).collect(),
            });
        }
        matches(name, &app, size);
    }
    for (name, size) in [("start", USUAL), ("start-small", SMALL)] {
        let mut app = staged(size);
        asking(&mut app);
        matches(name, &app, size);
    }
    let mut app = staged(USUAL);
    asking(&mut app);
    keys(&mut app, b"\x17");
    matches("start-worktree", &app, USUAL);

    let mut app = staged(USUAL);
    let ignored = [".env", "node_modules/", "target/", "a.log", "b.log"];
    let key = app.fleet().selection().unwrap().clone();
    app.ask_to_confirm(Confirm::Dismiss(Box::new(Parting {
        key,
        label: "reef-claude-1".into(),
        worktree: Spent::staged("/trees/reef-claude-1", "claude-1", &ignored),
    })));
    matches("dismiss", &app, USUAL);

    let mut app = staged(USUAL);
    keys(&mut app, b"q");
    matches("quit", &app, USUAL);
    keys(&mut app, b"n");
    assert!(matches!(app.mode(), Mode::Fleet), "anything but yes stays");
}

/// Give it a shell, with something in it.
fn with_shell(mut app: App) -> App {
    let grid = SharedGrid::with_scrollback(Geometry::new(80, 6), 0);
    grid.sink_bytes(b"~/reef % git status --short\r\n M src/ui/mod.rs\r\n~/reef % ");
    app.set_shell(Shell::staged(grid));
    app
}

#[test]
fn the_shell_shares_the_agents_place_and_gives_it_back() {
    let mut app = with_shell(staged(USUAL));
    keys(&mut app, b"s");
    assert!(matches!(app.mode(), Mode::Shell) && !app.zoomed());
    matches("shell", &app, USUAL);
    assert!(text(&drawn(&app, USUAL)).contains("TIMELINE"));
    // What is typed is the shell's, whatever it means to the cockpit.
    keys(&mut app, b"q");
    assert!(matches!(app.mode(), Mode::Shell));

    keys(&mut app, b"\x1d");
    let shown = text(&drawn(&app, USUAL));
    assert!(matches!(app.mode(), Mode::Fleet) && shown.contains("git status"));
    keys(&mut app, b"S");
    let shown = text(&drawn(&app, USUAL));
    assert!(!shown.contains("SHELL"));

    // The whole screen, from which the way back leads to the agent.
    keys(&mut app, b"Z");
    assert!(app.zoomed());
    matches("shell-zoomed", &app, USUAL);
    keys(&mut app, b"\x1d");
    assert!(!app.zoomed() && !text(&drawn(&app, USUAL)).contains("SHELL"));

    // From the shell, on to whoever needs you.
    keys(&mut app, b"js\x1c");
    assert_eq!(app.fleet().selected_row().unwrap().label, "reef");
    assert!(matches!(app.mode(), Mode::Focus(_)));

    // Among all the terminals there is no place for it.
    let mut app = with_shell(staged(USUAL));
    keys(&mut app, b"w");
    assert!(!text(&drawn(&app, USUAL)).contains("SHELL"));
    keys(&mut app, b"s");
    assert!(app.zoomed());

    let mut app = with_shell(staged(WIDE));
    keys(&mut app, b"s");
    matches("shell-wide", &app, WIDE);

    // Where there is no pane to share, there is only the whole screen.
    let mut app = with_shell(staged(SMALL));
    keys(&mut app, b"s");
    assert!(app.zoomed());
    drawn(&app, SMALL);
}

#[test]
fn an_agent_that_tells_no_limits_says_why() {
    for (name, size) in [("usage-unknown-wide", WIDE), ("usage-unknown", USUAL)] {
        let mut app = staged(size);
        let mut limits = Limits::staged(&[
            ("claude", "armada hooks install"),
            ("codex", "no limits yet"),
            ("agy", "status line is off"),
        ]);
        limits.update("codex", vec![limit("5h", 100, 1)]);
        app.set_limits(limits);
        matches(name, &app, size);
        app.set_limits(Limits::staged(&[]));
        assert!(text(&drawn(&app, size)).contains("No subscription found."));
    }
}

#[test]
fn the_mouse_works_in_the_shell_too() {
    let mut app = with_shell(staged(USUAL));
    // "status" is on the first row of its pane, which starts on row 28.
    keys(&mut app, b"\x1b[<0;49;29M\x1b[<32;54;29M\x1b[<0;54;29m");
    assert_eq!(app.marked().unwrap().text(), "status");
    assert!(matches!(app.mode(), Mode::Fleet), "that was no click");
    keys(&mut app, b"\x1b[<0;50;29M\x1b[<0;50;29m");
    assert!(matches!(app.mode(), Mode::Shell));
    // A click on the agent moves the keyboard there, and back again.
    keys(&mut app, b"\x1b[<0;60;20M\x1b[<0;60;20m");
    assert!(matches!(app.mode(), Mode::Focus(_)));
    keys(&mut app, b"\x1b[<0;50;30M\x1b[<0;50;30m");
    assert!(matches!(app.mode(), Mode::Shell));
}

#[test]
fn nothing_breaks_however_small_the_screen() {
    for cols in [0, 1, 2, 7, 30, 90, 180] {
        for rows in [0, 1, 2, 3, 9, 36] {
            for typed in [
                &b""[..],
                b"w",
                b"f",
                b"t",
                b"i",
                b"?",
                b"n",
                b"\x10",
                b"/",
                b"\r",
                b"z",
                b"x",
                b"s",
                b"Z",
            ] {
                let mut app = with_shell(staged((cols, rows)));
                keys(&mut app, typed);
                drawn(&app, (cols, rows));
                super::hit(
                    &app,
                    ratatui::layout::Rect::new(0, 0, cols, rows),
                    Position::new(1, 1),
                );
            }
        }
    }
}

#[test]
fn an_agents_screen_keeps_its_own_colours_and_ground() {
    let buffer = drawn(&staged(USUAL), USUAL);
    let start = (0..USUAL.0)
        .find(|x| buffer[(*x, 2)].symbol() == "r" && buffer[(*x + 1, 2)].symbol() == "e" && *x > 34)
        .expect("the agent's first line");
    assert_eq!(buffer[(start, 2)].fg, Color::Indexed(1));
    assert_eq!(buffer[(start, 2)].bg, Color::Reset);
    assert_eq!(buffer[(start + 5, 2)].fg, Color::Reset);
    assert_eq!(buffer[(start + 60, 20)].bg, Color::Reset, "below it too");
    assert!(
        matches!(buffer[(1, 1)].bg, Color::Rgb(..)),
        "but not the rest"
    );
}

#[test]
fn without_colour_the_same_is_said_by_weight() {
    let mut app = staged(WIDE);
    let coloured = text(&drawn(&app, WIDE));
    app.set_theme(Theme::new(Depth::None));
    let plain = drawn(&app, WIDE);
    assert_eq!(text(&plain), coloured);

    let terminal = super::layout::areas(plain.area, false).terminal.unwrap();
    for y in 0..WIDE.1 {
        for x in 0..WIDE.0 {
            let cell = &plain[(x, y)];
            if !terminal.contains(Position::new(x, y)) {
                assert_eq!((cell.fg, cell.bg), (Color::Reset, Color::Reset), "{x},{y}");
            }
        }
    }
    assert!(plain[(1, 0)].modifier.contains(Modifier::REVERSED));
}

#[test]
fn what_is_clicked_is_what_is_drawn_there() {
    // Every row, file, event and tile, found by its text and then clicked.
    let find = |buffer: &Buffer, needle: &str, from: Position| {
        let shown = text(buffer);
        shown.lines().enumerate().find_map(|(y, line)| {
            let at = line.char_indices().enumerate();
            let mut hits = at.filter(|(_, (byte, _))| line[*byte..].starts_with(needle));
            let x = hits.find(|(x, _)| *x >= usize::from(from.x))?.0;
            (y >= usize::from(from.y)).then_some((x + 1, y + 1))
        })
    };
    let click = |app: &mut App, needle: &str, from: Position| {
        let (x, y) = find(&drawn(app, WIDE), needle, from).expect(needle);
        keys(app, format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m").as_bytes());
    };
    let selected = |app: &App| app.fleet().selected_row().unwrap().label.to_string();

    let mut app = staged(WIDE);
    click(&mut app, "harbour", Position::new(0, 1));
    assert_eq!(selected(&app), "harbour");
    click(&mut app, "wants to use Bash", Position::new(0, 38));
    assert_eq!(selected(&app), "reef", "by its line in the timeline");
    // Past an event that is only listed in the whole timeline.
    click(&mut app, "All 12 tests", Position::new(0, 38));
    assert_eq!(selected(&app), "lagoon");
    keys(&mut app, b"g");

    click(&mut app, "src/old.rs", Position::new(180, 1));
    assert!(matches!(app.mode(), Mode::Files(f) if f.selected == 1));
    keys(&mut app, b"\x1b[<65;1;5M\x1b[<64;1;5M");
    click(&mut app, "notes/", Position::new(0, 1));
    assert!(matches!(app.mode(), Mode::Files(f) if f.selected == 2));

    let mut app = staged(WIDE);
    click(&mut app, "May I run", Position::new(38, 1));
    assert!(matches!(app.mode(), Mode::Focus(_)));

    let mut app = staged(WIDE);
    keys(&mut app, b"w");
    click(&mut app, "building", Position::new(0, 1));
    assert_eq!(selected(&app), "harbour");
    assert!(!app.zoomed());
    click(&mut app, "building", Position::new(0, 1));
    assert!(app.zoomed(), "a second click goes in");
    keys(&mut app, b"\x1d");
    assert!(app.in_wall() && !app.zoomed(), "and out leads back");
}

fn asking(app: &mut App) {
    let dirs = ["reef", "harbour", "lagoon/deep"].map(|d| PathBuf::from("/work").join(d));
    let agents = ["claude", "codex", "agy", "zsh"].map(String::from).to_vec();
    let prompt = SpawnPrompt::new(dirs.to_vec(), agents);
    app.ask(prompt.with_repos(|dir| dir.ends_with("reef")));
}

#[test]
fn transcript_is_read_only_and_closes_to_the_fleet() {
    let mut app = App::alone(USUAL, Some(Server::users()));
    app.fleet_mut()
        .set_discovered(vec![session("codex", "harbour", Place::Elsewhere)]);
    app.tick();
    keys(&mut app, b"T");
    assert!(text(&drawn(&app, USUAL)).contains("CODEX MESSAGES"));
    keys(&mut app, b"\x1b[<64;30;10M\x1b[5~\r");
    assert!(matches!(app.mode(), Mode::Transcript(_)));
    assert_eq!(app.back(), 0);
    keys(&mut app, b"T");
    assert!(matches!(app.mode(), Mode::Fleet));
}

#[test]
fn codex_without_tmux_history_points_to_the_transcript() {
    let mut app = App::alone(USUAL, Some(Server::users()));
    app.fleet_mut()
        .set_discovered(vec![session("codex", "harbour", Place::Pane("%2".into()))]);
    app.tick();
    keys(&mut app, b"\x1b[5~");
    assert!(app.back() > 0);
    app.on_lens(LensEvent::Shown {
        target: Target {
            server: Server::users(),
            pane: "%2".into(),
            back: 0,
        },
        grid: SharedGrid::with_scrollback(Geometry::new(70, 20), 0),
        oldest: true,
    });
    assert_eq!(app.back(), 0);
    assert!(app.status().unwrap().contains("Ctrl-T"));
}

#[test]
fn what_to_start_can_be_chosen_with_the_mouse() {
    for size in [WIDE, USUAL, SMALL] {
        let mut app = staged(size);
        let click = |app: &mut App, needle: &str| {
            let shown = text(&drawn(app, size));
            let (y, line) = shown
                .lines()
                .enumerate()
                .filter(|(y, _)| *y > 0)
                .find(|(_, line)| line.contains(needle))
                .expect(needle);
            // The last on its line, as the dialog may lie over the fleet.
            let x = unicode_width::UnicodeWidthStr::width(&line[..line.rfind(needle).unwrap()]);
            let at = format!("{};{}", x + 1, y + 1);
            keys(app, format!("\x1b[<0;{at}M\x1b[<0;{at}m").as_bytes());
        };
        let command = |app: &App| match app.mode() {
            Mode::Spawn(p) => (p.command().to_string(), p.selected_index()),
            _ => panic!("not choosing"),
        };
        click(&mut app, "+ new session");
        assert!(matches!(app.mode(), Mode::Spawn(_)), "{size:?}");

        asking(&mut app);
        click(&mut app, " codex ");
        assert_eq!(command(&app).0, "codex --no-alt-screen");
        click(&mut app, "] continue last");
        assert_eq!(command(&app).0, "codex resume --last --no-alt-screen");
        click(&mut app, " zsh ");
        assert_eq!(command(&app).0, "zsh");
        assert!(!text(&drawn(&app, size)).contains("] continue last"));
        click(&mut app, "] new worktree");
        keys(&mut app, b"tide");
        let shown = text(&drawn(&app, size));
        assert!(shown.contains("[x] new worktree on branch tide"));
        click(&mut app, "dir  ");
        keys(&mut app, b"e");
        click(&mut app, "on branch");
        keys(&mut app, b"s");
        assert!(text(&drawn(&app, size)).contains("on branch tides"));
        click(&mut app, "dir  ");
        keys(&mut app, b"\x7f");
        click(&mut app, "lagoon/deep");
        assert!(text(&drawn(&app, size)).contains("only in a Git repository"));
        assert_eq!(command(&app).1, 2);
    }
}

#[test]
fn text_is_marked_by_dragging_and_a_click_still_goes_in() {
    let shown = |app: &App| {
        let buffer = drawn(app, USUAL);
        let mut lit = String::new();
        for y in 1..39 {
            for x in 35..110 {
                let cell = &buffer[(x, y)];
                if cell.modifier.contains(Modifier::REVERSED) {
                    lit.push_str(cell.symbol());
                }
            }
        }
        lit
    };
    let output = |app: &mut App, bytes: &[u8]| {
        let key = app.fleet().selection().unwrap().clone();
        app.screen(&key).unwrap().sink_bytes(bytes);
        app.tick();
    };
    for zoomed in [false, true] {
        let mut app = staged(USUAL);
        // "May" is on the second row, in from the border unless zoomed.
        let (x, y) = if zoomed { (1, 3) } else { (36, 4) };
        if zoomed {
            keys(&mut app, b"z");
        }
        let at = |button: u16, x: u16, end: char| format!("\x1b[<{button};{x};{y}{end}");
        keys(&mut app, at(0, x, 'M').as_bytes());
        keys(&mut app, at(32, x + 4, 'M').as_bytes());
        // What is written meanwhile does not move what is being marked.
        output(&mut app, b"\x1b[1;1H\x1b[2JSomething else");
        assert_eq!(app.marked().unwrap().text(), "May I");
        assert!(text(&drawn(&app, USUAL)).contains("May I run this?"));
        output(&mut app, b"\x1b[2;1HMay I run this?");
        keys(&mut app, at(0, x + 4, 'm').as_bytes());
        assert_eq!(matches!(app.mode(), Mode::Focus(_)), zoomed);
        assert!(text(&drawn(&app, USUAL)).contains("Something else"));
        if !zoomed {
            assert_eq!(shown(&app), "May I");
        }
        output(&mut app, b"\x1b[4;1Hmore");
        assert!(app.marked().is_some(), "still there");
        output(&mut app, b"\x1b[2;1HNow");
        assert!(app.marked().is_none(), "written over");
    }

    let mut app = staged(USUAL);
    keys(&mut app, b"\x1b[<0;36;4M");
    assert!(matches!(app.mode(), Mode::Fleet), "not until it comes up");
    keys(&mut app, b"\x1b[<0;36;4m");
    assert!(matches!(app.mode(), Mode::Focus(_)));
    assert!(app.marked().is_none());
    // Dragging works while typing too, and a key puts it away.
    keys(&mut app, b"\x1b[<0;36;4M\x1b[<32;38;4M\x1b[<0;38;4m");
    assert_eq!(app.marked().unwrap().text(), "May");
    keys(&mut app, b"\x1b[C");
    assert!(app.marked().is_none());
}

#[test]
fn typing_goes_on_in_the_next_session_that_needs_you() {
    let typing_into = |app: &App| match app.mode() {
        Mode::Focus(Selection::Discovered(key)) => key.clone(),
        _ => panic!("not typing"),
    };
    for (enter, zoomed) in [(b"j\r", false), (b"jz", true)] {
        let mut app = staged(USUAL);
        keys(&mut app, enter);
        assert!(typing_into(&app).contains("harbour"));
        keys(&mut app, b"\x1c");
        assert!(typing_into(&app).contains("reef"));
        assert_eq!(app.zoomed(), zoomed);
        // Nobody else does, so it stays, and says so.
        keys(&mut app, b"\x1c");
        assert!(typing_into(&app).contains("reef"));
        assert!(app.status().unwrap().contains("nothing else"));
        keys(&mut app, b"\x1b[C");
        assert_eq!(app.status(), None);
    }

    // Even if it is filtered out.
    let mut app = staged(USUAL);
    keys(&mut app, b"/harbour\r\r\x1c");
    assert!(typing_into(&app).contains("reef"));
}

/// The sessions in the README's pictures: nobody's real ones.
fn showcase(size: (u16, u16)) -> App {
    let mut app = App::alone(size, Some(Server::users()));
    app.set_theme(Theme::new(Depth::True).on(GROUND));
    app.stopped_at = Some(noon());
    let sessions = [
        ("claude", "tide-tables"),
        ("codex", "harbour-api"),
        ("agy", "lighthouse"),
        ("claude", "kelp-forest"),
        ("codex", "moorings"),
        ("agy", "chart-room"),
    ];
    let found = sessions.iter().zip(1..).map(|((agent, name), i)| {
        let mut found = session(agent, name, Place::Pane(format!("%{i}")));
        found.cwd = Some(PathBuf::from("/work").join(name));
        found
    });
    app.fleet_mut().set_discovered(found.collect());
    for (_, name) in &sessions[..4] {
        let mut busy = activity(Phase::Working);
        busy.edited.clear();
        busy.edited
            .insert("/work/tide-tables/src/predict.rs".into());
        app.fleet_mut().set_activity(name.to_string(), busy);
    }
    app.fleet_mut().apply_hook(&HookEvent::Permission {
        session_id: "tide-tables".into(),
        tool_name: "Bash".into(),
        summary: Some("cargo test --workspace".into()),
    });
    for (name, does) in [
        ("harbour-api", "pnpm test --filter berths"),
        ("kelp-forest", "rg -n 'fn grow' src"),
    ] {
        app.fleet_mut().apply_hook(&HookEvent::PreToolUse {
            session_id: name.into(),
            tool_name: "Bash".into(),
            summary: Some(does.into()),
        });
    }
    app.fleet_mut()
        .set_asking([("lighthouse".into(), "Run this command?".into())].into());
    app.tick();

    const ASKS: &str = "\x1b[1m> Spring tides are an hour out in March. Fix it.\x1b[0m\n\n\
        \x1b[36m*\x1b[0m The offset is applied twice when the clocks change. I moved it into\n  \
        \x1b[36mpredict()\x1b[0m and added a test for the changeover weekend.\n\n\
        \x1b[2m  src/predict.rs\x1b[0m\n  \
        \x1b[31m- let t = station.offset(day) + clock.offset(day);\x1b[0m\n  \
        \x1b[32m+ let t = station.offset(day);\x1b[0m\n\n\
        \x1b[1mRun the tests?\x1b[0m\n  \x1b[2mcargo test --workspace\x1b[0m\n\n\
        \x1b[36m> 1. Yes\n\x1b[0m  2. Yes, and don't ask again for cargo test\n  3. No\n";
    let screens = [
        ASKS,
        "\x1b[1m> Berths can be booked twice\x1b[0m\n\nAdded a unique index on (berth, tide).\n\n\
         \x1b[2m$ pnpm test --filter berths\x1b[0m\n \x1b[32mok\x1b[0m books a free berth\n \
         \x1b[32mok\x1b[0m refuses a taken one\n \x1b[33m..\x1b[0m frees it at low water\n",
        "\x1b[1m> Dim the lamp by day\x1b[0m\n\nThe schedule needs a new dependency.\n\n\
         Run this command?\n\x1b[35m> 1. Yes, run command\x1b[0m\n  2. No, cancel\n",
        "\x1b[1m> Why does growth stall at 20 m?\x1b[0m\n\nLooking for where light is attenuated.\n\n\
         \x1b[2m$ rg -n 'fn grow' src\x1b[0m\nsrc/frond.rs:\x1b[32m88\x1b[0m: fn grow(&mut self)\n",
        "\x1b[1m> Document the mooring plan\x1b[0m\n\nWrote docs/moorings.md, with a diagram of\n\
         the inner basin.\n\n>\n",
        "\x1b[1m> Import the 2026 charts\x1b[0m\n\nAll 214 charts imported. Three had no scale\n\
         and are listed in import.log.\n\n>\n",
    ];
    for (screen, i) in screens.iter().zip(1..) {
        let rows = screen.lines().count() as u16 + 1;
        let grid = SharedGrid::with_scrollback(Geometry::new(110, rows), 0);
        grid.sink_bytes(screen.replace('\n', "\r\n").as_bytes());
        app.on_lens(LensEvent::Shown {
            target: Target {
                server: Server::users(),
                pane: format!("%{i}"),
                back: 0,
            },
            grid,
            oldest: false,
        });
    }
    let file = |path: &str, status, lines| FileChange {
        path: path.into(),
        status,
        lines: Some(lines),
    };
    let mut limits = Limits::staged(&[("claude", ""), ("codex", ""), ("agy", "")]);
    limits.update("claude", vec![limit("5h", 62, 2), limit("7d", 38, 96)]);
    limits.update("codex", vec![limit("5h", 17, 4), limit("7d", 91, 50)]);
    limits.update(
        "agy",
        vec![limit("gemini 5h", 8, 3), limit("gemini 7d", 25, 97)],
    );
    app.set_limits(limits);
    app.on_repo(RepoEvent::Changes(Changes {
        cwd: "/work/tide-tables".into(),
        root: Some("/work/tide-tables".into()),
        branch: "fix-march".into(),
        files: vec![
            file("src/predict.rs", 'M', (14, 9)),
            file("src/clock.rs", 'M', (2, 6)),
            file("tests/changeover.rs", 'A', (31, 0)),
        ],
    }));
    for (minutes, kind, label, agent, text) in [
        (
            31,
            Kind::Finished,
            "chart-room",
            "agy",
            "All 214 charts imported.",
        ),
        (
            18,
            Kind::Finished,
            "moorings",
            "codex",
            "Wrote docs/moorings.md.",
        ),
        (
            7,
            Kind::Risky,
            "harbour-api",
            "codex",
            "sql-drop: drop index berth_tide",
        ),
        (2, Kind::Asked, "lighthouse", "agy", "Run this command?"),
        (
            0,
            Kind::Asked,
            "tide-tables",
            "claude",
            "wants to use Bash: cargo test --workspace",
        ),
    ] {
        app.timeline_mut().add(Entry {
            at: noon() - Duration::from_secs(minutes * 60),
            kind,
            key: None,
            label: label.into(),
            agent: agent.into(),
            text: text.into(),
        });
    }
    app
}

/// The background of the terminal in the pictures.
const GROUND: (u8, u8, u8) = (0x0b, 0x0f, 0x14);

/// A screen as a picture. Every run of text is held to its own columns, so that
/// it lines up whatever font it is shown in.
fn svg(buffer: &Buffer) -> String {
    use std::fmt::Write;
    use unicode_width::UnicodeWidthStr;

    let (r, g, b) = GROUND;
    let bare: &str = &format!("#{r:02x}{g:02x}{b:02x}");
    const INK: &str = "#c9d4df";
    let colour = |c: Color, other: &str| match c {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Indexed(i) => {
            const ANSI: [&str; 8] = [
                "#5c6773", "#f06a6f", "#86d17a", "#ffcf6b", "#6cb6ff", "#c39bff", "#5fd7d0", INK,
            ];
            ANSI[usize::from(i % 8)].into()
        }
        _ => other.into(),
    };
    let (w, h) = (buffer.area.width, buffer.area.height);
    let (mut grounds, mut runs) = (String::new(), String::new());
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let first = &buffer[(x, y)];
            let style = (first.fg, first.bg, first.modifier);
            let (start, mut run) = (x, String::new());
            while x < w {
                let cell = &buffer[(x, y)];
                // Words a gap apart are placed by themselves: spaces shrink.
                let gap = run.ends_with("  ") && cell.symbol() != " ";
                if (cell.fg, cell.bg, cell.modifier) != style || gap {
                    break;
                }
                run.push_str(cell.symbol());
                x += cell.symbol().width().max(1) as u16;
            }
            let (left, wide) = (start * 8, (x - start) * 8);
            let (mut ink, mut ground) = (colour(style.0, INK), colour(style.1, bare));
            if style.2.contains(Modifier::REVERSED) {
                std::mem::swap(&mut ink, &mut ground);
            }
            if ground != bare {
                let top = y * 17;
                writeln!(
                    grounds,
                    r#"<path fill="{ground}" d="M{left} {top}h{wide}v17h-{wide}z"/>"#
                )
                .unwrap();
            }
            // Spaces at either end would be stretched along with the text.
            let text = run.trim_end();
            let lead = text.width() - text.trim_start().width();
            let text = text.trim_start();
            if text.is_empty() {
                continue;
            }
            let bold = style.2.contains(Modifier::BOLD);
            let dim = style.2.contains(Modifier::DIM);
            writeln!(
                runs,
                r#"<text x="{}" y="{}" textLength="{}" fill="{ink}"{}{}>{}</text>"#,
                usize::from(left) + lead * 8,
                y * 17 + 13,
                text.width() * 8,
                if bold { r#" font-weight="700""# } else { "" },
                if dim { r#" opacity=".6""# } else { "" },
                text.replace('&', "&amp;").replace('<', "&lt;"),
            )
            .unwrap();
        }
    }
    let (w, h) = (w * 8, h * 17);
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}" height="{h}" font-family="ui-monospace,Menlo,Consolas,'DejaVu Sans Mono',monospace" font-size="13.3" shape-rendering="crispEdges" xml:space="preserve">
<rect width="{w}" height="{h}" fill="{bare}"/>
{grounds}{runs}</svg>
"#
    )
}

#[test]
fn the_pictures_in_the_readme_are_up_to_date() {
    const SIZE: (u16, u16) = (184, 42);
    for (name, typed) in [("cockpit", &b""[..]), ("wall", b"w")] {
        let mut app = showcase(SIZE);
        keys(&mut app, typed);
        let picture = svg(&drawn(&app, SIZE));
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs")
            .join(format!("{name}.svg"));
        if std::env::var_os("ARMADA_BLESS").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &picture).unwrap();
        }
        let known = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(picture == known, "docs/{name}.svg is out of date");
    }
}
