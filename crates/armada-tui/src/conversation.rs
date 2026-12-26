//! Read-only snapshot of a Codex rollout. The live pane keeps running behind it.
use armada_adapter::codex::Message;
use unicode_width::UnicodeWidthChar;

use crate::input::Key;

pub enum Row {
    Speaker(&'static str),
    Text(String),
}

pub struct Conversation {
    pub id: String,
    pub label: String,
    messages: Vec<Message>,
    notice: Option<&'static str>,
    rows: Vec<Row>,
    height: usize,
    back: usize,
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
        }
    }

    pub fn loaded(&mut self, result: std::io::Result<(Vec<Message>, bool)>) {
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
        self.scroll(0);
    }

    pub fn visible(&self) -> &[Row] {
        let end = self.rows.len().saturating_sub(self.back);
        &self.rows[end.saturating_sub(self.height)..end]
    }

    pub fn scroll(&mut self, by: isize) {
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
