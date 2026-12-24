use std::path::{Path, PathBuf};
use std::time::Duration;

/// How recently Claude Code must have touched a session's status for it to mean
/// anything.
///
/// Not a guess: observed entries claiming `busy` and `waiting` whose
/// `statusUpdatedAt` was **69 hours** old. The field is a report the session
/// leaves behind, not a heartbeat, so past this age it says nothing about what
/// the agent is doing now.
pub const STATUS_FRESH: Duration = Duration::from_secs(300);

/// What a session last reported about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReportedStatus {
    Waiting,
    Busy,
    Idle,
    Other(String),
}

impl ReportedStatus {
    fn parse(s: &str) -> Self {
        match s {
            "waiting" => Self::Waiting,
            "busy" => Self::Busy,
            "idle" => Self::Idle,
            other => Self::Other(other.to_string()),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Waiting => "waiting",
            Self::Busy => "busy",
            Self::Idle => "idle",
            Self::Other(s) => s,
        }
    }

    pub fn needs_you(&self) -> bool {
        matches!(self, Self::Waiting)
    }
}

/// How the session was started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionKind {
    /// Someone is sitting in front of it.
    Interactive,
    /// A background agent.
    Background,
    Other(String),
}

impl SessionKind {
    fn parse(s: &str) -> Self {
        match s {
            "interactive" => Self::Interactive,
            "bg" => Self::Background,
            other => Self::Other(other.to_string()),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Interactive => "interactive",
            Self::Background => "background",
            Self::Other(s) => s,
        }
    }
}

/// A Claude Code session running somewhere else on this machine.
///
/// Discovered by reading the registry Claude Code already maintains, so this
/// costs nothing and changes nothing. What it cannot offer is control: the
/// terminal belongs to whoever started it, and Armada must never present one of
/// these as though it could be driven.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSession {
    pub session_id: String,
    pub pid: i32,
    pub cwd: PathBuf,
    /// The session's own name, when it has derived or been given one.
    pub name: Option<String>,
    pub kind: SessionKind,
    /// What it last reported, and how long ago. `None` when the report is too
    /// old to mean anything.
    pub status: Option<(ReportedStatus, Duration)>,
    /// tmux pane target, when the session runs in tmux. This is the only way to
    /// reach a session Armada does not own.
    pub tmux: Option<String>,
    pub started_at_ms: Option<u64>,
}

impl ExternalSession {
    /// A short label for the fleet list: the session's name, else its directory.
    pub fn label(&self) -> String {
        if let Some(name) = &self.name
            && !name.trim().is_empty()
        {
            return name.clone();
        }
        self.cwd
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("?")
            .to_string()
    }

    pub fn needs_you(&self) -> bool {
        self.status.as_ref().is_some_and(|(s, _)| s.needs_you())
    }

    pub fn uptime(&self) -> Option<Duration> {
        let started = self.started_at_ms?;
        let now = now_ms();
        (now > started).then(|| Duration::from_millis(now - started))
    }
}

/// The directory Claude Code registers running sessions in.
pub fn default_sessions_dir() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(".claude").join("sessions"),
        None => PathBuf::from(".claude/sessions"),
    }
}

/// Every Claude Code session currently running on this machine.
///
/// `is_alive` is required rather than optional because **the registry is full
/// of dead entries** — observed 10 files for 5 live processes. Nothing removes
/// them when a session exits, so an unfiltered read reports agents that stopped
/// days ago. Making the caller supply the check means it cannot be forgotten.
pub fn discover(is_alive: impl Fn(i32) -> bool) -> Vec<ExternalSession> {
    discover_in(&default_sessions_dir(), is_alive)
}

pub fn discover_in(dir: &Path, is_alive: impl Fn(i32) -> bool) -> Vec<ExternalSession> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    let entries = entries
        .flatten()
        .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|text| parse(&text))
        .filter(|e| is_alive(e.session.pid))
        .collect();
    let mut out = joined(entries);

    // Stable ordering: oldest first, so the list does not reshuffle between
    // refreshes while someone is reading it.
    out.sort_by(|a, b| {
        a.started_at_ms
            .cmp(&b.started_at_ms)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    out
}

/// What the registry says of one process.
struct Entry {
    session: ExternalSession,
    /// What a background session goes by.
    job: Option<String>,
    /// The background session that this one's terminal shows instead of itself.
    shows: Option<String>,
}

/// Every session once.
///
/// A conversation sent to the background goes on in a process of its own, while
/// the terminal it was started in keeps showing it and taking its keys. To
/// whoever is watching that is one session: the background one, there.
fn joined(mut entries: Vec<Entry>) -> Vec<ExternalSession> {
    let mut out = Vec::new();
    while let Some(i) = entries.iter().position(|e| e.shows.is_some()) {
        let Entry {
            mut session, shows, ..
        } = entries.swap_remove(i);
        // Something of its own going on is not to be hidden.
        let resting = !matches!(
            session.status,
            Some((ReportedStatus::Busy | ReportedStatus::Waiting, _))
        );
        if resting && let Some(j) = entries.iter().position(|e| e.job == shows) {
            let shown = entries.swap_remove(j).session;
            session = ExternalSession {
                // Where it is, and what would have to stop for it to close.
                pid: session.pid,
                tmux: session.tmux,
                started_at_ms: session.started_at_ms,
                ..shown
            };
        }
        out.push(session);
    }
    out.extend(entries.into_iter().map(|e| e.session));
    out
}

fn parse(text: &str) -> Option<Entry> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;

    // Claude Code keeps processes warm for background sessions to come, and
    // registers them like any other. Nobody has started anything in one until
    // this mark is gone.
    if v.get("spare").and_then(serde_json::Value::as_bool) == Some(true) {
        return None;
    }

    let pid = v.get("pid")?.as_i64()? as i32;
    let session_id = v.get("sessionId")?.as_str()?.to_string();
    let cwd = PathBuf::from(v.get("cwd")?.as_str()?);

    let string = |k: &str| {
        v.get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    let started_at_ms = v.get("startedAt").and_then(serde_json::Value::as_u64);

    // A status is only meaningful alongside how old it is.
    let status = match (
        string("status"),
        v.get("statusUpdatedAt").and_then(serde_json::Value::as_u64),
    ) {
        (Some(s), Some(at)) => {
            let age = Duration::from_millis(now_ms().saturating_sub(at));
            (age <= STATUS_FRESH).then(|| (ReportedStatus::parse(&s), age))
        }
        // No timestamp means no way to judge it, so it is not reported.
        _ => None,
    };

    let session = ExternalSession {
        session_id,
        pid,
        cwd,
        name: string("name"),
        kind: string("kind").map_or(SessionKind::Other(String::new()), |k| {
            SessionKind::parse(&k)
        }),
        status,
        tmux: string("tmux"),
        started_at_ms,
    };
    Some(Entry {
        session,
        job: string("jobId"),
        shows: string("parkedJobId"),
    })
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

    struct Dir(PathBuf);

    impl Dir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let p = std::env::temp_dir().join(format!("armada-sessions-{tag}-{nanos}"));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn write(&self, name: &str, body: &str) {
            fs::write(self.0.join(name), body).unwrap();
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn record(pid: i32, id: &str, status: &str, status_age_ms: u64) -> String {
        let at = now_ms().saturating_sub(status_age_ms);
        format!(
            r#"{{"pid":{pid},"sessionId":"{id}","cwd":"/Users/x/Projects/demo","kind":"interactive",
               "name":"demo-a1","status":"{status}","statusUpdatedAt":{at},"startedAt":{at},
               "tmux":"61:@61.%88"}}"#
        )
    }

    #[test]
    fn live_sessions_are_discovered() {
        let d = Dir::new("live");
        d.write("1.json", &record(111, "aaa", "waiting", 1_000));
        let found = discover_in(&d.0, |_| true);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id, "aaa");
        assert_eq!(found[0].pid, 111);
        assert_eq!(found[0].kind, SessionKind::Interactive);
        assert_eq!(found[0].tmux.as_deref(), Some("61:@61.%88"));
    }

    #[test]
    fn dead_sessions_are_filtered_out() {
        // The registry keeps entries for sessions that exited days ago: 10
        // files for 5 live processes was the observed ratio.
        let d = Dir::new("dead");
        d.write("1.json", &record(111, "alive", "busy", 1_000));
        d.write("2.json", &record(222, "gone", "busy", 1_000));
        let found = discover_in(&d.0, |pid| pid == 111);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id, "alive");
    }

    #[test]
    fn a_spare_process_is_not_a_session_until_it_is_used() {
        let d = Dir::new("spare");
        let entry = |spare: &str| {
            format!(r#"{{"pid":111,"sessionId":"aaa","cwd":"/x","kind":"bg"{spare}}}"#)
        };
        d.write("1.json", &entry(r#","spare":true"#));
        assert!(discover_in(&d.0, |_| true).is_empty());
        d.write("1.json", &entry(""));
        assert_eq!(discover_in(&d.0, |_| true).len(), 1);
    }

    #[test]
    fn a_terminal_and_the_background_session_it_shows_are_one() {
        let now = now_ms();
        let terminal = |status: &str| {
            format!(
                r#"{{"pid":1,"sessionId":"front","cwd":"/x","kind":"interactive","startedAt":5,
                   "tmux":"a:@0.%0","status":"{status}","statusUpdatedAt":{now},
                   "parkedJobId":"job"}}"#
            )
        };
        let d = Dir::new("parked");
        d.write("1.json", &terminal("idle"));
        d.write(
            "2.json",
            &format!(
                r#"{{"pid":2,"sessionId":"back","cwd":"/x","kind":"bg","name":"The work",
                   "status":"busy","statusUpdatedAt":{now},"jobId":"job"}}"#
            ),
        );
        let ids = |alive: fn(i32) -> bool| -> Vec<_> {
            let found = discover_in(&d.0, alive);
            found.into_iter().map(|s| (s.pid, s.session_id)).collect()
        };

        let found = discover_in(&d.0, |_| true);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].pid, &*found[0].session_id), (1, "back"));
        assert_eq!(found[0].tmux.as_deref(), Some("a:@0.%0"));
        assert_eq!(found[0].label(), "The work");
        assert!(matches!(found[0].status, Some((ReportedStatus::Busy, _))));

        // Either can be there without the other.
        assert_eq!(ids(|pid| pid == 1), [(1, "front".to_string())]);
        assert_eq!(ids(|pid| pid == 2), [(2, "back".to_string())]);

        // A terminal with something of its own to say is not covered up.
        d.write("1.json", &terminal("waiting"));
        assert_eq!(ids(|_| true).len(), 2);
    }

    #[test]
    fn a_stale_status_is_not_reported() {
        // Entries were observed claiming "busy" with a 69-hour-old timestamp.
        // Showing that as the current state would be a confident lie.
        let d = Dir::new("stale");
        d.write("1.json", &record(111, "aaa", "busy", 69 * 3600 * 1000));
        let found = discover_in(&d.0, |_| true);
        assert_eq!(found.len(), 1, "the session is still listed");
        assert!(found[0].status.is_none(), "but its status is not claimed");
    }

    #[test]
    fn a_fresh_status_is_reported_with_its_age() {
        let d = Dir::new("fresh");
        d.write("1.json", &record(111, "aaa", "waiting", 30_000));
        let found = discover_in(&d.0, |_| true);
        let (status, age) = found[0].status.clone().expect("reported");
        assert_eq!(status, ReportedStatus::Waiting);
        assert!(status.needs_you());
        assert!(
            age.as_secs() >= 29 && age.as_secs() <= 40,
            "age was {age:?}"
        );
    }

    #[test]
    fn a_status_without_a_timestamp_is_not_reported() {
        let d = Dir::new("notime");
        d.write(
            "1.json",
            r#"{"pid":111,"sessionId":"aaa","cwd":"/x","status":"busy"}"#,
        );
        let found = discover_in(&d.0, |_| true);
        assert!(found[0].status.is_none(), "no way to judge how old it is");
    }

    #[test]
    fn unparseable_and_incomplete_records_are_skipped() {
        let d = Dir::new("junk");
        d.write("1.json", "not json");
        d.write("2.json", r#"{"pid":1}"#); // no sessionId or cwd
        d.write("3.json", r#"{"sessionId":"x","cwd":"/x"}"#); // no pid
        d.write("4.txt", &record(111, "ignored", "busy", 0)); // not .json
        d.write("5.json", &record(222, "good", "busy", 1_000));
        let found = discover_in(&d.0, |_| true);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id, "good");
    }

    #[test]
    fn ordering_is_stable_across_refreshes() {
        // The list must not reshuffle under someone who is reading it.
        let d = Dir::new("order");
        for (i, id) in [(3_000u64, "c"), (1_000, "a"), (2_000, "b")] {
            d.write(&format!("{id}.json"), &record(100, id, "busy", i));
        }
        let ids: Vec<_> = discover_in(&d.0, |_| true)
            .into_iter()
            .map(|s| s.session_id)
            .collect();
        let again: Vec<_> = discover_in(&d.0, |_| true)
            .into_iter()
            .map(|s| s.session_id)
            .collect();
        assert_eq!(ids, again);
        // Oldest first: "c" has the oldest startedAt.
        assert_eq!(ids, vec!["c", "b", "a"]);
    }

    #[test]
    fn a_missing_registry_is_not_an_error() {
        assert!(discover_in(Path::new("/nonexistent-armada-sessions"), |_| true).is_empty());
    }

    #[test]
    fn labels_prefer_the_name_then_the_directory() {
        let d = Dir::new("label");
        d.write("1.json", &record(111, "aaa", "busy", 1_000));
        assert_eq!(discover_in(&d.0, |_| true)[0].label(), "demo-a1");

        let d2 = Dir::new("label2");
        d2.write(
            "1.json",
            r#"{"pid":111,"sessionId":"aaa","cwd":"/Users/x/Projects/demo","kind":"bg"}"#,
        );
        let s = &discover_in(&d2.0, |_| true)[0];
        assert_eq!(s.label(), "demo");
        assert_eq!(s.kind, SessionKind::Background);
    }
}
