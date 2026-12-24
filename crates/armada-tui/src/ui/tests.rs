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
use crate::app::{App, Mode};
use crate::fleet::{Discovered, Selection};
use crate::hooks::HookEvent;
use crate::input::KeyDecoder;
use crate::locate::Place;
use crate::repo::{Changes, FileChange, RepoEvent};
use crate::timeline::{Entry, Kind};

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
    let hour = Duration::from_secs(3600);
    limited.limits = [(hour * 5, 16), (hour * 168, 91)]
        .map(|(window, used_percent)| Limit {
            window,
            used_percent,
        })
        .to_vec();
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
            ] {
                let mut app = staged((cols, rows));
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

    let terminal = super::layout::areas(plain.area).terminal.unwrap();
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
