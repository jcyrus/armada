use std::ffi::OsString;
use std::io::{Error, Result, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use armada_core::{ExitReason, Geometry};
use armada_pty::VesselSpec;

/// Configuration of the private server: a bare host that adds nothing between
/// the cockpit and the agent.
const CONFIG: &str = "\
# Written by Armada for its private tmux server. Changes here are overwritten.
set -g status off
set -g prefix None
set -g prefix2 None
set -s escape-time 0
set -g mouse off
set -g focus-events on
set -s extended-keys on
set -g history-limit 20000
set -g default-terminal \"tmux-256color\"
set -as terminal-features \",*:RGB\"
# An agent that has exited stays, so the cockpit can say how it ended.
set -g remain-on-exit on
set -g remain-on-exit-format \"\"
";

/// A tmux server, addressed by socket name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// Arguments that select the server, given before every command.
    select: Vec<OsString>,
}

/// A session to start on a private server.
pub struct NewSession<'a> {
    pub name: &'a str,
    pub label: &'a str,
    /// The command as the operator typed it, for display.
    pub command: &'a str,
    /// The agent's own session id, when it is known in advance.
    pub agent_session: Option<&'a str>,
    pub cwd: &'a Path,
    pub argv: &'a [String],
    pub geometry: Geometry,
    /// Whether it stays once the program has exited, to tell how that ended.
    pub stays: bool,
}

/// A session found on a private server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hosted {
    pub name: String,
    pub label: String,
    pub command: String,
    pub agent_session: Option<String>,
    pub cwd: PathBuf,
    pub tty: String,
    /// `None` while the agent is running.
    pub exit: Option<ExitReason>,
    pub age: Duration,
}

/// A pane on the user's server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pane {
    /// tmux's `%n`, unique on the server for as long as the pane exists.
    pub id: String,
    pub tty: String,
}

impl Server {
    /// The server on socket `name`, configured from a file written to `dir`.
    ///
    /// Fails if tmux is not installed.
    pub fn private(name: &str, dir: &Path) -> Result<Self> {
        let status = Command::new("tmux")
            .arg("-V")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(Error::other("tmux is not usable"));
        }
        std::fs::create_dir_all(dir)?;
        let config = dir.join("tmux.conf");
        std::fs::write(&config, CONFIG)?;
        Ok(Self {
            select: vec!["-L".into(), name.into(), "-f".into(), config.into()],
        })
    }

    /// The server the user's own terminals are on.
    pub fn users() -> Self {
        Self { select: Vec::new() }
    }

    /// Whether `$TMUX`, as given, is of a pane on this server.
    pub fn is_in(&self, tmux: &str) -> bool {
        let socket = tmux.split(',').next().map(Path::new);
        let name = socket.and_then(Path::file_name);
        name.is_some() && self.select.get(1).map(OsString::as_os_str) == name
    }

    pub(crate) fn command(&self) -> Command {
        let mut command = Command::new("tmux");
        // `-u`: the output is parsed here, not shown, so UTF-8 whatever the
        // locale says. Without it tmux replaces such characters with `_`.
        command.arg("-u").args(&self.select);
        command
    }

    /// Run a command and return what it printed.
    pub(crate) fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        let output = self.command().args(args).stdin(Stdio::null()).output()?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(Error::other(
                String::from_utf8_lossy(&output.stderr).trim().to_string(),
            ))
        }
    }

    /// Run a command that reads `input`.
    pub(crate) fn run_with_input(&self, args: &[&str], input: &[u8]) -> Result<()> {
        let mut child = self
            .command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(input)?;
        }
        if child.wait()?.success() {
            Ok(())
        } else {
            Err(Error::other("tmux refused the input"))
        }
    }

    /// Start a session, detached. It keeps running until it exits or is killed,
    /// whatever happens to the cockpit.
    pub fn start(&self, new: &NewSession) -> Result<()> {
        let (cols, rows) = (new.geometry.cols.to_string(), new.geometry.rows.to_string());
        let cwd = literal(&new.cwd.to_string_lossy());
        // The server keeps the environment it was first started with. PATH is
        // the part that goes stale in a way that stops agents being found. The
        // rest is left alone: this argument is visible to `ps`.
        let path = literal(&format!(
            "PATH={}",
            std::env::var("PATH").unwrap_or_default()
        ));

        let mut args = vec![
            "new-session",
            "-d",
            "-s",
            new.name,
            "-x",
            &cols,
            "-y",
            &rows,
            "-c",
            &cwd,
            "-e",
            &path,
            "-e",
            "COLORTERM=truecolor",
            "--",
            // tmux hands a lone argument to a shell but executes several as
            // they are. Going through `env` makes it always several.
            "/usr/bin/env",
        ];
        let argv: Vec<String> = new.argv.iter().map(|a| literal(a)).collect();
        args.extend(argv.iter().map(String::as_str));

        let target = format!("={}:", new.name);
        let cwd = new.cwd.to_string_lossy();
        let options = [
            ("@armada_label", new.label),
            ("@armada_command", new.command),
            ("@armada_session", new.agent_session.unwrap_or("")),
            ("@armada_cwd", &cwd),
        ]
        .map(|(key, value)| (key, encode(value)));
        for (key, value) in &options {
            args.extend([";", "set-option", "-t", &target, key, value]);
        }
        if !new.stays {
            args.extend([
                ";",
                "set-option",
                "-w",
                "-t",
                &target,
                "remain-on-exit",
                "off",
            ]);
        }
        self.run(&args).map(drop)
    }

    /// The terminal of a session, if there is one of that name.
    pub fn tty(&self, name: &str) -> Option<String> {
        // Compared here, as tmux makes do with a name that is only like it.
        let out = self
            .run(&["list-panes", "-a", "-F", "#{session_name}|#{pane_tty}"])
            .ok()?;
        String::from_utf8_lossy(&out)
            .lines()
            .filter_map(|line| line.split_once('|'))
            .find(|(session, _)| *session == name)
            .map(|(_, tty)| tty.to_string())
    }

    /// Every session Armada has on this server that was given a command to show.
    /// Empty if it is not running.
    pub fn hosted(&self) -> Vec<Hosted> {
        const FORMAT: &str = "#{session_name}|#{pane_dead}|#{pane_dead_status}|\
            #{pane_dead_signal}|#{session_created}|#{pane_tty}|#{@armada_label}|\
            #{@armada_command}|#{@armada_session}|#{@armada_cwd}";
        let out = self
            .run(&["list-panes", "-a", "-F", FORMAT])
            .unwrap_or_default();
        String::from_utf8_lossy(&out)
            .lines()
            .filter_map(parse_hosted)
            .collect()
    }

    /// Every pane on this server. Empty if it is not running.
    pub fn panes(&self) -> Vec<Pane> {
        let out = self
            .run(&["list-panes", "-a", "-F", "#{pane_id}|#{pane_tty}"])
            .unwrap_or_default();
        String::from_utf8_lossy(&out)
            .lines()
            .filter_map(|line| {
                let (id, tty) = line.split_once('|')?;
                Some(Pane {
                    id: id.into(),
                    tty: tty.into(),
                })
            })
            .collect()
    }

    /// What a pane shows, as plain text.
    pub fn text(&self, pane: &str) -> Option<String> {
        let out = self.run(&["capture-pane", "-p", "-t", pane]).ok()?;
        Some(String::from_utf8_lossy(&out).into_owned())
    }

    /// End a session and everything running in it.
    pub fn kill(&self, name: &str) -> Result<()> {
        self.run(&["kill-session", "-t", &format!("={name}")])
            .map(drop)
    }

    /// How to run a client that shows a session. Ending the client leaves the
    /// session running.
    pub fn client(&self, name: &str, geometry: Geometry) -> VesselSpec {
        let command = self.command();
        VesselSpec::new("tmux")
            .args(command.get_args().map(|a| a.to_string_lossy().into_owned()))
            .args(["attach-session", "-t", &format!("={name}")])
            .geometry(geometry)
            .env("TERM", "xterm-256color")
            // tmux declines to attach from inside a tmux pane otherwise.
            .env("TMUX", "")
    }
}

fn parse_hosted(line: &str) -> Option<Hosted> {
    let fields: Vec<&str> = line.split('|').collect();
    let [
        name,
        dead,
        status,
        signal,
        created,
        tty,
        label,
        command,
        session,
        cwd,
    ] = fields[..]
    else {
        return None;
    };
    // Something else on this socket, not started by Armada.
    if command.is_empty() {
        return None;
    }
    let exit = (dead == "1").then(|| match (status.parse(), signal.parse()) {
        (_, Ok(signal)) => ExitReason::Signal(signal),
        (Ok(code), _) => ExitReason::Code(code),
        _ => ExitReason::Eof,
    });
    let created = UNIX_EPOCH + Duration::from_secs(created.parse().unwrap_or(0));
    Some(Hosted {
        name: name.into(),
        label: decode(label),
        command: decode(command),
        agent_session: Some(decode(session)).filter(|s| !s.is_empty()),
        cwd: PathBuf::from(decode(cwd)),
        tty: tty.into(),
        exit,
        age: SystemTime::now()
            .duration_since(created)
            .unwrap_or_default(),
    })
}

/// Protect an argument from tmux's own parsing: a trailing `;` would otherwise
/// end the command there.
pub(crate) fn literal(arg: &str) -> String {
    match arg.strip_suffix(';') {
        Some(head) => format!("{head}\\;"),
        None => arg.to_string(),
    }
}

/// Percent-encode everything that could mean something to tmux or to the
/// `|`-separated listing it is read back from.
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02x}"));
        }
    }
    out
}

fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_survives_being_stored_in_tmux() {
        for s in [
            "",
            "armada",
            "a|b;c",
            "100% #{x} \"q\" 'r'\n",
            "héllo 你好 🚀",
        ] {
            let stored = encode(s);
            assert!(!stored.contains(['|', ';', '#', ' ', '\n']), "{stored}");
            assert_eq!(decode(&stored), s);
        }
    }

    #[test]
    fn a_trailing_semicolon_does_not_end_the_command() {
        assert_eq!(literal("a;"), "a\\;");
        assert_eq!(literal(";"), "\\;");
        assert_eq!(literal("a;b"), "a;b");
    }

    #[test]
    fn sessions_armada_did_not_start_are_ignored() {
        assert!(parse_hosted("x|0|||1|/dev/ttys001||||").is_none());
        assert!(parse_hosted("nonsense").is_none());
    }

    #[test]
    fn exits_are_read_as_a_code_or_a_signal() {
        let exit = |dead, code, signal| {
            parse_hosted(&format!("a|{dead}|{code}|{signal}|1|/dev/t|l|c|s|/w"))
                .unwrap()
                .exit
        };
        assert_eq!(exit("0", "", ""), None);
        assert_eq!(exit("1", "3", ""), Some(ExitReason::Code(3)));
        assert_eq!(exit("1", "", "15"), Some(ExitReason::Signal(15)));
        assert_eq!(exit("1", "", ""), Some(ExitReason::Eof));
    }
}
