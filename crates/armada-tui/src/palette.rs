//! Everything the cockpit can be told to do, and finding it by name.

use std::collections::BTreeMap;

use crate::fleet::{Row, Selection};
use crate::input::Key;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    New,
    /// The same, where the selected session works.
    NewHere,
    Next,
    Previous,
    NextWaiting,
    Type,
    Zoom,
    ScrollUp,
    ScrollDown,
    /// Type into the operator's own shell.
    Shell,
    HideShell,
    ZoomShell,
    Wall,
    Files,
    Details,
    Transcript,
    Timeline,
    Filter,
    Palette,
    Stop,
    Dismiss,
    DismissEnded,
    Mouse,
    Help,
    Quit,
    StopAll,
    Go(Selection),
}

/// A command, the keys for it, and what it does.
pub struct Action {
    /// What `config.toml` calls it. Empty if it has no key to choose.
    name: &'static str,
    /// The key it has unless another is chosen.
    key: &'static str,
    /// A key that always does it.
    fixed: &'static str,
    pub title: &'static str,
    pub command: Command,
}

const fn action(
    name: &'static str,
    key: &'static str,
    fixed: &'static str,
    title: &'static str,
    command: Command,
) -> Action {
    Action {
        name,
        key,
        fixed,
        title,
        command,
    }
}

pub const ACTIONS: &[Action] = &[
    action("new", "n", "", "start a session", Command::New),
    action(
        "new-here",
        "N",
        "",
        "start another in its directory",
        Command::NewHere,
    ),
    action("", "", "⏎", "type into the selected session", Command::Type),
    action(
        "zoom",
        "z",
        "",
        "zoom it to the whole screen",
        Command::Zoom,
    ),
    action("shell", "s", "", "type into your shell", Command::Shell),
    action(
        "hide-shell",
        "S",
        "",
        "put the shell away",
        Command::HideShell,
    ),
    action(
        "zoom-shell",
        "Z",
        "",
        "your shell on the whole screen",
        Command::ZoomShell,
    ),
    action(
        "needs-you",
        "g",
        "",
        "go to the next that needs you",
        Command::NextWaiting,
    ),
    action(
        "wall",
        "w",
        "",
        "watch every terminal at once",
        Command::Wall,
    ),
    action(
        "files",
        "f",
        "",
        "changed files and their diffs",
        Command::Files,
    ),
    action(
        "timeline",
        "t",
        "",
        "timeline of every agent",
        Command::Timeline,
    ),
    action(
        "details",
        "i",
        "",
        "details of the selected session",
        Command::Details,
    ),
    action(
        "transcript",
        "T",
        "",
        "read recent Codex messages",
        Command::Transcript,
    ),
    action("filter", "/", "", "filter the fleet", Command::Filter),
    action(
        "find",
        "^P",
        "",
        "find a session or command",
        Command::Palette,
    ),
    action("next", "j", "↓", "select the next session", Command::Next),
    action(
        "previous",
        "k",
        "↑",
        "select the previous session",
        Command::Previous,
    ),
    action("", "", "PgUp", "scroll back", Command::ScrollUp),
    action("", "", "PgDn", "scroll forward", Command::ScrollDown),
    action("stop", "x", "", "stop the selected session", Command::Stop),
    action(
        "dismiss",
        "d",
        "",
        "dismiss a finished session",
        Command::Dismiss,
    ),
    action(
        "dismiss-ended",
        "D",
        "",
        "dismiss every finished session",
        Command::DismissEnded,
    ),
    action(
        "mouse",
        "m",
        "",
        "mouse on or off in Armada",
        Command::Mouse,
    ),
    action("help", "?", "", "help", Command::Help),
    action(
        "quit",
        "q",
        "",
        "quit, leaving agents running",
        Command::Quit,
    ),
    action(
        "stop-all",
        "Q",
        "",
        "stop every agent and quit",
        Command::StopAll,
    ),
];

/// Which key does what while moving around the fleet. The keyboard, the
/// palette, the help and every hint on screen read this, so they cannot
/// disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keys(Vec<String>);

impl Default for Keys {
    fn default() -> Self {
        Self(ACTIONS.iter().map(|a| a.key.to_string()).collect())
    }
}

impl Keys {
    /// The usual keys, but for the actions named.
    pub fn with(changes: &BTreeMap<String, String>) -> Result<Self, String> {
        let mut keys = Self::default();
        for (name, key) in changes {
            let i = ACTIONS
                .iter()
                .position(|a| !a.name.is_empty() && a.name == name)
                .ok_or_else(|| format!("there is no action \"{name}\" to give a key"))?;
            keys.0[i] = written(key).ok_or_else(|| {
                format!("{name}: \"{key}\" cannot be used; give one character, or ^ and a letter")
            })?;
        }
        for (i, key) in keys.0.iter().enumerate().filter(|(_, k)| !k.is_empty()) {
            if let Some(j) = keys.0[..i].iter().position(|k| k == key) {
                let (a, b) = (ACTIONS[j].name, ACTIONS[i].name);
                return Err(format!("\"{key}\" is the key for both {a} and {b}"));
            }
        }
        Ok(keys)
    }

    pub fn command_for(&self, key: &Key) -> Option<Command> {
        let chosen = match key {
            Key::Down => return Some(Command::Next),
            Key::Up => return Some(Command::Previous),
            Key::Enter => return Some(Command::Type),
            Key::PageUp | Key::ShiftPageUp => return Some(Command::ScrollUp),
            Key::PageDown | Key::ShiftPageDown => return Some(Command::ScrollDown),
            Key::Ctrl('c') => return Some(Command::Quit),
            Key::Ctrl(c) => format!("^{}", c.to_ascii_uppercase()),
            Key::Char(c) => c.to_string(),
            _ => return None,
        };
        let i = self.0.iter().position(|k| *k == chosen)?;
        Some(ACTIONS[i].command.clone())
    }

    /// The key to mention for a command.
    pub fn hint(&self, command: &Command) -> &str {
        let i = ACTIONS.iter().position(|a| a.command == *command);
        i.map_or("", |i| match self.0[i].as_str() {
            "" => ACTIONS[i].fixed,
            key => key,
        })
    }

    /// Every action, with all of its keys.
    pub fn listed(&self) -> impl Iterator<Item = (String, &'static Action)> {
        let label = |key: &str, a: &Action| format!("{key} {}", a.fixed).trim().to_string();
        self.0
            .iter()
            .zip(ACTIONS)
            .map(move |(k, a)| (label(k, a), a))
    }
}

/// A key as somebody wrote it, in the one way it is kept.
fn written(key: &str) -> Option<String> {
    let mut chars = key.chars();
    match (chars.next()?, chars.next(), chars.next()) {
        (c, None, _) if !c.is_whitespace() && !c.is_control() => Some(c.to_string()),
        // The rest arrive as Tab, Enter, Backspace or Ctrl-C, which is taken.
        ('^', Some(c), None) if c.is_ascii_alphabetic() => {
            let c = c.to_ascii_uppercase();
            (!"CHIJM".contains(c)).then(|| format!("^{c}"))
        }
        _ => None,
    }
}

pub struct Item {
    pub title: String,
    /// The key that does the same, or the agent of a session.
    pub hint: String,
    pub command: Command,
}

pub enum Outcome {
    Pending,
    Cancelled,
    Chosen(Command),
}

pub struct Palette {
    items: Vec<Item>,
    query: String,
    matches: Vec<usize>,
    selected: usize,
}

impl Palette {
    pub fn new(rows: &[Row], keys: &Keys) -> Self {
        let sessions = rows.iter().map(|row| Item {
            title: row.label.to_string(),
            hint: row.agent.to_string(),
            command: Command::Go(row.key.clone()),
        });
        let actions = keys
            .listed()
            .filter(|(_, a)| a.command != Command::Palette)
            .map(|(key, a)| Item {
                title: a.title.to_string(),
                hint: key,
                command: a.command.clone(),
            });
        let mut palette = Self {
            items: sessions.chain(actions).collect(),
            query: String::new(),
            matches: Vec::new(),
            selected: 0,
        };
        palette.search();
        palette
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn matches(&self) -> impl Iterator<Item = &Item> {
        self.matches.iter().map(|i| &self.items[*i])
    }

    fn search(&mut self) {
        let mut found: Vec<(u8, usize)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let text = format!("{} {}", item.title, item.hint);
                Some((rank(&self.query, &text)?, i))
            })
            .collect();
        found.sort();
        // Letters found scattered about are only of use if nothing is better.
        let best = found.first().map_or(0, |(rank, _)| *rank);
        found.retain(|(rank, _)| *rank < SCATTERED || best == SCATTERED);
        self.matches = found.into_iter().map(|(_, i)| i).collect();
        self.selected = 0;
    }

    pub fn on_key(&mut self, key: &Key) -> Outcome {
        let n = self.matches.len();
        match key {
            Key::Esc | Key::Ctrl('c' | 'p') => return Outcome::Cancelled,
            Key::Enter => {
                let chosen = self.matches.get(self.selected);
                return match chosen {
                    Some(i) => Outcome::Chosen(self.items[*i].command.clone()),
                    None => Outcome::Pending,
                };
            }
            Key::Down | Key::Tab if n > 0 => self.selected = (self.selected + 1) % n,
            Key::Up | Key::BackTab if n > 0 => self.selected = (self.selected + n - 1) % n,
            Key::Backspace => {
                self.query.pop();
                self.search();
            }
            Key::Char(c) => {
                self.query.push(*c);
                self.search();
            }
            Key::Paste(text) => {
                self.query.push_str(text.lines().next().unwrap_or(""));
                self.search();
            }
            _ => {}
        }
        Outcome::Pending
    }
}

const SCATTERED: u8 = 3;

/// How well `query` finds `text`; less is better. `None` if it does not.
fn rank(query: &str, text: &str) -> Option<u8> {
    let (query, text) = (query.to_lowercase(), text.to_lowercase());
    if text.starts_with(&query) {
        return Some(0);
    }
    if text.split_whitespace().any(|word| word.starts_with(&query)) {
        return Some(1);
    }
    if text.contains(&query) {
        return Some(2);
    }
    let mut left = text.chars();
    query
        .chars()
        .filter(|c| !c.is_whitespace())
        .all(|c| left.any(|t| t == c))
        .then_some(SCATTERED)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_has_a_key_that_does_it() {
        let keys = Keys::default();
        for (_, action) in keys.listed() {
            let key = match keys.hint(&action.command) {
                "⏎" => Key::Enter,
                "^P" => Key::Ctrl('p'),
                "PgUp" => Key::PageUp,
                "PgDn" => Key::PageDown,
                key => Key::Char(key.chars().next().unwrap()),
            };
            assert_eq!(keys.command_for(&key), Some(action.command.clone()));
        }
        assert_eq!(keys.command_for(&Key::Char('P')), None);
        assert_eq!(keys.command_for(&Key::Char('^')), None);
    }

    #[test]
    fn a_chosen_key_replaces_the_usual_one() {
        let set = |pairs: &[(&str, &str)]| {
            let pairs = pairs.iter().map(|(a, k)| (a.to_string(), k.to_string()));
            Keys::with(&pairs.collect())
        };
        // Two can swap, whichever is read first.
        let keys = set(&[("wall", "f"), ("files", "w"), ("next", "^n")]).unwrap();
        assert_eq!(keys.command_for(&Key::Char('f')), Some(Command::Wall));
        assert_eq!(keys.command_for(&Key::Char('w')), Some(Command::Files));
        assert_eq!(keys.command_for(&Key::Ctrl('n')), Some(Command::Next));
        assert_eq!(keys.command_for(&Key::Char('j')), None);
        assert_eq!(keys.command_for(&Key::Down), Some(Command::Next));
        assert_eq!(keys.hint(&Command::Next), "^N");

        assert!(set(&[("wall", "f")]).unwrap_err().contains("both"));
        for key in ["", " ", "ab", "^c", "^m", "^1", "^ab", "\t"] {
            assert!(set(&[("wall", key)]).is_err(), "{key:?}");
        }
        assert!(set(&[("", "a")]).is_err());
    }

    #[test]
    fn closer_matches_come_first() {
        assert_eq!(rank("zoom", "zoom it"), Some(0));
        assert_eq!(rank("fil", "changed files"), Some(1));
        assert_eq!(rank("iles", "changed files"), Some(2));
        assert_eq!(rank("chfi", "changed files"), Some(3));
        assert_eq!(rank("xyz", "changed files"), None);
    }

    #[test]
    fn typing_narrows_and_enter_chooses() {
        let mut p = Palette::new(&[], &Keys::default());
        assert_eq!(p.matches().count(), ACTIONS.len() - 1);
        for c in "timeline".chars() {
            p.on_key(&Key::Char(c));
        }
        assert!(matches!(
            p.on_key(&Key::Enter),
            Outcome::Chosen(Command::Timeline)
        ));
        p.on_key(&Key::Char('?'));
        assert_eq!(p.matches().count(), 0);
        assert!(matches!(p.on_key(&Key::Enter), Outcome::Pending));
        assert!(matches!(p.on_key(&Key::Esc), Outcome::Cancelled));
    }
}
