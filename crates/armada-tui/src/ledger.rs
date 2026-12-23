use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;

use crate::redact::redact;

/// An append-only record of every risky command seen.
///
/// # Why JSONL rather than sqlite
///
/// ADR 001 specified sqlite. This is append-only, write-only data whose whole
/// purpose is to answer "what did I approve last week" — and `jq` answers that
/// over JSONL without a schema, a migration story, or compiling SQLite from
/// source into every build. If a query UI ever justifies the dependency, the
/// lines import trivially.
///
/// Note what this is *not*: an approval log. Armada does not arbitrate
/// permissions — the agent's own prompt does — so a line here means "this ran",
/// never "this was allowed by the operator". The distinction matters if anyone
/// ever reads the file as an audit trail.
///
/// Every failure is silent. A supervisor that refused to run because it could
/// not open its own log would be worse than one that logs nothing.
pub struct Ledger {
    path: PathBuf,
}

impl Ledger {
    /// `~/.armada/gates.jsonl`, or `None` if it cannot be created.
    pub fn open() -> Option<Self> {
        let home = std::env::var_os("HOME")?;
        let dir = PathBuf::from(home).join(".armada");
        std::fs::create_dir_all(&dir).ok()?;
        let ledger = Self {
            path: dir.join("gates.jsonl"),
        };
        ledger.restrict();
        Some(ledger)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Tighten a file written before the log was private. Commands say a lot
    /// about a person's machine even with the secrets taken out.
    fn restrict(&self) {
        let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
    }

    pub fn record(&self, label: &str, tool: &str, command: &str, rule: &str) {
        let line = serde_json::json!({
            "at": now_unix(),
            "project": label,
            "tool": tool,
            "command": redact(command),
            "rule": rule,
        });

        let _ = self.append(&line.to_string());
    }

    fn append(&self, line: &str) -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)?;
        writeln!(file, "{line}")
    }
}

/// Seconds since the epoch, so no date library is needed.
///
/// Sorts and diffs correctly, which is what a log needs; `jq` can render it
/// when a human is reading.
fn now_unix() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{}", secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ledger(tag: &str) -> Ledger {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        Ledger {
            path: std::env::temp_dir().join(format!("armada-ledger-{tag}-{nanos}.jsonl")),
        }
    }

    #[test]
    fn every_risky_command_is_recorded_as_one_line() {
        let ledger = temp_ledger("lines");
        ledger.record("armada", "Bash", "git push --force", "vcs-force-push");
        ledger.record("web", "Bash", "rm -rf dist", "destructive-fs");

        let text = std::fs::read_to_string(ledger.path()).expect("written");
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        for line in &lines {
            serde_json::from_str::<serde_json::Value>(line).expect("each line is valid JSON");
        }
        let _ = std::fs::remove_file(ledger.path());
    }

    #[test]
    fn a_line_records_what_ran_and_why_it_was_notable() {
        let ledger = temp_ledger("fields");
        ledger.record("armada", "Bash", "git push --force", "vcs-force-push");

        let text = std::fs::read_to_string(ledger.path()).unwrap();
        let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(v["project"], "armada");
        assert_eq!(v["command"], "git push --force");
        assert_eq!(v["rule"], "vcs-force-push");
        let _ = std::fs::remove_file(ledger.path());
    }

    #[test]
    fn secrets_are_not_written_and_the_file_is_private() {
        let ledger = temp_ledger("secret");
        std::fs::write(ledger.path(), "").unwrap();
        std::fs::set_permissions(ledger.path(), std::fs::Permissions::from_mode(0o644)).unwrap();
        ledger.restrict();
        ledger.record(
            "db",
            "Bash",
            "PGPASSWORD=hunter2 psql -c 'drop table x'",
            "sql",
        );

        let text = std::fs::read_to_string(ledger.path()).unwrap();
        assert!(!text.contains("hunter2"), "{text}");
        assert!(text.contains("drop table x"), "{text}");
        let mode = std::fs::metadata(ledger.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = std::fs::remove_file(ledger.path());
    }

    #[test]
    fn nothing_in_a_line_claims_the_command_was_approved() {
        // Armada does not arbitrate permissions. A reader of this file must not
        // be able to mistake "this ran" for "the operator allowed this".
        let ledger = temp_ledger("noapproval");
        ledger.record("armada", "Bash", "git push --force", "vcs-force-push");
        let text = std::fs::read_to_string(ledger.path()).unwrap();
        let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert!(v.get("decision").is_none());
        assert!(v.get("steer").is_none());
        assert!(v.get("waited_ms").is_none());
        let _ = std::fs::remove_file(ledger.path());
    }

    #[test]
    fn an_unwritable_ledger_does_not_panic() {
        // Logging must never be able to take the cockpit down.
        let ledger = Ledger {
            path: PathBuf::from("/nonexistent-dir-armada/gates.jsonl"),
        };
        ledger.record("armada", "Bash", "git push --force", "vcs-force-push");
    }
}
