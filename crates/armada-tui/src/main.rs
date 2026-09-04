//! The Armada cockpit.
//!
//! A keyboard-first terminal UI for supervising every AI agent session on this
//! machine from one screen.
//!
//! At this stage the cockpit owns its vessels in-process: there is no daemon.
//! That is deliberate for a local-only tool — a daemon exists to let sessions
//! outlive their client and to serve remote ones, and neither is needed yet.
//! The consequence is stated plainly rather than hidden: **quitting the cockpit
//! stops every agent it started.**

mod app;
mod fleet;
mod gate;
mod hooks;
mod input;
mod ledger;
mod notify;
mod spawn;
mod terminal;
mod ui;

use std::process::ExitCode;

use app::App;
use terminal::TerminalGuard;

const USAGE: &str = "\
armada — supervise every AI agent on this machine from one terminal

USAGE:
    armada [OPTIONS]

OPTIONS:
    -h, --help      Show this help
    -V, --version   Show version

KEYS:
    n         start a new vessel (pick a directory, confirm the command)
    j / k     move the selection
    ⏎         attach to the selected vessel; Ctrl-] detaches
    g         jump to the next vessel waiting on you

WHEN A GATE IS OPEN:
    a         approve (Claude Code's own permission rules still apply)
    A         approve, and stop asking about this kind of command
    r         reject
    s         steer — deny, and tell the agent what to do instead
    x         kill the selected vessel and its process group
    d         dismiss a finished vessel from the list
    q, ^C     quit (this stops every vessel)
";

fn main() -> ExitCode {
    // The cockpit takes no positional arguments; vessels are started from
    // inside it, not from the command line.
    if let Some(arg) = std::env::args().nth(1) {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "-V" | "--version" => {
                println!("armada {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            other => {
                eprintln!("armada: unknown argument: {other}\n");
                print!("{USAGE}");
                return ExitCode::FAILURE;
            }
        }
    }

    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // The guard has already restored the terminal by now, so this is
            // readable rather than smeared across a raw-mode screen.
            eprintln!("armada: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> std::io::Result<()> {
    let size = crossterm::terminal::size().unwrap_or((80, 24));
    let (_guard, mut terminal) = TerminalGuard::enter()?;
    App::new(size).run(&mut terminal)
}
