//! A working copy of a repository for one agent alone, so that two in the same
//! project do not edit the same files.
//!
//! Making and removing these is all Armada ever writes with Git. Making one adds
//! a branch and a directory, and touches neither what is checked out nor what is
//! there already. One is removed only when asked to, and only if every change in
//! it is committed and every commit is somewhere else as well.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::repo::{git, parse_status, read};

/// Whether a directory is in a repository, as far as looking can tell.
pub fn in_repo(dir: &Path) -> bool {
    dir.ancestors().any(|d| d.join(".git").exists())
}

/// Where they are kept: out of the project, where they would show up as files
/// of its own.
pub fn home() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join(".armada/worktrees"))
}

/// Check out the last commit of the repository around `from` on a new branch,
/// in a new directory under `home`. Returns the counterpart of `from` there.
///
/// Without a `name` the branch gets one after the `agent`.
pub fn make(from: &Path, name: &str, agent: &str, home: &Path) -> Result<PathBuf, String> {
    let ask = |args: &[&str]| {
        read(git(from).arg("rev-parse").args(args)).map(|s| s.trim_end_matches('\n').to_string())
    };
    let common = ask(&["--path-format=absolute", "--git-common-dir"])
        .ok_or("that directory is not in a Git repository")?;
    if ask(&["--verify", "-q", "HEAD"]).is_none() {
        return Err("the repository has no commits yet".into());
    }
    let common = Path::new(&common);
    let place = |branch: &str| home.join(directory(common, branch));
    let branch_exists = |branch: &str| {
        let name = format!("refs/heads/{branch}");
        ask(&["--verify", "-q", &name]).is_some()
    };
    let branch = if name.is_empty() {
        (1..)
            .map(|n| format!("{agent}-{n}"))
            .find(|b| !branch_exists(b) && !place(b).exists())
            .ok_or("no name is left for a branch")?
    } else {
        let full = format!("refs/heads/{name}");
        if name.starts_with('-') || read(git(from).args(["check-ref-format", &full])).is_none() {
            return Err(format!("\"{name}\" cannot be the name of a branch"));
        }
        if branch_exists(name) {
            return Err(format!("there is already a branch {name}"));
        }
        name.to_string()
    };
    let dir = place(&branch);
    if dir.exists() {
        return Err(format!("{} is already there", dir.display()));
    }
    std::fs::create_dir_all(home).map_err(|e| format!("{}: {e}", home.display()))?;

    let out = git(from)
        .args(["worktree", "add", "--quiet", "-b", &branch, "--"])
        .arg(&dir)
        .arg("HEAD")
        // Nobody could see it ask.
        .env("GIT_TERMINAL_PROMPT", "0")
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("git could not be run: {e}"))?;
    // One of the repository's hooks may fail once all is in place, and then it
    // stays. Git takes back what it could not finish itself.
    if !out.status.success() && !dir.join(".git").exists() {
        let said = String::from_utf8_lossy(&out.stderr);
        let why = said.lines().rev().find(|l| !l.trim().is_empty());
        return Err(why.unwrap_or("git gave no reason").trim().to_string());
    }

    let inside = dir.join(ask(&["--show-prefix"]).unwrap_or_default());
    // Not there if nothing in it has been committed.
    Ok(if inside.is_dir() {
        inside.components().collect()
    } else {
        dir
    })
}

/// What the directory of a branch's worktree is called.
fn directory(common: &Path, branch: &str) -> String {
    format!("{}-{}", project(common), branch.replace('/', "-"))
}

/// The worktree under `home` that `dir` is in, if it is still there.
pub fn around(dir: &Path, home: &Path) -> Option<PathBuf> {
    let name = dir.strip_prefix(home).ok()?.components().next()?;
    let root = home.join(name);
    // A worktree has a file there. A directory would be a whole repository.
    root.join(".git").is_file().then_some(root)
}

/// A worktree that can go without any work being lost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spent {
    pub dir: PathBuf,
    /// The branch made for it, which goes too. `None` if it is on another now.
    pub branch: Option<String>,
    /// What is in it that Git ignores, and so knows nothing of.
    pub ignored: Vec<String>,
    /// Where the repository's own data is.
    common: PathBuf,
    head: String,
}

#[cfg(test)]
impl Spent {
    pub fn staged(dir: &str, branch: &str, ignored: &[&str]) -> Self {
        Self {
            dir: dir.into(),
            branch: Some(branch.into()),
            ignored: ignored.iter().map(|i| i.to_string()).collect(),
            common: PathBuf::new(),
            head: String::new(),
        }
    }
}

/// See whether anything would be lost with a worktree, or say what.
pub fn inspect(dir: &Path) -> Result<Spent, String> {
    let ask =
        |args: &[&str]| read(git(dir).args(args)).map(|s| s.trim_end_matches('\n').to_string());
    let unsure = || "Git cannot tell what is in it".to_string();
    // Spelled out, since settings could have it leave some of this unsaid.
    let status = read(git(dir).args([
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=normal",
        "--ignored=traditional",
        "--ignore-submodules=none",
    ]));
    let (_, files) = parse_status(&status.ok_or_else(unsure)?);
    let (ignored, changed): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| f.status == '!');

    let common = ask(&["rev-parse", "--path-format=absolute", "--git-common-dir"]);
    let common = PathBuf::from(common.ok_or_else(unsure)?);
    let head = ask(&["rev-parse", "--verify", "-q", "HEAD"]).ok_or_else(unsure)?;
    // An agent may have moved on to a branch that was there before, which is
    // not Armada's to delete.
    let branch = ask(&["symbolic-ref", "-q", "--short", "HEAD"]).filter(|b| {
        dir.file_name()
            .is_some_and(|n| *n == *directory(&common, b))
    });

    let without = branch.as_ref().map(|b| format!("--exclude={b}"));
    let mut count = vec!["rev-list", "--count", "HEAD", "--not"];
    count.extend(without.as_deref());
    count.extend(["--branches", "--tags", "--remotes"]);
    let only_here: usize = ask(&count)
        .and_then(|n| n.parse().ok())
        .ok_or_else(unsure)?;

    let some = |n: usize, one: &str, rest: &str| match n {
        0 => None,
        1 => Some(format!("1 {one} {rest}")),
        n => Some(format!("{n} {one}s {rest}")),
    };
    let lost: Vec<String> = [
        some(changed.len(), "change", "not committed"),
        some(only_here, "commit", "on no other branch"),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !lost.is_empty() {
        return Err(lost.join(", "));
    }
    Ok(Spent {
        dir: dir.to_path_buf(),
        branch,
        ignored: ignored.into_iter().map(|f| f.path).collect(),
        common,
        head,
    })
}

impl Spent {
    /// Remove it and the branch made for it, if it is still as it was.
    pub fn remove(&self) -> Result<(), String> {
        if inspect(&self.dir)? != *self {
            return Err("something in it has changed".into());
        }
        // Asked from the repository, as the worktree is about to go. Without
        // `--force`, so that Git has a last look as well.
        let run = |command: &mut std::process::Command| {
            let out = command.stderr(Stdio::piped()).output();
            let out = out.map_err(|e| format!("git could not be run: {e}"))?;
            if out.status.success() {
                return Ok(());
            }
            Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
        };
        run(git(&self.common)
            .args(["worktree", "remove", "--"])
            .arg(&self.dir))?;
        if let Some(branch) = &self.branch {
            // Seen to be elsewhere just now. `-d` would only compare it with
            // whatever the project has checked out.
            run(git(&self.common).args(["branch", "-q", "-D", "--", branch]))
                .map_err(|why| format!("only its branch {branch} is left: {why}"))?;
        }
        Ok(())
    }
}

/// What a repository is called, going by where its data is: the same from any
/// of its worktrees.
fn project(common: &Path) -> String {
    let named = if common.file_name().is_some_and(|n| n == ".git") {
        common.parent().unwrap_or(common)
    } else {
        common
    };
    let name = named.file_name().unwrap_or_default().to_string_lossy();
    name.strip_suffix(".git").unwrap_or(&name).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let id = std::process::id();
            let dir = std::env::temp_dir().join(format!("armada-trees-{tag}-{id}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("reef/src/deep")).unwrap();
            Self(dir.canonicalize().unwrap())
        }

        fn git(&self, args: &[&str]) -> String {
            let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
            let quiet = ["-c", "commit.gpgsign=false"];
            let mut command = git(&self.0.join("reef"));
            read(command.args(who).args(quiet).args(args)).unwrap_or_else(|| panic!("{args:?}"))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn each_is_a_branch_and_a_directory_of_its_own() {
        let s = Scratch::new("make");
        let reef = s.0.join("reef");
        let home = s.0.join("trees");
        assert!(!in_repo(&reef.join("src")));
        assert!(
            make(&reef, "", "claude", &home)
                .unwrap_err()
                .contains("not in")
        );
        s.git(&["init", "-q", "-b", "main"]);
        assert!(in_repo(&reef.join("src")));
        let early = make(&reef, "", "claude", &home).unwrap_err();
        assert!(early.contains("no commits"), "{early}");

        std::fs::write(reef.join("src/a"), "one").unwrap();
        s.git(&["add", "."]);
        s.git(&["commit", "-qm", "one"]);
        std::fs::write(reef.join("src/a"), "not committed").unwrap();

        let first = make(&reef.join("src"), "", "claude", &home).unwrap();
        assert_eq!(first, home.join("reef-claude-1/src"));
        assert_eq!(std::fs::read_to_string(first.join("a")).unwrap(), "one");
        // Asked from the first one, the project is still the same.
        let second = make(&first, "", "claude", &home).unwrap();
        assert_eq!(second, home.join("reef-claude-2/src"));
        // What was never committed has no counterpart.
        let named = make(&reef.join("src/deep"), "fix/tide", "claude", &home).unwrap();
        assert_eq!(named, home.join("reef-fix-tide"));

        for (name, why) in [
            ("fix/tide", "already a branch"),
            ("fix-tide", "already there"),
            ("-f", "cannot be"),
            ("a..b", "cannot be"),
        ] {
            let said = make(&reef, name, "claude", &home).unwrap_err();
            assert!(said.contains(why), "{name}: {said}");
        }

        // The project itself is as it was.
        assert_eq!(s.git(&["branch", "--show-current"]).trim(), "main");
        assert_eq!(s.git(&["status", "--porcelain"]), " M src/a\n");
        let branches = s.git(&["branch", "--format=%(refname:short)"]);
        let expected = ["claude-1", "claude-2", "fix/tide", "main"];
        assert_eq!(branches.lines().collect::<Vec<_>>(), expected);
    }

    #[test]
    fn a_hook_that_fails_does_not_lose_the_worktree() {
        use std::os::unix::fs::PermissionsExt;

        let s =
            Scratch(std::env::temp_dir().join(format!("armada-trees-hook-{}", std::process::id())));
        let reef = s.0.join("reef");
        std::fs::create_dir_all(&reef).unwrap();
        s.git(&["init", "-q"]);
        s.git(&["commit", "-qm", "one", "--allow-empty"]);
        let hook = reef.join(".git/hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&hook, PermissionsExt::from_mode(0o755)).unwrap();
        let made = make(&reef, "tide", "sh", &s.0.join("trees")).unwrap();
        assert!(made.join(".git").exists());
    }

    #[test]
    fn one_can_go_only_if_nothing_is_lost_with_it() {
        let s = Scratch::new("spent");
        let reef = s.0.join("reef");
        let home = s.0.join("trees");
        s.git(&["init", "-q", "-b", "main"]);
        std::fs::write(reef.join("src/a"), "one").unwrap();
        std::fs::write(reef.join(".gitignore"), "*.log\nbuilt/\n").unwrap();
        s.git(&["add", "."]);
        s.git(&["commit", "-qm", "one"]);
        // Settings that would hide what is there.
        s.git(&["config", "status.showUntrackedFiles", "no"]);

        let cwd = make(&reef.join("src"), "fix/tide", "claude", &home).unwrap();
        let tree = around(&cwd, &home).unwrap();
        assert_eq!(tree, home.join("reef-fix-tide"));
        assert_eq!(around(&reef, &home), None);
        assert_eq!(around(&home, &home), None);
        assert_eq!(around(&home.join("gone/src"), &home), None);
        let there = |args: &[&str]| {
            let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
            let quiet = ["-c", "commit.gpgsign=false"];
            read(git(&tree).args(who).args(quiet).args(args)).unwrap_or_else(|| panic!("{args:?}"))
        };

        std::fs::write(tree.join("new"), "").unwrap();
        std::fs::write(tree.join("src/a"), "two").unwrap();
        assert_eq!(inspect(&tree).unwrap_err(), "2 changes not committed");
        there(&["add", "."]);
        there(&["commit", "-qm", "two"]);
        std::fs::write(tree.join("newer"), "").unwrap();
        let both = "1 change not committed, 1 commit on no other branch";
        assert_eq!(inspect(&tree).unwrap_err(), both);
        std::fs::remove_file(tree.join("newer")).unwrap();
        // A commit on no branch at all is no safer.
        there(&["checkout", "-q", "--detach"]);
        there(&["commit", "-qm", "three", "--allow-empty"]);
        assert!(inspect(&tree).unwrap_err().contains("1 commit"));
        there(&["checkout", "-q", "fix/tide"]);

        s.git(&["merge", "-q", "fix/tide"]);
        std::fs::write(tree.join("a.log"), "").unwrap();
        std::fs::create_dir(tree.join("built")).unwrap();
        std::fs::write(tree.join("built/x"), "").unwrap();
        let spent = inspect(&tree).unwrap();
        assert_eq!(spent.branch.as_deref(), Some("fix/tide"));
        assert_eq!(spent.ignored, ["a.log", "built/"]);

        // What has changed since it was asked about stays.
        std::fs::write(tree.join("late"), "").unwrap();
        assert!(spent.remove().unwrap_err().contains("not committed"));
        std::fs::remove_file(tree.join("late")).unwrap();
        std::fs::write(tree.join("b.log"), "").unwrap();
        assert!(spent.remove().unwrap_err().contains("has changed"));
        std::fs::remove_file(tree.join("b.log")).unwrap();
        assert!(tree.join("src/a").exists());

        spent.remove().unwrap();
        assert!(!tree.exists());
        assert_eq!(s.git(&["branch", "--format=%(refname:short)"]), "main\n");
        assert_eq!(s.git(&["worktree", "list"]).lines().count(), 1);
        assert_eq!(std::fs::read_to_string(reef.join("src/a")).unwrap(), "two");
    }

    #[test]
    fn a_branch_that_was_not_made_for_it_stays() {
        let s = Scratch::new("other");
        s.git(&["init", "-q", "-b", "main"]);
        s.git(&["commit", "-qm", "one", "--allow-empty"]);
        s.git(&["branch", "older"]);
        let home = s.0.join("trees");
        let tree = make(&s.0.join("reef"), "", "claude", &home).unwrap();
        read(git(&tree).args(["checkout", "-q", "older"])).unwrap();
        let spent = inspect(&tree).unwrap();
        assert_eq!(spent.branch, None);
        spent.remove().unwrap();
        let branches = s.git(&["branch", "--format=%(refname:short)"]);
        assert_eq!(branches, "claude-1\nmain\nolder\n");
    }

    #[test]
    fn a_project_is_named_after_its_repository() {
        for (common, name) in [
            ("/work/reef/.git", "reef"),
            ("/srv/reef.git", "reef"),
            ("/work/sea/.git/modules/reef", "reef"),
        ] {
            assert_eq!(project(Path::new(common)), name);
        }
    }
}
