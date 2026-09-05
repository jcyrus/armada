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
mod install;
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

COMMANDS:
    hooks install   Report every Claude Code session on this machine to Armada
    hooks remove    Undo that
    hooks status    Show whether it is installed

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
    let args: Vec<String> = std::env::args().skip(1).collect();

    // `hooks` is the one thing Armada does to your machine rather than inside
    // itself, so it is a command you run deliberately and can undo — never
    // something the cockpit arranges on first start.
    if args.first().map(String::as_str) == Some("hooks") {
        return run_hooks(args.get(1).map(String::as_str));
    }

    // Otherwise the cockpit takes no positional arguments; vessels are started
    // from inside it, not from the command line.
    if let Some(arg) = args.into_iter().next() {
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

fn run_hooks(action: Option<&str>) -> ExitCode {
    let result = match action {
        Some("install") => install::install(),
        Some("remove") | Some("uninstall") => install::remove(),
        Some("status") | None => Ok(install::status()),
        Some(other) => {
            eprintln!("armada hooks: unknown action: {other}");
            eprintln!("expected: install, remove, status");
            return ExitCode::FAILURE;
        }
    };

    match result {
        Ok(report) => {
            println!("{}", report.message);
            println!("  settings: {}", report.settings.display());
            if action == Some("install") {
                println!();
                println!("Every Claude Code session now reports to the cockpit while it is");
                println!("running, and no-ops when it is not. Undo with: armada hooks remove");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("armada hooks: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> std::io::Result<()> {
    let size = crossterm::terminal::size().unwrap_or((80, 24));
    let (_guard, mut terminal) = TerminalGuard::enter()?;
    App::new(size).run(&mut terminal)
}
