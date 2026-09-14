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
mod hooks;
mod input;
mod install;
mod ledger;
mod notify;
mod risk;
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

COMMANDS:
    hooks install   report every Claude Code session on this machine to the
                    cockpit (merges into ~/.claude/settings.json, reversible)
    hooks remove    take Armada's hooks back out
    hooks status    show what is installed

    rules           show which risk rules are loaded, and from where
    rules init      write ~/.armada/rules.toml so you can edit them
    rules path      print where that file would live

OPTIONS:
    -h, --help      Show this help
    -V, --version   Show version

KEYS:
    n         start a new vessel (pick a directory, confirm the command)
    j / k     move the selection
    ⏎         attach to the selected vessel; Ctrl-] detaches
    g         jump to the next vessel waiting on you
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

    if args.first().map(String::as_str) == Some("rules") {
        return run_rules(&args[1..]);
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

/// `armada rules [init [--force]]`.
///
/// With no action it reports what is loaded and from where, because "which
/// rules are actually running" should never require reading the source.
fn run_rules(args: &[String]) -> ExitCode {
    use risk::{Rules, Source};

    match args.first().map(String::as_str) {
        None | Some("status") | Some("list") => {
            let rules = Rules::load();
            match rules.source() {
                Source::Defaults => {
                    println!("using the built-in defaults (no rules.toml)");
                    match risk::rules_path() {
                        Some(p) => println!(
                            "  write them out to edit: armada rules init  ({})",
                            p.display()
                        ),
                        None => println!("  $HOME is not set, so a rules file cannot be located"),
                    }
                }
                Source::File(path) => println!("loaded from {}", path.display()),
                Source::Broken { path, error } => {
                    // Loud, and a failure exit: a rules file you believe is
                    // running and is not is worse than having none.
                    eprintln!("armada rules: {} could not be used", path.display());
                    eprintln!("  {error}");
                    eprintln!("\nthe built-in defaults are in force instead");
                    return ExitCode::FAILURE;
                }
            }
            println!();
            for rule in rules.rules() {
                println!("  {:<16} {}", rule.key, rule.reason);
            }
            println!(
                "\n{} rule(s). These only decide what is highlighted and logged;",
                rules.rules().len()
            );
            println!("Armada cannot block or delay a command.");
            ExitCode::SUCCESS
        }
        Some("init") => {
            let force = args.iter().any(|a| a == "--force" || a == "-f");
            let Some(path) = risk::rules_path() else {
                eprintln!("armada rules: $HOME is not set, so there is nowhere to write");
                return ExitCode::FAILURE;
            };
            if path.exists() && !force {
                eprintln!("armada rules: {} already exists", path.display());
                eprintln!("  overwrite it with: armada rules init --force");
                return ExitCode::FAILURE;
            }
            if let Some(dir) = path.parent()
                && let Err(e) = std::fs::create_dir_all(dir)
            {
                eprintln!("armada rules: {}: {e}", dir.display());
                return ExitCode::FAILURE;
            }
            match std::fs::write(&path, risk::DEFAULT_RULES) {
                Ok(()) => {
                    println!("wrote {}", path.display());
                    println!();
                    println!("These are the current defaults, with the format documented inline.");
                    println!(
                        "Edit freely: rules only decide what the cockpit highlights and logs,"
                    );
                    println!("so a wrong rule costs a noisy log line, never a blocked command.");
                    println!("Delete the file to go back to the built-in defaults.");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("armada rules: {}: {e}", path.display());
                    ExitCode::FAILURE
                }
            }
        }
        Some("path") => match risk::rules_path() {
            Some(p) => {
                println!("{}", p.display());
                ExitCode::SUCCESS
            }
            None => ExitCode::FAILURE,
        },
        Some(other) => {
            eprintln!("armada rules: unknown action: {other}");
            eprintln!("expected: status, init, path");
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
