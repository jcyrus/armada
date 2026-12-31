//! The cockpit end to end: the real binary, in a real terminal, on a real tmux.
//!
//! It is driven as a vessel through Armada's own PTY layer, which is the only
//! way to exercise the terminal handling.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use armada_pty::{Geometry, SharedGrid, Vessel, VesselSpec};

const COLS: u16 = 140;
const ROWS: u16 = 30;
const STEP_OUT: &[u8] = b"\x1d";

/// A home, hook socket and tmux servers of its own.
///
/// Without this the cockpit under test would show the developer's real
/// sessions, type into them, and take over their cockpit's hooks.
struct Sandbox {
    dir: PathBuf,
    tmux: String,
}

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmux = format!("armada-it-{}-{n}", std::process::id());
        let dir = PathBuf::from("/tmp").join(&tmux);
        std::fs::create_dir_all(dir.join("Projects/demo")).expect("create a sandbox");
        Self { dir, tmux }
    }

    /// Where the pretend user's own tmux server listens.
    fn users_socket(&self) -> String {
        self.dir.join("user.sock").to_string_lossy().into_owned()
    }

    fn users_tmux(&self, args: &[&str]) -> String {
        let out = Command::new("tmux")
            .args(["-f", "/dev/null", "-S", &self.users_socket()])
            .args(args)
            .env_remove("TMUX")
            .output()
            .expect("run tmux");
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn cockpit_with(&self, tmux: &str) -> Cockpit {
        self.cockpit_of(tmux, ROWS)
    }

    /// One with room for the timeline, and for the shell below an agent.
    fn tall_cockpit(&self) -> Cockpit {
        self.cockpit_of(&self.tmux, 40)
    }

    fn own_tmux(&self, args: &[&str]) -> String {
        let out = Command::new("tmux")
            .args(["-L", &self.tmux])
            .args(args)
            .output()
            .expect("run tmux");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn cockpit_of(&self, tmux: &str, rows: u16) -> Cockpit {
        let spec = VesselSpec::new(env!("CARGO_BIN_EXE_armada"))
            .geometry(Geometry::new(COLS, rows))
            .cwd(self.dir.join("Projects/demo"))
            .env("HOME", self.dir.to_string_lossy())
            .env("SHELL", "/bin/sh")
            .env("PATH", self.path_with_a_clipboard())
            .env("SSH_CONNECTION", "")
            .env("SSH_TTY", "")
            .env("ARMADA_SOCKET_DIR", self.dir.join("s").to_string_lossy())
            .env("ARMADA_TMUX", tmux)
            .env("TMUX", format!("{},1,0", self.users_socket()));
        let (vessel, grid) = Vessel::spawn_with_grid(spec).expect("spawn the cockpit");
        let cockpit = Cockpit { vessel, grid };
        cockpit.expect("FLEET");
        cockpit
    }

    /// Programs that keep what is copied in a file, ahead of the real ones.
    fn path_with_a_clipboard(&self) -> String {
        use std::os::unix::fs::PermissionsExt;

        let bin = self.dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for name in ["pbcopy", "wl-copy"] {
            let script = format!(
                "#!/bin/sh\ncat > '{0}.new' && mv '{0}.new' '{0}'\n",
                self.dir.join("clipboard").display()
            );
            std::fs::write(bin.join(name), script).unwrap();
            std::fs::set_permissions(bin.join(name), PermissionsExt::from_mode(0o755)).unwrap();
        }
        format!("{}:{}", bin.display(), std::env::var("PATH").unwrap())
    }

    fn cockpit(&self) -> Cockpit {
        self.cockpit_with(&self.tmux)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        for select in [["-L", &self.tmux], ["-S", &self.users_socket()]] {
            let _ = Command::new("tmux")
                .args(select)
                .arg("kill-server")
                .output();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Cockpit {
    vessel: Vessel,
    grid: SharedGrid,
}

impl Cockpit {
    fn keys(&mut self, bytes: &[u8]) {
        self.vessel.write_input(bytes).unwrap();
    }

    #[track_caller]
    fn until(&self, what: &str, check: impl Fn(&str) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !check(&self.grid.contents()) {
            assert!(
                Instant::now() < deadline,
                "never happened: {what}\n{}",
                self.grid.contents()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[track_caller]
    fn expect(&self, text: &str) {
        self.until(text, |s| s.contains(text));
    }

    #[track_caller]
    fn expect_gone(&self, text: &str) {
        self.until(&format!("no {text}"), |s| !s.contains(text));
    }

    /// Turn the wheel up over the last place that says `text`.
    #[track_caller]
    fn wheel_over(&mut self, text: &str) {
        self.expect(text);
        let screen = self.grid.contents();
        let (y, x) = screen
            .lines()
            .enumerate()
            .filter_map(|(y, line)| Some((y + 1, line[..line.rfind(text)?].chars().count() + 1)))
            .last()
            .unwrap();
        self.keys(format!("\x1b[<64;{x};{y}M").as_bytes());
    }

    fn replace_command(&mut self, command: &str) {
        self.keys(b"\t");
        // Clear even the longest default when Codex is first on PATH.
        self.keys(&[0x7f; "codex --no-alt-screen".len()]);
        self.keys(command.as_bytes());
    }

    /// Start `command` in the first directory offered, and step out of it.
    #[track_caller]
    fn start(&mut self, command: &str) {
        self.start_typing(command);
        self.keys(STEP_OUT);
        self.expect("? help");
    }

    /// Start `command`, which leaves the keyboard in it.
    #[track_caller]
    fn start_typing(&mut self, command: &str) {
        self.keys(b"n");
        self.expect("START A");
        self.replace_command(command);
        self.expect(&format!("run  {command}"));
        self.keys(b"\r");
        self.expect(&format!("\u{b7} {command}"));
        self.expect("back to the fleet");
    }

    #[track_caller]
    fn quits(mut self) {
        self.keys(b"q");
        self.expect("Quit Armada?");
        self.ends_with(b"y");
    }

    #[track_caller]
    fn ends_with(mut self, keys: &[u8]) {
        self.keys(keys);
        let reason = self
            .vessel
            .wait(Duration::from_secs(5))
            .expect("the cockpit should exit");
        assert!(reason.is_clean(), "cockpit exited badly: {reason:?}");
    }
}

#[test]
fn typing_zooming_and_stepping_out_all_leave_the_cockpit_intact() {
    let sandbox = Sandbox::new();
    let mut c = sandbox.cockpit();
    c.start("sh");

    // Typing happens beside the fleet, which stays on screen.
    c.keys(b"\r");
    c.expect("back to the fleet");
    // `q` belongs to the shell now. If it reached the cockpit it would quit.
    c.keys(b"echo q-$((40+2))\r");
    c.expect("q-42");
    c.expect("FLEET");

    // The alternate screen, with colours, is what full-screen agents use.
    c.keys(b"printf '\\033[?1049h\\033[31mALT-%s\\n' SCREEN\r");
    c.expect("ALT-SCREEN");
    c.keys(STEP_OUT);
    c.expect("new");

    c.keys(b"z");
    c.expect_gone("FLEET");
    c.expect("ALT-SCREEN");
    c.keys(b"stty size\r");
    c.expect(&format!("{} {COLS}", ROWS - 1));
    c.keys(STEP_OUT);
    for pane in ["FLEET", "WORKING", "ALT-SCREEN"] {
        c.expect(pane);
    }
    c.quits();
}

#[test]
fn agents_survive_the_cockpit_being_killed() {
    let sandbox = Sandbox::new();
    let mut c = sandbox.cockpit();
    c.start("sh");
    c.keys(b"\recho still-$((40+2))\r");
    c.expect("still-42");
    let pid = c.vessel.pid().to_string();
    assert!(
        Command::new("kill")
            .args(["-9", &pid])
            .status()
            .unwrap()
            .success()
    );
    drop(c);

    let mut c = sandbox.cockpit();
    c.expect("\u{b7} sh");
    c.expect("still-42");

    // Quitting normally leaves it too. That and stopping it need a yes.
    c.keys(b"xn");
    c.expect("new");
    for quit in [&b"q"[..], b"\x03"] {
        c.keys(quit);
        c.expect("Your session keeps running.");
        c.keys(b"\x1b");
        c.expect_gone("Quit Armada?");
    }
    c.quits();

    let mut c = sandbox.cockpit();
    c.expect("still-42");
    c.keys(b"x");
    c.expect("Stop ");
    c.keys(b"y");
    c.expect("killed");
    c.keys(b"d");
    c.expect_gone("killed");
    c.quits();
}

#[test]
fn finished_sessions_are_cleared_at_once_and_running_ones_stay() {
    let sandbox = Sandbox::new();
    let mut c = sandbox.cockpit();
    c.start("cat");
    for _ in 0..2 {
        c.start_typing("sh");
        c.keys(b"exit\r");
        c.expect("new session");
        c.expect("ENDED");
        c.keys(STEP_OUT);
        c.expect("? help");
    }
    c.expect("ENDED 2");
    c.expect("clear D");
    c.keys(b"D");
    c.expect("dismissed 2 sessions");
    c.expect_gone("ENDED");
    c.expect("\u{b7} cat");
    // tmux has let go of them too.
    let left = sandbox.own_tmux(&["list-sessions", "-F", "#{session_name}"]);
    assert_eq!(left.lines().count(), 1, "{left}");

    // Or with a click on the heading.
    c.start_typing("sh");
    c.keys(b"exit\r");
    c.expect("the agent has exited; d takes it off the list");
    c.keys(STEP_OUT);
    c.expect("d dismiss");
    c.expect("clear D");
    let screen = c.grid.contents();
    let (y, x) = screen
        .lines()
        .enumerate()
        .find_map(|(y, line)| Some((y + 1, line[..line.find("clear D")?].chars().count() + 1)))
        .unwrap();
    c.keys(format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m").as_bytes());
    c.expect("dismissed 1 session");
    c.expect_gone("ENDED");
    c.quits();
}

#[test]
fn the_shell_is_typed_into_put_away_and_outlives_the_cockpit() {
    let sandbox = Sandbox::new();
    let mut c = sandbox.tall_cockpit();
    c.expect("TIMELINE");
    c.keys(b"s");
    c.expect("goes to your shell");
    c.expect("SHELL");
    c.expect("TIMELINE");
    // `q` is the shell's, `tmux` is not Armada's, and it has its pane's size.
    c.keys(b"echo q-$((40+2)) ${TMUX##*/}; stty size\r");
    c.expect("q-42 user.sock,1,0");
    c.expect(&format!("8 {}", COLS - 36));
    assert!(
        c.grid.contents().contains("No agents yet"),
        "it is no agent"
    );

    c.keys(STEP_OUT);
    c.expect("? help");
    c.expect("q-42 user.sock");
    c.keys(b"S");
    c.expect_gone("SHELL");
    c.expect_gone("q-42");
    c.keys(b"Z");
    c.expect("q-42 user.sock");
    c.expect_gone("FLEET");
    c.keys(b"clear; stty size\r");
    c.expect(&format!("39 {COLS}"));
    c.keys(STEP_OUT);
    c.expect("TIMELINE");
    c.expect_gone("q-42");
    c.quits();

    let mut c = sandbox.tall_cockpit();
    c.keys(b"s");
    c.expect(&format!("39 {COLS}"));
    // What has scrolled away can be read again.
    c.keys(b"clear; seq 100 140\r");
    // Not 140, which the command itself has in it.
    c.expect("139");
    c.expect_gone("112");
    for _ in 0..7 {
        c.keys(b"\x1b[5;2~");
    }
    c.expect("112");
    c.expect("28 lines back");
    c.keys(b"exit\r");
    c.expect("the shell has ended");
    c.expect("TIMELINE");
    assert_eq!(sandbox.own_tmux(&["list-sessions"]), "");
    c.quits();
}

#[test]
fn an_agent_makes_room_for_the_shell_and_gets_it_back() {
    let sandbox = Sandbox::new();
    let mut c = sandbox.tall_cockpit();
    c.start("sh");
    // Over and over, as tmux takes a moment to pass a new size on.
    c.keys(b"\rwhile sleep 0.1; do clear; stty size; done\r");
    c.expect(&format!("29 {}", COLS - 36));
    c.keys(STEP_OUT);
    c.keys(b"s");
    c.expect("goes to your shell");
    c.expect(&format!("19 {}", COLS - 36));
    c.keys(STEP_OUT);
    c.keys(b"S");
    c.expect_gone("SHELL");
    c.expect(&format!("29 {}", COLS - 36));
    c.quits();
}

#[test]
fn an_agent_in_the_shell_is_listed_and_leads_there() {
    let sandbox = Sandbox::new();
    let mut c = sandbox.tall_cockpit();
    c.keys(b"s");
    c.expect("goes to your shell");
    let pid = sandbox.own_tmux(&["list-panes", "-a", "-F", "#{pane_pid}"]);
    let registry = sandbox.dir.join(".claude/sessions");
    std::fs::create_dir_all(&registry).unwrap();
    std::fs::write(
        registry.join("1.json"),
        format!(r#"{{"pid":{pid},"sessionId":"abc","cwd":"/x/inside","kind":"interactive"}}"#),
    )
    .unwrap();
    c.expect("This one runs in your shell");
    c.keys(STEP_OUT);
    c.keys(b"S");
    c.expect_gone("SHELL");
    c.keys(b"\r");
    c.expect("goes to your shell");
}

#[test]
fn stopping_everything_stops_the_shell_even_from_another_cockpit() {
    let sandbox = Sandbox::new();
    let mut c = sandbox.tall_cockpit();
    c.keys(b"s");
    c.expect("goes to your shell");
    c.keys(STEP_OUT);
    c.expect("? help");
    c.quits();
    assert!(
        sandbox
            .own_tmux(&["list-sessions"])
            .contains("armada-shell")
    );

    let mut c = sandbox.tall_cockpit();
    c.keys(b"Q");
    c.expect("Stop the shell and quit?");
    c.ends_with(b"y");
    assert_eq!(sandbox.own_tmux(&["list-sessions"]), "");
}

#[test]
fn an_exit_is_shown_and_typing_stops() {
    let sandbox = Sandbox::new();
    let mut c = sandbox.cockpit();
    c.start("sh");
    c.keys(b"\rexit 7\r");
    c.expect("exit 7");
    c.expect("the agent has exited");
    c.quits();
}

#[test]
fn a_program_that_fills_the_screen_scrolls_itself() {
    let sandbox = Sandbox::new();
    let mut c = sandbox.cockpit();
    c.start_typing("sh");
    // `cat` has whatever it is sent shown by the terminal.
    c.keys(b"printf '\\033[?1049h\\033[H\\033[?1003h\\033[?1006hFULL%s\\n' SCREEN; exec cat\r");
    c.wheel_over("FULLSCREEN");
    c.expect("^[[<64;1;1M");
    // From the fleet too, and by the page.
    c.keys(b"\r");
    c.keys(STEP_OUT);
    c.expect("? help");
    c.keys(b"\x1b[6~");
    c.expect("^[[<65;");
    assert!(!c.grid.contents().contains("nothing to scroll"));
    c.quits();
}

#[test]
fn a_session_in_the_users_own_tmux_can_be_seen_and_typed_into() {
    let sandbox = Sandbox::new();
    sandbox.users_tmux(&[
        "new-session",
        "-d",
        "-x",
        "70",
        "-y",
        "12",
        "--",
        "/usr/bin/env",
        "sh",
        "-c",
        "printf 'THEIR-PANE\\n\\033[?1000h\\033[?1006h'; exec cat",
    ]);
    let pid = sandbox.users_tmux(&["list-panes", "-a", "-F", "#{pane_pid}"]);
    let registry = sandbox.dir.join(".claude/sessions");
    std::fs::create_dir_all(&registry).unwrap();
    std::fs::write(
        registry.join("1.json"),
        format!(r#"{{"pid":{pid},"sessionId":"abc","cwd":"/x/theirs","kind":"interactive"}}"#),
    )
    .unwrap();

    let mut c = sandbox.cockpit();
    c.expect("THEIR-PANE");
    c.keys(b"\r");
    c.expect("back to the fleet");
    c.keys(b"hi there; \x1b[200~pasted\x1b[201~\r");
    // Once as typed, once repeated by `cat`.
    c.until("the line arrives", |s| {
        s.matches("hi there; pasted").count() == 2
    });
    c.keys(STEP_OUT);
    // It asked for the mouse, so the wheel is its own.
    c.wheel_over("THEIR-PANE");
    c.expect("^[[<64;1;1M");

    // It is not Armada's to resize, nor to stop a process that is no agent.
    let size = sandbox.users_tmux(&["list-panes", "-a", "-F", "#{pane_width}x#{pane_height}"]);
    assert_eq!(size, "70x12");
    c.keys(b"x");
    c.expect("cannot tell which process");

    sandbox.users_tmux(&["kill-server"]);
    c.expect("No agents yet");
    c.quits();
}

#[test]
fn a_session_started_elsewhere_stops_only_when_confirmed() {
    use std::os::unix::fs::PermissionsExt;

    let sandbox = Sandbox::new();
    // An agent that takes over the screen and the mouse, and gives neither back.
    let agent = sandbox.dir.join("claude");
    let script = "#!/bin/sh\nprintf '\\033[?1049h\\033[?1000hAGENT-HERE'\n\
                  while :; do sleep 0.1; done\n";
    std::fs::write(&agent, script).unwrap();
    std::fs::set_permissions(&agent, PermissionsExt::from_mode(0o755)).unwrap();
    let shell = format!(
        "'{}' & echo $! > '{}'; wait; sleep 1; echo SHELL-IS-BACK; exec cat",
        agent.display(),
        sandbox.dir.join("pid").display()
    );
    sandbox.users_tmux(&[
        "new-session",
        "-d",
        "-x",
        "70",
        "-y",
        "12",
        "--",
        "sh",
        "-c",
        &shell,
    ]);
    let started = Instant::now();
    let pid = loop {
        let pid = std::fs::read_to_string(sandbox.dir.join("pid")).unwrap_or_default();
        if !pid.trim().is_empty() {
            break pid.trim().to_string();
        }
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(20));
    };
    let registry = sandbox.dir.join(".claude/sessions");
    std::fs::create_dir_all(&registry).unwrap();
    std::fs::write(
        registry.join("1.json"),
        format!(r#"{{"pid":{pid},"sessionId":"abc","cwd":"/x/theirs","kind":"interactive"}}"#),
    )
    .unwrap();
    let mut c = sandbox.cockpit();
    c.expect("AGENT-HERE");

    c.keys(b"x");
    c.expect("Stop theirs (claude)?");
    c.keys(b"n");
    c.expect_gone("SURE?");
    c.expect("AGENT-HERE");

    c.keys(b"x");
    c.expect("SURE?");
    c.keys(b"y");
    c.expect("stopped theirs");
    c.expect("No agents yet");
    // Only the agent has gone, and what it had taken is back.
    let format = "#{alternate_on} #{mouse_any_flag}";
    let state = sandbox.users_tmux(&["list-panes", "-a", "-F", format]);
    assert_eq!(state, "0 0");
    std::thread::sleep(Duration::from_millis(1200));
    let screen = sandbox.users_tmux(&["capture-pane", "-p"]);
    assert!(screen.contains("SHELL-IS-BACK"), "{screen}");
    c.quits();
}

#[test]
fn without_tmux_quitting_asks_first() {
    let sandbox = Sandbox::new();
    let mut c = sandbox.cockpit_with("off");
    c.expect("no tmux");
    c.start("sh");
    c.keys(b"\recho direct-$((40+2))\r");
    c.expect("direct-42");
    c.keys(STEP_OUT);
    c.expect("new");
    c.keys(b"q");
    c.expect("1 running without tmux will stop.");
    c.ends_with(b"y");
}

#[test]
fn every_terminal_can_be_watched_at_once_and_reached_from_there() {
    let sandbox = Sandbox::new();
    let mut c = sandbox.cockpit();
    for tag in ["first", "other"] {
        c.start("sh");
        c.keys(format!("\recho {tag}-$((40+2))\r").as_bytes());
        c.expect(&format!("{tag}-42"));
        c.keys(STEP_OUT);
        c.expect("help");
    }
    c.keys(b"w");
    c.until("both are on the wall", |s| {
        s.contains("first-42") && s.contains("other-42") && !s.contains("FLEET")
    });
    // A click selects, a second one goes in, and stepping out leads back.
    c.keys(b"\x1b[<0;5;5M\x1b[<0;5;5m\x1b[<0;5;5M\x1b[<0;5;5m");
    c.expect("\u{5d} back");
    c.keys(b"echo from-$((1+1))\r");
    c.expect("from-2");
    c.expect_gone("other-42");
    c.keys(STEP_OUT);
    c.expect("other-42");
    c.keys(b"\x1b[C\x1b");
    c.expect("FLEET");
    c.quits();
}

#[test]
fn changes_in_the_project_are_shown_with_their_diffs() {
    let sandbox = Sandbox::new();
    let project = sandbox.dir.join("Projects/demo");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .arg("-C")
            .arg(&project)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "-q"]);
    std::fs::write(project.join("reef.txt"), "one\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "one"]);
    std::fs::write(project.join("reef.txt"), "two\n").unwrap();

    let mut c = sandbox.cockpit();
    c.start("sh");
    c.keys(b"f");
    c.expect("reef.txt");
    c.expect("-one");
    c.expect("+two");
    // Read again while it is open, as an agent goes on working.
    std::fs::write(project.join("reef.txt"), "three\n").unwrap();
    c.expect("+three");
    c.keys(b"\x1b");
    c.expect("FLEET");
    c.quits();
}

#[test]
fn a_session_is_found_by_name_and_mouse_reports_never_reach_it() {
    let sandbox = Sandbox::new();
    let mut c = sandbox.cockpit();
    c.start("cat");
    c.keys(b"\x10");
    c.expect("FIND");
    c.keys(b"zoom\r");
    c.expect("\u{5d} back");
    c.keys(b"\x1b[<0;9;9M\x1b[<0;9;9m\x1b[<65;9;9M\x1b[<0;9Mclean\r");
    c.until("the line arrives alone", |s| {
        s.lines().filter(|l| l.trim() == "clean").count() == 2
    });
    c.keys(STEP_OUT);
    c.expect("FLEET");
    c.quits();
}

#[test]
fn a_session_started_from_a_path_takes_keys_at_once_and_its_text_can_be_copied() {
    let sandbox = Sandbox::new();
    // Not where projects are looked for.
    std::fs::create_dir_all(sandbox.dir.join("elsewhere/cove")).unwrap();
    let mut c = sandbox.cockpit();
    c.keys(b"n");
    c.expect("START A");
    c.keys(b"~/elsewhere/co\t");
    c.expect("dir  ~/elsewhere/cove/");
    c.replace_command("sh");
    c.keys(b"\r");
    c.expect("back to the fleet");
    c.keys(b"clear; pwd; echo copy-$((40+2)) this; cat\r");
    c.expect("elsewhere/cove");
    c.expect("copy-42 this");

    // From the start of its line to the end of "copy-42".
    let screen = c.grid.contents();
    let (row, line) = screen
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains("copy-42 this"))
        .unwrap();
    let col = line[..line.find("copy-42").unwrap()].chars().count();
    let (x, y) = (col + 1, row + 1);
    let drag = format!("\x1b[<0;{x};{y}M\x1b[<32;{0};{y}M\x1b[<0;{0};{y}m", x + 6);
    c.keys(drag.as_bytes());
    c.expect("copied 1 line");
    let copied = std::fs::read_to_string(sandbox.dir.join("clipboard")).unwrap();
    assert_eq!(copied, "copy-42");

    // None of that reached the program, and typing carries on.
    c.keys(b"clean\r");
    c.until("the line arrives alone", |s| {
        s.matches("clean").count() == 2 && !s.contains("[<")
    });
    c.expect("back to the fleet");
    c.keys(STEP_OUT);

    c.keys(b"N");
    c.expect("START A");
    c.replace_command("sh");
    c.keys(b"\r");
    c.expect("2 agents");
    c.keys(b"clear; pwd\r");
    c.expect("elsewhere/cove");
    c.keys(STEP_OUT);
    c.quits();
}

#[test]
fn a_session_can_have_a_worktree_of_its_own() {
    let sandbox = Sandbox::new();
    let project = sandbox.dir.join("Projects/demo");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false", "-C"])
            .arg(&project)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    git(&["init", "-q"]);
    git(&["commit", "-qm", "one", "--allow-empty"]);

    let mut c = sandbox.cockpit();
    let open = |c: &mut Cockpit, branch: &str| {
        c.keys(b"n");
        c.expect("START A");
        c.replace_command("sh");
        c.keys(b"\x17");
        c.keys(branch.as_bytes());
        c.expect(&format!("on branch {branch}"));
        c.keys(b"\r");
    };
    for (branch, named) in [("tide", "tide"), ("", "sh-1")] {
        open(&mut c, branch);
        c.expect("back to the fleet");
        c.keys(b"clear; git branch --show-current; echo at-$((40+2))\r");
        c.expect("at-42");
        c.expect(&format!("demo-{named}"));
        c.expect(named);
        assert!(
            sandbox
                .dir
                .join(".armada/worktrees")
                .join(format!("demo-{named}/.git"))
                .exists()
        );
        c.keys(STEP_OUT);
        c.expect("? help");
    }
    open(&mut c, "tide");
    c.expect("there is already a branch tide");
    c.expect("2 agents");

    // The second is selected. With nothing to lose, it can go altogether.
    let trees = sandbox.dir.join(".armada/worktrees");
    c.keys(b"\rexit\r");
    c.expect("the agent has exited");
    c.keys(b"d");
    c.expect("Remove the worktree of demo-sh-1 too?");
    c.keys(b"\x1b");
    c.expect_gone("Remove the worktree");
    c.expect("2 agents");
    c.keys(b"d");
    c.expect("Remove the worktree of demo-sh-1 too?");
    c.keys(b"y");
    c.expect("removed the worktree of demo-sh-1");
    c.expect("1 agent ");
    assert!(!trees.join("demo-sh-1").exists());

    // The first has something nobody committed, so only the session goes.
    c.keys(b"\recho > pearl; exit\r");
    c.expect("the agent has exited");
    c.keys(b"d");
    c.expect("its worktree stays: 1 change not committed");
    c.expect("No agents yet");
    assert!(trees.join("demo-tide/pearl").exists());
    c.quits();
}

#[test]
fn settings_apply_while_the_cockpit_runs_and_a_mistake_is_said() {
    let sandbox = Sandbox::new();
    let file = sandbox.dir.join(".armada/config.toml");
    let armada = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_armada"))
            .args(args)
            .env("HOME", &sandbox.dir)
            .output()
            .unwrap()
    };
    assert!(armada(&["config", "init"]).status.success());
    assert!(!armada(&["config", "init"]).status.success(), "kept");
    assert!(armada(&["config"]).status.success());

    let mut c = sandbox.cockpit();
    c.expect("w wall");
    std::fs::write(&file, "[keys]\nwall = \"v\"\n").unwrap();
    c.expect("settings reloaded");
    c.keys(b"w");
    c.expect("v wall");
    std::fs::write(&file, "[keys]\nwall = \"f\"\n").unwrap();
    c.expect("both wall and files");
    c.expect("config.toml has a mistake");
    c.keys(b"\x1b");
    c.expect("v wall");
    assert!(!armada(&["config"]).status.success());
    c.quits();
}
