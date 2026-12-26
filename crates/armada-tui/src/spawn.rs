use std::path::{Path, PathBuf};

use crate::input::Key;
use crate::ui::home_relative;

/// Which field the prompt is editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Directory,
    Command,
    /// The branch of a new worktree.
    Branch,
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
        /// The branch to start on, in a worktree made for it. Empty to have
        /// one named.
        worktree: Option<String>,
    },
}

/// Split a command into words as a shell would, so that an argument with spaces
/// can be quoted. Nothing else a shell does happens here.
pub fn words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some('"'), '\\') if matches!(chars.peek(), Some('"' | '\\')) => {
                word.get_or_insert_default().extend(chars.next());
            }
            (None, '\\') => word.get_or_insert_default().extend(chars.next()),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, _) if c.is_whitespace() => words.extend(word.take()),
            _ => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

/// How to start each agent, afresh or where its last session in the directory
/// left off.
const AGENTS: &[(&str, &str)] = &[
    ("claude", "claude --continue"),
    ("codex", "codex resume --last --no-alt-screen"),
    ("agy", "agy --continue"),
];

// Codex can use the alternate screen without requesting wheel events,
// leaving tmux no history. Keep the inline option visible in the editable command.
fn fresh_command(agent: &str) -> &str {
    match agent {
        "codex" => "codex --no-alt-screen",
        _ => agent,
    }
}

pub fn known_agent(name: &str) -> Option<&'static str> {
    AGENTS.iter().map(|(n, _)| *n).find(|n| *n == name)
}

/// What can be started here: the agents that are installed, or the usual one if
/// none are found, so that the prompt says something rather than nothing. Then
/// the user's shell.
pub fn installed() -> Vec<String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    let shell = std::env::var("SHELL").unwrap_or_default();
    offered(&shell, |name| {
        dirs.iter().any(|dir| dir.join(name).is_file())
    })
}

fn offered(shell: &str, installed: impl Fn(&str) -> bool) -> Vec<String> {
    let mut found: Vec<String> = AGENTS
        .iter()
        .map(|(name, _)| name.to_string())
        .filter(|name| installed(name))
        .collect();
    if found.is_empty() {
        found.push(AGENTS[0].0.into());
    }
    // By its name alone if that finds it, since that is what gets shown.
    let name = shell.rsplit('/').next().unwrap_or_default();
    if !name.is_empty() {
        found.push(if installed(name) { name } else { shell }.into());
    }
    found
}

/// The "start a vessel" modal: pick a directory, confirm a command.
///
/// Ad-hoc rather than a config file. Starting an agent is something you do in
/// the middle of thinking about a project, and a file to maintain would be one
/// more thing between the impulse and the agent running.
pub struct SpawnPrompt {
    candidates: Vec<PathBuf>,
    filter: String,
    matches: Vec<PathBuf>,
    selected: usize,
    command: String,
    agents: Vec<String>,
    field: Field,
    /// The branch typed, if a new worktree is wanted.
    worktree: Option<String>,
    in_repo: fn(&Path) -> bool,
    /// The directory last picked with the mouse.
    picked: Option<PathBuf>,
}

impl SpawnPrompt {
    pub fn new(candidates: Vec<PathBuf>, agents: Vec<String>) -> Self {
        let mut prompt = Self {
            candidates,
            filter: String::new(),
            matches: Vec::new(),
            selected: 0,
            command: agents
                .first()
                .map(|a| fresh_command(a).to_owned())
                .unwrap_or_default(),
            agents,
            field: Field::Directory,
            worktree: None,
            in_repo: crate::worktree::in_repo,
            picked: None,
        };
        prompt.refilter();
        prompt
    }

    /// Offer this agent first, if it is there.
    pub fn starting_with(mut self, agent: Option<&str>) -> Self {
        if let Some(agent) = agent.filter(|a| self.agents.iter().any(|x| x == a)) {
            self.set_command(agent, false);
        }
        self
    }

    /// Offer this directory first.
    pub fn starting_in(mut self, dir: Option<PathBuf>) -> Self {
        if let Some(dir) = dir {
            self.candidates.retain(|d| *d != dir);
            self.candidates.insert(0, dir);
            self.refilter();
        }
        self
    }

    /// Directories worth offering: where agents were lately started, then the
    /// current one and everything one and two levels under `roots`.
    pub fn discover(recent: &[PathBuf], roots: &[PathBuf]) -> Vec<PathBuf> {
        let mut rest = Vec::new();
        if let Ok(cwd) = std::env::current_dir() {
            rest.push(cwd);
        }
        for root in roots {
            collect_dirs(root, 2, &mut rest);
        }
        rest.sort();
        rest.dedup();
        rest.retain(|dir| !recent.contains(dir));
        recent.iter().cloned().chain(rest).collect()
    }

    pub fn agents(&self) -> &[String] {
        &self.agents
    }

    /// The agent the command starts, if it is one of those offered.
    pub fn agent(&self) -> Option<&str> {
        let program = self.command.split_whitespace().next()?;
        self.agents
            .iter()
            .map(String::as_str)
            .find(|a| *a == program)
    }

    /// Whether what the command starts can pick up its last session.
    pub fn can_resume(&self) -> bool {
        self.agent().is_some_and(|a| known_agent(a).is_some())
    }

    /// Whether the command picks up where the last session left off.
    pub fn resumes(&self) -> bool {
        AGENTS.iter().any(|(_, resume)| *resume == self.command)
    }

    fn choose_agent(&mut self, step: usize) {
        let n = self.agents.len();
        let now = self.agent();
        let next = match self.agents.iter().position(|a| Some(a.as_str()) == now) {
            Some(i) => (i + step) % n,
            None => 0,
        };
        self.pick_agent(next);
    }

    /// Start this one of the agents offered.
    pub fn pick_agent(&mut self, i: usize) {
        if let Some(agent) = self.agents.get(i).cloned() {
            self.set_command(&agent, self.resumes());
        }
    }

    /// Continue the agent's last session, or do not.
    pub fn toggle_resume(&mut self) {
        if let Some(agent) = self.agent().map(str::to_string) {
            self.set_command(&agent, !self.resumes());
        }
        if self.resumes() {
            self.leave_worktree();
        }
    }

    /// Whether the selected directory is in a repository.
    pub fn can_branch(&self) -> bool {
        self.selected_dir().is_some_and(self.in_repo)
    }

    /// The branch typed for a new worktree, if there is to be one.
    pub fn worktree(&self) -> Option<&str> {
        self.worktree.as_deref().filter(|_| self.can_branch())
    }

    /// Start in a new worktree, or do not.
    pub fn toggle_worktree(&mut self) {
        if self.worktree().is_some() {
            self.leave_worktree();
        } else if self.can_branch() {
            self.worktree.get_or_insert_default();
            self.field = Field::Branch;
            // There is no last session where nobody has been.
            if self.resumes() {
                self.toggle_resume();
            }
        }
    }

    fn leave_worktree(&mut self) {
        self.worktree = None;
        if self.field == Field::Branch {
            self.field = Field::Directory;
        }
    }

    #[cfg(test)]
    pub fn with_repos(mut self, in_repo: fn(&Path) -> bool) -> Self {
        self.in_repo = in_repo;
        self
    }

    /// Select a directory by its place in the list. Doing so again starts there.
    pub fn pick_dir(&mut self, i: usize) -> Outcome {
        let Some(dir) = self.matches.get(i) else {
            return Outcome::Pending;
        };
        // The one selected to begin with has not been picked by anybody.
        let again = i == self.selected && self.picked.as_ref() == Some(dir);
        self.picked = Some(dir.clone());
        self.selected = i;
        if again {
            self.launch()
        } else {
            Outcome::Pending
        }
    }

    pub fn edit(&mut self, field: Field) {
        self.field = field;
    }

    fn launch(&self) -> Outcome {
        match self.selected_dir() {
            Some(dir) if !self.command.trim().is_empty() => Outcome::Launch {
                cwd: dir.to_path_buf(),
                command: self.command.trim().to_string(),
                worktree: self
                    .worktree()
                    .map(|b| b.split_whitespace().collect::<Vec<_>>().join("-")),
            },
            _ => Outcome::Pending,
        }
    }

    /// Write out the selected directory, if a path is being typed and there is
    /// more of it to write.
    fn complete(&mut self) -> bool {
        if self.field != Field::Directory || typed_path(&self.filter).is_none() {
            return false;
        }
        let Some(dir) = self.selected_dir() else {
            return false;
        };
        let whole = format!("{}/", home_relative(dir).trim_end_matches('/'));
        if whole == self.filter {
            return false;
        }
        self.filter = whole;
        self.refilter();
        true
    }

    fn set_command(&mut self, agent: &str, resume: bool) {
        self.command = match AGENTS.iter().find(|(name, _)| *name == agent) {
            Some((_, resumed)) if resume => resumed.to_string(),
            _ => fresh_command(agent).to_string(),
        };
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
        self.matches.iter().map(PathBuf::as_path).collect()
    }

    pub fn selected_dir(&self) -> Option<&Path> {
        self.matches.get(self.selected).map(PathBuf::as_path)
    }

    pub fn on_key(&mut self, key: &Key) -> Outcome {
        match key {
            Key::Esc => Outcome::Cancelled,
            Key::Enter => self.launch(),
            Key::Tab if self.complete() => Outcome::Pending,
            Key::Tab | Key::BackTab => {
                let branch = self.worktree().is_some();
                self.field = match (self.field, *key == Key::Tab) {
                    (Field::Directory, true) => Field::Command,
                    (Field::Command, true) | (Field::Directory, false) if branch => Field::Branch,
                    (Field::Branch, false) => Field::Command,
                    (Field::Directory, false) => Field::Command,
                    _ => Field::Directory,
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
            Key::Right if !self.agents.is_empty() => {
                self.choose_agent(1);
                Outcome::Pending
            }
            Key::Left if !self.agents.is_empty() => {
                self.choose_agent(self.agents.len() - 1);
                Outcome::Pending
            }
            Key::Ctrl('r') => {
                self.toggle_resume();
                Outcome::Pending
            }
            Key::Ctrl('w') => {
                self.toggle_worktree();
                Outcome::Pending
            }
            Key::Backspace => self.type_with(|text| {
                text.pop();
            }),
            Key::Char(c) => self.type_with(|text| text.push(*c)),
            // None of the fields has a second line.
            Key::Paste(text) => {
                self.type_with(|field| field.push_str(text.lines().next().unwrap_or("")))
            }
            _ => Outcome::Pending,
        }
    }

    /// Change the text of the field being edited.
    fn type_with(&mut self, change: impl FnOnce(&mut String)) -> Outcome {
        match (self.field, &mut self.worktree) {
            (Field::Command, _) => change(&mut self.command),
            (Field::Branch, Some(branch)) => change(branch),
            _ => {
                change(&mut self.filter);
                self.refilter();
            }
        }
        Outcome::Pending
    }

    /// Case-insensitive substring match against the whole path.
    ///
    /// Matching the full path rather than the final component lets
    /// `open/arm` narrow to `~/Projects/opensource/armada`, which is how people
    /// actually remember where things live.
    ///
    /// Something that starts as a path does is taken for one, and can lead
    /// anywhere on the machine.
    fn refilter(&mut self) {
        if let Some(path) = typed_path(&self.filter) {
            self.matches = under(&path, self.filter == "~" || self.filter.ends_with('/'));
            self.selected = 0;
            return;
        }
        let needle = self.filter.to_lowercase();
        self.matches = self
            .candidates
            .iter()
            .filter(|p| needle.is_empty() || p.to_string_lossy().to_lowercase().contains(&needle))
            .cloned()
            .collect();
        if self.selected >= self.matches.len() {
            self.selected = self.matches.len().saturating_sub(1);
        }
    }
}

/// What was typed, if it is a path: from the root, or from home.
fn typed_path(text: &str) -> Option<PathBuf> {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let path = match text.strip_prefix('~') {
        Some("") => home()?,
        Some(rest) => home()?.join(rest.strip_prefix('/')?),
        None if text.starts_with('/') => PathBuf::from(text),
        None => return None,
    };
    // Without a trailing slash, which would make it look like another path.
    Some(path.components().collect())
}

/// The directory at `path` and those in it if it is `whole`, or else those
/// beside it whose names begin the same way.
fn under(path: &Path, whole: bool) -> Vec<PathBuf> {
    let (parent, start) = match (whole, path.parent(), path.file_name()) {
        (false, Some(parent), Some(name)) => (parent, name.to_string_lossy().to_lowercase()),
        _ => (path, String::new()),
    };
    let mut found: Vec<PathBuf> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            name.starts_with(&start) && (start.starts_with('.') || !name.starts_with('.'))
        })
        .map(|entry| entry.path())
        .filter(|dir| dir.is_dir() && dir != path)
        .collect();
    found.sort();
    // On a disk that ignores case this may be one of those found by another
    // spelling, and then it need not be there twice.
    let listed = |dir: &PathBuf| {
        dir.to_string_lossy().to_lowercase() == path.to_string_lossy().to_lowercase()
    };
    if path.is_dir() && !found.iter().any(listed) {
        found.insert(0, path.to_path_buf());
    }
    found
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

    #[test]
    fn quoted_arguments_stay_whole() {
        for (command, expected) in [
            (
                "claude  --model haiku ",
                &["claude", "--model", "haiku"][..],
            ),
            ("a 'Bash(git *)' b", &["a", "Bash(git *)", "b"]),
            (r#"a --p="x \"y\" 'z'" ''"#, &["a", r#"--p=x "y" 'z'"#, ""]),
            (r"a my\ dir '\n'", &["a", "my dir", r"\n"]),
            ("a 'not closed", &["a", "not closed"]),
            ("  ", &[]),
        ] {
            assert_eq!(words(command), expected, "{command}");
        }
    }

    fn prompt() -> SpawnPrompt {
        SpawnPrompt::new(
            vec![
                PathBuf::from("/Users/x/Projects/opensource/armada"),
                PathBuf::from("/Users/x/Projects/kelpstaff.asia"),
                PathBuf::from("/Users/x/Projects/tidemarket-vn"),
            ],
            ["claude", "codex", "agy"].map(String::from).to_vec(),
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
        for c in "KELPSTAFF".chars() {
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
        for c in "tide".chars() {
            p.on_key(&Key::Char(c));
        }
        match p.on_key(&Key::Enter) {
            Outcome::Launch { cwd, command, .. } => {
                assert!(cwd.ends_with("tidemarket-vn"));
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
    fn codex_starts_inline_when_first_or_configured_as_default() {
        let first = SpawnPrompt::new(vec![], vec!["codex".into()]);
        let mut configured = prompt().starting_with(Some("codex"));
        assert_eq!(first.command(), "codex --no-alt-screen");
        assert_eq!(configured.command(), first.command());
        configured.toggle_resume();
        configured.toggle_resume();
        assert_eq!(configured.command(), first.command());
    }

    #[test]
    fn arrows_choose_the_agent_and_ctrl_r_continues_its_last_session() {
        let mut p = prompt();
        p.on_key(&Key::Right);
        assert_eq!(p.command(), "codex --no-alt-screen");
        p.on_key(&Key::Ctrl('r'));
        assert_eq!(p.command(), "codex resume --last --no-alt-screen");
        assert_eq!((p.agent(), p.resumes()), (Some("codex"), true));
        p.on_key(&Key::Right);
        assert_eq!(p.command(), "agy --continue");
        p.on_key(&Key::Right);
        p.on_key(&Key::Ctrl('r'));
        assert_eq!(p.command(), "claude");
        p.on_key(&Key::Left);
        assert_eq!(p.command(), "agy");
    }

    #[test]
    fn recent_directories_come_first_and_only_once() {
        let here = std::env::current_dir().unwrap();
        let found = SpawnPrompt::discover(&["/zzz".into(), here.clone()], &[]);
        assert_eq!(found, [PathBuf::from("/zzz"), here]);
    }

    #[test]
    fn the_shell_is_offered_after_the_agents() {
        let has = |names: &'static [&str]| move |name: &str| names.contains(&name);
        assert_eq!(
            offered("/bin/zsh", has(&["codex", "zsh"])),
            ["codex", "zsh"]
        );
        assert_eq!(offered("/x/fish", has(&["agy"])), ["agy", "/x/fish"]);
        assert_eq!(offered("", has(&[])), ["claude"]);

        let agents = ["claude", "zsh"].map(String::from).to_vec();
        let mut p = SpawnPrompt::new(vec!["/x".into()], agents);
        assert!(p.can_resume());
        p.on_key(&Key::Ctrl('r'));
        p.on_key(&Key::Right);
        assert_eq!((p.command(), p.can_resume()), ("zsh", false));
        p.on_key(&Key::Ctrl('r'));
        assert_eq!(p.command(), "zsh", "a shell has nothing to continue");
        p.on_key(&Key::Right);
        assert_eq!(p.command(), "claude");
    }

    #[test]
    fn a_path_leads_anywhere_and_tab_completes_it() {
        let root = std::env::temp_dir().join(format!("armada-spawn-{}", std::process::id()));
        let root = root.as_path();
        for dir in ["reef/inner", "reef-two", "Lagoon", ".hidden"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("reef.txt"), "").unwrap();
        let mut p = prompt();
        let typed = |p: &mut SpawnPrompt, text: &str| {
            p.on_key(&Key::Paste(text.into()));
        };
        typed(&mut p, &format!("{}/", root.display()));
        let all = ["", "Lagoon", "reef", "reef-two"].map(|d| root.join(d));
        assert_eq!(p.visible(), all);
        typed(&mut p, "ree");
        assert_eq!(p.visible(), [root.join("reef"), root.join("reef-two")]);
        p.on_key(&Key::Tab);
        assert_eq!(p.filter(), format!("{}/reef/", root.display()));
        assert_eq!(p.visible(), [root.join("reef"), root.join("reef/inner")]);
        assert_eq!(p.field(), Field::Directory);
        // Nothing is left to complete, so it does what it usually does.
        p.on_key(&Key::Tab);
        assert_eq!(p.field(), Field::Command);
        match p.on_key(&Key::Enter) {
            Outcome::Launch { cwd, .. } => assert_eq!(cwd, root.join("reef")),
            other => panic!("{other:?}"),
        }
        p.on_key(&Key::BackTab);
        typed(&mut p, "nowhere");
        assert!(p.visible().is_empty());
        assert_eq!(p.on_key(&Key::Enter), Outcome::Pending);
        std::fs::remove_dir_all(root).unwrap();

        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert_eq!(typed_path("~"), Some(home.clone()));
        assert_eq!(typed_path("~/a/"), Some(home.join("a")));
        assert_eq!(typed_path("~a"), None);
        assert_eq!(typed_path("a/b"), None);
    }

    #[test]
    fn a_directory_picked_twice_starts_there() {
        let mut p = prompt().starting_in(Some("/work/reef".into()));
        assert_eq!(p.selected_dir(), Some(Path::new("/work/reef")));
        assert_eq!(p.visible().len(), 4);
        assert_eq!(p.pick_dir(0), Outcome::Pending, "not picked before");
        assert_eq!(p.pick_dir(2), Outcome::Pending);
        assert_eq!(p.pick_dir(9), Outcome::Pending);
        let started = p.pick_dir(2);
        assert!(matches!(started, Outcome::Launch { cwd, .. } if cwd.ends_with("kelpstaff.asia")));
    }

    #[test]
    fn a_worktree_is_offered_only_in_a_repository() {
        let mut p = prompt().with_repos(|dir| dir.ends_with("armada"));
        let started = |p: &mut SpawnPrompt| match p.on_key(&Key::Enter) {
            Outcome::Launch {
                command, worktree, ..
            } => (command, worktree),
            other => panic!("{other:?}"),
        };
        p.on_key(&Key::Ctrl('r'));
        p.on_key(&Key::Ctrl('w'));
        assert_eq!(p.field(), Field::Branch);
        assert_eq!(started(&mut p), ("claude".into(), Some(String::new())));
        p.on_key(&Key::Paste(" fix the tide ".into()));
        assert_eq!(started(&mut p).1.as_deref(), Some("fix-the-tide"));
        assert_eq!(p.filter(), "");

        for field in [Field::Directory, Field::Command, Field::Branch] {
            p.on_key(&Key::Tab);
            assert_eq!(p.field(), field);
        }
        for field in [Field::Command, Field::Directory, Field::Branch] {
            p.on_key(&Key::BackTab);
            assert_eq!(p.field(), field);
        }

        // Elsewhere there is nothing to branch from, but it is not forgotten.
        p.on_key(&Key::Down);
        assert_eq!(started(&mut p).1, None);
        p.on_key(&Key::Up);
        assert!(p.worktree().is_some());

        p.on_key(&Key::Ctrl('r'));
        assert!(p.resumes() && p.worktree().is_none());
        assert_eq!(p.field(), Field::Directory);
        p.on_key(&Key::Down);
        p.on_key(&Key::Ctrl('w'));
        assert_eq!(p.worktree(), None);
        assert!(p.resumes(), "left alone, as nothing came of it");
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
