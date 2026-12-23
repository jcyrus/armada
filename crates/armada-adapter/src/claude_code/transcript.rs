use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::activity::{ToolKind, Usage};

/// One thing worth knowing that happened in a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptEvent {
    /// The agent invoked a tool.
    ToolUse { name: String, kind: ToolKind },
    /// Token accounting for one assistant reply, reported once.
    Usage(Usage),
    /// Further tokens on a reply already counted: not a new turn.
    UsageMore(Usage),
}

/// Tails a Claude Code session transcript.
///
/// # Why the transcript at all
///
/// Claude Code appends a JSONL record per event to
/// `~/.claude/projects/<slugified-cwd>/<session-id>.jsonl`. It carries the
/// complete tool history *and* token usage, retroactively — a client attaching
/// halfway through still sees everything that came before, which no live event
/// stream can offer. Hooks are the complement: they are the only thing that can
/// *block*, but they only see events from the moment they are installed.
///
/// # Finding the file
///
/// Armada spawns agents with `claude --session-id <uuid>`, so the file name is
/// known before the process starts. We search for that name rather than
/// deriving the directory from the working directory, because the slug is built
/// from the *resolved* path: a vessel started in `/tmp` on macOS lands in
/// `-private-tmp`, and symlinked project directories would go similarly wrong.
#[derive(Debug)]
pub struct TranscriptReader {
    session_id: String,
    projects_dir: PathBuf,
    path: Option<PathBuf>,
    offset: u64,
    /// Usage already counted, by message id.
    ///
    /// One reply is written as one record *per content block*, and every one of
    /// them repeats the whole reply's usage. Summing records rather than
    /// replies overstated real sessions 2.55 times.
    counted: HashMap<String, Usage>,
}

impl TranscriptReader {
    /// Watch for the transcript of `session_id` under the default projects
    /// directory (`~/.claude/projects`).
    pub fn for_session(session_id: impl Into<String>) -> Self {
        Self::with_projects_dir(session_id, default_projects_dir())
    }

    pub fn with_projects_dir(
        session_id: impl Into<String>,
        projects_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            projects_dir: projects_dir.into(),
            path: None,
            offset: 0,
            counted: HashMap::new(),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The transcript file, once it exists.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Whether the agent has written anything yet.
    pub fn is_live(&self) -> bool {
        self.path.is_some()
    }

    /// Read everything appended since the last call.
    ///
    /// Returns an empty vector — not an error — while the session is still
    /// starting up and the file does not exist. A vessel that has just been
    /// spawned is in that state for a second or so, and that is not a failure.
    pub fn poll(&mut self) -> Vec<TranscriptEvent> {
        if self.path.is_none() {
            self.path = self.locate();
        }
        let Some(path) = self.path.clone() else {
            return Vec::new();
        };

        let Ok(file) = File::open(&path) else {
            return Vec::new();
        };
        let Ok(len) = file.metadata().map(|m| m.len()) else {
            return Vec::new();
        };

        // The transcript is append-only. If it ever shrinks, something replaced
        // it (a session reset, a manual edit) and our offset is meaningless.
        if len < self.offset {
            self.offset = 0;
            self.counted.clear();
        }
        if len == self.offset {
            return Vec::new();
        }

        let mut reader = BufReader::new(file);
        if reader.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }

        // Read raw bytes rather than lines. Two reasons: a record caught
        // mid-write has no trailing newline and must not be parsed yet, and a
        // read that lands inside a multi-byte character would make `read_line`
        // fail on invalid UTF-8 and desynchronise the offset.
        let mut buf = Vec::new();
        if reader.read_to_end(&mut buf).is_err() {
            return Vec::new();
        }

        let mut events = Vec::new();
        let mut consumed = 0usize;
        for (i, byte) in buf.iter().enumerate() {
            if *byte != b'\n' {
                continue;
            }
            let line = String::from_utf8_lossy(&buf[consumed..i]);
            parse_line(line.trim_end_matches('\r'), &mut self.counted, &mut events);
            consumed = i + 1;
        }

        // Anything after the last newline is a half-written record. Leaving it
        // unconsumed means it is simply re-read once the writer finishes it.
        self.offset += consumed as u64;
        events
    }

    /// Find `<session-id>.jsonl` anywhere under the projects directory.
    fn locate(&self) -> Option<PathBuf> {
        let target = format!("{}.jsonl", self.session_id);
        let entries = std::fs::read_dir(&self.projects_dir).ok()?;
        for entry in entries.flatten() {
            let candidate = entry.path().join(&target);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }
}

/// `~/.claude/projects`, or a relative fallback if there is no home directory.
pub fn default_projects_dir() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(".claude").join("projects"),
        None => PathBuf::from(".claude/projects"),
    }
}

// The transcript format is undocumented and varies across Claude Code
// versions: `content` is an array for assistant turns but a bare string for
// user messages, and new record types appear over time. We therefore navigate
// the JSON directly and skip anything that does not match, rather than
// modelling it with structs that would fail a whole record over one new field.
fn parse_line(line: &str, counted: &mut HashMap<String, Usage>, out: &mut Vec<TranscriptEvent>) {
    if line.is_empty() {
        return;
    }
    let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
        return;
    };
    let Some(message) = record.get("message") else {
        return;
    };

    if let Some(blocks) = message.get("content").and_then(|c| c.as_array()) {
        for block in blocks {
            if block.get("type").and_then(serde_json::Value::as_str) != Some("tool_use") {
                continue;
            }
            let Some(name) = block.get("name").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let input = block.get("input").unwrap_or(&serde_json::Value::Null);
            out.push(TranscriptEvent::ToolUse {
                name: name.to_string(),
                kind: ToolKind::classify(name, input),
            });
        }
    }

    if let Some(usage) = message.get("usage") {
        let field = |k: &str| {
            usage
                .get(k)
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
        };
        let usage = Usage {
            input_tokens: field("input_tokens"),
            output_tokens: field("output_tokens"),
            cache_read_input_tokens: field("cache_read_input_tokens"),
            cache_creation_input_tokens: field("cache_creation_input_tokens"),
        };
        // Without an id there is nothing to match a repeat against, so the
        // record has to be taken as a reply of its own.
        let previous = message
            .get("id")
            .and_then(serde_json::Value::as_str)
            .and_then(|id| counted.insert(id.to_string(), usage));
        match previous {
            None => out.push(TranscriptEvent::Usage(usage)),
            Some(before) => {
                let more = usage.beyond(&before);
                if more != Usage::default() {
                    out.push(TranscriptEvent::UsageMore(more));
                }
            }
        }
    }
}
