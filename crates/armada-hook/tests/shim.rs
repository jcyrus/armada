//! The shim as an agent runs it.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn run(args: &[&str], payload: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_armada-hook"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn it_says_nothing_whatever_happens() {
    for (args, payload) in [
        (&["/nonexistent.sock"][..], r#"{"session_id":"a"}"#),
        (&["/nonexistent.sock"][..], "not json"),
        (&[][..], "{}"),
    ] {
        let out = run(args, payload);
        assert!(out.status.success(), "an agent must never be stopped");
        assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    }
}

#[test]
fn agy_gets_the_empty_answer_it_requires() {
    let out = run(&["/nonexistent.sock", "agy"], "{}");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
}

#[test]
fn the_event_arrives_without_what_the_tool_printed() {
    let path = format!("/tmp/armada-shim-{}.sock", std::process::id());
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let reader = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        line
    });

    let event = format!(
        "{{\"session_id\":\"a\",\n\"tool_name\":\"Bash\",\"tool_response\":\"{}\"}}",
        "x".repeat(1 << 20)
    );
    assert!(run(&[&path], &event).stdout.is_empty());
    let line = reader.join().unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(line, "{\"session_id\":\"a\",\"tool_name\":\"Bash\"}\n");
}

#[test]
fn a_cockpit_that_never_reads_costs_little() {
    let path = format!("/tmp/armada-shim-{}-stuck.sock", std::process::id());
    let _ = std::fs::remove_file(&path);
    let _listener = UnixListener::bind(&path).unwrap();
    let event = format!(r#"{{"session_id":"a","prompt":"{}"}}"#, "x".repeat(1 << 22));
    let started = Instant::now();
    assert!(run(&[&path], &event).status.success());
    std::fs::remove_file(&path).unwrap();
    assert!(started.elapsed() < Duration::from_secs(3));
}

const SAID: &str = r#"{"email":"me@example.com","rate_limits":{"five_hour":{"used_percentage":16}},
    "quota":{"gemini-5h":{"remaining_fraction":1}}}"#;

#[test]
fn the_status_line_that_was_there_is_still_drawn() {
    // Whether or not there is a cockpit, or anything to tell it.
    let settings = r#"{"command":"grep -o me@ex; printf 'it'\\''s 5%%'; exit 3"}"#;
    let out = run(
        &["/nonexistent.sock", "statusline", "claude", settings],
        SAID,
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "me@ex\nit's 5%");
    assert_eq!(out.status.code(), Some(3));

    let settings = r#"{"command":"echo drawn"}"#;
    let out = run(
        &["/nonexistent.sock", "statusline", "claude", settings],
        "?",
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "drawn\n");

    for settings in ["null", r#"{"command":""}"#, "?"] {
        let out = run(&["/nonexistent.sock", "statusline", "agy", settings], SAID);
        assert!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    }
}

#[test]
fn a_status_line_tells_the_limits_and_nothing_else() {
    for (agent, expected) in [
        (
            "claude",
            r#"{"limits_of":"claude","limits":{"five_hour":{"used_percentage":16}}}"#,
        ),
        (
            "agy",
            r#"{"limits_of":"agy","limits":{"gemini-5h":{"remaining_fraction":1}}}"#,
        ),
    ] {
        let path = format!("/tmp/armada-shim-{}-{agent}.sock", std::process::id());
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let settings = r#"{"command":"echo drawn"}"#;
        let out = run(&[&path, "statusline", agent, settings], SAID);
        assert_eq!(String::from_utf8_lossy(&out.stdout), "drawn\n");
        let mut line = String::new();
        let (stream, _) = listener.accept().unwrap();
        BufReader::new(stream).read_line(&mut line).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(line.trim(), expected);
    }
}
