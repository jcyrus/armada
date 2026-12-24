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

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::time::Duration;

/// How long the cockpit may keep an agent waiting by not reading. Only reached
/// when it is frozen and the event is too large for the socket's buffer.
const TIMEOUT: Duration = Duration::from_millis(500);

/// What tools printed. Often megabytes, and the cockpit has no use for it.
const BULKY: &[&str] = &["tool_response", "result"];

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let socket = args.next();

    let mut payload = String::new();
    if std::io::stdin().read_to_string(&mut payload).is_ok()
        && let Some(socket) = socket
    {
        let _ = send(&payload, &socket);
    }

    // `agy` insists on a document. An empty one asks for nothing. Every other
    // agent takes silence to mean that.
    if args.next().as_deref() == Some("agy") {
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
    // Serialised again, so it is certain to be a single line.
    let line = format!("{event}\n");

    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_write_timeout(Some(TIMEOUT)).ok()?;
    stream.write_all(line.as_bytes()).ok()
}
