//! Reading what Codex and `agy` write, from records shaped like real ones.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use armada_adapter::activity::{Activity, Phase};
use armada_adapter::transcript::TranscriptReader;
use armada_adapter::{antigravity, claude_code, codex};

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("armada-{tag}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, path: &str, lines: &[&str]) {
        let file = self.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, lines.join("\n") + "\n").unwrap();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn read(mut reader: TranscriptReader) -> Activity {
    let mut activity = Activity::default();
    activity.apply_all(&reader.poll());
    activity
}

const THREAD: &str = "01a2a41b-5cb7-7262-a6c2-40bd45fb83c4";

#[test]
fn a_codex_rollout_is_found_and_read() {
    let dir = Dir::new("codex");
    // Filed under the local date, here a day ahead of the one in the id.
    dir.write(
        &format!("2026/12/24/rollout-2026-12-24T01-13-06-{THREAD}.jsonl"),
        &[
            r#"{"timestamp":"t","type":"session_meta","payload":{"id":"x","cwd":"/x/demo","thread_source":"user"}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"task_started","turn_id":"1"}}"#,
            r#"{"timestamp":"t","type":"turn_context","payload":{"cwd":"/x/demo","model":"gpt-x"}}"#,
            r#"{"timestamp":"t","type":"response_item","payload":{"type":"custom_tool_call","name":"exec"}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"item_completed","item":{"type":"CommandExecution","id":"a"}}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","id":"b"}}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"item_completed","item":{"type":"McpToolCall","server":"github","tool":"get_pr"}}}"#,
            r#"{"timestamp":"t","type":"token_usage_record","payload":{"usage":{"input_tokens":1000,"cached_input_tokens":900,"cache_write_input_tokens":0,"output_tokens":50,"total_tokens":1050}}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":1050},"model_context_window":258400},"rate_limits":{"primary":{"used_percent":36.4,"window_minutes":300,"resets_at":1798661586},"secondary":{"used_percent":91.0,"window_minutes":10080}}}}"#,
            r#"{"timestamp":"t","type":"event_msg","payload":{"type":"task_complete","turn_id":"1"}}"#,
        ],
    );

    let activity = read(codex::transcript_in(THREAD, &dir.0));
    let tools: Vec<_> = activity
        .tools
        .iter()
        .map(|(k, n)| (k.as_str(), *n))
        .collect();
    assert_eq!(tools, [("Bash", 1), ("mcp__github__get_pr", 1)]);
    assert_eq!(activity.mcp_servers["github"], 1);
    // Cached input is part of the input, and must not be counted on top of it.
    assert_eq!(activity.usage.input_tokens, 100);
    assert_eq!(activity.usage.total(), 1050);
    assert_eq!(activity.turns, 1);
    assert_eq!(activity.model.as_deref(), Some("gpt-x"));
    assert_eq!(activity.context, Some((1050, Some(258_400))));
    let limits: Vec<_> = activity
        .limits
        .iter()
        .map(|l| (l.name.as_str(), l.used_percent, l.resets_at))
        .collect();
    let resets_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_798_661_586);
    assert_eq!(limits, [("5h", 36, Some(resets_at)), ("7d", 91, None)]);
    assert_eq!(activity.phase, Some(Phase::Idle));

    let thread = codex::Rollouts::new(&dir.0).thread(THREAD, 7).unwrap();
    assert_eq!(thread.cwd, PathBuf::from("/x/demo"));
}

#[test]
fn a_thread_codex_started_for_itself_is_not_a_session() {
    let dir = Dir::new("codex-sub");
    dir.write(
        &format!("2026/12/23/rollout-x-{THREAD}.jsonl"),
        &[r#"{"type":"session_meta","payload":{"cwd":"/x","thread_source":"subagent"}}"#],
    );
    assert!(codex::Rollouts::new(&dir.0).thread(THREAD, 7).is_none());
}

#[test]
fn an_agy_transcript_is_read() {
    let dir = Dir::new("agy");
    let path = "conv/.system_generated/logs/transcript_full.jsonl";
    let working = [
        r#"{"step_index":0,"type":"USER_INPUT","status":"DONE","content":"go"}"#,
        r#"{"step_index":1,"type":"PLANNER_RESPONSE","model":"gemini-x","input_tokens":100,"cache_read_tokens":900,"output_tokens":20,"tool_calls":[{"name":"run_command","args":{"CommandLine":"ls"}},{"name":"call_mcp_tool","args":{"ServerName":"github","ToolName":"get_pr"}}]}"#,
        r#"{"step_index":2,"type":"GENERIC","status":"DONE","content":"ok"}"#,
    ];
    dir.write(path, &working);

    let mut reader = antigravity::transcript_in("conv", &dir.0);
    let mut activity = Activity::default();
    activity.apply_all(&reader.poll());
    assert_eq!(activity.phase, Some(Phase::Working));
    assert_eq!(activity.tools["run_command"], 1);
    assert_eq!(activity.tools["mcp__github__get_pr"], 1);
    assert_eq!(activity.usage.total(), 1020);
    assert_eq!(activity.model.as_deref(), Some("gemini-x"));

    let answer = r#"{"step_index":3,"type":"PLANNER_RESPONSE","input_tokens":1,"cache_read_tokens":0,"output_tokens":2}"#;
    dir.write(path, &[&working[..], &[answer]].concat());
    activity.apply_all(&reader.poll());
    assert_eq!(activity.phase, Some(Phase::Idle));
    assert_eq!(activity.turns, 2);
}

#[test]
fn files_an_agent_changes_and_when_it_spends_are_read_for_each() {
    let dir = Dir::new("edits");
    dir.write(
        "claude/p/s.jsonl",
        &[
            r#"{"type":"assistant","timestamp":"2026-12-24T01:27:03.756Z","message":{"id":"m","usage":{"output_tokens":7},"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"/x/a.rs"}},{"type":"tool_use","name":"Read","input":{"file_path":"/x/no.rs"}}]}}"#,
        ],
    );
    let change = |status: &str, file: &str| {
        format!(
            r#"{{"type":"event_msg","payload":{{"type":"item_completed","item":{{"type":"FileChange","status":"{status}","changes":{{"{file}":{{}}}}}}}}}}"#
        )
    };
    dir.write(
        &format!("codex/2026/12/23/rollout-x-{THREAD}.jsonl"),
        &[
            &change("completed", "/x/a.rs"),
            &change("failed", "/x/no.rs"),
            r#"{"timestamp":"2026-12-24T01:59:59Z","type":"token_usage_record","payload":{"usage":{"output_tokens":7}}}"#,
        ],
    );
    dir.write(
        "agy/c/.system_generated/logs/transcript_full.jsonl",
        &[
            r#"{"type":"PLANNER_RESPONSE","created_at":"2026-12-24T01:00:00Z","output_tokens":7,"tool_calls":[{"name":"view_file","args":{"AbsolutePath":"/x/no.rs"}},{"name":"replace_file_content","args":{"TargetFile":"/x/a.rs"}}]}"#,
        ],
    );
    for reader in [
        claude_code::transcript_in("s", dir.0.join("claude")),
        codex::transcript_in(THREAD, dir.0.join("codex")),
        antigravity::transcript_in("c", dir.0.join("agy")),
    ] {
        let activity = read(reader);
        let edited: Vec<_> = activity.edited.iter().collect();
        assert_eq!(edited, [&PathBuf::from("/x/a.rs")]);
        // One o'clock in the morning of the 24th, counted in hours.
        assert_eq!(activity.hourly, [(20_811 * 24 + 1, 7)].into());
    }
}

/// Make a file look as if it was last written this long ago.
fn age(dir: &Dir, path: &str, secs: u64) {
    let file = fs::File::options()
        .write(true)
        .open(dir.0.join(path))
        .unwrap();
    let then = std::time::SystemTime::now() - Duration::from_secs(secs);
    file.set_modified(then).unwrap();
}

#[test]
fn claude_subagents_are_listed_with_what_is_known_of_them() {
    let dir = Dir::new("claude-sub");
    let at = |file: &str| format!("p/s/subagents/{file}");
    for (id, note, written, noted) in [
        (
            "done",
            r#"{"description":"Review it","agentType":"Explore","finished":true}"#,
            60,
            60,
        ),
        (
            "running",
            r#"{"description":" ","agentType":"Plan"}"#,
            0,
            60,
        ),
        (
            "resumed",
            r#"{"description":"Again","finished":true}"#,
            0,
            60,
        ),
        ("half", r#"{"descr"#, 0, 0),
        ("stale", r#"{"description":"Long ago"}"#, 3600, 3600),
    ] {
        let (log, meta) = (
            at(&format!("agent-{id}.jsonl")),
            at(&format!("agent-{id}.meta.json")),
        );
        dir.write(&log, &["{}"]);
        dir.write(&meta, &[note]);
        age(&dir, &log, written);
        age(&dir, &meta, noted);
    }
    dir.write(&at("agent-bare.jsonl"), &["{}"]);
    dir.write(&at("agent-done.forked-skill.json"), &["{}"]);
    dir.write(&at("model-calls/calls.jsonl.record"), &["{}"]);

    let mut found = claude_code::subagents_in("s", &dir.0);
    found.sort_by(|a, b| a.id.cmp(&b.id));
    let seen: Vec<_> = found
        .iter()
        .map(|s| (&*s.id, s.name.as_deref(), s.kind.as_deref(), s.finished))
        .collect();
    assert_eq!(
        seen,
        [
            ("bare", None, None, false),
            ("done", Some("Review it"), Some("Explore"), true),
            ("half", None, None, false),
            ("resumed", Some("Again"), None, false),
            ("running", None, Some("Plan"), false),
        ]
    );
    assert!(claude_code::subagents_in("other", &dir.0).is_empty());
}

#[test]
fn a_claude_subagent_is_followed_in_its_own_right() {
    let dir = Dir::new("claude-sub-read");
    let path = "p/s/subagents/agent-a.jsonl";
    let working = r#"{"type":"assistant","isSidechain":true,"message":{"id":"m","model":"model-x","stop_reason":"tool_use","usage":{"output_tokens":7},"content":[{"type":"tool_use","name":"Bash","input":{"command":"cargo test"}}]}}"#;
    dir.write(path, &[working]);
    let mut reader = claude_code::subagent_transcript_in("s", "a", &dir.0);
    let mut activity = Activity::default();
    activity.apply_all(&reader.poll());
    assert_eq!(activity.phase, Some(Phase::Working));
    assert_eq!(activity.model.as_deref(), Some("model-x"));
    assert_eq!(activity.last_tool.as_deref(), Some("Bash"));
    assert_eq!(activity.doing.as_deref(), Some("cargo test"));

    let answer = r#"{"type":"assistant","isSidechain":true,"message":{"id":"n","stop_reason":"end_turn","content":[{"type":"text","text":"ok"}]}}"#;
    dir.write(path, &[working, answer]);
    activity.apply_all(&reader.poll());
    assert_eq!(activity.phase, Some(Phase::Idle));
}

#[test]
fn a_codex_subagent_says_whose_it_is() {
    let dir = Dir::new("codex-helper");
    let file = format!("2026/12/23/rollout-x-{THREAD}.jsonl");
    dir.write(
        &file,
        &[
            r#"{"type":"session_meta","payload":{"cwd":"/x","session_id":"root","thread_source":"subagent","source":{"subagent":{"thread_spawn":{"parent_thread_id":"asker","agent_path":"/root/auth_reviewer","agent_nickname":"Mencius","agent_role":null}}}}}"#,
        ],
    );
    let rollouts = codex::Rollouts::new(&dir.0);
    let helper = rollouts.helper(THREAD).unwrap();
    assert_eq!(helper.of, ["root", "asker"]);
    assert_eq!(helper.subagent.name.as_deref(), Some("auth reviewer"));
    assert_eq!(helper.subagent.kind, None);
    assert!(rollouts.thread(THREAD, 7).is_none());

    // The reviewer that answers permission requests is nobody's subagent.
    dir.write(
        &file,
        &[
            r#"{"type":"session_meta","payload":{"cwd":"/x","session_id":"root","thread_source":"guardian_review","source":{"subagent":{"other":"guardian"}}}}"#,
        ],
    );
    assert!(rollouts.helper(THREAD).is_none());
}
