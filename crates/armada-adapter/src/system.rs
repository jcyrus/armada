//! Questions about processes and files that agents do not answer themselves.
//!
//! Everything here runs a program or touches the disk, so callers keep what
//! they learn: a process does not change terminal, nor a lock its holder.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Whether a process exists.
pub fn is_alive(pid: i32) -> bool {
    rustix::process::Pid::from_raw(pid).is_some_and(|pid| {
        // Not being allowed to signal it still means that it is there.
        rustix::process::test_kill_process(pid) != Err(rustix::io::Errno::SRCH)
    })
}

/// One particular process, still told apart if its number is used again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pid: i32,
    started: String,
    tty: Option<String>,
}

impl Running {
    /// The process `pid`, if it is one that runs `program`. What an agent wrote
    /// down about itself can outlive it, so the number alone is not enough.
    pub fn find(pid: i32, program: &str) -> Option<Self> {
        let fields = ["-o", "tty=,lstart=,args=", "-p", &pid.to_string()];
        Self::parse(pid, &output("ps", fields), program)
    }

    fn parse(pid: i32, line: &str, program: &str) -> Option<Self> {
        let fields: Vec<&str> = line.split_whitespace().collect();
        // The start is a date in five words. The program comes after it, or
        // after the interpreter that runs it.
        let (tty, started, args) = (fields.first()?, fields.get(1..6)?, &fields[6..]);
        let named = |arg: &&str| Path::new(arg).file_name().is_some_and(|n| n == program);
        args.iter().take(2).any(named).then(|| Self {
            pid,
            started: started.join(" "),
            tty: tty_path(tty),
        })
    }

    /// Ask it to exit, and wait until it has. Returns whether it did.
    ///
    /// It is never forced to. Codex exits without giving its terminal back, so
    /// that is done here: otherwise a shell is left behind on a dead screen,
    /// with every move of the mouse typed into it.
    pub fn stop(&self, program: &str, patience: Duration) -> bool {
        if Self::find(self.pid, program).as_ref() != Some(self) {
            return !is_alive(self.pid);
        }
        let Some(pid) = rustix::process::Pid::from_raw(self.pid) else {
            return false;
        };
        if rustix::process::kill_process(pid, rustix::process::Signal::TERM).is_err() {
            return !is_alive(self.pid);
        }
        let asked = Instant::now();
        while is_alive(self.pid) {
            if asked.elapsed() > patience {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if let Some(tty) = &self.tty {
            give_back(Path::new(tty));
        }
        true
    }
}

/// Put a terminal back as a shell expects it: no mouse or focus reports, plain
/// keys, the normal screen, and a cursor. None of it matters to a terminal that
/// is in order already, or that closed with the agent.
fn give_back(tty: &Path) {
    use rustix::fs::{Mode, OFlags};

    const PLAIN: &[u8] =
        b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\x1b[<u\x1b[?1049l\x1b[?25h";
    let flags = OFlags::WRONLY | OFlags::NOCTTY | OFlags::NONBLOCK;
    if let Ok(tty) = rustix::fs::open(tty, flags, Mode::empty()) {
        let _ = std::fs::File::from(tty).write_all(PLAIN);
    }
}

/// The terminal device of each process that has one, as tmux writes it.
pub fn ttys(pids: &[i32]) -> HashMap<i32, String> {
    if pids.is_empty() {
        return HashMap::new();
    }
    let text = output("ps", ["-o", "pid=,tty=", "-p", &join(pids)]);
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.parse().ok()?, tty_path(fields.next()?)?))
        })
        .collect()
}

/// A process with a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: i32,
    pub age: Duration,
    pub args: Vec<String>,
}

/// Every process running `program` in a terminal.
///
/// Costs tens of milliseconds of CPU, so not something to poll.
pub fn in_terminals(program: &str) -> Vec<Process> {
    parse_processes(&output("ps", ["-axo", "pid=,tty=,etime=,args="]), program)
}

fn parse_processes(text: &str, program: &str) -> Vec<Process> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            tty_path(fields.next()?)?;
            let age = parse_etime(fields.next()?)?;
            let args: Vec<String> = fields.map(String::from).collect();
            let name = Path::new(args.first()?).file_name()?;
            (name == program).then_some(Process { pid, age, args })
        })
        .collect()
}

/// `ps` writes elapsed time as `[[dd-]hh:]mm:ss`.
fn parse_etime(text: &str) -> Option<Duration> {
    let (days, clock) = match text.split_once('-') {
        Some((d, rest)) => (d.parse::<u64>().ok()?, rest),
        None => (0, text),
    };
    let mut secs = 0;
    for part in clock.split(':') {
        secs = secs * 60 + part.parse::<u64>().ok()?;
    }
    Some(Duration::from_secs(days * 86_400 + secs))
}

/// `?` and `??` mean a process has no terminal.
fn tty_path(tty: &str) -> Option<String> {
    (!tty.starts_with('?')).then(|| format!("/dev/{tty}"))
}

/// Which process has each of these files open.
pub fn holders(files: &[PathBuf]) -> HashMap<PathBuf, i32> {
    if files.is_empty() {
        return HashMap::new();
    }
    let args = ["-Fpn".into(), "--".into()]
        .into_iter()
        .chain(files.iter().map(|f| f.clone().into_os_string()));
    parse_lsof(&output("lsof", args))
        .into_iter()
        .map(|(pid, name)| (name, pid))
        .collect()
}

/// The working directory of each process.
pub fn working_dirs(pids: &[i32]) -> HashMap<i32, PathBuf> {
    if pids.is_empty() {
        return HashMap::new();
    }
    let args = ["-a", "-d", "cwd", "-Fpn", "-p", &join(pids)];
    parse_lsof(&output("lsof", args)).into_iter().collect()
}

/// `lsof -F` prints a `p<pid>` line, then an `n<name>` line per file.
fn parse_lsof(text: &str) -> Vec<(i32, PathBuf)> {
    let mut out = Vec::new();
    let mut pid = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().ok();
        } else if let (Some(name), Some(pid)) = (line.strip_prefix('n'), pid) {
            out.push((pid, PathBuf::from(name)));
        }
    }
    out
}

/// The ids whose `<id>.lock` in `dir` somebody holds a lock on.
///
/// Agents mark a conversation as open this way, and the files of closed ones
/// can be left behind, so it is the lock that says so and not the file.
///
/// Asking has a small cost: testing a lock that *nobody* holds takes it for the
/// microseconds until it is released, during which an agent opening that very
/// conversation could be refused. A shared lock is requested to keep that as
/// unlikely as it can be.
pub fn held_locks(dir: &Path) -> Vec<String> {
    use rustix::fs::{FlockOperation, flock};

    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut held: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("lock") {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_string();
            let file = std::fs::File::open(&path).ok()?;
            match flock(&file, FlockOperation::NonBlockingLockShared) {
                Ok(()) => {
                    let _ = flock(&file, FlockOperation::Unlock);
                    None
                }
                Err(_) => Some(id),
            }
        })
        .collect();
    // Never by activity: rows would swap places under whoever is reading them.
    held.sort();
    held
}

fn join(pids: &[i32]) -> String {
    let pids: Vec<String> = pids.iter().map(i32::to_string).collect();
    pids.join(",")
}

/// What a command prints, or nothing if it cannot be run: not being able to
/// place an agent leaves it visible, only out of reach.
fn output<A: Into<OsString>>(program: &str, args: impl IntoIterator<Item = A>) -> String {
    Command::new(program)
        .args(args.into_iter().map(Into::into))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_named_program_in_a_terminal_is_found() {
        let found = parse_processes(
            "  101 ttys005     01:02 codex -m x hello\n\
             \x20 102 ??       09:01:02 /x/bin/codex app-server\n\
             \x20 103 pts/3  2-00:00:01 /usr/bin/codex\n\
             \x20 104 ttys006     00:01 vim codex\n",
            "codex",
        );
        let ids: Vec<_> = found.iter().map(|p| (p.pid, p.age.as_secs())).collect();
        assert_eq!(ids, [(101, 62), (103, 172_801)]);
        assert_eq!(found[0].args[1..], ["-m", "x", "hello"]);
    }

    #[test]
    fn files_are_matched_to_the_process_listed_above_them() {
        let found = parse_lsof("p10\nf3\nn/x/aaa.lock\np20\nf4\nn/x/bbb.lock\n");
        assert_eq!(
            found,
            [(10, "/x/aaa.lock".into()), (20, "/x/bbb.lock".into())]
        );
    }

    #[test]
    fn a_process_is_known_by_what_it_runs_and_when_it_started() {
        let line = |args: &str| format!("ttys005 Thu Dec 24 09:55:00 2026 {args}\n");
        let found = |args: &str| Running::parse(7, &line(args), "claude");
        let running = found("/opt/bin/claude --continue").unwrap();
        assert_eq!(running.tty.as_deref(), Some("/dev/ttys005"));
        assert_eq!(running.started, "Thu Dec 24 09:55:00 2026");
        assert!(found("node /usr/bin/claude").is_some());
        assert!(found("vim -p claude").is_none());
        assert!(found("claudette").is_none());
        assert!(Running::parse(7, "", "claude").is_none());
    }

    #[test]
    fn only_the_process_that_was_meant_is_stopped() {
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id() as i32;
        let sleep = Running::find(pid, "sleep").unwrap();
        assert!(Running::find(pid, "claude").is_none());

        // The same number, but not the same process.
        let earlier = Running {
            started: "Thu Jan 1 00:00:00 1970".into(),
            ..sleep.clone()
        };
        assert!(!earlier.stop("sleep", Duration::ZERO));
        assert!(child.try_wait().unwrap().is_none(), "left alone");

        let waiting = std::thread::spawn(move || child.wait());
        assert!(sleep.stop("sleep", Duration::from_secs(5)));
        assert!(!waiting.join().unwrap().unwrap().success());
    }

    #[test]
    fn this_process_is_alive_and_an_absurd_one_is_not() {
        assert!(is_alive(std::process::id() as i32));
        assert!(!is_alive(i32::MAX));
    }
}
