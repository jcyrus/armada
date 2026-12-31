//! The Armada cockpit.
//!
//! A keyboard-first terminal UI for supervising every AI agent session on this
//! machine from one screen.
//!
//! Agents it starts run on a tmux server of its own, so quitting the cockpit
//! leaves them running and the next one picks them up. Without tmux they run
//! directly under the cockpit and end with it, which it says on screen.

mod app;
mod asking;
mod clipboard;
mod clock;
mod config;
mod conversation;
mod fleet;
mod hooks;
mod input;
mod install;
mod ledger;
mod limits;
mod locate;
mod marked;
mod notify;
mod palette;
mod recent;
mod redact;
mod repo;
mod risk;
#[cfg(target_os = "macos")]
mod sender;
mod shell;
mod spawn;
mod subagents;
mod survey;
mod terminal;
mod timeline;
mod ui;
mod worktree;

use std::process::ExitCode;

use app::App;
use install::Target;
use terminal::TerminalGuard;

const USAGE: &str = "\
armada — supervise every AI agent on this machine from one terminal

USAGE:
    armada [COMMAND]

COMMANDS:
    hooks install [claude|codex|agy]
                    have agents report to the cockpit whatever they are doing,
                    in every terminal, and how much of their subscription is
                    used (merges into their own hook and status line settings,
                    reversible); all that are found here, unless you name one
    hooks remove [claude|codex|agy]
                    take Armada's hooks back out
    hooks status    show what is installed

    rules           show which risk rules are loaded, and from where
    rules init      write ~/.armada/rules.toml so you can edit them
    rules path      print where that file would live

    config          check the settings, and show where they come from
    config init     write ~/.armada/config.toml so you can edit it: project
                    directories, default agent, notifications, keys, colours
    config path     print where that file would live

    notify          send a test notification; macOS asks you to allow them the
                    first time

OPTIONS:
    -h, --help      Show this help
    -V, --version   Show version

KEYS, unless config.toml says otherwise:
    n         start a session (pick an agent and a directory, or type a path;
              Ctrl-W gives it a Git worktree of its own)
    N         start another in the selected session's directory
    j / k     move the selection
    Enter     type into the selected session; Ctrl-] steps back out, and
              Ctrl-\\ goes on to the next session waiting on you
    z         the same, with the whole screen
    PgUp/PgDn scroll back (with Shift while typing into a session)
    s         type into a shell of your own, below the selected session; it
              keeps running when Armada quits
    S         put the shell away
    Z         the shell on the whole screen
    g         jump to the next session waiting on you
    w         watch every terminal at once
    f         changed files in the selected session's repository, with diffs
    t         timeline of what every agent did
    T         read recent Codex messages (Ctrl-T inside Codex)
    i         details of the selected session
    /         filter the list; Ctrl-P finds any session or command
    m         turn the mouse off or on, to have the terminal's own selection
    ?         every key, on screen
    x         stop the selected session, after asking
    d         dismiss a finished session from the list; asks whether to remove
              its worktree, if no work would be lost
    D         dismiss every finished session; their worktrees stay
    q, ^C     quit, after asking; sessions keep running
    Q         stop every session Armada started, and the shell, and quit

MOUSE:
    click to select, click a terminal to type into it, wheel to scroll,
    drag over a terminal to copy text from it

ENVIRONMENT:
    NO_COLOR      set to draw without colour
    ARMADA_TMUX   name of Armada's own tmux server, or \"off\" to do without
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // `hooks` is the one thing Armada does to your machine rather than inside
    // itself, so it is a command you run deliberately and can undo — never
    // something the cockpit arranges on first start.
    if args.first().map(String::as_str) == Some("hooks") {
        return run_hooks(
            args.get(1).map(String::as_str),
            args.get(2).map(String::as_str),
        );
    }

    if args.first().map(String::as_str) == Some("rules") {
        return run_rules(&args[1..]);
    }

    if args.first().map(String::as_str) == Some("config") {
        return run_config(&args[1..]);
    }

    if args.first().map(String::as_str) == Some("notify") {
        return run_notify();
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
            if !write_defaults("rules", risk::rules_path(), risk::DEFAULT_RULES, args) {
                return ExitCode::FAILURE;
            }
            println!();
            println!("These are the current defaults, with the format documented inline.");
            println!("Edit freely: rules only decide what the cockpit highlights and logs,");
            println!("so a wrong rule costs a noisy log line, never a blocked command.");
            println!("Delete the file to go back to the built-in defaults.");
            ExitCode::SUCCESS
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

/// `armada config [init [--force] | path]`.
fn run_config(args: &[String]) -> ExitCode {
    use risk::Source;

    match args.first().map(String::as_str) {
        None => {
            let loaded = config::Loaded::load();
            match loaded.source() {
                Source::Defaults => {
                    println!("using the defaults (no config.toml)");
                    println!("  write them out to edit: armada config init");
                }
                Source::File(path) => println!("loaded from {}", path.display()),
                Source::Broken { path, error } => {
                    eprintln!("armada config: {} could not be used", path.display());
                    eprintln!("  {error}");
                    return ExitCode::FAILURE;
                }
            }
            for dir in loaded.config.projects.iter().filter(|d| !d.is_dir()) {
                println!("note: {} is not a directory", dir.display());
            }
            ExitCode::SUCCESS
        }
        Some("init") => {
            if !write_defaults("config", config::path(), config::DEFAULT_CONFIG, args) {
                return ExitCode::FAILURE;
            }
            println!("Remove the # from a line to change it. Open cockpits follow along.");
            ExitCode::SUCCESS
        }
        Some("path") => match config::path() {
            Some(p) => {
                println!("{}", p.display());
                ExitCode::SUCCESS
            }
            None => ExitCode::FAILURE,
        },
        Some(other) => {
            eprintln!("armada config: unknown action: {other}");
            eprintln!("expected: init, path");
            ExitCode::FAILURE
        }
    }
}

/// `armada notify`: find out now, not when an agent is waiting, whether
/// notifications arrive.
fn run_notify() -> ExitCode {
    let message = notify::Message {
        title: "Armada".into(),
        subtitle: "notifications work".into(),
        body: "This is how you hear that an agent needs you or has finished.".into(),
    };
    match notify::deliver(&message) {
        Ok(()) => {
            println!("sent a test notification");
            if cfg!(target_os = "macos") {
                println!(
                    "The first time, macOS asks whether to allow Armada instead of showing it:"
                );
                println!("choose Allow, then run this again. If nothing appears at all, look in");
                println!("System Settings > Notifications, and check that no Focus is on.");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("armada notify: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Write a file out for editing, but not over one that is there unless told to.
fn write_defaults(
    command: &str,
    path: Option<std::path::PathBuf>,
    text: &str,
    args: &[String],
) -> bool {
    let force = args.iter().any(|a| a == "--force" || a == "-f");
    let Some(path) = path else {
        eprintln!("armada {command}: $HOME is not set, so there is nowhere to write");
        return false;
    };
    if path.exists() && !force {
        eprintln!("armada {command}: {} already exists", path.display());
        eprintln!("  overwrite it with: armada {command} init --force");
        return false;
    }
    let dir = path.parent().unwrap_or(&path);
    if let Err(e) = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&path, text)) {
        eprintln!("armada {command}: {}: {e}", path.display());
        return false;
    }
    println!("wrote {}", path.display());
    true
}

fn run_hooks(action: Option<&str>, agent: Option<&str>) -> ExitCode {
    let act: fn(Target) -> std::io::Result<String> = match action {
        Some("install") => install::install,
        Some("remove" | "uninstall") => install::remove,
        Some("status") | None => install::status,
        Some(other) => {
            eprintln!("armada hooks: unknown action: {other}");
            eprintln!("expected: install, remove, status");
            return ExitCode::FAILURE;
        }
    };
    let targets: Vec<Target> = match agent {
        None | Some("all") => Target::ALL.into_iter().filter(|t| t.is_present()).collect(),
        Some(name) => match Target::named(name) {
            Some(target) => vec![target],
            None => {
                eprintln!("armada hooks: unknown agent: {name}");
                eprintln!("expected: claude, codex, agy");
                return ExitCode::FAILURE;
            }
        },
    };
    if targets.is_empty() {
        println!("no supported agent has been used on this machine");
    }

    // One that fails must not keep the others from being done.
    let mut code = ExitCode::SUCCESS;
    for target in targets {
        match act(target) {
            Ok(message) => {
                println!("{:<8}{message}", target.name());
                println!("        {}", target.settings().display());
                if let Some(path) = target.line_settings().filter(|p| *p != target.settings()) {
                    println!("        {}", path.display());
                }
            }
            Err(e) => {
                eprintln!("{:<8}{e}", target.name());
                code = ExitCode::FAILURE;
            }
        }
    }
    code
}

fn run() -> std::io::Result<()> {
    let size = crossterm::terminal::size().unwrap_or((80, 24));
    let (_guard, mut terminal) = TerminalGuard::enter()?;
    App::new(size).run(&mut terminal)
}
