use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde_json::Value;

use super::{Helper, Thread};
use crate::Subagent;
use crate::activity::{Limit, Phase, ToolKind, TranscriptEvent, Usage};
use crate::limits::{from_unix, percent, window_name};
use crate::time::{civil, parse_utc};
use crate::transcript::{Format, TranscriptReader};

/// Codex writes `sessions/YYYY/MM/DD/rollout-<time>-<thread>.jsonl`.
pub struct Rollouts {
    dir: PathBuf,
}

/// Follow a thread, looking for its rollout under `sessions`.
pub fn transcript_in(thread: impl Into<String>, sessions: impl Into<PathBuf>) -> TranscriptReader {
    TranscriptReader::new(thread, Rollouts::new(sessions))
}

impl Rollouts {
    pub fn new(sessions: impl Into<PathBuf>) -> Self {
        Self {
            dir: sessions.into(),
        }
    }

    /// What a thread is, from the first record of its file. `None` if it has
    /// none yet, or is one Codex started for itself.
    pub fn thread(&self, id: &str, holder: i32) -> Option<Thread> {
        let meta = self.meta(id)?;
        if is_helper(&meta) {
            return None;
        }
        Some(Thread {
            id: id.to_string(),
            holder,
            cwd: PathBuf::from(meta.get("cwd")?.as_str()?),
            created: created(id)?,
        })
    }

    /// What a thread that a session opened for a subagent is.
    pub fn helper(&self, id: &str) -> Option<Helper> {
        let meta = self.meta(id)?;
        let spawn = meta.pointer("/source/subagent/thread_spawn")?;
        let text = |of: &Value, k: &str| {
            let text = of.get(k)?.as_str()?.trim();
            (!text.is_empty()).then(|| text.to_string())
        };
        // `/root/auth_reviewer`, which says more than the likes of "Mencius".
        let task = text(spawn, "agent_path")
            .and_then(|path| Some(path.rsplit('/').next()?.replace('_', " ")))
            .filter(|task| !task.is_empty());
        Some(Helper {
            // A subagent's own subagents are of the same session.
            of: [text(&meta, "session_id"), text(spawn, "parent_thread_id")]
                .into_iter()
                .flatten()
                .collect(),
            subagent: Subagent {
                id: id.to_string(),
                name: task.or_else(|| text(spawn, "agent_nickname")),
                kind: text(spawn, "agent_role"),
                started: created(id)?,
                finished: false,
            },
        })
    }

    /// The first record of a thread's file.
    fn meta(&self, id: &str) -> Option<Value> {
        // The record carries the whole system prompt, so it is long, but it
        // must not be possible for it to be unboundedly so.
        let mut first = String::new();
        BufReader::new(File::open(self.locate(id)?).ok()?.take(1 << 22))
            .read_line(&mut first)
            .ok()?;
        let mut record: Value = serde_json::from_str(&first).ok()?;
        Some(record.get_mut("payload")?.take())
    }
}

/// Whether Codex opened a thread for itself: a subagent, or the reviewer that
/// answers permission requests when they are not put to the user. No terminal
/// shows one, yet it is newer than the thread that one does show.
fn is_helper(meta: &Value) -> bool {
    let started_by = meta.get("thread_source").and_then(Value::as_str);
    matches!(started_by, Some("subagent" | "guardian_review"))
        || meta.pointer("/source/subagent").is_some()
}

impl Format for Rollouts {
    fn locate(&self, session: &str) -> Option<PathBuf> {
        let suffix = format!("-{session}.jsonl");
        let day = created(session)?
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()?
            .as_secs()
            / 86_400;
        // Filed under the local date, which is at most a day either side.
        [day, day + 1, day.saturating_sub(1)]
            .into_iter()
            .find_map(|day| {
                let (y, m, d) = civil(day);
                std::fs::read_dir(self.dir.join(format!("{y:04}/{m:02}/{d:02}")))
                    .ok()?
                    .flatten()
                    .find(|e| e.file_name().to_string_lossy().ends_with(&suffix))
                    .map(|e| e.path())
            })
    }

    fn parse(&mut self, line: &str, out: &mut Vec<TranscriptEvent>) {
        // Rollouts reach hundreds of megabytes, nearly all of it output and
        // reasoning that is of no use here. The kind is always near the front,
        // so most records can be skipped without parsing them.
        const WANTED: &[&str] = &[
            "\"turn_context\"",
            "\"token_usage_record\"",
            "\"token_count\"",
            "\"item_completed\"",
            "\"task_started\"",
            "\"task_complete\"",
            "\"turn_aborted\"",
        ];
        let front = &line.as_bytes()[..line.len().min(200)];
        let front = String::from_utf8_lossy(front);
        if !WANTED.iter().any(|w| front.contains(w)) {
            return;
        }
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let Some(payload) = record.get("payload") else {
            return;
        };
        let kind = record.get("type").and_then(Value::as_str);
        match (kind, payload.get("type").and_then(Value::as_str)) {
            (Some("turn_context"), _) => {
                if let Some(model) = payload.get("model").and_then(Value::as_str) {
                    out.push(TranscriptEvent::Model(model.to_string()));
                }
            }
            (Some("token_usage_record"), _) => {
                if let Some(usage) = payload.get("usage") {
                    let at = record.get("timestamp").and_then(Value::as_str);
                    out.extend(at.and_then(parse_utc).map(TranscriptEvent::At));
                    out.push(TranscriptEvent::Usage(read_usage(usage)));
                }
            }
            (_, Some("token_count")) => read_token_count(payload, out),
            (_, Some("item_completed")) => {
                let item = payload.get("item");
                // Each change is keyed by the file it was made to.
                if let Some(Value::Object(changes)) = item.and_then(|i| i.get("changes"))
                    && item.and_then(|i| i.get("status")?.as_str()) == Some("completed")
                {
                    out.extend(changes.keys().map(|f| TranscriptEvent::Edited(f.into())));
                }
                if let Some((name, kind)) = item.and_then(read_tool) {
                    out.push(TranscriptEvent::ToolUse { name, kind });
                }
            }
            (_, Some("task_started")) => out.push(TranscriptEvent::Phase(Phase::Working)),
            (_, Some("task_complete")) => out.push(TranscriptEvent::Phase(Phase::Idle)),
            (_, Some("turn_aborted")) => out.push(TranscriptEvent::Phase(Phase::Interrupted)),
            _ => {}
        }
    }
}

/// Codex counts cached tokens as part of the input; Armada keeps them apart.
fn read_usage(usage: &Value) -> Usage {
    let field = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
    let (read, written) = (
        field("cached_input_tokens"),
        field("cache_write_input_tokens"),
    );
    Usage {
        input_tokens: field("input_tokens").saturating_sub(read + written),
        output_tokens: field("output_tokens"),
        cache_read_input_tokens: read,
        cache_creation_input_tokens: written,
    }
}

fn read_token_count(payload: &Value, out: &mut Vec<TranscriptEvent>) {
    if let Some(info) = payload.get("info")
        && let Some(used) = info
            .pointer("/last_token_usage/total_tokens")
            .and_then(Value::as_u64)
    {
        out.push(TranscriptEvent::Context {
            used,
            window: info.get("model_context_window").and_then(Value::as_u64),
        });
    }
    let limits: Vec<Limit> = ["primary", "secondary"]
        .into_iter()
        .filter_map(|k| {
            let limit = payload.get("rate_limits")?.get(k)?;
            Some(Limit {
                name: window_name(Duration::from_secs(
                    limit.get("window_minutes")?.as_u64()? * 60,
                )),
                used_percent: percent(limit.get("used_percent")?.as_f64()?),
                resets_at: limit.get("resets_at").and_then(from_unix),
            })
        })
        .collect();
    if !limits.is_empty() {
        out.push(TranscriptEvent::Limits(limits));
    }
}

/// The tool behind a finished item, named as Codex names it to a hook where it
/// has such a name. `None` for messages and thoughts, which are items too.
fn read_tool(item: &Value) -> Option<(String, ToolKind)> {
    let field = |k: &str| item.get(k).and_then(Value::as_str);
    let name = match field("type")? {
        "CommandExecution" => "Bash",
        "FileChange" => "apply_patch",
        "ImageView" => "view_image",
        "Extension" => field("kind")?,
        "SubAgentActivity" if field("kind") == Some("started") => "spawn_agent",
        "McpToolCall" => {
            let (server, tool) = (field("server")?.to_string(), field("tool")?.to_string());
            return Some((
                format!("mcp__{server}__{tool}"),
                ToolKind::Mcp { server, tool },
            ));
        }
        _ => return None,
    };
    Some((name.to_string(), ToolKind::Builtin))
}

/// When a thread was created. Its id is a version 7 UUID, which begins with
/// the time in milliseconds.
fn created(id: &str) -> Option<SystemTime> {
    let hex: String = id.chars().filter(|c| *c != '-').take(13).collect();
    let millis = u64::from_str_radix(hex.get(..12)?, 16).ok()?;
    (hex.ends_with('7')).then(|| SystemTime::UNIX_EPOCH + Duration::from_millis(millis))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_codex_opens_for_itself_are_not_sessions() {
        for (meta, helper) in [
            (r#"{"source":"cli","thread_source":"user"}"#, false),
            (r#"{"source":"vscode","thread_source":"user"}"#, false),
            (r#"{"source":"cli"}"#, false),
            (r#"{"thread_source":"subagent"}"#, true),
            (
                r#"{"source":{"subagent":{"other":"guardian"}},"thread_source":"guardian_review"}"#,
                true,
            ),
            (
                r#"{"source":{"subagent":{"other":"new"}},"thread_source":"new"}"#,
                true,
            ),
        ] {
            let meta = serde_json::from_str(meta).unwrap();
            assert_eq!(is_helper(&meta), helper, "{meta}");
        }
    }

    #[test]
    fn only_a_time_based_id_gives_a_time() {
        let at = created("01a2a41b-5cb7-7262-a6c2-40bd45fb83c4").unwrap();
        let ms = at.duration_since(SystemTime::UNIX_EPOCH).unwrap();
        assert_eq!(ms.as_millis(), 0x01a2_a41b_5cb7);
        assert!(created("9861977e-ffea-4fac-ad4f-d6f16307568c").is_none());
        assert!(created("short").is_none());
    }
}
