//! Transcript location and incremental tailing.
//!
//! The awkward parts are all about reading a file that someone else is actively
//! appending to: it may not exist yet, the last line is routinely half-written,
//! and we must never replay an event we have already counted.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use armada_adapter::activity::{Activity, Phase, ToolKind, TranscriptEvent};
use armada_adapter::claude_code::transcript_in;
use armada_adapter::transcript::TranscriptReader;

const SESSION: &str = "9861977e-ffea-4fac-ad4f-d6f16307568c";

/// A throwaway `~/.claude/projects` tree.
struct Fixture {
    root: PathBuf,
    transcript: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "armada-transcript-{tag}-{}-{nanos}",
            std::process::id()
        ));
        // A realistic project directory: the slug is the resolved cwd with
        // separators replaced, which is exactly why we never derive it.
        let project = root.join("-Users-someone-Projects-armada");
        fs::create_dir_all(&project).unwrap();
        Self {
            transcript: project.join(format!("{SESSION}.jsonl")),
            root,
        }
    }

    fn reader(&self) -> TranscriptReader {
        transcript_in(SESSION, &self.root)
    }

    fn append(&self, text: &str) {
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.transcript)
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
        f.flush().unwrap();
    }

    fn append_line(&self, line: &str) {
        self.append(&format!("{line}\n"));
    }
}

/// The events that are totted up, leaving out the running commentary.
fn counted(reader: &mut TranscriptReader) -> Vec<TranscriptEvent> {
    let mut events = reader.poll();
    events.retain(|e| {
        matches!(
            e,
            TranscriptEvent::ToolUse { .. }
                | TranscriptEvent::Usage(_)
                | TranscriptEvent::UsageMore(_)
        )
    });
    events
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn assistant_tool(name: &str, input: &str) -> String {
    format!(
        r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","name":"{name}","input":{input}}}]}}}}"#
    )
}

fn assistant_usage(input: u64, output: u64, cache_read: u64) -> String {
    format!(
        r#"{{"type":"assistant","message":{{"content":[],"usage":{{"input_tokens":{input},"output_tokens":{output},"cache_read_input_tokens":{cache_read}}}}}}}"#
    )
}

#[test]
fn a_missing_transcript_is_not_an_error() {
    // A freshly spawned vessel has no transcript for a second or so.
    let fx = Fixture::new("missing");
    let mut reader = fx.reader();
    assert!(counted(&mut reader).is_empty());
    assert!(!reader.is_live());
    assert!(reader.path().is_none());
}

#[test]
fn the_transcript_is_found_once_it_appears() {
    let fx = Fixture::new("appears");
    let mut reader = fx.reader();
    assert!(counted(&mut reader).is_empty(), "nothing to read yet");

    fx.append_line(&assistant_tool("Bash", r#"{"command":"ls"}"#));

    let events = counted(&mut reader);
    assert_eq!(events.len(), 1);
    assert!(reader.is_live());
    assert_eq!(reader.path().unwrap(), fx.transcript);
}

#[test]
fn tailing_never_replays_events() {
    let fx = Fixture::new("tail");
    let mut reader = fx.reader();

    fx.append_line(&assistant_tool("Bash", "{}"));
    assert_eq!(counted(&mut reader).len(), 1);

    // Nothing new: polling again must yield nothing rather than the same event.
    assert!(counted(&mut reader).is_empty());

    fx.append_line(&assistant_tool("Read", "{}"));
    fx.append_line(&assistant_tool("Edit", "{}"));
    let events = counted(&mut reader);
    assert_eq!(events.len(), 2);
    assert!(counted(&mut reader).is_empty());
}

#[test]
fn a_half_written_line_is_held_until_it_is_complete() {
    // The writer appends without regard for our polling, so catching a record
    // mid-write is routine rather than exceptional.
    let fx = Fixture::new("partial");
    let mut reader = fx.reader();

    let line = assistant_tool("Bash", r#"{"command":"echo hi"}"#);
    let (head, tail) = line.split_at(line.len() / 2);

    fx.append(head);
    assert!(
        counted(&mut reader).is_empty(),
        "an incomplete record must not be parsed"
    );

    fx.append(tail);
    fx.append("\n");
    let events = counted(&mut reader);
    assert_eq!(events.len(), 1, "the record should arrive once completed");
    assert_eq!(
        events[0],
        TranscriptEvent::ToolUse {
            name: "Bash".into(),
            kind: ToolKind::Builtin
        }
    );
}

#[test]
fn unparseable_and_unrelated_records_are_skipped() {
    let fx = Fixture::new("junk");
    let mut reader = fx.reader();

    fx.append_line("not json at all");
    fx.append_line(r#"{"type":"mode","sessionId":"x"}"#); // no message
    fx.append_line(r#"{"type":"user","message":{"role":"user","content":"hi"}}"#); // string content
    fx.append_line(
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hello"}]}}"#,
    );
    fx.append_line(&assistant_tool("Bash", "{}"));

    let events = counted(&mut reader);
    assert_eq!(
        events.len(),
        1,
        "only the tool_use should survive: {events:?}"
    );
}

#[test]
fn tool_kinds_are_classified_from_the_stream() {
    let fx = Fixture::new("kinds");
    let mut reader = fx.reader();

    fx.append_line(&assistant_tool("Bash", "{}"));
    fx.append_line(&assistant_tool("mcp__claude-in-chrome__navigate", "{}"));
    fx.append_line(&assistant_tool("Skill", r#"{"skill":"artifact-design"}"#));

    let mut activity = Activity::default();
    activity.apply_all(&counted(&mut reader));

    assert_eq!(activity.total_tool_calls(), 3);
    assert_eq!(activity.mcp_servers.get("claude-in-chrome"), Some(&1));
    assert_eq!(activity.skills.get("artifact-design"), Some(&1));
}

#[test]
fn usage_accumulates_across_turns() {
    let fx = Fixture::new("usage");
    let mut reader = fx.reader();

    fx.append_line(&assistant_usage(100, 50, 1000));
    fx.append_line(&assistant_usage(20, 10, 2000));

    let mut activity = Activity::default();
    activity.apply_all(&counted(&mut reader));

    assert_eq!(activity.turns, 2);
    assert_eq!(activity.usage.input_tokens, 120);
    assert_eq!(activity.usage.output_tokens, 60);
    assert_eq!(activity.usage.cache_read_input_tokens, 3000);
    assert_eq!(activity.usage.total(), 3180);
}

#[test]
fn a_reply_split_over_several_records_is_counted_once() {
    let fx = Fixture::new("repeat");
    let mut reader = fx.reader();
    let record = |id: &str, output: u64| {
        format!(
            r#"{{"type":"assistant","message":{{"id":"{id}","content":[],"usage":{{"input_tokens":100,"output_tokens":{output}}}}}}}"#
        )
    };

    let mut activity = Activity::default();
    fx.append_line(&record("msg_1", 50));
    fx.append_line(&record("msg_1", 50));
    activity.apply_all(&counted(&mut reader));
    // The repeat can equally arrive in a later poll, or with more output.
    fx.append_line(&record("msg_1", 70));
    fx.append_line(&record("msg_2", 5));
    activity.apply_all(&counted(&mut reader));

    assert_eq!(activity.turns, 2);
    assert_eq!(activity.usage.input_tokens, 200);
    assert_eq!(activity.usage.output_tokens, 75);
}

#[test]
fn a_replaced_transcript_is_reread_from_the_start() {
    let fx = Fixture::new("truncate");
    let mut reader = fx.reader();

    fx.append_line(&assistant_tool("Bash", "{}"));
    fx.append_line(&assistant_tool("Read", "{}"));
    assert_eq!(counted(&mut reader).len(), 2);

    // Shorter than our offset: the file was replaced, so the offset is
    // meaningless and starting over is the only correct response.
    File::create(&fx.transcript).unwrap();
    fx.append_line(&assistant_tool("Edit", "{}"));

    let events = counted(&mut reader);
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0],
        TranscriptEvent::ToolUse {
            name: "Edit".into(),
            kind: ToolKind::Builtin
        }
    );
}

#[test]
fn a_turn_is_followed_from_question_to_answer() {
    let fx = Fixture::new("phase");
    let mut reader = fx.reader();
    let mut activity = Activity::default();
    let mut after = |line: &str| {
        fx.append_line(line);
        activity.apply_all(&reader.poll());
        activity.phase
    };

    assert_eq!(
        after(r#"{"type":"user","message":{"content":"do it"}}"#),
        Some(Phase::Working)
    );
    assert_eq!(
        after(r#"{"type":"assistant","message":{"stop_reason":"tool_use","content":[]}}"#),
        Some(Phase::Working)
    );
    // A subagent finishing is not the session finishing.
    assert_eq!(
        after(
            r#"{"type":"assistant","isSidechain":true,"message":{"stop_reason":"end_turn","content":[]}}"#
        ),
        Some(Phase::Working)
    );
    // No hook reports this, so the transcript is the only place to learn it.
    assert_eq!(
        after(
            r#"{"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#
        ),
        Some(Phase::Interrupted)
    );
    assert_eq!(
        after(r#"{"type":"assistant","message":{"stop_reason":"end_turn","content":[]}}"#),
        Some(Phase::Idle)
    );
}

#[test]
fn multiple_events_in_one_record_are_all_emitted() {
    let fx = Fixture::new("multi");
    let mut reader = fx.reader();

    // One assistant turn: two tool calls plus usage.
    fx.append_line(
        r#"{"type":"assistant","message":{"content":[
            {"type":"tool_use","name":"Read","input":{}},
            {"type":"text","text":"thinking"},
            {"type":"tool_use","name":"Edit","input":{}}
        ],"usage":{"input_tokens":5,"output_tokens":7}}}"#
            .replace('\n', "")
            .as_str(),
    );

    let events = counted(&mut reader);
    assert_eq!(events.len(), 3, "two tools and one usage: {events:?}");
}

/// Reads this machine's real Claude Code transcripts. Ignored by default —
/// it depends on local state that CI does not have.
///
/// `cargo test -p armada-adapter --test transcript -- --ignored --nocapture`
#[test]
#[ignore = "reads the developer's real ~/.claude/projects"]
fn scan_real_transcripts() {
    let dir = armada_adapter::claude_code::default_projects_dir();
    let Ok(projects) = fs::read_dir(&dir) else {
        println!("no projects directory at {}", dir.display());
        return;
    };

    let mut sessions = 0;
    let mut total = Activity::default();
    for project in projects.flatten() {
        let Ok(files) = fs::read_dir(project.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let mut reader = transcript_in(stem.to_string(), project.path().parent().unwrap());
            total.apply_all(&counted(&mut reader));
            sessions += 1;
        }
    }

    println!("\nscanned {sessions} sessions");
    println!("tool calls: {}", total.total_tool_calls());
    println!("top tools:  {:?}", total.top_tools(8));
    println!("mcp servers: {:?}", total.mcp_servers);
    println!("skills:      {:?}", total.skills);
    println!(
        "tokens: in {} out {} cache-read {} → total {}",
        total.usage.input_tokens,
        total.usage.output_tokens,
        total.usage.cache_read_input_tokens,
        total.usage.total()
    );

    assert!(sessions > 0, "expected at least one real transcript");
    assert!(total.total_tool_calls() > 0, "expected some tool calls");
}
