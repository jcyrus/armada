use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

/// How long a connection handler waits for the cockpit to answer before giving
/// up and letting the agent proceed.
///
/// Shorter than the hook binary's own timeout, so the cockpit is the side that
/// yields first and the hook always gets *some* answer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(180);

/// A hook event from a supervised session.
///
/// Events carry `session_id` rather than a vessel id: Armada spawns Claude Code
/// with `--session-id`, so the value it reports is the one we chose, and events
/// attribute themselves without any extra plumbing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookEvent {
    /// About to run a tool. The only event that can be blocked.
    PreToolUse {
        session_id: String,
        tool_name: String,
        summary: Option<String>,
    },
    /// Finished running a tool.
    PostToolUse {
        session_id: String,
        tool_name: String,
    },
    /// The agent finished its turn: it is waiting for you.
    Stop {
        session_id: String,
        last_message: Option<String>,
    },
    /// The agent wants attention — a permission request, or an idle prompt.
    Notification {
        session_id: String,
        message: Option<String>,
    },
    /// You submitted a prompt: the agent is no longer waiting on you.
    UserPrompt { session_id: String },
    /// Anything else Claude Code sends. Kept rather than dropped so an
    /// unrecognised event is visible instead of silently ignored.
    Other { session_id: String, name: String },
}

impl HookEvent {
    pub fn session_id(&self) -> &str {
        match self {
            Self::PreToolUse { session_id, .. }
            | Self::PostToolUse { session_id, .. }
            | Self::Stop { session_id, .. }
            | Self::Notification { session_id, .. }
            | Self::UserPrompt { session_id }
            | Self::Other { session_id, .. } => session_id,
        }
    }

    fn parse(value: &serde_json::Value) -> Option<Self> {
        let session_id = value.get("session_id")?.as_str()?.to_string();
        let name = value.get("hook_event_name")?.as_str()?.to_string();

        Some(match name.as_str() {
            "PreToolUse" => Self::PreToolUse {
                session_id,
                tool_name: string_field(value, "tool_name").unwrap_or_default(),
                summary: summarise_tool_input(value.get("tool_input")),
            },
            "PostToolUse" => Self::PostToolUse {
                session_id,
                tool_name: string_field(value, "tool_name").unwrap_or_default(),
            },
            "Stop" => Self::Stop {
                session_id,
                last_message: string_field(value, "last_assistant_message"),
            },
            "Notification" => Self::Notification {
                session_id,
                message: string_field(value, "message"),
            },
            "UserPromptSubmit" => Self::UserPrompt { session_id },
            _ => Self::Other { session_id, name },
        })
    }
}

fn string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    let s = value.get(key)?.as_str()?.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// A one-line description of what a tool is about to do.
///
/// The interesting field differs per tool, and the point is a line a human can
/// judge at a glance — `git push --force`, not a JSON blob.
fn summarise_tool_input(input: Option<&serde_json::Value>) -> Option<String> {
    let input = input?;
    for key in ["command", "file_path", "path", "pattern", "url", "skill"] {
        if let Some(v) = input.get(key).and_then(|v| v.as_str()) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// A hook event awaiting an answer.
///
/// Every request **must** be answered, or the hook waits out its timeout and the
/// agent stalls for that long. Dropping one answers it with "allow", so a
/// forgotten branch fails open rather than freezing an agent.
pub struct HookRequest {
    pub event: HookEvent,
    reply: Option<Sender<String>>,
}

impl HookRequest {
    /// A request wired to a channel the test owns, so gate behaviour can be
    /// asserted on the answer the agent would actually receive.
    ///
    /// The gate path had no such test until 2026-09-14, and the consequence was
    /// not theoretical: expiry denied every one of the first 23 real gates.
    #[cfg(test)]
    pub fn for_test(event: HookEvent) -> (Self, std::sync::mpsc::Receiver<String>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            Self {
                event,
                reply: Some(tx),
            },
            rx,
        )
    }

    /// Let the agent proceed with nothing to say.
    pub fn allow(mut self) {
        if let Some(tx) = self.reply.take() {
            let _ = tx.send(String::new());
        }
    }

    /// Answer with a hook response document, which Claude Code reads as JSON on
    /// the hook's stdout.
    ///
    /// The other half of the request/response protocol, unused until gates land
    /// — deliberately built now so gates need no protocol change: a denial is
    /// just a different answer on a connection that is already open.
    #[allow(dead_code, reason = "the gate path; see the doc comment")]
    pub fn respond(mut self, json: String) {
        if let Some(tx) = self.reply.take() {
            let _ = tx.send(json);
        }
    }
}

impl Drop for HookRequest {
    fn drop(&mut self) {
        if let Some(tx) = self.reply.take() {
            let _ = tx.send(String::new());
        }
    }
}

/// Listens for hook events from supervised sessions.
///
/// The socket lives at `/tmp/armada-<uid>/<pid>.sock`. Short by necessity:
/// macOS caps a Unix socket path at 104 bytes, and the per-user temp directory
/// alone can be most of that.
pub struct HookServer {
    path: PathBuf,
    /// False when another cockpit already owned the well-known socket, so a
    /// globally installed hook is reporting to that one and not to us.
    well_known: bool,
    rx: Receiver<HookRequest>,
}

impl HookServer {
    pub fn bind() -> std::io::Result<Self> {
        let dir = socket_dir()?;
        std::fs::create_dir_all(&dir)?;
        // Only this user may reach the socket: anyone who can connect can
        // answer a gate.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;

        let path = choose_socket_path(&dir);
        let well_known = path == well_known_socket(&dir);
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;

        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("armada:hooks".into())
            .spawn(move || accept_loop(listener, tx))?;

        Ok(Self {
            path,
            well_known,
            rx,
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.path
    }

    /// Whether a globally installed hook will reach this cockpit.
    ///
    /// `armada hooks install` writes one well-known path into the user's
    /// settings, so exactly one cockpit can receive those events. A second one
    /// still sees sessions it spawns itself — which is why this is a warning
    /// on the header rather than a refusal to start — but it is blind to every
    /// other session on the machine, and saying nothing about that cost two
    /// days of mysteriously failing `git push`es to diagnose.
    pub fn owns_well_known(&self) -> bool {
        self.well_known
    }

    /// Every request received since the last call. Never blocks.
    pub fn drain(&self) -> Vec<HookRequest> {
        let mut out = Vec::new();
        while let Ok(request) = self.rx.try_recv() {
            out.push(request);
        }
        out
    }
}

impl Drop for HookServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The socket a globally installed hook expects to find.
///
/// A hook installed into the user's settings runs for **every** Claude session,
/// including ones Armada never started, so it cannot be told a per-cockpit
/// path at spawn time the way an injected hook can. A well-known name is what
/// makes a global install possible at all.
pub fn well_known_socket(dir: &Path) -> PathBuf {
    dir.join("cockpit.sock")
}

/// Prefer the well-known path; fall back to a per-process one if another
/// cockpit already holds it.
///
/// A socket file left behind by a crashed cockpit is indistinguishable from a
/// live one by existence alone, so liveness is decided by trying to connect:
/// refused means stale, and stale files are removed rather than worked around.
fn choose_socket_path(dir: &Path) -> PathBuf {
    let preferred = well_known_socket(dir);
    if !preferred.exists() {
        return preferred;
    }
    match UnixStream::connect(&preferred) {
        // Somebody is listening: another cockpit owns the well-known name.
        Ok(_) => dir.join(format!("{}.sock", std::process::id())),
        Err(_) => {
            let _ = std::fs::remove_file(&preferred);
            preferred
        }
    }
}

pub fn socket_dir() -> std::io::Result<PathBuf> {
    // The uid comes from the home directory's owner rather than a libc call, so
    // this stays in safe std.
    let uid = std::env::var_os("HOME")
        .and_then(|home| std::fs::metadata(home).ok())
        .map(|m| m.uid())
        .unwrap_or(0);
    Ok(PathBuf::from(format!("/tmp/armada-{uid}")))
}

fn accept_loop(listener: UnixListener, tx: Sender<HookRequest>) {
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let tx = tx.clone();
        // A connection per thread, because a gate holds its connection open
        // until a human answers. Handling them inline would mean one pending
        // gate blocked every other agent's events.
        if std::thread::Builder::new()
            .name("armada:hook-conn".into())
            .spawn(move || handle(stream, tx))
            .is_err()
        {
            // Out of threads: let the agent through rather than stall it.
            continue;
        }
    }
}

fn handle(stream: UnixStream, tx: Sender<HookRequest>) {
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
        return;
    }

    let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
        return;
    };
    let Some(event) = HookEvent::parse(&value) else {
        return;
    };

    let (reply_tx, reply_rx) = mpsc::channel();
    if tx
        .send(HookRequest {
            event,
            reply: Some(reply_tx),
        })
        .is_err()
    {
        return; // cockpit is gone; closing the socket lets the agent proceed
    }

    // Whatever happens, the connection closes and the hook stops waiting.
    let answer = reply_rx.recv_timeout(REPLY_TIMEOUT).unwrap_or_default();
    let mut stream = stream;
    let _ = stream.write_all(answer.as_bytes());
    let _ = stream.flush();
}

/// The hook configuration Armada injects into a supervised session.
///
/// Passed to `claude --settings '<json>'`, which **merges** with the user's own
/// settings rather than replacing them — verified, because clobbering someone's
/// existing hooks would be a silent and nasty surprise.
///
/// | event | what it buys |
/// |---|---|
/// | `PreToolUse` | what the agent is running *right now*; the only blockable event |
/// | `PostToolUse` | the tool finished |
/// | `Stop` | the agent is **waiting for you**, with what it last said |
/// | `Notification` | the agent is asking for something |
/// | `UserPromptSubmit` | you replied, so it is no longer waiting |
pub fn settings_json(hook_binary: &Path, socket: &Path) -> String {
    let command = format!("{} {}", shell_quote(hook_binary), shell_quote(socket));
    let entry = |matcher: Option<&str>| match matcher {
        Some(m) => serde_json::json!({
            "matcher": m,
            "hooks": [{"type": "command", "command": command}]
        }),
        None => serde_json::json!({
            "hooks": [{"type": "command", "command": command}]
        }),
    };

    serde_json::json!({
        "hooks": {
            "PreToolUse": [entry(Some("*"))],
            "PostToolUse": [entry(Some("*"))],
            "Stop": [entry(None)],
            "Notification": [entry(None)],
            "UserPromptSubmit": [entry(None)],
        }
    })
    .to_string()
}

/// Single-quote a path for the shell Claude Code runs hook commands through.
fn shell_quote(path: &Path) -> String {
    let s = path.to_string_lossy();
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(v: serde_json::Value) -> Option<HookEvent> {
        HookEvent::parse(&v)
    }

    #[test]
    fn pre_tool_use_carries_a_readable_summary() {
        let event = parse(json!({
            "session_id": "abc",
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "git push --force", "description": "push"}
        }))
        .expect("parsed");
        assert_eq!(
            event,
            HookEvent::PreToolUse {
                session_id: "abc".into(),
                tool_name: "Bash".into(),
                summary: Some("git push --force".into()),
            }
        );
    }

    #[test]
    fn a_stop_event_carries_what_the_agent_last_said() {
        // This is what makes "waiting for you" actionable rather than just true.
        let event = parse(json!({
            "session_id": "abc",
            "hook_event_name": "Stop",
            "last_assistant_message": "  I've finished the migration.  "
        }))
        .expect("parsed");
        assert_eq!(
            event,
            HookEvent::Stop {
                session_id: "abc".into(),
                last_message: Some("I've finished the migration.".into()),
            }
        );
    }

    #[test]
    fn missing_optional_fields_are_none_not_empty() {
        let event = parse(json!({"session_id": "abc", "hook_event_name": "Stop"})).unwrap();
        assert_eq!(
            event,
            HookEvent::Stop {
                session_id: "abc".into(),
                last_message: None
            }
        );
    }

    #[test]
    fn blank_fields_are_treated_as_missing() {
        let event = parse(json!({
            "session_id": "abc", "hook_event_name": "Stop", "last_assistant_message": "   "
        }))
        .unwrap();
        assert!(matches!(
            event,
            HookEvent::Stop {
                last_message: None,
                ..
            }
        ));
    }

    #[test]
    fn unknown_events_are_kept_rather_than_dropped() {
        let event = parse(json!({"session_id": "abc", "hook_event_name": "SessionEnd"})).unwrap();
        assert_eq!(
            event,
            HookEvent::Other {
                session_id: "abc".into(),
                name: "SessionEnd".into()
            }
        );
    }

    #[test]
    fn events_without_a_session_are_rejected() {
        // Nothing can be attributed to a vessel without one.
        assert!(parse(json!({"hook_event_name": "Stop"})).is_none());
        assert!(parse(json!({"session_id": "abc"})).is_none());
    }

    #[test]
    fn tool_summaries_fall_back_across_field_names() {
        for (input, expected) in [
            (json!({"command": "ls"}), Some("ls".to_string())),
            (json!({"file_path": "/tmp/x"}), Some("/tmp/x".to_string())),
            (json!({"skill": "dataviz"}), Some("dataviz".to_string())),
            (json!({"unknown": "x"}), None),
            (json!({}), None),
        ] {
            assert_eq!(summarise_tool_input(Some(&input)), expected, "{input}");
        }
    }

    #[test]
    fn a_dropped_request_answers_allow() {
        // A forgotten branch must not leave an agent waiting out the timeout.
        let (tx, rx) = mpsc::channel();
        let request = HookRequest {
            event: HookEvent::Other {
                session_id: "abc".into(),
                name: "X".into(),
            },
            reply: Some(tx),
        };
        drop(request);
        assert_eq!(rx.recv().expect("an answer"), "");
    }
}
