//! The subagents of a session, each of which has a transcript of its own.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::{SUBAGENT_RECENT, Subagent};

/// How much later than the note that it finished a transcript may have been
/// written without that meaning it was set to work again. The two are written
/// together, within a second of each other.
const TOGETHER: Duration = Duration::from_secs(2);

/// Where Claude Code keeps what a session's subagents do, if it has had any:
/// `<projects>/<slug>/<session>/subagents`.
pub(super) fn dir_of(session: &str, projects: &Path) -> Option<PathBuf> {
    std::fs::read_dir(projects)
        .ok()?
        .flatten()
        .map(|project| project.path().join(session).join("subagents"))
        .find(|dir| dir.is_dir())
}

/// The subagents of `session` that did something lately.
///
/// A long session leaves hundreds behind, so only the notes on those are read.
pub fn subagents_in(session: &str, projects: &Path) -> Vec<Subagent> {
    let Some(files) = dir_of(session, projects).and_then(|dir| std::fs::read_dir(dir).ok()) else {
        return Vec::new();
    };
    files
        .flatten()
        .filter_map(|file| {
            let name = file.file_name();
            let id = name
                .to_str()?
                .strip_prefix("agent-")?
                .strip_suffix(".jsonl")?;
            let meta = file.metadata().ok()?;
            let written = meta.modified().ok()?;
            if written.elapsed().is_ok_and(|age| age > SUBAGENT_RECENT) {
                return None;
            }
            let about = file.path().with_file_name(format!("agent-{id}.meta.json"));
            Some(read(id, &about, meta.created().unwrap_or(written), written))
        })
        .collect()
}

/// What the note beside a transcript says. It may be missing or half written,
/// which leaves a subagent without a name rather than out.
fn read(id: &str, about: &Path, started: SystemTime, written: SystemTime) -> Subagent {
    let note: Value = std::fs::read(about)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let field = |k: &str| {
        let text = note.get(k)?.as_str()?.trim();
        (!text.is_empty()).then(|| text.to_string())
    };
    let noted = std::fs::metadata(about).and_then(|m| m.modified()).ok();
    let resumed = noted
        .and_then(|noted| written.duration_since(noted).ok())
        .is_some_and(|later| later > TOGETHER);
    Subagent {
        id: id.to_string(),
        name: field("description"),
        kind: field("agentType"),
        started,
        finished: note.get("finished") == Some(&Value::Bool(true)) && !resumed,
    }
}
