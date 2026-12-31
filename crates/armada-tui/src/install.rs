//! Asking agents to report to the cockpit.
//!
//! Each keeps its hooks in a file that belongs to the user and usually has
//! hooks of theirs in it. Armada merges its own in, touches nothing else, and
//! can take them out again.

use std::path::{Path, PathBuf};

use armada_adapter::{antigravity, codex};
use serde_json::{Map, Value, json};

use crate::hooks;

/// How an Armada entry is recognised in someone else's settings file.
///
/// By the command rather than a marker of our own: the schemas are not ours,
/// and an unexpected key is a worse bet than the one thing that is
/// unambiguously Armada's.
const MARKER: &str = "armada-hook";

/// The hook `agy` groups Armada's events under. It names hooks, others do not.
const AGY_HOOK: &str = "armada";

/// An event to subscribe to, and whether it is about a tool, in which case the
/// entry says which tools it is for.
type Event = (&'static str, bool);

const CLAUDE: &[Event] = &[
    ("PreToolUse", true),
    ("PermissionRequest", true),
    ("PostToolUse", true),
    ("Stop", false),
    ("Notification", false),
    ("UserPromptSubmit", false),
];

const CODEX: &[Event] = &[
    ("PreToolUse", true),
    ("PermissionRequest", true),
    ("PostToolUse", true),
    ("Stop", false),
    ("UserPromptSubmit", false),
];

/// Not `PreToolUse`: `agy` documents a reply that decides nothing as *allow*,
/// so merely watching it could wave through a tool its user would have been
/// asked about (ADR 005).
const AGY: &[Event] = &[
    ("PostToolUse", true),
    ("PreInvocation", false),
    ("Stop", false),
];

/// An agent Armada can install its hooks into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Claude,
    Codex,
    Agy,
}

impl Target {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Agy];

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }

    /// Whether this agent has ever been used here.
    pub fn is_present(self) -> bool {
        match self {
            Self::Claude => home().join(".claude").is_dir(),
            Self::Codex => codex::codex_home().is_dir(),
            Self::Agy => antigravity::agy_root().is_dir(),
        }
    }

    pub fn settings(self) -> PathBuf {
        match self {
            Self::Claude => home().join(".claude/settings.json"),
            Self::Codex => codex::codex_home().join("hooks.json"),
            Self::Agy => home().join(".gemini/config/hooks.json"),
        }
    }

    /// The settings with its status line, if that tells of limits.
    pub fn line_settings(self) -> Option<PathBuf> {
        match self {
            Self::Claude => Some(self.settings()),
            // In its rollouts, which are read anyway.
            Self::Codex => None,
            Self::Agy => Some(antigravity::agy_root().join("settings.json")),
        }
    }

    /// Whether it tells how much of its subscription is used.
    pub fn reports_limits(self) -> Reports {
        match self.line_settings().map(|path| read(&path)) {
            None => Reports::Yes,
            Some(Ok(root)) => line_reports(&root),
            Some(Err(_)) => Reports::NotInstalled,
        }
    }

    fn events(self) -> &'static [Event] {
        match self {
            Self::Claude => CLAUDE,
            Self::Codex => CODEX,
            Self::Agy => AGY,
        }
    }

    fn command(self, binary: &Path, socket: &Path) -> String {
        let command = shim(binary, socket);
        match self {
            // It wants a reply, if only an empty one.
            Self::Agy => command + " agy",
            _ => command,
        }
    }

    fn entry(self, command: &str, about_tool: bool) -> Value {
        let handler = json!({
            "type": "command",
            "command": command,
            // The shim gives up long before this. It caps what a wedged machine
            // could cost, and nothing here ever waits on a person.
            "timeout": 10,
        });
        match (about_tool, self) {
            (true, _) => json!({ "matcher": "*", "hooks": [handler] }),
            (false, Self::Agy) => handler,
            (false, _) => json!({ "hooks": [handler] }),
        }
    }

    /// Add Armada to what the file says.
    fn merge(self, root: &mut Value, command: &str) -> Result<(), String> {
        let key = if self == Self::Agy { AGY_HOOK } else { "hooks" };
        let events = object(root, "the file")?
            .entry(key)
            .or_insert_with(|| json!({}));
        let events = object(events, key)?;
        for (event, about_tool) in self.events() {
            let entry = self.entry(command, *about_tool);
            let list = events
                .entry(*event)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or_else(|| format!("{key}.{event} is not a list"))?;
            // Replaced where it stands and otherwise added last. Codex files
            // its user's trust in a hook under its position, so moving the
            // others would have them all reviewed again.
            match list.iter().position(is_ours) {
                Some(i) => list[i] = entry,
                None => list.push(entry),
            }
        }
        Ok(())
    }
}

/// The settings of a status line that Armada changes. It keeps what they were
/// in its own command, so that nothing else has to be found to undo it.
const LINE_KEYS: [&str; 3] = ["type", "command", "stack_with_default"];

/// Whether an agent tells Armada how much of its subscription is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reports {
    Yes,
    NotInstalled,
    /// Its user turned the status line off, which is what would tell.
    TurnedOff,
}

/// How the status line in these settings stands.
fn line_reports(root: &Value) -> Reports {
    let line = root.get("statusLine");
    if line.and_then(|l| l.get("enabled")) == Some(&Value::Bool(false)) {
        Reports::TurnedOff
    } else if line.is_some_and(is_ours) {
        Reports::Yes
    } else {
        Reports::NotInstalled
    }
}

/// The shim and where it reports, which is how every command of ours begins.
fn shim(binary: &Path, socket: &Path) -> String {
    format!("{} {}", quote(binary), quote(socket))
}

/// Put Armada in front of the command that draws the status line, if any.
fn wrap_line(root: &mut Value, target: Target, command: &str) -> Result<(), String> {
    if line_reports(root) == Reports::TurnedOff {
        return Ok(());
    }
    // Never around itself.
    unwrap_line(root)?;
    let root = object(root, "the file")?;
    let mut before = Value::Null;
    if let Some(line) = root.get_mut("statusLine") {
        let line = object(line, "statusLine")?;
        let kept = LINE_KEYS.into_iter();
        before = kept
            .filter_map(|k| Some((k.to_string(), line.get(k)?.clone())))
            .collect::<Map<_, _>>()
            .into();
    }
    let drawn = before.get("command").and_then(Value::as_str);
    let has_own = drawn.is_some_and(|c| !c.trim().is_empty());
    let line = root.entry("statusLine").or_insert_with(|| json!({}));
    line["type"] = "command".into();
    line["command"] = format!(
        "{command} statusline {} {}",
        target.name(),
        quote_text(&before.to_string())
    )
    .into();
    if target == Target::Agy && !has_own {
        // Its built-in line would otherwise make way for nothing.
        line["stack_with_default"] = true.into();
    }
    Ok(())
}

/// Put the status line back to what it was. Returns whether it was Armada's.
fn unwrap_line(root: &mut Value) -> Result<bool, String> {
    let Some(line) = root.get_mut("statusLine").filter(|l| is_ours(l)) else {
        return Ok(false);
    };
    let command = line["command"].as_str().unwrap_or_default();
    let before = crate::spawn::words(command).pop();
    let before = before.and_then(|b| serde_json::from_str::<Value>(&b).ok());
    match before {
        Some(Value::Null) => {
            object(root, "the file")?.shift_remove("statusLine");
        }
        Some(Value::Object(mut before)) => {
            let line = object(line, "statusLine")?;
            for key in LINE_KEYS {
                match before.remove(key) {
                    Some(value) => line.insert(key.into(), value),
                    None => line.shift_remove(key),
                };
            }
        }
        _ => return Err("statusLine was changed since Armada was put in it".into()),
    }
    Ok(true)
}

/// Take Armada out of what a file says. Returns how many entries there were.
fn unmerge(root: &mut Value) -> usize {
    let mut removed = 0;
    let Some(root) = root.as_object_mut() else {
        return 0;
    };
    for key in ["hooks", AGY_HOOK] {
        let Some(events) = root.get_mut(key).and_then(Value::as_object_mut) else {
            continue;
        };
        events.retain(|_, list| {
            let Some(list) = list.as_array_mut() else {
                return true;
            };
            let before = list.len();
            list.retain(|entry| !is_ours(entry));
            removed += before - list.len();
            // Only what this emptied. An event the user configured and then
            // cleared is theirs to keep.
            before == list.len() || !list.is_empty()
        });
    }
    if removed > 0
        && root
            .get(AGY_HOOK)
            .and_then(Value::as_object)
            .is_some_and(Map::is_empty)
    {
        root.shift_remove(AGY_HOOK);
    }
    removed
}

fn installed(root: &Value) -> Vec<&str> {
    ["hooks", AGY_HOOK]
        .into_iter()
        .filter_map(|key| root.get(key)?.as_object())
        .flatten()
        .filter(|(_, list)| list.as_array().is_some_and(|l| l.iter().any(is_ours)))
        .map(|(event, _)| event.as_str())
        .collect()
}

/// Whether an entry was put there by Armada.
fn is_ours(entry: &Value) -> bool {
    let command = |h: &Value| {
        h.get("command")
            .and_then(Value::as_str)
            .is_some_and(|c| c.contains(MARKER))
    };
    let nested = entry.get("hooks").and_then(Value::as_array);
    command(entry) || nested.is_some_and(|handlers| handlers.iter().any(command))
}

fn object<'a>(value: &'a mut Value, what: &str) -> Result<&'a mut Map<String, Value>, String> {
    value
        .as_object_mut()
        .ok_or_else(|| format!("{what} is not an object"))
}

/// Add Armada's hooks to an agent. Returns what to tell the user.
///
/// Deliberately a command you run, not something the cockpit does on first
/// start: this changes the agent in every terminal on the machine, which is
/// for its user to decide, and undo.
pub fn install(target: Target) -> std::io::Result<String> {
    let binary = hook_binary_path()?;
    let socket = hooks::well_known_socket(&hooks::socket_dir()?);
    let command = target.command(&binary, &socket);
    let mut changed = edit(&target.settings(), |root| target.merge(root, &command))?;
    if let Some(path) = target.line_settings() {
        changed |= edit(&path, |root| {
            wrap_line(root, target, &shim(&binary, &socket))
        })?;
    }
    if !changed {
        return Ok("already installed".into());
    }
    Ok(match target {
        Target::Codex => "installed, but Codex skips new hooks until you trust them: run \
                          /hooks in Codex and approve the armada-hook entries"
            .into(),
        _ => "installed".into(),
    })
}

/// Take Armada's hooks back out, leaving everything else as it was.
pub fn remove(target: Target) -> std::io::Result<String> {
    let mut removed = 0;
    edit(&target.settings(), |root| {
        removed += unmerge(root);
        Ok(())
    })?;
    if let Some(path) = target.line_settings() {
        edit(&path, |root| {
            removed += usize::from(unwrap_line(root)?);
            Ok(())
        })?;
    }
    Ok(match removed {
        0 => "not installed".into(),
        n => format!("removed {n} entries"),
    })
}

/// Change a settings file. Returns whether that made a difference.
fn edit(
    path: &Path,
    change: impl FnOnce(&mut Value) -> Result<(), String>,
) -> std::io::Result<bool> {
    let before = read(path)?;
    let mut root = before.clone();
    change(&mut root).map_err(|why| {
        std::io::Error::other(format!("{}: {why}; refusing to change it", path.display()))
    })?;
    let changed = root != before;
    if changed {
        write(path, &root)?;
    }
    Ok(changed)
}

pub fn status(target: Target) -> std::io::Result<String> {
    let root = read(&target.settings())?;
    let events = installed(&root);
    Ok(match events[..] {
        [] => "not installed".into(),
        _ if events.len() < target.events().len()
            || target.reports_limits() == Reports::NotInstalled =>
        {
            "installed by an older version; run `armada hooks install` to update".into()
        }
        _ => {
            let limits = match target.reports_limits() {
                Reports::TurnedOff => "; its status line is off, so usage limits are not known",
                _ => " and usage limits",
            };
            format!("installed for {}{limits}", events.join(", "))
        }
    })
}

/// The settings that make one Claude Code session report, for
/// `claude --settings`, which merges them with the user's own.
pub fn claude_settings(binary: &Path, socket: &Path) -> String {
    let mut root = json!({});
    Target::Claude
        .merge(&mut root, &Target::Claude.command(binary, socket))
        .expect("an empty document has nothing to clash with");
    root.to_string()
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from)
}

fn read(path: &Path) -> std::io::Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(json!({})),
        Ok(text) => serde_json::from_str(&text).map_err(|e| {
            // Whatever is in there is the user's, and a rewrite would lose it.
            std::io::Error::other(format!(
                "{} is not valid JSON ({e}); refusing to change it",
                path.display()
            ))
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e),
    }
}

/// Replace a settings file, keeping a copy of what it said.
fn write(path: &Path, root: &Value) -> std::io::Result<()> {
    // Written through a link rather than over it: people keep these files in a
    // dotfiles repository.
    let path = &std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = serde_json::to_string_pretty(root)?;
    text.push('\n');

    // Aside and then renamed, so that being interrupted cannot leave half a
    // file.
    let tmp = path.with_extension(format!("json.armada-tmp-{}", std::process::id()));
    if path.exists() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        std::fs::copy(path, path.with_extension(format!("json.armada-{stamp}")))?;
        // Copied first so that the replacement has the same permissions.
        std::fs::copy(path, &tmp)?;
    }
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// The hook shim, which lives beside the cockpit binary.
pub fn hook_binary_path() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let binary = lasting(&exe)
        .filter(|path| path.is_file())
        .unwrap_or_else(|| exe.with_file_name("armada-hook"));
    if !binary.is_file() {
        return Err(std::io::Error::other(format!(
            "armada-hook not found next to {}; build it with `cargo build`",
            exe.display()
        )));
    }
    Ok(binary)
}

/// Where Homebrew keeps the shim of whichever version is installed.
///
/// On Linux a program sees itself in the directory of its version, which the
/// next upgrade removes. Agents keep the path they were given for good.
fn lasting(exe: &Path) -> Option<PathBuf> {
    let cellar = exe.ancestors().find(|dir| dir.ends_with("Cellar"))?;
    let formula = exe.strip_prefix(cellar).ok()?.components().next()?;
    let current = cellar.parent()?.join("opt").join(formula);
    Some(current.join("bin/armada-hook"))
}

/// Single-quote a path for the shell that agents run hook commands through.
fn quote(path: &Path) -> String {
    quote_text(&path.to_string_lossy())
}

fn quote_text(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMAND: &str = "'/x/armada-hook' '/tmp/s.sock'";

    #[test]
    fn what_only_a_hook_is_told_stays_out_of_the_status_line() {
        let (binary, socket) = (Path::new("/x/armada-hook"), Path::new("/tmp/s.sock"));
        assert_eq!(shim(binary, socket), COMMAND);
        assert_eq!(
            Target::Agy.command(binary, socket),
            format!("{COMMAND} agy")
        );
    }

    fn theirs() -> Value {
        json!({"matcher":"Bash","hooks":[{"type":"command","command":"/usr/local/bin/graphify hook-guard"}]})
    }

    /// Settings with hooks of the user's own, in each agent's shape.
    fn existing(target: Target) -> Value {
        match target {
            Target::Agy => json!({"theirs": {"Stop": [{"command": "x"}]}}),
            _ => {
                json!({"model": "opus", "hooks": {"PreToolUse": [theirs()], "SessionStart": [theirs()]}})
            }
        }
    }

    #[test]
    fn hooks_name_a_path_that_outlives_a_homebrew_upgrade() {
        let brew = "/home/linuxbrew/.linuxbrew";
        assert_eq!(
            lasting(Path::new(&format!("{brew}/Cellar/armada/0.1.0/bin/armada"))),
            Some(format!("{brew}/opt/armada/bin/armada-hook").into())
        );
        assert_eq!(lasting(Path::new("/opt/homebrew/bin/armada")), None);
        assert_eq!(lasting(Path::new("/x/target/release/armada")), None);
    }

    #[test]
    fn installing_and_removing_leaves_no_trace() {
        for target in Target::ALL {
            let before = existing(target);
            let mut root = before.clone();
            target.merge(&mut root, COMMAND).unwrap();
            assert_eq!(installed(&root).len(), target.events().len());

            let once = root.clone();
            target.merge(&mut root, COMMAND).unwrap();
            assert_eq!(root, once, "installing twice must change nothing");

            assert_eq!(unmerge(&mut root), target.events().len());
            assert_eq!(root.to_string(), before.to_string(), "{target:?}");
        }
    }

    #[test]
    fn a_status_line_is_wrapped_and_put_back() {
        for target in [Target::Claude, Target::Agy] {
            for text in [
                r#"{"model":"opus"}"#,
                r#"{"statusLine":{"type":"","command":"","enabled":true},"a":1}"#,
                r#"{"statusLine":{"type":"command","command":"~/it's \\ \"here\".sh","padding":2},"a":1}"#,
                r#"{"statusLine":{"command":"x","stack_with_default":false}}"#,
            ] {
                let before: Value = serde_json::from_str(text).unwrap();
                let mut root = before.clone();
                wrap_line(&mut root, target, COMMAND).unwrap();
                assert_eq!(line_reports(&root), Reports::Yes);
                assert_eq!(
                    root["statusLine"]["padding"],
                    before["statusLine"]["padding"]
                );
                // What the shim is given is what was there.
                let command = root["statusLine"]["command"].as_str().unwrap();
                let words = crate::spawn::words(command);
                assert_eq!(words[2..4], ["statusline", target.name()]);
                let given: Value = serde_json::from_str(&words[4]).unwrap();
                assert_eq!(given["command"], before["statusLine"]["command"]);
                // agy goes on drawing its own line, unless there was another.
                let own = given["command"].as_str().is_some_and(|c| !c.is_empty());
                let stacked = root["statusLine"]["stack_with_default"] == true;
                assert_eq!(stacked, target == Target::Agy && !own, "{text}");

                let once = root.clone();
                wrap_line(&mut root, target, COMMAND).unwrap();
                assert_eq!(root, once, "installing twice must change nothing");
                assert_eq!(unwrap_line(&mut root), Ok(true));
                assert_eq!(root.to_string(), before.to_string());
                assert_eq!(unwrap_line(&mut root), Ok(false));
            }
        }
    }

    #[test]
    fn a_status_line_that_is_off_or_was_edited_is_left_alone() {
        let mut off = json!({"statusLine": {"command": "x", "enabled": false}});
        let before = off.clone();
        wrap_line(&mut off, Target::Agy, COMMAND).unwrap();
        assert_eq!((line_reports(&off), &off), (Reports::TurnedOff, &before));

        let edited = "'/x/armada-hook' '/tmp/s.sock' statusline claude 'null' | cut -c1-9";
        let mut root = json!({"statusLine": {"command": edited}});
        assert!(wrap_line(&mut root, Target::Claude, COMMAND).is_err());
        assert!(wrap_line(&mut json!({"statusLine": 3}), Target::Claude, COMMAND).is_err());
    }

    #[test]
    fn hooks_already_there_keep_their_positions() {
        // Codex files trust under a position: a hook that moves is untrusted.
        let mut root = existing(Target::Codex);
        Target::Codex.merge(&mut root, COMMAND).unwrap();
        let list = root["hooks"]["PreToolUse"].as_array_mut().unwrap();
        assert_eq!(list[0], theirs());
        list.push(theirs());

        Target::Codex
            .merge(&mut root, "/moved/armada-hook")
            .unwrap();
        let list = root["hooks"]["PreToolUse"].as_array().unwrap();
        assert!(!is_ours(&list[0]) && is_ours(&list[1]) && !is_ours(&list[2]));
        assert_eq!(list[1]["hooks"][0]["command"], "/moved/armada-hook");
    }

    #[test]
    fn agy_is_never_asked_about_a_tool_before_it_runs() {
        // Any reply there that is not a decision counts as permission.
        let mut root = json!({});
        Target::Agy.merge(&mut root, COMMAND).unwrap();
        assert!(!root.to_string().contains("PreToolUse"));
        // It groups the handlers of tool events only.
        assert_eq!(root["armada"]["PostToolUse"][0]["matcher"], "*");
        assert_eq!(root["armada"]["Stop"][0]["command"], COMMAND);
    }

    #[test]
    fn a_file_with_an_unexpected_shape_is_refused() {
        for text in [r#"{"hooks": []}"#, r#"{"hooks": {"Stop": {}}}"#, "[]"] {
            let mut root = serde_json::from_str(text).unwrap();
            assert!(Target::Claude.merge(&mut root, COMMAND).is_err(), "{text}");
        }
    }

    #[test]
    fn a_missing_file_reads_as_empty_and_a_broken_one_is_refused() {
        assert_eq!(
            read(Path::new("/nonexistent-armada/s.json")).unwrap(),
            json!({})
        );

        let p = std::env::temp_dir().join(format!("armada-bad-{}.json", std::process::id()));
        std::fs::write(&p, "{ not json").unwrap();
        let err = read(&p).expect_err("should refuse");
        assert!(err.to_string().contains("refusing to change"));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_linked_file_stays_a_link_and_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("armada-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (real, link) = (dir.join("real.json"), dir.join("link.json"));
        std::fs::write(&real, "{}").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        write(&link, &json!({"a": 1})).unwrap();
        assert!(link.is_symlink());
        assert_eq!(read(&real).unwrap(), json!({"a": 1}));
        let mode = std::fs::metadata(&real).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paths_with_quotes_cannot_break_out_of_the_shell_word() {
        assert_eq!(quote(Path::new("/a/b")), "'/a/b'");
        assert_eq!(quote(Path::new("/it's/here")), r"'/it'\''s/here'");
    }

    #[test]
    fn key_order_survives_a_rewrite() {
        // Reshuffling someone's settings would be a gratuitous diff in a file
        // they may well have in version control.
        let text = r#"{"zebra":1,"model":"opus","alpha":2}"#;
        let v: Value = serde_json::from_str(text).unwrap();
        assert_eq!(v.to_string(), text, "serde_json needs preserve_order");
    }
}
