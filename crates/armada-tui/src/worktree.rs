//! A working copy of a repository for one agent alone, so that two in the same
//! project do not edit the same files.
//!
//! Making one is the only thing Armada ever writes with Git. It adds a branch
//! and a directory, and touches neither what is checked out nor what is there
//! already. Removing them is left to whoever knows if the work is wanted.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::repo::{git, read};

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
    let project = project(Path::new(&common));

    let place = |branch: &str| home.join(format!("{project}-{}", branch.replace('/', "-")));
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
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("armada-trees-{}", std::process::id()));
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
        let s = Scratch::new();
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
