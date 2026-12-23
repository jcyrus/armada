//! Questions about processes and files that agents do not answer themselves.
//!
//! Everything here runs a program or touches the disk, so callers keep what
//! they learn: a process does not change terminal, nor a lock its holder.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Whether a process exists.
pub fn is_alive(pid: i32) -> bool {
    rustix::process::Pid::from_raw(pid).is_some_and(|pid| {
        // Not being allowed to signal it still means that it is there.
        rustix::process::test_kill_process(pid) != Err(rustix::io::Errno::SRCH)
    })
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
    fn this_process_is_alive_and_an_absurd_one_is_not() {
        assert!(is_alive(std::process::id() as i32));
        assert!(!is_alive(i32::MAX));
    }
}
