use std::path::{Path, PathBuf};

use crate::input::Key;

/// Which field the prompt is editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Directory,
    Command,
}

/// What the prompt wants the app to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Still editing.
    Pending,
    Cancelled,
    Launch {
        cwd: PathBuf,
        command: String,
    },
}

/// The "start a vessel" modal: pick a directory, confirm a command.
///
/// Ad-hoc rather than a config file. Starting an agent is something you do in
/// the middle of thinking about a project, and a file to maintain would be one
/// more thing between the impulse and the agent running.
pub struct SpawnPrompt {
    candidates: Vec<PathBuf>,
    filter: String,
    matches: Vec<usize>,
    selected: usize,
    command: String,
    field: Field,
}

impl SpawnPrompt {
    pub fn new(candidates: Vec<PathBuf>, default_command: &str) -> Self {
        let mut prompt = Self {
            candidates,
            filter: String::new(),
            matches: Vec::new(),
            selected: 0,
            command: default_command.to_string(),
            field: Field::Directory,
        };
        prompt.refilter();
        prompt
    }

    /// Directories worth offering: the current one, plus everything one and two
    /// levels under `~/Projects`.
    pub fn discover(roots: &[PathBuf]) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(cwd) = std::env::current_dir() {
            out.push(cwd);
        }
        for root in roots {
            collect_dirs(root, 2, &mut out);
        }
        out.sort();
        out.dedup();
        out
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn field(&self) -> Field {
        self.field
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    /// The directories currently matching the filter.
    pub fn visible(&self) -> Vec<&Path> {
        self.matches
            .iter()
            .filter_map(|i| self.candidates.get(*i))
            .map(PathBuf::as_path)
            .collect()
    }

    pub fn selected_dir(&self) -> Option<&Path> {
        self.matches
            .get(self.selected)
            .and_then(|i| self.candidates.get(*i))
            .map(PathBuf::as_path)
    }

    pub fn on_key(&mut self, key: &Key) -> Outcome {
        match key {
            Key::Esc => Outcome::Cancelled,
            Key::Enter => match self.selected_dir() {
                Some(dir) if !self.command.trim().is_empty() => Outcome::Launch {
                    cwd: dir.to_path_buf(),
                    command: self.command.trim().to_string(),
                },
                _ => Outcome::Pending,
            },
            Key::Tab | Key::BackTab => {
                self.field = match self.field {
                    Field::Directory => Field::Command,
                    Field::Command => Field::Directory,
                };
                Outcome::Pending
            }
            Key::Up => {
                if self.selected > 0 {
                    self.selected -= 1;
                }
                Outcome::Pending
            }
            Key::Down => {
                if self.selected + 1 < self.matches.len() {
                    self.selected += 1;
                }
                Outcome::Pending
            }
            Key::Backspace => {
                match self.field {
                    Field::Directory => {
                        self.filter.pop();
                        self.refilter();
                    }
                    Field::Command => {
                        self.command.pop();
                    }
                }
                Outcome::Pending
            }
            Key::Char(c) => {
                match self.field {
                    Field::Directory => {
                        self.filter.push(*c);
                        self.refilter();
                    }
                    Field::Command => self.command.push(*c),
                }
                Outcome::Pending
            }
            // A path or a command, pasted. Neither has a second line.
            Key::Paste(text) => {
                let line = text.lines().next().unwrap_or("");
                match self.field {
                    Field::Directory => {
                        self.filter.push_str(line);
                        self.refilter();
                    }
                    Field::Command => self.command.push_str(line),
                }
                Outcome::Pending
            }
            _ => Outcome::Pending,
        }
    }

    /// Case-insensitive substring match against the whole path.
    ///
    /// Matching the full path rather than the final component lets
    /// `open/arm` narrow to `~/Projects/opensource/armada`, which is how people
    /// actually remember where things live.
    fn refilter(&mut self) {
        let needle = self.filter.to_lowercase();
        self.matches = self
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                needle.is_empty() || p.to_string_lossy().to_lowercase().contains(&needle)
            })
            .map(|(i, _)| i)
            .collect();
        if self.selected >= self.matches.len() {
            self.selected = self.matches.len().saturating_sub(1);
        }
    }
}

fn collect_dirs(root: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        // Dotfile directories are noise in a project picker.
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }
        out.push(path.clone());
        collect_dirs(&path, depth - 1, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt() -> SpawnPrompt {
        SpawnPrompt::new(
            vec![
                PathBuf::from("/Users/x/Projects/opensource/armada"),
                PathBuf::from("/Users/x/Projects/hipstaff.asia"),
                PathBuf::from("/Users/x/Projects/giftmarket-vn"),
            ],
            "claude",
        )
    }

    #[test]
    fn everything_matches_an_empty_filter() {
        assert_eq!(prompt().visible().len(), 3);
    }

    #[test]
    fn typing_narrows_the_list() {
        let mut p = prompt();
        for c in "arm".chars() {
            p.on_key(&Key::Char(c));
        }
        let visible = p.visible();
        assert_eq!(visible.len(), 1);
        assert!(visible[0].ends_with("armada"));
    }

    #[test]
    fn matching_spans_the_whole_path_not_just_the_last_component() {
        let mut p = prompt();
        for c in "opensource".chars() {
            p.on_key(&Key::Char(c));
        }
        assert_eq!(p.visible().len(), 1);
    }

    #[test]
    fn filtering_is_case_insensitive() {
        let mut p = prompt();
        for c in "HIPSTAFF".chars() {
            p.on_key(&Key::Char(c));
        }
        assert_eq!(p.visible().len(), 1);
    }

    #[test]
    fn backspace_widens_the_list_again() {
        let mut p = prompt();
        for c in "arm".chars() {
            p.on_key(&Key::Char(c));
        }
        assert_eq!(p.visible().len(), 1);
        for _ in 0..3 {
            p.on_key(&Key::Backspace);
        }
        assert_eq!(p.visible().len(), 3);
    }

    #[test]
    fn selection_stays_inside_the_filtered_list() {
        // Narrowing the list must not leave the cursor pointing past its end.
        let mut p = prompt();
        p.on_key(&Key::Down);
        p.on_key(&Key::Down);
        assert_eq!(p.selected_index(), 2);
        for c in "arm".chars() {
            p.on_key(&Key::Char(c));
        }
        assert_eq!(p.selected_index(), 0);
        assert!(p.selected_dir().is_some());
    }

    #[test]
    fn enter_launches_the_selected_directory() {
        let mut p = prompt();
        for c in "gift".chars() {
            p.on_key(&Key::Char(c));
        }
        match p.on_key(&Key::Enter) {
            Outcome::Launch { cwd, command } => {
                assert!(cwd.ends_with("giftmarket-vn"));
                assert_eq!(command, "claude");
            }
            other => panic!("expected a launch, got {other:?}"),
        }
    }

    #[test]
    fn tab_switches_fields_and_typing_edits_the_command() {
        let mut p = prompt();
        p.on_key(&Key::Tab);
        assert_eq!(p.field(), Field::Command);
        for _ in 0..6 {
            p.on_key(&Key::Backspace);
        }
        for c in "sh".chars() {
            p.on_key(&Key::Char(c));
        }
        assert_eq!(p.command(), "sh");
        // The filter is untouched while editing the command.
        assert_eq!(p.filter(), "");
    }

    #[test]
    fn escape_cancels() {
        assert_eq!(prompt().on_key(&Key::Esc), Outcome::Cancelled);
    }

    #[test]
    fn enter_with_no_match_does_nothing() {
        let mut p = prompt();
        for c in "zzzz".chars() {
            p.on_key(&Key::Char(c));
        }
        assert!(p.visible().is_empty());
        assert_eq!(p.on_key(&Key::Enter), Outcome::Pending);
    }

    #[test]
    fn enter_with_an_empty_command_does_nothing() {
        let mut p = prompt();
        p.on_key(&Key::Tab);
        for _ in 0..10 {
            p.on_key(&Key::Backspace);
        }
        assert_eq!(p.on_key(&Key::Enter), Outcome::Pending);
    }
}
