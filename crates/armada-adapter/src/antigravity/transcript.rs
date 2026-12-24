use std::path::PathBuf;

use serde_json::Value;

use crate::activity::{Phase, ToolKind, TranscriptEvent, Usage};
use crate::time::parse_utc;
use crate::transcript::{Format, TranscriptReader};

/// `agy` writes `brain/<conversation>/.system_generated/logs/transcript_full.jsonl`.
struct Brain {
    dir: PathBuf,
}

/// Follow a conversation, looking for its transcript under `brain`.
pub fn transcript_in(
    conversation: impl Into<String>,
    brain: impl Into<PathBuf>,
) -> TranscriptReader {
    TranscriptReader::new(conversation, Brain { dir: brain.into() })
}

impl Format for Brain {
    fn locate(&self, session: &str) -> Option<PathBuf> {
        let file = self
            .dir
            .join(session)
            .join(".system_generated/logs/transcript_full.jsonl");
        file.is_file().then_some(file)
    }

    fn parse(&mut self, line: &str, out: &mut Vec<TranscriptEvent>) {
        let Ok(step) = serde_json::from_str::<Value>(line) else {
            return;
        };
        match step.get("type").and_then(Value::as_str) {
            Some("PLANNER_RESPONSE") => {}
            // A question, or the result of a tool: either way it has the floor.
            Some("USER_INPUT" | "GENERIC") => {
                return out.push(TranscriptEvent::Phase(Phase::Working));
            }
            _ => return,
        }

        let tools = step.get("tool_calls").and_then(Value::as_array);
        for call in tools.into_iter().flatten() {
            let Some(name) = call.get("name").and_then(Value::as_str) else {
                continue;
            };
            let arg = |k: &str| call.get("args")?.get(k)?.as_str().map(String::from);
            // Its tools have been renamed over time, but all name the file.
            if ["write", "edit", "replace"]
                .iter()
                .any(|w| name.starts_with(w))
            {
                let file = arg("TargetFile").or_else(|| arg("Path"));
                out.extend(file.map(|f| TranscriptEvent::Edited(f.into())));
            }
            // Every MCP call goes through one tool, which would say nothing.
            let (name, kind) = match (name, arg("ServerName"), arg("ToolName")) {
                ("call_mcp_tool", Some(server), Some(tool)) => (
                    format!("mcp__{server}__{tool}"),
                    ToolKind::Mcp { server, tool },
                ),
                _ => (name.to_string(), ToolKind::Builtin),
            };
            out.push(TranscriptEvent::ToolUse { name, kind });
        }

        let field = |k: &str| step.get(k).and_then(Value::as_u64).unwrap_or(0);
        let usage = Usage {
            input_tokens: field("input_tokens"),
            output_tokens: field("output_tokens"),
            cache_read_input_tokens: field("cache_read_tokens"),
            cache_creation_input_tokens: 0,
        };
        if usage != Usage::default() {
            let at = step.get("created_at").and_then(Value::as_str);
            out.extend(at.and_then(parse_utc).map(TranscriptEvent::At));
            out.push(TranscriptEvent::Usage(usage));
            out.push(TranscriptEvent::Context {
                used: usage.total(),
                window: None,
            });
        }
        if let Some(model) = step.get("model").and_then(Value::as_str) {
            out.push(TranscriptEvent::Model(model.to_string()));
        }
        let done = tools.is_none_or(Vec::is_empty);
        out.push(TranscriptEvent::Phase(if done {
            Phase::Idle
        } else {
            Phase::Working
        }));
    }
}
