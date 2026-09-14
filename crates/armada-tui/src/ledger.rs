use std::io::Write;
use std::path::PathBuf;

use crate::gate::{Decision, ResolvedGate};

/// An append-only record of every gate decision.
///
/// # Why JSONL rather than sqlite
///
/// ADR 001 specified sqlite. This is append-only, write-only data whose whole
/// purpose is to answer "what did I approve last week" — and `jq` answers that
/// over JSONL without a schema, a migration story, or compiling SQLite from
/// source into every build. If a query UI ever justifies the dependency, the
/// lines import trivially.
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
        Some(Self {
            path: dir.join("gates.jsonl"),
        })
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub fn record(&self, vessel: &str, resolved: &ResolvedGate) {
        let (decision, steer) = match &resolved.decision {
            Decision::Approve => ("approve", None),
            Decision::ApproveAlways => ("approve_always", None),
            Decision::Reject => ("reject", None),
            Decision::Steer(m) => ("steer", Some(m.as_str())),
            // Recorded as its own outcome, never as an approval: reading the
            // log later, "nobody was there" and "I approved this" must not
            // look the same.
            Decision::Expired => ("expired", None),
        };

        let line = serde_json::json!({
            "at": now_unix(),
            "vessel": vessel,
            "project": resolved.label,
            "tool": resolved.tool,
            "command": resolved.summary,
            "rule": resolved.rule,
            "decision": decision,
            "steer": steer,
            "waited_ms": resolved.waited.as_millis() as u64,
        });

        let _ = self.append(&line.to_string());
    }

    fn append(&self, line: &str) -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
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
    use std::time::Duration;

    fn resolved(decision: Decision) -> ResolvedGate {
        ResolvedGate {
            label: "armada".into(),
            tool: "Bash".into(),
            summary: "git push --force".into(),
            rule: "vcs-force-push",
            waited: Duration::from_millis(2500),
            decision,
        }
    }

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
    fn every_decision_is_recorded_as_one_line() {
        let ledger = temp_ledger("lines");
        ledger.record("vsl_a", &resolved(Decision::Approve));
        ledger.record("vsl_b", &resolved(Decision::Reject));
        ledger.record("vsl_c", &resolved(Decision::Steer("open a PR".into())));

        let text = std::fs::read_to_string(ledger.path()).expect("written");
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        for line in &lines {
            serde_json::from_str::<serde_json::Value>(line).expect("each line is valid JSON");
        }
        let _ = std::fs::remove_file(ledger.path());
    }

    #[test]
    fn a_steer_records_what_was_said() {
        let ledger = temp_ledger("steer");
        ledger.record(
            "vsl_a",
            &resolved(Decision::Steer("open a PR instead".into())),
        );

        let text = std::fs::read_to_string(ledger.path()).unwrap();
        let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(v["decision"], "steer");
        assert_eq!(v["steer"], "open a PR instead");
        assert_eq!(v["rule"], "vcs-force-push");
        assert_eq!(v["command"], "git push --force");
        assert_eq!(v["waited_ms"], 2500);
        let _ = std::fs::remove_file(ledger.path());
    }

    #[test]
    fn approvals_record_no_steer_message() {
        let ledger = temp_ledger("approve");
        ledger.record("vsl_a", &resolved(Decision::ApproveAlways));
        let text = std::fs::read_to_string(ledger.path()).unwrap();
        let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(v["decision"], "approve_always");
        assert!(v["steer"].is_null());
        let _ = std::fs::remove_file(ledger.path());
    }

    #[test]
    fn an_unwritable_ledger_does_not_panic() {
        // Logging must never be able to take the cockpit down.
        let ledger = Ledger {
            path: PathBuf::from("/nonexistent-dir-armada/gates.jsonl"),
        };
        ledger.record("vsl_a", &resolved(Decision::Approve));
    }
}
