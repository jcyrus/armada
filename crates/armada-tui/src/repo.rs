//! What has changed in the project an agent is working in.
//!
//! Git is asked on a thread of its own. Here it is only asked to read, and in
//! ways that take no lock, because the agent is using the same repository and
//! must not find it busy.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// How often to look while the agent is working, and while it is not.
const LIVELY: Duration = Duration::from_secs(3);
const STILL: Duration = Duration::from_secs(10);

/// The most of a diff that is read. Nobody scrolls through more.
const DIFF_LIMIT: u64 = 1 << 20;

/// One file that differs from the last commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// Relative to the repository. Ends in `/` for a new directory.
    pub path: String,
    /// As Git names it: `M`, `A`, `D`, `R`, `U` for a conflict, `?` for new.
    pub status: char,
    /// Lines added and removed, when Git can count them.
    pub lines: Option<(u64, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changes {
    /// The directory this was asked about.
    pub cwd: PathBuf,
    /// `None` if that is not in a repository.
    pub root: Option<PathBuf>,
    pub branch: String,
    pub files: Vec<FileChange>,
}

#[derive(Debug)]
pub enum RepoEvent {
    Changes(Changes),
    Diff { path: String, lines: Vec<String> },
}

/// What to follow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watch {
    pub cwd: PathBuf,
    /// Where to look if that is not in a repository. Agents are often started
    /// in the directory above several, and then work in one of them.
    pub fallback: Option<PathBuf>,
    /// Whether somebody is at work in it.
    pub lively: bool,
}

enum Request {
    Watch(Option<Watch>),
    Diff(PathBuf, FileChange),
}

/// A handle to the thread that asks Git, which stops when this is dropped.
pub struct Repo {
    requests: Sender<Request>,
    watching: Option<Watch>,
}

impl Repo {
    pub fn spawn(report: impl Fn(RepoEvent) + Send + 'static) -> std::io::Result<Self> {
        let (requests, inbox) = mpsc::channel();
        std::thread::Builder::new()
            .name("armada:repo".into())
            .spawn(move || {
                let mut watching: Option<Watch> = None;
                let mut last: Option<Changes> = None;
                let mut wait = Duration::ZERO;
                loop {
                    let idle = Duration::from_secs(3600);
                    let wait_now = watching.as_ref().map_or(idle, |_| wait);
                    match inbox.recv_timeout(wait_now) {
                        Ok(Request::Watch(new)) => {
                            let cwd = |w: &Option<Watch>| w.as_ref().map(|w| w.cwd.clone());
                            let moved = cwd(&watching) != cwd(&new);
                            watching = new;
                            if moved {
                                last = None;
                            }
                            // Moving through the fleet passes over projects
                            // nobody is going to look at.
                            wait = Duration::from_millis(120);
                            continue;
                        }
                        Ok(Request::Diff(root, file)) => {
                            report(RepoEvent::Diff {
                                lines: diff(&root, &file),
                                path: file.path,
                            });
                            continue;
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                    let Some(watch) = &watching else {
                        continue;
                    };
                    let started = Instant::now();
                    let found = changes(&watch.cwd, watch.fallback.as_deref());
                    // A repository that is slow to look at is looked at less.
                    wait = (if watch.lively { LIVELY } else { STILL }).max(started.elapsed() * 20);
                    if last.as_ref() != Some(&found) {
                        last = Some(found.clone());
                        report(RepoEvent::Changes(found));
                    }
                }
            })?;
        Ok(Self {
            requests,
            watching: None,
        })
    }

    /// Choose what to follow. Cheap to call repeatedly with the same answer.
    pub fn watch(&mut self, watch: Option<Watch>) {
        if watch != self.watching {
            self.watching.clone_from(&watch);
            let _ = self.requests.send(Request::Watch(watch));
        }
    }

    /// Ask for the diff of one file.
    pub fn diff(&self, root: &Path, file: &FileChange) {
        let _ = self
            .requests
            .send(Request::Diff(root.to_path_buf(), file.clone()));
    }
}

/// A Git command that does nothing besides what it is asked.
pub fn git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        // Neither starts a background process nor runs one of the repository's.
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
        .args(["-c", "core.quotepath=off", "-C"])
        .arg(dir)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    // Set when the cockpit itself was started from a Git hook.
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
        command.env_remove(name);
    }
    command
}

const PLAIN: [&str; 3] = ["--no-ext-diff", "--no-textconv", "--no-color"];

/// What it printed, if it succeeded.
pub fn read(command: &mut Command) -> Option<String> {
    let out = command.output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    out.status.success().then_some(text)
}

fn changes(cwd: &Path, fallback: Option<&Path>) -> Changes {
    let mut found = Changes {
        cwd: cwd.to_path_buf(),
        root: None,
        branch: String::new(),
        files: Vec::new(),
    };
    let root_of = |dir| read(git(dir).args(["rev-parse", "--show-toplevel"]));
    let Some(root) = root_of(cwd).or_else(|| root_of(fallback?)) else {
        return found;
    };
    let root = PathBuf::from(root.trim_end_matches('\n'));
    let status = ["status", "--porcelain=v1", "-z", "--branch"];
    if let Some(status) = read(git(&root).args(status)) {
        (found.branch, found.files) = parse_status(&status);
    }
    // Fails before the first commit, when there is nothing to compare with.
    let count = ["diff", "--numstat", "-z", "HEAD"];
    if !found.files.is_empty()
        && let Some(counts) = read(git(&root).args(count).args(PLAIN))
    {
        let counts = parse_counts(&counts);
        for file in &mut found.files {
            file.lines = counts.get(&file.path).copied();
        }
    }
    found.root = Some(root);
    found
}

/// The branch and the files `git status --porcelain=v1 -z --branch` tells of.
pub fn parse_status(text: &str) -> (String, Vec<FileChange>) {
    let mut branch = String::new();
    let mut files = Vec::new();
    let mut fields = text.split('\0');
    while let Some(field) = fields.next() {
        if let Some(head) = field.strip_prefix("## ") {
            let name = head.strip_prefix("No commits yet on ").unwrap_or(head);
            branch = name.split("...").next().unwrap_or(name).to_string();
            continue;
        }
        let (Some(code), Some(path)) = (field.get(..2), field.get(3..)) else {
            continue;
        };
        // What it was called before follows as a field of its own.
        if code.contains(['R', 'C']) {
            fields.next();
        }
        let status = match code {
            "??" => '?',
            "DD" | "AA" => 'U',
            _ if code.contains('U') => 'U',
            _ => code.trim().chars().next().unwrap_or('M'),
        };
        files.push(FileChange {
            path: path.to_string(),
            status,
            lines: None,
        });
    }
    (branch, files)
}

fn parse_counts(text: &str) -> HashMap<String, (u64, u64)> {
    let mut counts = HashMap::new();
    let mut fields = text.split('\0');
    while let Some(field) = fields.next() {
        let mut parts = field.splitn(3, '\t');
        let (Some(added), Some(removed), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        // A rename leaves the path empty, and gives the old and the new after.
        let path = if path.is_empty() {
            fields.next();
            fields.next().unwrap_or_default()
        } else {
            path
        };
        // Binary files have `-` for both.
        if let (Ok(added), Ok(removed)) = (added.parse(), removed.parse()) {
            counts.insert(path.to_string(), (added, removed));
        }
    }
    counts
}

fn diff(root: &Path, file: &FileChange) -> Vec<String> {
    let mut command = git(root);
    if file.path.ends_with('/') {
        command
            .args(["ls-files", "--others", "--exclude-standard", "--"])
            .arg(&file.path);
    } else if file.status == '?' {
        command
            .args(["diff", "--no-index"])
            .args(PLAIN)
            .args(["--", "/dev/null", &file.path]);
    } else {
        // Before the first commit there is only what has been staged.
        let commit = read(git(root).args(["rev-parse", "--verify", "-q", "HEAD"]));
        command.arg("diff").args(PLAIN);
        command.arg(if commit.is_some() { "HEAD" } else { "--cached" });
        command.args(["--", &file.path]);
    }
    let Ok(mut child) = command.stdout(Stdio::piped()).spawn() else {
        return vec!["git could not be run".into()];
    };
    let mut bytes = Vec::new();
    if let Some(out) = child.stdout.take() {
        let _ = out.take(DIFF_LIMIT).read_to_end(&mut bytes);
    }
    let cut = bytes.len() as u64 == DIFF_LIMIT;
    // It may still have more to say, which nobody is going to read.
    let _ = child.kill();
    let _ = child.wait();

    let mut lines: Vec<String> = String::from_utf8_lossy(&bytes)
        .lines()
        .map(printable)
        .collect();
    if cut {
        lines.push("… and more than can be shown here".into());
    }
    if lines.is_empty() {
        lines.push("nothing to show".into());
    }
    lines
}

/// A line of a file, without anything that a terminal would act on.
fn printable(line: &str) -> String {
    line.replace('\t', "    ")
        .chars()
        .map(|c| if c.is_control() { '·' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Project(PathBuf);

    impl Project {
        fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("armada-repo-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            // As Git reports it, which on macOS is not how it is reached.
            Self(dir.canonicalize().unwrap())
        }

        fn git(&self, args: &[&str]) {
            let ok = Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args([
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "core.hooksPath=/dev/null",
                ])
                .arg("-C")
                .arg(&self.0)
                .args(args)
                .stdout(Stdio::null())
                .status()
                .unwrap()
                .success();
            assert!(ok, "{args:?}");
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_working_tree_is_read_whatever_state_it_is_in() {
        let p = Project::new("tree");
        assert_eq!(changes(&p.0, None).root, None);

        p.git(&["init", "-q", "-b", "trunk"]);
        p.write("kept name.txt", "1\n2\n3\n");
        p.write("old.txt", "a\nb\nc\nd\ne\n");
        p.git(&["add", "."]);
        let found = changes(&p.0, None);
        assert_eq!((found.branch.as_str(), found.files.len()), ("trunk", 2));
        assert!(diff(&p.0, &found.files[0]).contains(&"+1".to_string()));

        p.git(&["commit", "-qm", "one"]);
        assert_eq!(changes(&p.0, None).files, []);

        p.write("kept name.txt", "1\n2\nthree\tx\u{1b}[31m\n4\n");
        p.git(&["mv", "old.txt", "new é.txt"]);
        p.write("fresh.txt", "hello\n");
        p.write("dir/a.txt", "x\n");
        // From a subdirectory, since that is where an agent may be.
        let found = changes(&p.0.join("dir"), None);
        assert_eq!(found.root.as_ref(), Some(&p.0));
        let file = |path: &str| found.files.iter().find(|f| f.path == path).unwrap();
        let kept = file("kept name.txt");
        assert_eq!((kept.status, kept.lines), ('M', Some((2, 1))));
        assert_eq!(file("new é.txt").status, 'R');
        assert_eq!(
            (file("fresh.txt").status, file("fresh.txt").lines),
            ('?', None)
        );
        assert_eq!(found.files.len(), 4);

        let shown = diff(&p.0, kept);
        assert!(shown.contains(&"-3".to_string()), "{shown:?}");
        assert!(shown.contains(&"+three    x·[31m".to_string()), "{shown:?}");
        assert!(diff(&p.0, file("fresh.txt")).contains(&"+hello".to_string()));
        assert_eq!(diff(&p.0, file("dir/")), ["dir/a.txt"]);
    }

    #[test]
    fn the_repository_worked_in_stands_in_for_the_directory_above() {
        let p = Project::new("above");
        let inner = p.0.join("inner");
        p.write("inner/a", "1\n");
        let ok = git(&inner).args(["init", "-q"]).status().unwrap().success();
        assert!(ok);
        let found = changes(&p.0, Some(&inner));
        assert_eq!((&found.cwd, found.root.as_ref()), (&p.0, Some(&inner)));
        assert_eq!(found.files.len(), 1);
    }

    #[test]
    fn looking_takes_no_lock() {
        let p = Project::new("lock");
        p.git(&["init", "-q"]);
        p.write("a", "1\n");
        p.git(&["add", "."]);
        p.git(&["commit", "-qm", "one"]);
        p.write("a", "2\n");
        // As if the agent were in the middle of a commit.
        p.write(".git/index.lock", "");
        assert_eq!(changes(&p.0, None).files.len(), 1);
    }
}
