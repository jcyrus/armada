//! Against a real tmux, on sockets of their own.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use armada_core::{ExitReason, Geometry};
use armada_pty::{SharedGrid, Vessel};
use armada_tmux::{KeyInput, Lens, LensEvent, NewSession, Server, Target};

struct Fixture {
    server: Server,
    name: String,
    dir: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let name = format!("armada-test-{tag}-{}", std::process::id());
        let dir = PathBuf::from("/tmp").join(&name);
        let server = Server::private(&name, &dir).expect("tmux must be installed");
        Self { server, name, dir }
    }

    fn start(&self, name: &str, argv: &[&str]) {
        let argv: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
        self.server
            .start(&NewSession {
                name,
                label: "my | project;",
                command: "the command",
                agent_session: Some("sid-1"),
                cwd: Path::new("/"),
                argv: &argv,
                geometry: Geometry::new(60, 10),
                stays: true,
            })
            .expect("start a session");
    }

    fn target(&self, name: &str) -> Target {
        Target {
            server: self.server.clone(),
            pane: format!("={name}:"),
            back: 0,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::process::Command::new("tmux")
            .args(["-L", &self.name, "kill-server"])
            .output();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_session_without_a_command_is_not_listed_and_goes_when_it_ends() {
    let f = Fixture::new("unlisted");
    f.start("agent", &["cat"]);
    let argv = ["sh", "-c", "read line"].map(String::from);
    f.server
        .start(&NewSession {
            name: "shell",
            label: "shell",
            command: "",
            agent_session: None,
            cwd: Path::new("/"),
            argv: &argv,
            geometry: Geometry::new(60, 6),
            stays: false,
        })
        .unwrap();
    let names: Vec<String> = f.server.hosted().into_iter().map(|h| h.name).collect();
    assert_eq!(names, ["agent"]);
    assert!(
        f.server
            .tty("shell")
            .is_some_and(|t| t.starts_with("/dev/"))
    );
    assert!(f.server.is_in(&format!("/tmp/tmux-1/{},12,0", f.name)));
    assert!(!f.server.is_in("/tmp/tmux-1/default,12,0") && !f.server.is_in(""));
    assert_eq!(f.server.tty("shel"), None, "only by its whole name");

    let mut client = Vessel::spawn_with_grid(f.server.client("shell", Geometry::new(60, 6)))
        .unwrap()
        .0;
    eventually("a client", || {
        let _ = client.write_input(b"\r");
        f.server.tty("shell").is_none()
    });
    assert!(client.wait(Duration::from_secs(5)).is_some());
}

fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn lens() -> (Lens, Receiver<LensEvent>) {
    let (tx, rx) = mpsc::channel();
    (Lens::spawn(move |e| drop(tx.send(e))).unwrap(), rx)
}

/// The grid that the first pane shown is drawn in.
fn first_shown(events: &Receiver<LensEvent>) -> SharedGrid {
    match events.recv_timeout(Duration::from_secs(5)) {
        Ok(LensEvent::Shown { grid, .. }) => grid,
        other => panic!("nothing shown: {other:?}"),
    }
}

#[test]
fn a_session_outlives_its_client_and_keeps_its_details() {
    let fx = Fixture::new("outlive");
    fx.start("one", &["sh", "-c", "echo hello-from-$0; cat", "a;"]);

    let spec = fx.server.client("one", Geometry::new(60, 10));
    let (client, grid) = Vessel::spawn_with_grid(spec).unwrap();
    eventually("the client shows the session", || {
        grid.contents().contains("hello-from-a;")
    });
    drop(client);

    let hosted = fx.server.hosted();
    assert_eq!(hosted.len(), 1);
    assert_eq!(hosted[0].name, "one");
    assert_eq!(hosted[0].label, "my | project;");
    assert_eq!(hosted[0].command, "the command");
    assert_eq!(hosted[0].agent_session.as_deref(), Some("sid-1"));
    assert_eq!(hosted[0].cwd, Path::new("/"));
    assert_eq!(hosted[0].exit, None);

    // A second client, as after a restart, finds the same screen.
    let spec = fx.server.client("one", Geometry::new(60, 10));
    let (_client, grid) = Vessel::spawn_with_grid(spec).unwrap();
    eventually("the screen is still there", || {
        grid.contents().contains("hello-from-a;")
    });
}

#[test]
fn an_exit_is_reported_until_the_session_is_killed() {
    let fx = Fixture::new("exit");
    fx.start("one", &["sh", "-c", "exit 3"]);
    eventually("the exit code is reported", || {
        fx.server.hosted().first().and_then(|h| h.exit) == Some(ExitReason::Code(3))
    });
    fx.server.kill("one").unwrap();
    assert!(fx.server.hosted().is_empty());
}

#[test]
fn the_lens_shows_types_and_pastes_without_resizing() {
    let fx = Fixture::new("lens");
    // Without echo, so `cat` repeating a line cannot land amid the next one.
    fx.start("one", &["sh", "-c", "stty -echo; echo ready; cat"]);
    let (mut lens, events) = lens();
    let target = fx.target("one");
    lens.look(vec![target.clone()]);
    let grid = first_shown(&events);
    eventually("the program is ready", || grid.contents().contains("ready"));

    lens.send(
        &target.server,
        &target.pane,
        vec![
            KeyInput::Raw("typed é; ".into()),
            KeyInput::Paste("pasted 你好;\nsecond".into()),
            KeyInput::Raw(b"!\r".to_vec()),
        ],
    );
    eventually("everything arrives in order", || {
        let screen = grid.contents();
        screen.contains("typed é; pasted 你好;") && screen.contains("second!")
    });
    assert_eq!(grid.geometry(), Geometry::new(60, 10));
    assert!(
        fx.server.panes().len() == 1,
        "looking must not add anything to the server"
    );
}

#[test]
fn the_lens_looks_back_no_further_than_there_is_history() {
    let fx = Fixture::new("back");
    fx.start("one", &["sh", "-c", "seq -f 'n%g.' 1 50; cat"]);
    let (mut lens, events) = lens();
    let mut target = fx.target("one");
    lens.look(vec![target.clone()]);
    let grid = first_shown(&events);
    eventually("the tail is shown", || grid.contents().contains("n50."));

    target.back = 10_000;
    lens.look(vec![target]);
    eventually("the start is shown", || {
        let screen = grid.contents();
        screen.contains("n1.") && !screen.contains("n50.")
    });
    let shown = events.try_iter().last();
    assert!(
        matches!(&shown, Some(LensEvent::Shown { target, oldest: true, .. }) if target.back > 0 && target.back < 50),
        "{shown:?}"
    );
}

#[test]
fn a_closed_pane_is_reported_lost() {
    let fx = Fixture::new("lost");
    fx.start("one", &["cat"]);
    let (mut lens, events) = lens();
    lens.look(vec![fx.target("one")]);
    eventually("it is shown first", || {
        matches!(events.try_recv(), Ok(LensEvent::Shown { .. }))
    });
    fx.server.kill("one").unwrap();
    eventually("then lost", || {
        matches!(events.try_recv(), Ok(LensEvent::Lost(_)))
    });
}

#[test]
fn several_panes_are_shown_at_once_even_as_one_closes() {
    let fx = Fixture::new("several");
    for name in ["one", "two", "three"] {
        fx.start(name, &["sh", "-c", &format!("echo I-am-{name}; cat")]);
    }
    let (mut lens, events) = lens();
    lens.look(["one", "two", "three"].map(|n| fx.target(n)).to_vec());

    let mut grids = HashMap::new();
    eventually("each has a screen of its own", || {
        for event in events.try_iter() {
            if let LensEvent::Shown { target, grid, .. } = event {
                grids.insert(target.pane, grid);
            }
        }
        ["one", "two", "three"].iter().all(|n| {
            let grid = grids.get(&fx.target(n).pane);
            grid.is_some_and(|g| g.contents().trim() == format!("I-am-{n}"))
        })
    });

    fx.server.kill("two").unwrap();
    eventually("only that one is lost", || {
        events
            .try_iter()
            .any(|e| matches!(e, LensEvent::Lost(t) if t.pane == fx.target("two").pane))
    });
    let three = fx.target("three");
    lens.send(
        &three.server,
        &three.pane,
        vec![KeyInput::Raw(b"more\r".to_vec())],
    );
    eventually("the others are still followed", || {
        grids[&three.pane].contents().contains("more")
    });
}
