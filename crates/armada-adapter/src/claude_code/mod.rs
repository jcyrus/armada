//! Claude Code adapter.
//!
//! Two independent sources of truth about a session, with different strengths:
//!
//! | | transcript (here) | hooks |
//! |---|---|---|
//! | history | complete, retroactive | only from installation onward |
//! | token usage | yes | no |
//! | what it is doing *now* | no | yes |
//!
//! Counts come from the transcript only. Counting from both would report every
//! tool call twice.

mod sessions;
mod subagents;
mod transcript;

pub use sessions::{
    ExternalSession, ReportedStatus, STATUS_FRESH, SessionKind, default_sessions_dir, discover,
    discover_in,
};
pub use subagents::subagents_in;
pub use transcript::{default_projects_dir, subagent_transcript_in, transcript_in};

use std::time::SystemTime;

use crate::transcript::TranscriptReader;
use crate::{Agent, Found, Subagent, short_duration, system};

/// Claude Code, which keeps a registry of its running sessions.
pub struct ClaudeCode;

impl Agent for ClaudeCode {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn discover(&mut self) -> Vec<Found> {
        discover(system::is_alive)
            .into_iter()
            .map(|session| Found {
                agent: self.name(),
                key: session.pid.to_string(),
                label: session.label(),
                needs_you: session.needs_you(),
                busy_since: match &session.status {
                    Some((ReportedStatus::Busy, age)) => SystemTime::now().checked_sub(*age),
                    _ => None,
                },
                // The status is a report, not a heartbeat, so it always carries
                // its age; discovery drops it entirely once stale.
                status: session
                    .status
                    .map(|(s, age)| format!("{} {}", s.label(), short_duration(age))),
                pid: Some(session.pid),
                cwd: Some(session.cwd),
                session: Some(session.session_id),
            })
            .collect()
    }

    fn transcript(&self, session: &str) -> TranscriptReader {
        transcript_in(session, default_projects_dir())
    }

    fn subagents(&mut self, session: &str) -> Vec<Subagent> {
        subagents_in(session, &default_projects_dir())
    }

    fn subagent_transcript(&self, session: &str, id: &str) -> TranscriptReader {
        subagent_transcript_in(session, id, default_projects_dir())
    }
}

/// Mint a session id to pass to `claude --session-id`.
///
/// Claude Code requires a valid UUID and writes the session transcript to a
/// file named after it, so choosing the id in advance is what makes the
/// vessel-to-transcript mapping deterministic instead of a guess about which
/// file appeared most recently.
///
/// This is a UUIDv4 shape built from system randomness; it does not warrant a
/// `uuid` dependency.
pub fn mint_session_id() -> String {
    let mut bytes = [0u8; 16];
    getrandom(&mut bytes);
    // Version 4, RFC 4122 variant.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    let h = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    format!(
        "{}-{}-{}-{}-{}",
        h(&bytes[0..4]),
        h(&bytes[4..6]),
        h(&bytes[6..8]),
        h(&bytes[8..10]),
        h(&bytes[10..16])
    )
}

fn getrandom(buf: &mut [u8]) {
    use std::io::Read;
    // /dev/urandom is always present on the unix platforms Armada targets, but
    // fall back rather than panic: a session id that is merely unique-enough is
    // far better than refusing to start a vessel.
    if let Ok(mut f) = std::fs::File::open("/dev/urandom")
        && f.read_exact(buf).is_ok()
    {
        return;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = u128::from(std::process::id());
    let seed = nanos ^ (pid << 64);
    for (i, b) in buf.iter_mut().enumerate() {
        *b = ((seed >> ((i % 16) * 8)) & 0xff) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn minted_session_ids_are_uuid_shaped() {
        let id = mint_session_id();
        assert_eq!(id.len(), 36, "{id}");
        let parts: Vec<_> = id.split('-').collect();
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            vec![8, 4, 4, 4, 12]
        );
        assert!(id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
        assert!(parts[2].starts_with('4'), "version nibble: {id}");
        assert!(
            matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'),
            "variant nibble: {id}"
        );
    }

    #[test]
    fn minted_session_ids_are_unique() {
        let ids: HashSet<_> = (0..1000).map(|_| mint_session_id()).collect();
        assert_eq!(ids.len(), 1000);
    }
}
