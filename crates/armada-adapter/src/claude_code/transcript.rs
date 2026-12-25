use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::Value;

use super::subagents::dir_of;
use crate::activity::{Phase, ToolKind, TranscriptEvent, Usage, tool_target};
use crate::time::parse_utc;
use crate::transcript::{Format, TranscriptReader};

/// Claude Code writes `~/.claude/projects/<slugified-cwd>/<session-id>.jsonl`.
#[derive(Debug)]
pub struct Projects {
    dir: PathBuf,
    /// The session it is a subagent of, if it is one.
    parent: Option<String>,
    /// Usage already counted, by message id.
    ///
    /// One reply is written as one record *per content block*, and every one of
    /// them repeats the whole reply's usage. Summing records rather than
    /// replies overstated real sessions 2.55 times.
    counted: HashMap<String, Usage>,
}

/// Follow a session, looking for its transcript under `projects_dir`.
pub fn transcript_in(
    session_id: impl Into<String>,
    projects_dir: impl Into<PathBuf>,
) -> TranscriptReader {
    TranscriptReader::new(
        session_id,
        Projects {
            dir: projects_dir.into(),
            parent: None,
            counted: HashMap::new(),
        },
    )
}

/// Follow a subagent of a session.
pub fn subagent_transcript_in(
    session_id: impl Into<String>,
    subagent: impl Into<String>,
    projects_dir: impl Into<PathBuf>,
) -> TranscriptReader {
    TranscriptReader::new(
        subagent,
        Projects {
            dir: projects_dir.into(),
            parent: Some(session_id.into()),
            counted: HashMap::new(),
        },
    )
}

pub fn default_projects_dir() -> PathBuf {
    crate::home().join(".claude/projects")
}

impl Format for Projects {
    /// Searches for the file name rather than deriving the directory from the
    /// working directory, because the slug is built from the *resolved* path: a
    /// session in `/tmp` on macOS lands in `-private-tmp`, and symlinked
    /// project directories would go similarly wrong.
    fn locate(&self, session: &str) -> Option<PathBuf> {
        if let Some(parent) = &self.parent {
            let file = dir_of(parent, &self.dir)?.join(format!("agent-{session}.jsonl"));
            return file.is_file().then_some(file);
        }
        let name = format!("{session}.jsonl");
        std::fs::read_dir(&self.dir)
            .ok()?
            .flatten()
            .map(|project| project.path().join(&name))
            .find(|file| file.is_file())
    }

    fn restart(&mut self) {
        self.counted.clear();
    }

    // `content` is an array for assistant turns but a bare string for user
    // messages, so the JSON is navigated rather than modelled: a struct would
    // fail a whole record over one new field.
    fn parse(&mut self, line: &str, out: &mut Vec<TranscriptEvent>) {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(message) = record.get("message") else {
            return;
        };
        let flag = |k: &str| record.get(k).and_then(Value::as_bool) == Some(true);
        // A subagent's own turns say nothing about the session's.
        let own = flag("isSidechain") == self.parent.is_some() && !flag("isMeta");
        let content = message.get("content");

        for block in content.and_then(Value::as_array).into_iter().flatten() {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let Some(name) = block.get("name").and_then(Value::as_str) else {
                continue;
            };
            let input = block.get("input").unwrap_or(&Value::Null);
            if matches!(name, "Edit" | "MultiEdit" | "Write" | "NotebookEdit") {
                let file = ["file_path", "notebook_path"]
                    .iter()
                    .find_map(|k| input.get(k)?.as_str());
                out.extend(file.map(|f| TranscriptEvent::Edited(f.into())));
            }
            out.push(TranscriptEvent::ToolUse {
                name: name.to_string(),
                kind: ToolKind::classify(name, input),
            });
            out.extend(tool_target(input).map(TranscriptEvent::Doing));
        }

        if let Some(usage) = message.get("usage") {
            let field = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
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
                .and_then(Value::as_str)
                .and_then(|id| self.counted.insert(id.to_string(), usage));
            let at = record.get("timestamp").and_then(Value::as_str);
            out.extend(at.and_then(parse_utc).map(TranscriptEvent::At));
            match previous {
                None => out.push(TranscriptEvent::Usage(usage)),
                Some(before) => {
                    let more = usage.beyond(&before);
                    if more != Usage::default() {
                        out.push(TranscriptEvent::UsageMore(more));
                    }
                }
            }
            if own && usage.total() > 0 {
                out.push(TranscriptEvent::Context {
                    used: usage.total(),
                    window: None,
                });
            }
        }

        if !own {
            return;
        }
        // Errors are written as replies from a model called `<synthetic>`.
        if let Some(model) = message.get("model").and_then(Value::as_str)
            && !model.starts_with('<')
        {
            out.push(TranscriptEvent::Model(model.to_string()));
        }
        let phase = match record.get("type").and_then(Value::as_str) {
            Some("assistant") => match message.get("stop_reason").and_then(Value::as_str) {
                Some("end_turn" | "stop_sequence") => Phase::Idle,
                _ => Phase::Working,
            },
            Some("user") if first_text(content).starts_with("[Request interrupted") => {
                Phase::Interrupted
            }
            Some("user") => Phase::Working,
            _ => return,
        };
        out.push(TranscriptEvent::Phase(phase));
    }
}

fn first_text(content: Option<&Value>) -> &str {
    match content {
        Some(Value::String(text)) => text,
        Some(Value::Array(blocks)) => blocks
            .iter()
            .find_map(|b| b.get("text").and_then(Value::as_str))
            .unwrap_or(""),
        _ => "",
    }
}
