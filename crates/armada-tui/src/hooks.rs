use std::io::{BufRead, BufReader};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use armada_adapter::activity::{Limit, tool_target};

/// How long a connected hook may take to say something.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Anything an agent reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    Hook(HookEvent),
    /// How much of its subscription is used up, from its status line.
    Limits {
        agent: String,
        limits: Vec<Limit>,
    },
}

impl Report {
    fn parse(value: &serde_json::Value) -> Option<Self> {
        let Some(agent) = string_field(value, "limits_of") else {
            return HookEvent::parse(value).map(Self::Hook);
        };
        let limits = armada_adapter::limits::read(&agent, value.get("limits")?);
        (!limits.is_empty()).then_some(Self::Limits { agent, limits })
    }
}

/// A hook event from a supervised session.
///
/// Events carry the agent's own id for the session, which is what discovery
/// knows it by too, so they attribute themselves without any extra plumbing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookEvent {
    /// About to run a tool.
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
    /// The agent is asking for permission to run a tool, right now.
    Permission {
        session_id: String,
        tool_name: String,
        summary: Option<String>,
    },
    /// The agent wants attention, for whatever reason it gives. Claude Code
    /// sends this some seconds after a permission request goes unanswered, and
    /// a while after finishing.
    Notification {
        session_id: String,
        message: Option<String>,
    },
    /// The agent has the floor again: it is no longer waiting on you.
    UserPrompt { session_id: String },
    /// Anything else an agent sends. Kept rather than dropped so an
    /// unrecognised event is visible instead of silently ignored.
    Other { session_id: String, name: String },
}

impl HookEvent {
    pub fn session_id(&self) -> &str {
        match self {
            Self::PreToolUse { session_id, .. }
            | Self::PostToolUse { session_id, .. }
            | Self::Permission { session_id, .. }
            | Self::Stop { session_id, .. }
            | Self::Notification { session_id, .. }
            | Self::UserPrompt { session_id }
            | Self::Other { session_id, .. } => session_id,
        }
    }

    fn parse(value: &serde_json::Value) -> Option<Self> {
        // `agy` has names of its own for everything.
        if value.get("conversationId").is_some() {
            return Self::parse_agy(value);
        }
        let session_id = value.get("session_id")?.as_str()?.to_string();
        let name = value.get("hook_event_name")?.as_str()?.to_string();

        Some(match name.as_str() {
            "PreToolUse" => Self::PreToolUse {
                session_id,
                tool_name: string_field(value, "tool_name").unwrap_or_default(),
                summary: value.get("tool_input").and_then(tool_target),
            },
            "PostToolUse" => Self::PostToolUse {
                session_id,
                tool_name: string_field(value, "tool_name").unwrap_or_default(),
            },
            "PermissionRequest" => Self::Permission {
                session_id,
                tool_name: string_field(value, "tool_name").unwrap_or_default(),
                summary: value.get("tool_input").and_then(tool_target),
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

    fn parse_agy(value: &serde_json::Value) -> Option<Self> {
        let session_id = string_field(value, "conversationId")?;
        // A subagent has a conversation of its own, and its finishing says
        // nothing about the one it is working for.
        if string_field(value, "rootConversationId").is_some_and(|root| root != session_id) {
            return None;
        }
        let name = string_field(value, "hookEventName")?;
        Some(match name.as_str() {
            "PostToolUse" => Self::PostToolUse {
                session_id,
                tool_name: value
                    .get("toolCall")
                    .and_then(|call| string_field(call, "name"))
                    .unwrap_or_default(),
            },
            // Before every call to the model, so also after each tool.
            "PreInvocation" => Self::UserPrompt { session_id },
            // Something it left running in the background will wake it again.
            "Stop" if value.get("fullyIdle").and_then(|v| v.as_bool()) == Some(false) => {
                Self::Other { session_id, name }
            }
            "Stop" => Self::Stop {
                session_id,
                last_message: string_field(value, "error"),
            },
            _ => Self::Other { session_id, name },
        })
    }
}

fn string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    let s = value.get(key)?.as_str()?.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// Listens for hook events from every agent session on the machine.
///
/// **It never answers.** An agent waits only until its connection closes, and
/// the connection closes as soon as the event has been read — before the
/// cockpit has seen it. So a busy or wedged cockpit cannot delay an agent, and
/// there is no code path that could deny a tool call. Approval belongs to the
/// agent's own prompt (ADR 005).
///
/// # One socket, newest cockpit wins
///
/// Hooks are installed with one well-known path, so exactly one cockpit can
/// receive them. That has to be the one somebody just opened: a window
/// forgotten on another tty once held the path for three days while the cockpit
/// in use was blind. Binding therefore *replaces* the path. The cockpit that
/// lost it notices through [`owns_well_known`](Self::owns_well_known).
///
/// The directory is short by necessity: macOS caps a Unix socket path at 104
/// bytes, and the per-user temp directory alone can be most of that.
pub struct HookServer {
    path: PathBuf,
    /// Device and inode of the socket we bound, which survive the rename and so
    /// tell our socket from a successor's at the same path.
    identity: (u64, u64),
}

impl HookServer {
    /// Listen on the well-known path in `dir`, calling `deliver` per report from
    /// a connection thread.
    pub fn bind(
        dir: &Path,
        deliver: impl Fn(Report) + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        // Events carry commands and messages, so only this user may connect or
        // replace the socket.
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;

        // Bind aside and rename into place: the path never disappears, so an
        // agent reporting mid-takeover reaches one cockpit or the other.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let staging = dir.join(format!("{}-{n}.new", std::process::id()));
        let _ = std::fs::remove_file(&staging);
        let listener = UnixListener::bind(&staging)?;
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o600))?;
        let identity = identity(&staging)
            .ok_or_else(|| std::io::Error::other("the hook socket vanished while binding"))?;

        let path = well_known_socket(dir);
        if let Err(e) = std::fs::rename(&staging, &path) {
            let _ = std::fs::remove_file(&staging);
            return Err(e);
        }

        let deliver = Arc::new(deliver);
        std::thread::Builder::new()
            .name("armada:hooks".into())
            .spawn(move || accept_loop(listener, deliver))?;

        Ok(Self { path, identity })
    }

    pub fn socket_path(&self) -> &Path {
        &self.path
    }

    /// Whether hooks still reach this cockpit, rather than a newer one.
    pub fn owns_well_known(&self) -> bool {
        identity(&self.path) == Some(self.identity)
    }

    /// Whether the path is free, i.e. the cockpit that took it has exited.
    pub fn is_vacant(&self) -> bool {
        identity(&self.path).is_none()
    }
}

impl Drop for HookServer {
    fn drop(&mut self) {
        // Only ever our own: removing a successor's socket would blind it.
        if self.owns_well_known() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn identity(path: &Path) -> Option<(u64, u64)> {
    std::fs::symlink_metadata(path)
        .ok()
        .map(|m| (m.dev(), m.ino()))
}

/// The socket a globally installed hook expects to find.
pub fn well_known_socket(dir: &Path) -> PathBuf {
    dir.join("cockpit.sock")
}

/// Overrides where the socket lives, so tests never touch a real cockpit's.
pub const SOCKET_DIR_ENV: &str = "ARMADA_SOCKET_DIR";

pub fn socket_dir() -> std::io::Result<PathBuf> {
    if let Some(dir) = std::env::var_os(SOCKET_DIR_ENV).filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    // The uid comes from the home directory's owner rather than a libc call, so
    // this stays in safe std.
    let uid = std::env::var_os("HOME")
        .and_then(|home| std::fs::metadata(home).ok())
        .map(|m| m.uid())
        .unwrap_or(0);
    Ok(PathBuf::from(format!("/tmp/armada-{uid}")))
}

type Deliver = dyn Fn(Report) + Send + Sync;

fn accept_loop(listener: UnixListener, deliver: Arc<Deliver>) {
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let deliver = Arc::clone(&deliver);
        // A thread each, so one agent writing slowly cannot hold up the rest.
        // If none can be started the stream drops, which lets the agent go on.
        let _ = std::thread::Builder::new()
            .name("armada:hook-conn".into())
            .spawn(move || {
                if let Some(event) = read_event(&stream) {
                    deliver(event);
                }
            });
    }
}

fn read_event(stream: &UnixStream) -> Option<Report> {
    // A peer that connects and says nothing must not hold a thread for ever.
    // Refused by macOS if it has already hung up, as the shim does once it has
    // spoken. Then there is no waiting to limit, and still an event to read.
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    Report::parse(&serde_json::from_str(line.trim()).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(v: serde_json::Value) -> Option<HookEvent> {
        HookEvent::parse(&v)
    }

    #[test]
    fn limits_are_told_apart_from_events() {
        let said = json!({"limits_of": "claude", "limits": {"five_hour": {"used_percentage": 16}}});
        let Some(Report::Limits { agent, limits }) = Report::parse(&said) else {
            panic!("not limits");
        };
        assert_eq!((&*agent, limits[0].used_percent), ("claude", 16));
        assert!(parse(said).is_none(), "an older cockpit ignores them");
        assert!(Report::parse(&json!({"limits_of": "claude", "limits": {}})).is_none());
        let event = json!({"session_id": "a", "hook_event_name": "Stop"});
        assert!(matches!(Report::parse(&event), Some(Report::Hook(_))));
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
    fn a_permission_request_says_what_for() {
        // The same from Claude Code and Codex.
        let event = parse(json!({
            "session_id": "abc",
            "hook_event_name": "PermissionRequest",
            "tool_name": "Bash",
            "tool_input": {"command": "touch x"}
        }));
        assert_eq!(
            event,
            Some(HookEvent::Permission {
                session_id: "abc".into(),
                tool_name: "Bash".into(),
                summary: Some("touch x".into()),
            })
        );
    }

    #[test]
    fn agy_events_are_understood() {
        let event = |name: &str, extra: serde_json::Value| {
            let mut v = json!({
                "conversationId": "c", "rootConversationId": "c", "hookEventName": name
            });
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            parse(v)
        };
        let session_id = "c".to_string();
        assert_eq!(
            event("PostToolUse", json!({"toolCall": {"name": "run_command"}})),
            Some(HookEvent::PostToolUse {
                session_id: session_id.clone(),
                tool_name: "run_command".into()
            })
        );
        assert_eq!(
            event("PreInvocation", json!({})),
            Some(HookEvent::UserPrompt {
                session_id: session_id.clone()
            })
        );
        assert_eq!(
            event("Stop", json!({"fullyIdle": true, "error": ""})),
            Some(HookEvent::Stop {
                session_id,
                last_message: None
            })
        );
        assert!(matches!(
            event("Stop", json!({"fullyIdle": false})),
            Some(HookEvent::Other { .. })
        ));
        assert_eq!(
            event("Stop", json!({"rootConversationId": "parent"})),
            None,
            "a subagent finishing is not the session finishing"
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
            assert_eq!(tool_target(&input), expected, "{input}");
        }
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(tag: &str) -> Self {
            // Not `temp_dir`: on macOS that alone can exceed a socket path.
            Self(PathBuf::from(format!(
                "/tmp/armada-test-{tag}-{}",
                std::process::id()
            )))
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// What the shim does: send one line, then wait for the close.
    fn report(dir: &Path, session: &str) {
        use std::io::{Read, Write};
        let mut stream = UnixStream::connect(well_known_socket(dir)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        writeln!(
            stream,
            r#"{{"session_id":"{session}","hook_event_name":"Stop"}}"#
        )
        .unwrap();
        let mut reply = String::new();
        stream
            .read_to_string(&mut reply)
            .expect("closed, not timed out");
        assert_eq!(reply, "", "the cockpit must never answer a hook");
    }

    #[test]
    fn an_agent_is_released_even_if_the_cockpit_never_looks() {
        let dir = Dir::new("frozen");
        let (tx, rx) = std::sync::mpsc::channel();
        let _server = HookServer::bind(&dir.0, move |e| drop(tx.send(e))).unwrap();

        // Nothing reads `rx` until every report has already returned.
        for i in 0..5 {
            report(&dir.0, &format!("s{i}"));
        }
        assert_eq!(rx.try_iter().count(), 5);
    }

    #[test]
    fn an_event_counts_even_if_its_sender_is_already_gone() {
        use std::io::Write;
        let dir = Dir::new("gone");
        let (tx, rx) = std::sync::mpsc::channel();
        let _server = HookServer::bind(&dir.0, move |e| drop(tx.send(e))).unwrap();
        for _ in 0..50 {
            let mut stream = UnixStream::connect(well_known_socket(&dir.0)).unwrap();
            stream
                .write_all(b"{\"session_id\":\"a\",\"hook_event_name\":\"Stop\"}\n")
                .unwrap();
            drop(stream);
            rx.recv_timeout(Duration::from_secs(5)).expect("delivered");
        }
    }

    #[test]
    fn the_newest_cockpit_receives_the_hooks() {
        let dir = Dir::new("takeover");
        let (old_tx, old_rx) = std::sync::mpsc::channel();
        let (new_tx, new_rx) = std::sync::mpsc::channel();

        let old = HookServer::bind(&dir.0, move |e| drop(old_tx.send(e))).unwrap();
        assert!(old.owns_well_known());
        let new = HookServer::bind(&dir.0, move |e| drop(new_tx.send(e))).unwrap();
        assert!(!old.owns_well_known(), "the older one must notice");
        assert!(new.owns_well_known());

        report(&dir.0, "a");
        assert_eq!(new_rx.try_iter().count(), 1);
        assert_eq!(old_rx.try_iter().count(), 0);

        // The older one closing must not take the newer one's socket with it.
        drop(old);
        assert!(new.owns_well_known());
        report(&dir.0, "b");
        assert_eq!(new_rx.try_iter().count(), 1);
    }

    #[test]
    fn an_older_cockpit_can_tell_when_the_path_is_free_again() {
        let dir = Dir::new("vacant");
        let old = HookServer::bind(&dir.0, |_| {}).unwrap();
        let new = HookServer::bind(&dir.0, |_| {}).unwrap();
        assert!(!old.is_vacant());
        drop(new);
        assert!(old.is_vacant());
    }
}
