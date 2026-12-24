//! Everything the cockpit can be told to do, and finding it by name.

use crate::fleet::{Row, Selection};
use crate::input::Key;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    New,
    Next,
    Previous,
    NextWaiting,
    Type,
    Zoom,
    ScrollUp,
    ScrollDown,
    Wall,
    Files,
    Details,
    Timeline,
    Filter,
    Palette,
    Stop,
    Dismiss,
    Mouse,
    Help,
    Quit,
    StopAll,
    Go(Selection),
}

/// A command, the key for it, and what it does. The keys, the palette and the
/// help all read this, so they cannot disagree.
pub struct Action {
    pub key: &'static str,
    pub title: &'static str,
    pub command: Command,
}

const fn action(key: &'static str, title: &'static str, command: Command) -> Action {
    Action {
        key,
        title,
        command,
    }
}

pub const ACTIONS: &[Action] = &[
    action("n", "start a session", Command::New),
    action("⏎", "type into the selected session", Command::Type),
    action("z", "zoom it to the whole screen", Command::Zoom),
    action("g", "go to the next that needs you", Command::NextWaiting),
    action("w", "watch every terminal at once", Command::Wall),
    action("f", "changed files and their diffs", Command::Files),
    action("t", "timeline of every agent", Command::Timeline),
    action("i", "details of the selected session", Command::Details),
    action("/", "filter the fleet", Command::Filter),
    action("^P", "find a session or command", Command::Palette),
    action("j ↓", "select the next session", Command::Next),
    action("k ↑", "select the previous session", Command::Previous),
    action("PgUp", "scroll back", Command::ScrollUp),
    action("PgDn", "scroll forward", Command::ScrollDown),
    action("x", "stop the selected session", Command::Stop),
    action("d", "dismiss a finished session", Command::Dismiss),
    action("m", "mouse on or off, to select text", Command::Mouse),
    action("?", "help", Command::Help),
    action("q", "quit, leaving agents running", Command::Quit),
    action("Q", "stop every agent and quit", Command::StopAll),
];

/// What a key means while moving around the fleet.
pub fn command_for(key: &Key) -> Option<Command> {
    Some(match key {
        Key::Down => Command::Next,
        Key::Up => Command::Previous,
        Key::Enter => Command::Type,
        Key::PageUp | Key::ShiftPageUp => Command::ScrollUp,
        Key::PageDown | Key::ShiftPageDown => Command::ScrollDown,
        Key::Ctrl('p') => Command::Palette,
        Key::Ctrl('c') => Command::Quit,
        Key::Char(c) => {
            // A letter by itself, or followed by an arrow that does the same.
            let named = |a: &&Action| {
                let mut key = a.key.chars();
                key.next() == Some(*c) && matches!(key.next(), None | Some(' '))
            };
            ACTIONS.iter().find(named)?.command.clone()
        }
        _ => return None,
    })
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
    pub fn new(rows: &[Row]) -> Self {
        let sessions = rows.iter().map(|row| Item {
            title: row.label.to_string(),
            hint: row.agent.to_string(),
            command: Command::Go(row.key.clone()),
        });
        let actions = ACTIONS
            .iter()
            .filter(|a| a.command != Command::Palette)
            .map(|a| Item {
                title: a.title.to_string(),
                hint: a.key.to_string(),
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
        for action in ACTIONS {
            let key = match action.key {
                "⏎" => Key::Enter,
                "^P" => Key::Ctrl('p'),
                "PgUp" => Key::PageUp,
                "PgDn" => Key::PageDown,
                key => Key::Char(key.chars().next().unwrap()),
            };
            assert_eq!(command_for(&key), Some(action.command.clone()), "{key:?}");
        }
        assert_eq!(command_for(&Key::Char('P')), None);
        assert_eq!(command_for(&Key::Char('^')), None);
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
        let mut p = Palette::new(&[]);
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
