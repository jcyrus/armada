//! A bounded snapshot for reading a conversation without sending keys to Codex.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

use super::Rollouts;
use crate::transcript::Format;
use serde_json::Value;

#[derive(Debug, PartialEq, Eq)]
pub enum Message {
    User(String),
    Codex(String),
}

impl Rollouts {
    pub fn messages(&self, id: &str) -> io::Result<(Vec<Message>, bool)> {
        let path = self.locate(id).ok_or(io::ErrorKind::NotFound)?;
        let mut file = File::open(path)?;
        // Tool results can make a rollout hundreds of megabytes long.
        const WINDOW: u64 = 16 << 20;
        let start = file.metadata()?.len().saturating_sub(WINDOW);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(WINDOW).read_to_end(&mut bytes)?;
        let mut records = bytes.split(|&b| b == b'\n');
        if start > 0 {
            records.next();
        }
        let mut messages = Vec::new();
        let mut size = 0;
        let mut limited = start > 0;
        for line in records.rev() {
            // Skip tool output, images and partial records without decoding them.
            if line.len() > 1 << 20 {
                continue;
            }
            let front = String::from_utf8_lossy(&line[..line.len().min(256)]);
            if !front.contains("item_completed") {
                continue;
            }
            if let Some(message) = completed(line) {
                let (Message::User(text) | Message::Codex(text)) = &message;
                size += text.len();
                if size > 256 * 1024 && !messages.is_empty() {
                    limited = true;
                    break;
                }
                messages.push(message);
            }
        }
        messages.reverse();
        Ok((messages, limited))
    }
}

fn completed(line: &[u8]) -> Option<Message> {
    let record: Value = serde_json::from_slice(line).ok()?;
    let payload = record.get("payload")?;
    if record.get("type")? != "event_msg" || payload.get("type")? != "item_completed" {
        return None;
    }
    let item = payload.get("item")?;
    let role = match item.get("type")?.as_str()? {
        "UserMessage" => Message::User,
        "AgentMessage" => Message::Codex,
        _ => return None,
    };
    let text = item
        .get("content")?
        .as_array()?
        .iter()
        .filter_map(|part| match part.get("type")?.as_str()? {
            "Text" | "text" => part.get("text")?.as_str(),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let text: String = text
        .replace('\t', "    ")
        .chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect();
    (!text.trim().is_empty()).then(|| role(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_completed_visible_text_is_read() {
        let record = |kind: &str| {
            serde_json::json!({
            "type":"event_msg","payload":{"type":"item_completed","item":{
                "type":kind,"content":[{"type":"text","text":"hello\u{1b}"},{"type":"Image","text":"hidden"},{"type":"Text","text":"\t\tworld"}]
            }}
        }).to_string()
        };
        assert_eq!(
            completed(record("UserMessage").as_bytes()),
            Some(Message::User("hello\n        world".into()))
        );
        assert_eq!(
            completed(record("AgentMessage").as_bytes()),
            Some(Message::Codex("hello\n        world".into()))
        );
        assert_eq!(completed(record("Reasoning").as_bytes()), None);
        assert_eq!(completed(b"{"), None);
    }
}
