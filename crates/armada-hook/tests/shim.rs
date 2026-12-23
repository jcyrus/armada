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
