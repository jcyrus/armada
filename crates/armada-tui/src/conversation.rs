//! Read-only snapshot of a Codex rollout. The live pane keeps running behind it.
use armada_adapter::codex::Message;
use unicode_width::UnicodeWidthChar;

use crate::input::Key;

pub enum Row {
    Speaker(&'static str),
    Text(String),
}

impl Row {
    // Wrapping splits text bytes without changing their total. Give each
    // speaker and empty line a position of its own, including separators.
    fn span(&self) -> usize {
        match self {
            Self::Speaker(_) => 1,
            Self::Text(text) => text.len().max(1),
        }
    }
}

pub struct Conversation {
    pub id: String,
    pub label: String,
    messages: Vec<Message>,
    notice: Option<&'static str>,
    rows: Vec<Row>,
    height: usize,
    back: usize,
    // Keep the original position through successive resizes until the user scrolls.
    anchor: Option<usize>,
}

impl Conversation {
    pub fn loading(id: String, label: String) -> Self {
        Self {
            id,
            label,
            messages: Vec::new(),
            notice: Some("Reading Codex messages…"),
            rows: Vec::new(),
            height: 0,
            back: 0,
            anchor: None,
        }
    }

    pub fn loaded(&mut self, result: std::io::Result<(Vec<Message>, bool)>) {
        self.anchor = None;
        self.back = 0;
        self.notice = match result {
            Ok((messages, limited)) => {
                self.messages = messages;
                if self.messages.is_empty() {
                    Some("No completed messages found in the recent rollout.")
                } else if limited {
                    Some("Showing recent messages only.")
                } else {
                    None
                }
            }
            Err(_) => Some("Could not read this Codex rollout. Try Ctrl-T inside Codex."),
        };
    }

    pub fn resize(&mut self, (cols, rows): (u16, u16)) {
        if self.back > 0 && self.anchor.is_none() {
            let top = self.rows.len().saturating_sub(self.back + self.height);
            self.anchor = Some(self.rows[..top].iter().map(Row::span).sum());
        }
        // Full-screen overlay with a border, side padding and one help line.
        let width = usize::from(cols.saturating_sub(4).max(1));
        self.height = usize::from(rows.saturating_sub(3));
        self.rows.clear();
        if let Some(notice) = self.notice {
            self.rows.push(Row::Text(notice.into()));
        }
        for message in &self.messages {
            let (role, text) = match message {
                Message::User(text) => ("You", text),
                Message::Codex(text) => ("Codex", text),
            };
            if !self.rows.is_empty() {
                self.rows.push(Row::Text(String::new()));
            }
            self.rows.push(Row::Speaker(role));
            for line in text.lines() {
                let mut start = 0;
                let mut used = 0;
                for (i, ch) in line.char_indices() {
                    let n = ch.width().unwrap_or(0);
                    if used + n > width && i > start {
                        self.rows.push(Row::Text(line[start..i].into()));
                        start = i;
                        used = 0;
                    }
                    used += n;
                }
                self.rows.push(Row::Text(line[start..].into()));
            }
        }
        if let Some(anchor) = self.anchor {
            let mut offset = 0;
            let top = self
                .rows
                .iter()
                .take_while(|row| {
                    offset += row.span();
                    offset <= anchor
                })
                .count();
            self.back = self.rows.len().saturating_sub(top + self.height);
        }
    }

    pub fn visible(&self) -> &[Row] {
        let end = self.rows.len().saturating_sub(self.back);
        &self.rows[end.saturating_sub(self.height)..end]
    }

    pub fn scroll(&mut self, by: isize) {
        if by == 0 {
            return;
        }
        self.anchor = None;
        self.back = self
            .back
            .saturating_add_signed(by)
            .min(self.rows.len().saturating_sub(self.height));
    }

    pub fn navigate(&mut self, key: &Key) {
        let page = self.height.saturating_sub(1).max(1) as isize;
        self.scroll(match key {
            Key::Up | Key::Char('k') => 1,
            Key::Down | Key::Char('j') => -1,
            Key::PageUp | Key::ShiftPageUp => page,
            Key::PageDown | Key::ShiftPageDown => -page,
            Key::Home => isize::MAX,
            Key::End => isize::MIN,
            _ => 0,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resizing_keeps_the_first_visible_text_or_follows_the_end() {
        let mut view = Conversation::loading("id".into(), "demo".into());
        view.loaded(Ok((
            vec![
                Message::User("你好abcdefghijklmno".into()),
                Message::Codex("later messages wrap too".into()),
            ],
            false,
        )));
        view.resize((8, 6));
        view.resize((11, 7));
        assert_eq!(view.back, 0);
        view.resize((8, 6));
        view.navigate(&Key::Home);
        view.scroll(-3);
        assert!(matches!(view.visible().first(), Some(Row::Text(s)) if s == "efgh"));
        view.resize((11, 7));
        assert!(matches!(view.visible().first(), Some(Row::Text(s)) if s == "defghij"));
        view.resize((100, 30));
        view.navigate(&Key::Enter);
        view.resize((8, 6));
        assert!(matches!(view.visible().first(), Some(Row::Text(s)) if s == "efgh"));
        view.navigate(&Key::End);
        view.resize((9, 5));
        assert_eq!(view.back, 0);
    }

    #[test]
    fn opens_at_end_wraps_wide_text_and_stops_at_each_edge() {
        let mut view = Conversation::loading("id".into(), "demo".into());
        view.loaded(Ok((
            vec![
                Message::User("你好世界".into()),
                Message::Codex("done".into()),
            ],
            false,
        )));
        view.resize((8, 6));
        assert!(matches!(view.visible().last(),Some(Row::Text(s)) if s=="done"));
        view.navigate(&Key::PageUp);
        assert_eq!(view.back, 2);
        view.navigate(&Key::Home);
        assert!(
            matches!(view.visible(),[Row::Speaker("You"),Row::Text(a),Row::Text(b)] if a=="你好" && b=="世界")
        );
        view.navigate(&Key::End);
        assert_eq!(view.back, 0);
        view.resize((1, 1));
        assert!(view.visible().is_empty());
    }
}
