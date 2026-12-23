use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// An `agy` conversation running right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgySession {
    pub conversation_id: String,
    /// The project it is working in, from the history file.
    pub workspace: Option<PathBuf>,
    /// The last thing asked of it — the closest thing `agy` offers to "what is
    /// this one doing".
    pub last_prompt: Option<String>,
    pub last_activity_ms: Option<u64>,
}

impl AgySession {
    /// A short label: the workspace's directory name, else the conversation id.
    pub fn label(&self) -> String {
        self.workspace
            .as_ref()
            .and_then(|w| w.file_name())
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| self.conversation_id.chars().take(8).collect())
    }

    /// How long since anything was asked of it.
    pub fn idle_for(&self) -> Option<Duration> {
        let last = self.last_activity_ms?;
        let now = now_ms();
        (now > last).then(|| Duration::from_millis(now - last))
    }
}

pub fn default_presence_dir() -> PathBuf {
    agy_root().join("presence")
}

pub fn default_history_path() -> PathBuf {
    agy_root().join("history.jsonl")
}

fn agy_root() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(".gemini").join("antigravity-cli"),
        None => PathBuf::from(".gemini/antigravity-cli"),
    }
}

/// Finds running `agy` conversations, re-reading the history only when it has
/// changed. That file grows forever and discovery runs every few seconds.
#[derive(Debug, Default)]
pub struct Discoverer {
    index: HashMap<String, Meta>,
    /// Size and modification time of the history `index` was built from.
    read: Option<(u64, SystemTime)>,
}

impl Discoverer {
    /// Every `agy` conversation currently running on this machine.
    pub fn discover(&mut self) -> Vec<AgySession> {
        self.discover_in(&default_presence_dir(), &default_history_path())
    }

    pub fn discover_in(&mut self, presence_dir: &Path, history: &Path) -> Vec<AgySession> {
        let live = live_conversations(presence_dir);
        if live.is_empty() {
            return Vec::new();
        }
        let stamp = std::fs::metadata(history)
            .and_then(|m| Ok((m.len(), m.modified()?)))
            .ok();
        if stamp.is_none() || stamp != self.read {
            self.index = history_index(history);
            self.read = stamp;
        }
        sessions(live, &self.index)
    }
}

fn sessions(live: Vec<String>, meta: &HashMap<String, Meta>) -> Vec<AgySession> {
    let mut out: Vec<AgySession> = live
        .into_iter()
        .map(|id| {
            let (workspace, last_prompt, last_activity_ms) =
                meta.get(&id).cloned().unwrap_or_default();
            AgySession {
                conversation_id: id,
                workspace,
                last_prompt,
                last_activity_ms,
            }
        })
        .collect();

    // Ordered by conversation id, which never changes for the life of a
    // session. Sorting by last activity would be more useful to read once and
    // wrong to live with: the key moves every time somebody types, so rows
    // would swap places under the cursor of whoever is looking at them.
    out.sort_by(|a, b| a.conversation_id.cmp(&b.conversation_id));
    out
}

/// Conversations whose presence lock is held.
///
/// `agy` marks a conversation live by holding a lock on
/// `presence/<id>.lock`, so a lock we cannot take is a session that is running.
/// Verified against `lsof`: of 58 lock files, exactly the 2 held ones matched
/// the two live `agy` processes.
///
/// Note the small cost of asking: testing a lock that *nobody* holds acquires
/// it for the microseconds before the file is closed. If `agy` tried to open
/// that same conversation in that window it could fail to take its own lock.
/// The window is tiny and only touches conversations that are not running, but
/// it is not nothing, which is why this is written down rather than assumed
/// harmless.
fn live_conversations(dir: &Path) -> Vec<String> {
    use rustix::fs::{FlockOperation, flock};

    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("lock") {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_string();
            let file = std::fs::File::open(&path).ok()?;

            match flock(&file, FlockOperation::NonBlockingLockShared) {
                // We took it, so nobody was holding it: not a live session.
                // Release immediately rather than waiting for the drop.
                Ok(()) => {
                    let _ = flock(&file, FlockOperation::Unlock);
                    None
                }
                // Refused: somebody holds it.
                Err(_) => Some(id),
            }
        })
        .collect()
}

type Meta = (Option<PathBuf>, Option<String>, Option<u64>);

/// The most recent workspace, prompt and timestamp per conversation.
///
/// `history.jsonl` is append-only and one line per user action, so the last
/// entry for a conversation is its current state.
fn history_index(path: &Path) -> HashMap<String, Meta> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };

    let mut index: HashMap<String, Meta> = HashMap::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(id) = v.get("conversationId").and_then(|x| x.as_str()) else {
            continue;
        };

        let workspace = v
            .get("workspace")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let display = v
            .get("display")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // Timestamps are strings of milliseconds in this file.
        let ts = v.get("timestamp").and_then(|x| match x {
            serde_json::Value::String(s) => s.parse::<u64>().ok(),
            serde_json::Value::Number(n) => n.as_u64(),
            _ => None,
        });

        let entry = index.entry(id.to_string()).or_default();
        if workspace.is_some() {
            entry.0 = workspace;
        }
        if display.is_some() {
            entry.1 = display;
        }
        if ts.is_some() {
            entry.2 = ts;
        }
    }
    index
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    struct Fixture {
        root: PathBuf,
        presence: PathBuf,
        history: PathBuf,
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!("armada-agy-{tag}-{nanos}"));
            let presence = root.join("presence");
            fs::create_dir_all(&presence).unwrap();
            Self {
                history: root.join("history.jsonl"),
                presence,
                root,
            }
        }

        fn lock_file(&self, id: &str) -> PathBuf {
            let p = self.presence.join(format!("{id}.lock"));
            fs::write(&p, b"").unwrap();
            p
        }

        /// Hold a lock the way a running `agy` would.
        fn hold(&self, id: &str) -> fs::File {
            let f = fs::File::open(self.lock_file(id)).unwrap();
            rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();
            f
        }

        fn history(&self, lines: &[&str]) {
            let mut f = fs::File::create(&self.history).unwrap();
            for l in lines {
                writeln!(f, "{l}").unwrap();
            }
        }

        fn discover(&self) -> Vec<AgySession> {
            Discoverer::default().discover_in(&self.presence, &self.history)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn only_conversations_whose_lock_is_held_are_live() {
        // 58 lock files for 2 running sessions was the observed ratio, so
        // filtering on the lock is the whole mechanism.
        let fx = Fixture::new("live");
        fx.lock_file("dead-one");
        fx.lock_file("dead-two");
        let _held = fx.hold("running");

        let found = fx.discover();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].conversation_id, "running");
    }

    #[test]
    fn nothing_running_means_nothing_reported() {
        let fx = Fixture::new("none");
        fx.lock_file("a");
        fx.lock_file("b");
        assert!(fx.discover().is_empty());
    }

    #[test]
    fn workspace_and_prompt_come_from_the_history_file() {
        let fx = Fixture::new("meta");
        let _held = fx.hold("conv-1");
        fx.history(&[
            r#"{"conversationId":"conv-1","workspace":"/Users/x/Projects/demo","display":"first","timestamp":"1000"}"#,
            r#"{"conversationId":"other","workspace":"/elsewhere","display":"nope","timestamp":"2000"}"#,
            r#"{"conversationId":"conv-1","workspace":"/Users/x/Projects/demo","display":"most recent ask","timestamp":"3000"}"#,
        ]);

        let found = fx.discover();
        assert_eq!(found.len(), 1);
        let s = &found[0];
        assert_eq!(
            s.workspace.as_deref(),
            Some(Path::new("/Users/x/Projects/demo"))
        );
        // The last line for a conversation is its current state.
        assert_eq!(s.last_prompt.as_deref(), Some("most recent ask"));
        assert_eq!(s.last_activity_ms, Some(3000));
        assert_eq!(s.label(), "demo");
    }

    #[test]
    fn a_live_session_with_no_history_is_still_reported() {
        // Better to show a conversation we cannot name than to hide a running
        // agent because its history line is missing.
        let fx = Fixture::new("nohist");
        let _held = fx.hold("abcdef0123456789");
        let found = fx.discover();
        assert_eq!(found.len(), 1);
        assert!(found[0].workspace.is_none());
        assert_eq!(found[0].label(), "abcdef01");
    }

    #[test]
    fn malformed_history_lines_are_skipped() {
        let fx = Fixture::new("junk");
        let _held = fx.hold("conv-1");
        fx.history(&[
            "not json",
            r#"{"no":"conversation id"}"#,
            r#"{"conversationId":"conv-1","workspace":"/w","display":"ok","timestamp":"5"}"#,
        ]);
        assert_eq!(fx.discover()[0].last_prompt.as_deref(), Some("ok"));
    }

    #[test]
    fn a_missing_presence_directory_is_not_an_error() {
        assert!(
            Discoverer::default()
                .discover_in(Path::new("/nonexistent-agy"), Path::new("/nonexistent"))
                .is_empty()
        );
    }

    #[test]
    fn ordering_does_not_change_when_a_session_is_used() {
        // Ordering on last activity would reshuffle rows under the cursor of
        // whoever is reading the fleet, which is worse than being unsorted.
        let fx = Fixture::new("order");
        let _a = fx.hold("aaa");
        let _b = fx.hold("bbb");
        fx.history(&[
            r#"{"conversationId":"aaa","display":"x","timestamp":"200"}"#,
            r#"{"conversationId":"bbb","display":"y","timestamp":"100"}"#,
        ]);
        let before: Vec<_> = fx
            .discover()
            .into_iter()
            .map(|s| s.conversation_id)
            .collect();
        assert_eq!(before, vec!["aaa", "bbb"]);

        // "bbb" becomes the most recently used; the order must not move.
        fx.history(&[
            r#"{"conversationId":"aaa","display":"x","timestamp":"200"}"#,
            r#"{"conversationId":"bbb","display":"y","timestamp":"9999"}"#,
        ]);
        let after: Vec<_> = fx
            .discover()
            .into_iter()
            .map(|s| s.conversation_id)
            .collect();
        assert_eq!(
            before, after,
            "a session being used must not move it in the list"
        );
    }
}
