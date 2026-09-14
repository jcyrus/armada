//! The hook shim Armada installs into supervised Claude Code sessions.
//!
//! Claude Code runs this once per hook event, passing a JSON payload on stdin.
//! It forwards that payload to the cockpit over a Unix socket and relays the
//! cockpit's answer back on stdout.
//!
//! # Two properties this binary must have
//!
//! **It must start fast.** It is spawned on every tool call, so its cold start
//! is a tax on every action the agent takes. Hence no async runtime, no
//! argument parser, and no dependency beyond JSON.
//!
//! **It must fail open.** If the cockpit is gone, wedged, or slow, this exits 0
//! and the agent proceeds. A supervisor that stops working must not take the
//! agents down with it — an unsupervised agent is a far better outcome than a
//! frozen one.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::time::Duration;

/// Fallback for where the cockpit is listening, if no socket was given as an
/// argument.
const SOCKET_ENV: &str = "ARMADA_SOCK";

/// How long to wait for the cockpit. Generous enough for a human to be reading
/// the cockpit's reply, short enough that a wedged one does not strand the
/// agent.
///
/// Was 240 s, sized for a human answering a gate. Nothing waits on a human now,
/// so this only needs to cover a local socket round trip — measured at 30-50 ms.
/// Must stay below the hook `timeout` in settings, or Claude Code kills the hook
/// rather than letting it fail open on its own terms.
const TIMEOUT: Duration = Duration::from_secs(5);

fn main() -> ExitCode {
    let mut payload = String::new();
    if std::io::stdin().read_to_string(&mut payload).is_err() {
        return ExitCode::SUCCESS;
    }

    match relay(&payload) {
        Some(reply) if !reply.trim().is_empty() => {
            // The cockpit's answer is a hook response document; Claude Code
            // reads it from stdout.
            print!("{reply}");
            let _ = std::io::stdout().flush();
            ExitCode::SUCCESS
        }
        // No cockpit, no answer, or nothing to say: allow.
        _ => ExitCode::SUCCESS,
    }
}

/// Send the payload to the cockpit and read its reply.
///
/// Every failure path returns `None`, which the caller treats as "allow". There
/// is deliberately no error reporting: anything written to stdout would be
/// parsed as a hook response, and anything on stderr would surface inside the
/// agent's own transcript as noise the user cannot act on.
fn relay(payload: &str) -> Option<String> {
    // The socket path is baked into the hook command at spawn, which is more
    // robust than the environment: a hook runs several processes deep and
    // anything along the way could strip it. The env var remains as a fallback.
    let socket = std::env::args()
        .nth(1)
        .or_else(|| std::env::var(SOCKET_ENV).ok())?;

    let stream = UnixStream::connect(&socket).ok()?;
    stream.set_read_timeout(Some(TIMEOUT)).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .ok()?;

    let mut stream = stream;
    // One line per message: the payload as a single line, terminated. Claude
    // Code's JSON contains no raw newlines, but re-serialising guarantees it.
    let compact = compact_json(payload)?;
    stream.write_all(compact.as_bytes()).ok()?;
    stream.write_all(b"\n").ok()?;
    stream.flush().ok()?;

    let mut reply = String::new();
    stream.read_to_string(&mut reply).ok()?;
    Some(reply)
}

/// Re-serialise to one line, and verify it is JSON at all.
fn compact_json(raw: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    serde_json::to_string(&value).ok()
}
