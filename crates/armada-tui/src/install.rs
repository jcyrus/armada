use std::path::{Path, PathBuf};

use crate::hooks;

/// How an Armada hook entry is recognised in someone else's settings file.
///
/// Matching on the command text rather than tagging entries with a marker
/// field: the schema belongs to Claude Code, and adding keys it does not
/// expect is a worse bet than reading the one thing that is unambiguously ours.
const MARKER: &str = "armada-hook";

/// Events a global install subscribes to. The same set the per-vessel
/// injection uses, so a discovered session reports exactly what a spawned one
/// does.
const EVENTS: &[(&str, bool)] = &[
    ("PreToolUse", true),
    ("PostToolUse", true),
    ("Stop", false),
    ("Notification", false),
    ("UserPromptSubmit", false),
];

pub struct Report {
    pub settings: PathBuf,
    pub message: String,
}

pub fn settings_path() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(".claude").join("settings.json"),
        None => PathBuf::from(".claude/settings.json"),
    }
}

/// Add Armada's handler to the user's Claude Code settings.
///
/// Deliberately a command you run, not something the cockpit does on first
/// start. This changes how `claude` behaves in every terminal on the machine,
/// which is a decision the operator should make on purpose and be able to
/// undo — silent installation is what would make it objectionable.
pub fn install() -> std::io::Result<Report> {
    let path = settings_path();
    let hook_binary = hook_binary_path()?;
    let socket = hooks::well_known_socket(&hooks::socket_dir()?);

    let mut root = read_settings(&path)?;
    backup(&path)?;

    let command = format!("{} {}", quote(&hook_binary), quote(&socket));
    let hooks_obj = root
        .as_object_mut()
        .expect("settings root is an object")
        .entry("hooks")
        .or_insert_with(|| serde_json::json!({}));
    let Some(hooks_map) = hooks_obj.as_object_mut() else {
        return Err(std::io::Error::other(
            "the \"hooks\" key in settings.json is not an object; refusing to overwrite it",
        ));
    };

    for (event, needs_matcher) in EVENTS {
        let list = hooks_map
            .entry(*event)
            .or_insert_with(|| serde_json::json!([]));
        let Some(array) = list.as_array_mut() else {
            return Err(std::io::Error::other(format!(
                "hooks.{event} in settings.json is not an array; refusing to overwrite it"
            )));
        };
        // Drop any previous Armada entry first, so installing twice does not
        // stack duplicates and a moved binary does not leave a stale path.
        array.retain(|entry| !is_ours(entry));
        array.push(entry_for(&command, *needs_matcher));
    }

    write_settings(&path, &root)?;
    Ok(Report {
        settings: path,
        message: format!(
            "installed for {} events; every Claude Code session on this machine will now report \
             to Armada when the cockpit is running",
            EVENTS.len()
        ),
    })
}

/// Take Armada's handler back out, leaving everything else exactly as it was.
pub fn remove() -> std::io::Result<Report> {
    let path = settings_path();
    let mut root = read_settings(&path)?;

    let mut removed = 0usize;
    if let Some(hooks_map) = root
        .as_object_mut()
        .and_then(|o| o.get_mut("hooks"))
        .and_then(|h| h.as_object_mut())
    {
        for (_, list) in hooks_map.iter_mut() {
            if let Some(array) = list.as_array_mut() {
                let before = array.len();
                array.retain(|entry| !is_ours(entry));
                removed += before - array.len();
            }
        }
        // Tidy up only what we emptied. An event the user configured and then
        // cleared themselves is theirs to keep.
        hooks_map.retain(|_, list| !list.as_array().is_some_and(Vec::is_empty));
    }

    if removed == 0 {
        return Ok(Report {
            settings: path,
            message: "nothing to remove; Armada was not installed".into(),
        });
    }

    backup(&path)?;
    write_settings(&path, &root)?;
    Ok(Report {
        settings: path,
        message: format!("removed {removed} Armada hook entries"),
    })
}

/// Which events currently have an Armada handler.
pub fn status() -> Report {
    let path = settings_path();
    let installed: Vec<String> = read_settings(&path)
        .ok()
        .and_then(|root| {
            root.get("hooks").and_then(|h| h.as_object()).map(|map| {
                map.iter()
                    .filter(|(_, list)| list.as_array().is_some_and(|a| a.iter().any(is_ours)))
                    .map(|(event, _)| event.clone())
                    .collect()
            })
        })
        .unwrap_or_default();

    let message = if installed.is_empty() {
        "not installed — only sessions Armada starts report to it".into()
    } else {
        format!("installed for: {}", installed.join(", "))
    };
    Report {
        settings: path,
        message,
    }
}

fn entry_for(command: &str, needs_matcher: bool) -> serde_json::Value {
    let handler = serde_json::json!({
        "type": "command",
        "command": command,
        // A socket round-trip with no human in it: measured at 30-50 ms.
        //
        // This was 300 s when a gate could hold the call while somebody
        // decided. Nothing waits on a human any more, so that budget is pure
        // downside — it is how long a wedged cockpit could stall every agent
        // on the machine. Ten seconds is ample for the round trip and caps the
        // worst case at something nobody would file a bug about.
        "timeout": 10,
    });
    if needs_matcher {
        serde_json::json!({ "matcher": "*", "hooks": [handler] })
    } else {
        serde_json::json!({ "hooks": [handler] })
    }
}

/// Whether a hook entry was put there by Armada.
fn is_ours(entry: &serde_json::Value) -> bool {
    entry
        .get("hooks")
        .and_then(|h| h.as_array())
        .is_some_and(|handlers| {
            handlers.iter().any(|h| {
                h.get("command")
                    .and_then(|c| c.as_str())
                    .is_some_and(|c| c.contains(MARKER))
            })
        })
}

fn read_settings(path: &Path) -> std::io::Result<serde_json::Value> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(serde_json::json!({})),
        Ok(text) => serde_json::from_str(&text).map_err(|e| {
            // Never write over a file we could not parse: whatever is in there
            // is the user's, and a rewrite would destroy it.
            std::io::Error::other(format!(
                "{} is not valid JSON ({e}); refusing to modify it",
                path.display()
            ))
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::json!({})),
        Err(e) => Err(e),
    }
}

/// Copy the current settings aside before changing them.
fn backup(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let backup = path.with_extension(format!("json.armada-{stamp}"));
    std::fs::copy(path, backup)?;
    Ok(())
}

/// Write via a temporary file and rename, so an interrupted write cannot leave
/// the user with a half-written settings file.
fn write_settings(path: &Path, root: &serde_json::Value) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(root)
        .map_err(|e| std::io::Error::other(format!("could not serialise settings: {e}")))?;
    let tmp = path.with_extension(format!("json.armada-tmp-{}", std::process::id()));
    std::fs::write(&tmp, format!("{text}\n"))?;
    std::fs::rename(&tmp, path)
}

fn hook_binary_path() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let candidate = exe
        .parent()
        .ok_or_else(|| std::io::Error::other("could not locate the armada binary"))?
        .join("armada-hook");
    if !candidate.is_file() {
        return Err(std::io::Error::other(format!(
            "armada-hook not found next to {}; build it with `cargo build`",
            exe.display()
        )));
    }
    Ok(candidate)
}

/// Single-quote a path for the shell Claude Code runs hook commands through.
fn quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ours() -> serde_json::Value {
        json!({"hooks":[{"type":"command","command":"'/x/armada-hook' '/tmp/s.sock'"}]})
    }
    fn theirs() -> serde_json::Value {
        json!({"matcher":"Bash","hooks":[{"type":"command","command":"/usr/local/bin/graphify hook-guard"}]})
    }

    #[test]
    fn armada_entries_are_recognised_and_others_are_not() {
        assert!(is_ours(&ours()));
        assert!(!is_ours(&theirs()));
        assert!(!is_ours(&json!({})));
        assert!(!is_ours(&json!({"hooks":[]})));
    }

    #[test]
    fn a_missing_or_empty_settings_file_reads_as_an_empty_object() {
        assert_eq!(
            read_settings(Path::new("/nonexistent-armada/settings.json")).unwrap(),
            json!({})
        );
    }

    #[test]
    fn an_unparseable_settings_file_is_refused_rather_than_overwritten() {
        // Whatever is in there is the user's; rewriting it would destroy it.
        let p = std::env::temp_dir().join(format!("armada-bad-{}.json", std::process::id()));
        std::fs::write(&p, "{ not json").unwrap();
        let err = read_settings(&p).expect_err("should refuse");
        assert!(err.to_string().contains("refusing to modify"));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn tool_events_carry_a_matcher_and_others_do_not() {
        let with = entry_for("cmd", true);
        assert_eq!(with["matcher"], "*");
        let without = entry_for("cmd", false);
        assert!(without.get("matcher").is_none());
        // Bounded well below anything a person would notice. Nothing waits on
        // a human, so a generous budget here is only a longer stall when the
        // cockpit is wedged.
        assert_eq!(with["hooks"][0]["timeout"], 10);
    }

    #[test]
    fn paths_with_quotes_cannot_break_out_of_the_shell_word() {
        assert_eq!(quote(Path::new("/a/b")), "'/a/b'");
        assert_eq!(quote(Path::new("/it's/here")), r"'/it'\''s/here'");
    }

    /// The property that matters most: installing must never disturb hooks the
    /// user configured themselves.
    #[test]
    fn merging_preserves_foreign_entries_and_is_idempotent() {
        let mut hooks_map = serde_json::Map::new();
        hooks_map.insert("PreToolUse".into(), json!([theirs()]));
        let mut root = json!({ "model": "opus", "hooks": hooks_map });

        // Two installs in a row, simulating the merge the real one performs.
        for _ in 0..2 {
            let map = root["hooks"].as_object_mut().unwrap();
            for (event, needs_matcher) in EVENTS {
                let list = map.entry(*event).or_insert_with(|| json!([]));
                let array = list.as_array_mut().unwrap();
                array.retain(|e| !is_ours(e));
                array.push(entry_for("'/x/armada-hook' '/tmp/s.sock'", *needs_matcher));
            }
        }

        let pre = root["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2, "installing twice must not stack duplicates");
        assert!(pre.iter().any(is_ours));
        assert!(
            pre.iter().any(|e| e == &theirs()),
            "the user's own hook must survive untouched"
        );
        // Unrelated settings are left alone.
        assert_eq!(root["model"], "opus");
    }

    #[test]
    fn removal_takes_only_ours_and_leaves_the_rest() {
        let mut root = json!({
            "hooks": {
                "PreToolUse": [theirs(), ours()],
                "Stop": [ours()],
                "SessionStart": [theirs()],
            }
        });

        let map = root["hooks"].as_object_mut().unwrap();
        for (_, list) in map.iter_mut() {
            if let Some(a) = list.as_array_mut() {
                a.retain(|e| !is_ours(e));
            }
        }
        map.retain(|_, list| !list.as_array().is_some_and(Vec::is_empty));

        assert_eq!(root["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        assert_eq!(root["hooks"]["SessionStart"].as_array().unwrap().len(), 1);
        assert!(
            root["hooks"].get("Stop").is_none(),
            "an event we emptied is tidied away"
        );
    }

    #[test]
    fn key_order_survives_a_rewrite() {
        // Rewriting someone's settings with the keys reshuffled would be a
        // gratuitous diff in a file they may well have in version control.
        let text = r#"{"zebra":1,"model":"opus","alpha":2}"#;
        let v: serde_json::Value = serde_json::from_str(text).unwrap();
        let out = serde_json::to_string(&v).unwrap();
        assert_eq!(out, text, "serde_json must be built with preserve_order");
    }
}
