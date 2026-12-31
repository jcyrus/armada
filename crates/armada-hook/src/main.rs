//! The hook shim Armada installs into coding agents.
//!
//! An agent runs this once per hook event, passing a JSON payload on stdin. It
//! forwards that to the cockpit over a Unix socket and exits.
//!
//! # Three properties this binary must have
//!
//! **It must be quick.** It runs on every tool call, so its cold start is a tax
//! on every action the agent takes. Hence no async runtime, no argument parser,
//! and no dependency beyond JSON.
//!
//! **It must fail open.** If the cockpit is gone, wedged, or slow, this exits 0
//! and the agent proceeds. A supervisor that stops working must not take the
//! agents down with it.
//!
//! **It must have no opinion.** Agents read a hook's output as a decision. This
//! never reads anything back from the cockpit, so there is nothing it could
//! pass on: approval belongs to the agent and its user (ADR 005).
//!
//! # As a status line
//!
//! `armada-hook <socket> statusline <agent> <settings>` stands in for the
//! command that draws an agent's status line, as that is what Claude Code and
//! `agy` tell how much of the subscription is used. It passes on that and
//! nothing else, and then is the command that `settings` had before.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

/// How long the cockpit may keep an agent waiting by not reading. Only reached
/// when it is frozen and the event is too large for the socket's buffer.
const TIMEOUT: Duration = Duration::from_millis(500);

/// What tools printed. Often megabytes, and the cockpit has no use for it.
const BULKY: &[&str] = &["tool_response", "result"];

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let socket = args.next();
    let kind = args.next();
    if let (Some(socket), Some("statusline")) = (&socket, kind.as_deref()) {
        let agent = args.next().unwrap_or_default();
        return status_line(socket, &agent, &args.next().unwrap_or_default());
    }

    let mut payload = String::new();
    if std::io::stdin().read_to_string(&mut payload).is_ok()
        && let Some(socket) = socket
    {
        let _ = send(&payload, &socket);
    }

    // `agy` insists on a document. An empty one asks for nothing. Every other
    // agent takes silence to mean that.
    if kind.as_deref() == Some("agy") {
        println!("{{}}");
    }
    ExitCode::SUCCESS
}

/// Deliver the event. Failing is not reported: anything on stderr would surface
/// inside the agent as noise its user can do nothing about.
fn send(payload: &str, socket: &str) -> Option<()> {
    let mut event: serde_json::Value = serde_json::from_str(payload).ok()?;
    for key in BULKY {
        event.as_object_mut()?.remove(*key);
    }
    deliver(&event, socket)
}

fn deliver(event: &serde_json::Value, socket: &str) -> Option<()> {
    // Serialised again, so it is certain to be a single line.
    let line = format!("{event}\n");

    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_write_timeout(Some(TIMEOUT)).ok()?;
    stream.write_all(line.as_bytes()).ok()
}

/// Report how much is used up, and draw the status line that was there before.
fn status_line(socket: &str, agent: &str, settings: &str) -> ExitCode {
    let mut payload = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut payload);

    // Started first, so that a cockpit that is slow does not hold it up.
    let before = serde_json::from_str::<serde_json::Value>(settings).ok();
    let command = before.as_ref().and_then(|s| s.get("command")?.as_str());
    let child = command.filter(|c| !c.trim().is_empty()).map(|command| {
        let mut child = Command::new("sh")
            .args(["-c", command])
            .stdin(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            // It need not read any of it.
            let _ = stdin.write_all(&payload);
        }
        std::io::Result::Ok(child)
    });

    let _ = send_limits(&payload, socket, agent);

    match child.map(|child| child?.wait()) {
        None => ExitCode::SUCCESS,
        Some(Ok(status)) => {
            let code = status.code().and_then(|code| u8::try_from(code).ok());
            code.map_or(ExitCode::FAILURE, ExitCode::from)
        }
        Some(Err(_)) => ExitCode::FAILURE,
    }
}

/// Only the limits leave here. The rest says who the user is, among much else.
fn send_limits(payload: &[u8], socket: &str, agent: &str) -> Option<()> {
    let said: serde_json::Value = serde_json::from_slice(payload).ok()?;
    let key = if agent == "agy" {
        "quota"
    } else {
        "rate_limits"
    };
    let limits = said.get(key).filter(|l| l.is_object())?;
    deliver(
        &serde_json::json!({ "limits_of": agent, "limits": limits }),
        socket,
    )
}
