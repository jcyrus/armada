use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

/// A terminal with Codex running in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    pub pid: i32,
    pub cwd: Option<PathBuf>,
    pub started: SystemTime,
}

/// A thread somebody has open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    pub id: String,
    /// The process holding it: a terminal, or the server many of them share.
    pub holder: i32,
    pub cwd: PathBuf,
    pub created: SystemTime,
}

/// How far apart a terminal and the thread it opened may have started. `ps`
/// counts whole seconds, and Codex takes a moment to get going.
const TOGETHER: Duration = Duration::from_secs(5);

/// Work out which thread each terminal is showing.
///
/// A terminal holding its own thread settles it. Otherwise the thread belongs
/// to the shared server and has to be recognised by folder, and among several
/// in one folder by having started when the terminal did. What cannot be told
/// apart is left out: showing one agent's work under another's name is worse
/// than showing none.
pub fn assign(
    terminals: &[Terminal],
    threads: &[&Thread],
    before: &HashMap<i32, String>,
) -> HashMap<i32, String> {
    let mut out: HashMap<i32, String> = HashMap::new();

    for terminal in terminals {
        // More than one after starting afresh: the newest is on screen.
        let own = threads.iter().filter(|t| t.holder == terminal.pid);
        if let Some(thread) = own.max_by_key(|t| t.created) {
            out.insert(terminal.pid, thread.id.clone());
        }
    }

    let pids: HashSet<i32> = terminals.iter().map(|t| t.pid).collect();
    let shared: Vec<&&Thread> = threads
        .iter()
        .filter(|t| !pids.contains(&t.holder))
        .collect();
    let folders: HashSet<&PathBuf> = shared.iter().map(|t| &t.cwd).collect();
    for folder in folders {
        let mut waiting: Vec<&Terminal> = terminals
            .iter()
            .filter(|t| t.cwd.as_ref() == Some(folder) && !out.contains_key(&t.pid))
            .collect();
        let mut free: Vec<&Thread> = shared
            .iter()
            .filter(|t| &t.cwd == folder)
            .map(|t| **t)
            .collect();

        // The only terminal in a folder shows its newest thread, which also
        // follows it when it starts afresh.
        if let [terminal] = waiting[..] {
            if let Some(thread) = free.iter().max_by_key(|t| t.created) {
                out.insert(terminal.pid, thread.id.clone());
            }
            continue;
        }

        let mut settle = |rule: &dyn Fn(&Terminal, &Thread) -> bool| {
            waiting.retain(|terminal| {
                let mut fits = (0..free.len()).filter(|i| rule(terminal, free[*i]));
                let (Some(i), None) = (fits.next(), fits.next()) else {
                    return true;
                };
                out.insert(terminal.pid, free.swap_remove(i).id.clone());
                false
            });
        };
        settle(&|terminal, thread| before.get(&terminal.pid) == Some(&thread.id));
        settle(&|terminal, thread| gap(terminal.started, thread.created) <= TOGETHER);
        if let ([terminal], [thread]) = (&waiting[..], &free[..]) {
            out.insert(terminal.pid, thread.id.clone());
        }
    }
    out
}

fn gap(a: SystemTime, b: SystemTime) -> Duration {
    a.duration_since(b).unwrap_or_else(|e| e.duration())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: i32 = 1;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn terminal(pid: i32, cwd: &str, started: u64) -> Terminal {
        Terminal {
            pid,
            cwd: Some(cwd.into()),
            started: at(started),
        }
    }

    fn thread(id: &str, holder: i32, cwd: &str, created: u64) -> Thread {
        Thread {
            id: id.into(),
            holder,
            cwd: cwd.into(),
            created: at(created),
        }
    }

    fn assigned(
        terminals: &[Terminal],
        threads: &[Thread],
        before: &[(i32, &str)],
    ) -> Vec<(i32, String)> {
        let before = before.iter().map(|(p, t)| (*p, t.to_string())).collect();
        let threads: Vec<&Thread> = threads.iter().collect();
        let mut out: Vec<_> = assign(terminals, &threads, &before).into_iter().collect();
        out.sort();
        out
    }

    fn pairs(expected: &[(i32, &str)]) -> Vec<(i32, String)> {
        expected.iter().map(|(p, t)| (*p, t.to_string())).collect()
    }

    #[test]
    fn a_terminal_shows_the_thread_it_holds() {
        let got = assigned(
            &[terminal(10, "/a", 100), terminal(11, "/a", 100)],
            &[thread("x", 11, "/a", 5), thread("y", 10, "/a", 900)],
            &[],
        );
        assert_eq!(got, pairs(&[(10, "y"), (11, "x")]));
    }

    #[test]
    fn a_shared_thread_is_recognised_by_folder() {
        let got = assigned(
            &[terminal(10, "/a", 100), terminal(11, "/b", 100)],
            &[thread("x", SERVER, "/b", 5), thread("y", SERVER, "/a", 900)],
            &[],
        );
        assert_eq!(got, pairs(&[(10, "y"), (11, "x")]));
    }

    #[test]
    fn two_in_one_folder_are_told_apart_by_when_they_started() {
        let got = assigned(
            &[terminal(10, "/a", 100), terminal(11, "/a", 200)],
            &[
                thread("x", SERVER, "/a", 201),
                thread("y", SERVER, "/a", 101),
            ],
            &[],
        );
        assert_eq!(got, pairs(&[(10, "y"), (11, "x")]));
    }

    #[test]
    fn a_match_stands_when_a_second_terminal_joins_it() {
        // The first resumed an old thread, which only the folder gave away.
        let got = assigned(
            &[terminal(10, "/a", 100), terminal(11, "/a", 200)],
            &[
                thread("old", SERVER, "/a", 5),
                thread("new", SERVER, "/a", 201),
            ],
            &[(10, "old")],
        );
        assert_eq!(got, pairs(&[(10, "old"), (11, "new")]));
    }

    #[test]
    fn what_cannot_be_told_apart_is_left_out() {
        let got = assigned(
            &[terminal(10, "/a", 100), terminal(11, "/a", 200)],
            &[thread("x", SERVER, "/a", 5), thread("y", SERVER, "/a", 6)],
            &[],
        );
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn a_terminal_without_a_thread_has_none() {
        assert!(assigned(&[terminal(10, "/a", 100)], &[], &[(10, "gone")]).is_empty());
    }
}
