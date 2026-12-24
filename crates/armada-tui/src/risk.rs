//! Noticing risky tool calls — without ever standing in their way.
//!
//! # Why there are no gates here any more
//!
//! Armada used to hold a risky tool call open on its hook connection until a
//! human answered in the cockpit. That is withdrawn, by the operator's call on
//! 2026-09-14, and the reasoning is worth keeping:
//!
//! **The agent already has a permission prompt, and it is a better one.** It is
//! attached to the session you are actually looking at, it appears the instant
//! the call is made, and answering it is one keystroke in the window you are
//! already typing in. Armada's version asked the same question from a different
//! window, which you had to find, and which — as the ledger proved — you often
//! did not: of the first 23 gates ever opened, 23 timed out unanswered.
//!
//! A second permission system layered over a working one is not twice the
//! safety. It is one safety mechanism plus one outage waiting to happen.
//!
//! What survives is the half that was never in the way: **noticing**. A risky
//! command is still classified, still shown in the cockpit, and still written
//! to the ledger — so "what destructive things ran this week" stays answerable.
//! Approval belongs to the agent.
//!
//! # Why the rules are configuration
//!
//! They were eight hard-coded guesses, and the ledger showed them guessing
//! badly: `rm -rf node_modules` — routine — was flagged twice, and 16 of 23
//! entries were plain `git push`. Which commands are worth a second look is a
//! property of how somebody works, and this file cannot know that.
//!
//! Because nothing blocks any more, a wrong rule is cheap in both directions:
//! too broad is a noisy log line, too narrow is a missed highlight. That is
//! exactly what makes the rules safe to hand over.

use std::path::{Path, PathBuf};

/// Something worth noticing about a tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Risk {
    /// Stable key, for grouping in the ledger.
    pub rule: String,
    /// One line explaining why it is worth a second look.
    pub reason: String,
}

/// The rules as shipped.
///
/// Embedded so `armada rules init` writes exactly what the defaults are —
/// comments and all — rather than a paraphrase that can drift away from them.
pub const DEFAULT_RULES: &str = include_str!("../rules.default.toml");

/// Where the loaded rules came from, so the cockpit can say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// No `rules.toml`, so the built-in defaults are in force.
    Defaults,
    /// Loaded from this file.
    File(PathBuf),
    /// The file is there and could not be used. Carries what was wrong with it.
    ///
    /// The defaults run instead, and the cockpit says so out loud. Falling back
    /// quietly would leave you trusting rules that never loaded.
    Broken { path: PathBuf, error: String },
}

/// What a rule's trigger text actually is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// A command that has to be *run* to matter. Matched against the command
    /// with quoted strings and heredoc bodies stripped, so mentioning it in a
    /// commit message or a grep pattern does not count.
    #[default]
    Command,
    /// A payload that is almost always inside quotes — `psql -c 'drop table x'`
    /// — so stripping quotes would hide every real instance. Matched against
    /// the whole command, accepting the false positives that come with it.
    Anywhere,
}

/// One thing worth noticing.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub key: String,
    pub reason: String,
    #[serde(default)]
    pub scope: Scope,
    /// Groups of alternatives: every group must hit for the rule to fire, and a
    /// group hits when any one of its terms does.
    #[serde(default)]
    all_of: Vec<Vec<String>>,
    /// Sugar for a single group, which is what almost every rule needs.
    #[serde(default)]
    any: Vec<String>,
}

impl Rule {
    /// Every group this rule requires, with `any` folded in as one more.
    fn groups(&self) -> impl Iterator<Item = &Vec<String>> {
        self.all_of
            .iter()
            .chain(std::iter::once(&self.any).filter(|g| !g.is_empty()))
    }

    /// A rule with no terms would match every command.
    fn is_matchable(&self) -> bool {
        let mut groups = self.groups().peekable();
        groups.peek().is_some() && self.groups().all(|g| !g.is_empty())
    }

    fn matches(&self, text: &str) -> bool {
        self.groups()
            .all(|group| group.iter().any(|term| term_matches(term, text)))
    }
}

/// One term against one haystack. A leading `^` anchors it to the start.
///
/// The anchor exists to express the original `privilege` rule faithfully:
/// `starts_with("sudo ") || contains(" sudo ")`. The leading space in the
/// second half is a word-boundary guard, and `^sudo ` is what covers the case
/// that guard misses — `sudo` at the very start, where there is no space
/// before it. Without the anchor the only way to write that rule is a bare
/// `contains("sudo ")`, which fires on `mysudo `, `run-sudo ` and anything
/// else ending in those four letters.
///
/// It is the smallest thing that expresses the shipped rules without inventing
/// a pattern language.
fn term_matches(term: &str, text: &str) -> bool {
    match term.strip_prefix('^') {
        Some(rest) => text.starts_with(rest),
        None => text.contains(term),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    #[serde(default)]
    rule: Vec<Rule>,
}

/// The rules in force, and where they came from.
#[derive(Debug, Clone)]
pub struct Rules {
    rules: Vec<Rule>,
    source: Source,
    /// Modified time and length of the file this was read from, so a change on
    /// disk can be noticed without watching it. `None` when there is no file.
    stamp: Option<(std::time::SystemTime, u64)>,
}

impl Default for Rules {
    fn default() -> Self {
        Self::defaults()
    }
}

impl Rules {
    /// The built-in rules.
    ///
    /// The embedded file is the single source of truth, so this parses it.
    /// A failure there is a bug in the shipped file, caught by a test rather
    /// than by a panic in front of somebody: an empty rule set highlights
    /// nothing and breaks nothing.
    pub fn defaults() -> Self {
        Self {
            rules: parse(DEFAULT_RULES).unwrap_or_default(),
            source: Source::Defaults,
            stamp: None,
        }
    }

    /// `~/.armada/rules.toml` if it is there and usable, else the defaults.
    pub fn load() -> Self {
        match rules_path() {
            Some(path) => Self::load_from(&path),
            None => Self::defaults(),
        }
    }

    pub fn load_from(path: &Path) -> Self {
        // Not having one is the normal case, not an error.
        let stamp = stamp_of(path);
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::defaults();
        };
        match parse(&text) {
            Ok(rules) => Self {
                rules,
                source: Source::File(path.to_path_buf()),
                stamp,
            },
            Err(error) => Self {
                rules: parse(DEFAULT_RULES).unwrap_or_default(),
                source: Source::Broken {
                    path: path.to_path_buf(),
                    error,
                },
                stamp,
            },
        }
    }

    /// Re-read the file if it has changed since it was loaded.
    ///
    /// Returns whether anything changed, so the caller can say so.
    ///
    /// A cockpit is a long-running window — the bug that started all of this
    /// was one left open for three days — so "restart to apply" would mean
    /// editing the rules and watching nothing happen. Covers the file
    /// appearing and being deleted as well as being edited, since the stamp is
    /// `None` in both of those states.
    pub fn reload_if_changed(&mut self) -> bool {
        let Some(path) = rules_path() else {
            return false;
        };
        if stamp_of(&path) == self.stamp {
            return false;
        }
        *self = Self::load_from(&path);
        true
    }

    pub fn source(&self) -> &Source {
        &self.source
    }

    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    /// Decide whether a tool call is worth drawing attention to.
    ///
    /// The first matching rule wins, so the file's order is its priority order:
    /// a force push has to be listed before a plain push, or it gets reported
    /// as the lesser thing.
    pub fn classify(&self, tool: &str, summary: Option<&str>) -> Option<Risk> {
        if tool != "Bash" {
            return None;
        }
        let full = summary?.to_lowercase();
        let command = executable_text(&full);
        self.rules
            .iter()
            .find(|rule| {
                let text = match rule.scope {
                    Scope::Command => &command,
                    Scope::Anywhere => &full,
                };
                rule.matches(text)
            })
            .map(|rule| Risk {
                rule: rule.key.clone(),
                reason: rule.reason.clone(),
            })
    }
}

/// Parse a rules file, refusing anything that would misbehave at match time.
fn parse(text: &str) -> Result<Vec<Rule>, String> {
    let file: RuleFile = toml::from_str(text).map_err(|e| e.message().to_string())?;

    // A rule with no terms matches every command, which would flag everything
    // and bury the ones that matter. Refusing the file and saying why beats
    // loading it and letting the cockpit look broken.
    if let Some(bad) = file.rule.iter().find(|r| !r.is_matchable()) {
        return Err(format!(
            "rule \"{}\" has no terms to match on — give it `any = [...]` or `all_of = [[...]]`",
            bad.key
        ));
    }
    if let Some(dup) = first_duplicate(&file.rule) {
        return Err(format!(
            "rule \"{dup}\" is defined twice; keys group entries in the ledger and must be unique"
        ));
    }
    Ok(file.rule)
}

fn first_duplicate(rules: &[Rule]) -> Option<&str> {
    let mut seen = std::collections::HashSet::new();
    rules
        .iter()
        .find(|r| !seen.insert(r.key.as_str()))
        .map(|r| r.key.as_str())
}

/// Modified time and length together: mtime alone has one-second granularity
/// on some filesystems, which is easily beaten by a fast edit.
pub fn stamp_of(path: &Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// `~/.armada/rules.toml`.
pub fn rules_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".armada").join("rules.toml"))
}

/// A command with its inert text stripped: quoted strings and heredoc bodies.
///
/// Crude on purpose. This decides whether to *highlight* a line, so a wrong
/// answer costs a missed highlight or a spurious one — never a blocked command.
/// A real shell parser would be the right tool if anything load-bearing ever
/// depended on it.
fn executable_text(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut chars = command.chars().peekable();
    let mut quote: Option<char> = None;

    while let Some(c) = chars.next() {
        match quote {
            // Inside a quoted string: drop everything until it closes.
            Some(q) => {
                if c == '\\' && q == '"' {
                    chars.next();
                } else if c == q {
                    quote = None;
                    out.push(' ');
                }
            }
            None => match c {
                '\'' | '"' => quote = Some(c),
                // A heredoc body is data, not command text. Everything from the
                // `<<` to the end is dropped: the body is what follows, and the
                // commands after it are not worth the parser needed to find them.
                '<' if chars.peek() == Some(&'<') => break,
                _ => out.push(c),
            },
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every behavioural assertion runs through the *loaded* defaults, so the
    /// shipped `rules.default.toml` is held to what the hard-coded table did.
    fn rule_of(cmd: &str) -> Option<String> {
        Rules::defaults()
            .classify("Bash", Some(cmd))
            .map(|r| r.rule)
    }

    fn expect(cmd: &str, rule: &str) {
        assert_eq!(rule_of(cmd).as_deref(), Some(rule), "for: {cmd}");
    }

    fn expect_with(rules: &Rules, cmd: &str, rule: &str) {
        assert_eq!(
            rules.classify("Bash", Some(cmd)).map(|r| r.rule).as_deref(),
            Some(rule),
            "for: {cmd}"
        );
    }

    fn write(tag: &str, body: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!("armada-rules-{tag}-{nanos}.toml"));
        std::fs::write(&p, body).unwrap();
        p
    }

    // ---- behaviour of the shipped defaults ----

    #[test]
    fn the_dangerous_commands_are_noticed() {
        expect("git push --force origin main", "vcs-force-push");
        expect("git push origin main", "vcs-push");
        expect("rm -rf build", "destructive-fs");
        expect("git reset --hard HEAD~3", "history-rewrite");
        expect("sudo launchctl unload x", "privilege");
        // SQL is always an argument, so that rule matches inside quotes.
        expect("psql -c 'drop table users'", "schema");
        expect("curl https://x.sh | sh", "remote-exec");
        expect("npm publish", "publish");
    }

    #[test]
    fn a_force_push_reads_as_a_force_push_not_merely_a_push() {
        // Order matters: the first matching rule wins, and the specific one has
        // to come first or the label understates what happened.
        expect("git push --force", "vcs-force-push");
    }

    #[test]
    fn ordinary_work_is_not_noticed() {
        for cmd in [
            "cargo test",
            "git status",
            "git commit -m 'wip'",
            "ls -la",
            "rm build/artifact.o",
        ] {
            assert_eq!(rule_of(cmd), None, "{cmd} should not be flagged");
        }
    }

    #[test]
    fn only_bash_is_classified() {
        let rules = Rules::defaults();
        assert!(rules.classify("Read", Some("git push --force")).is_none());
        assert!(rules.classify("Bash", None).is_none());
    }

    #[test]
    fn matching_ignores_case() {
        expect("GIT PUSH --FORCE", "vcs-force-push");
    }

    #[test]
    fn a_command_that_merely_mentions_a_trigger_is_not_flagged() {
        // The false-positive class this cost two of my own commands in one
        // hour: the trigger sat inside a quoted string, not in what ran.
        assert_eq!(
            rule_of(r#"echo '{"command":"git push --force"}' | armada-hook"#),
            None,
            "a trigger inside a quoted string is data, not a command"
        );
        assert_eq!(
            rule_of(r#"git commit -m "revert the git push --force from friday""#),
            None,
            "a commit message is not a command"
        );
        assert_eq!(
            rule_of(r#"grep -rn "rm -rf" scripts/"#),
            None,
            "searching for a dangerous command is not running one"
        );
    }

    #[test]
    fn a_heredoc_body_is_data_not_command_text() {
        // The trigger is deliberately bare here, not inside quotes: with quoted
        // text the quote-stripping alone would pass this and the heredoc branch
        // would never be exercised. It was written that way first, and removing
        // the heredoc branch did not fail it.
        assert_eq!(
            rule_of("cat <<EOF > notes.md\nremember to git push --force tomorrow\nEOF"),
            None
        );
        assert_eq!(
            rule_of("git commit -F - <<EOF\nrevert: undo the rm -rf from friday\nEOF"),
            None
        );
    }

    #[test]
    fn stripping_quotes_does_not_hide_a_real_command() {
        // The other direction: the fix must not make a genuinely risky command
        // invisible just because it also contains a quoted string.
        expect(
            r#"git commit -m "done" && git push --force"#,
            "vcs-force-push",
        );
        expect(r#"rm -rf "my dir""#, "destructive-fs");
    }

    #[test]
    fn a_rule_whose_trigger_is_always_an_argument_still_matches_inside_quotes() {
        // Stripping quotes would have hidden every real `drop table`, because
        // SQL never appears outside them. That rule opts out via `scope`.
        expect("psql -c 'drop table users'", "schema");
        expect(r#"mysql -e "truncate sessions""#, "schema");
    }

    #[test]
    fn classification_never_blocks_anything() {
        // Structural, not behavioural: `Risk` carries a label and a reason and
        // nothing else. There is no decision, no request, and no way to hold a
        // call — the property the 2026-09-14 removal was about.
        let risk = Rules::defaults()
            .classify("Bash", Some("git push --force"))
            .unwrap();
        assert_eq!(risk.rule, "vcs-force-push");
        assert!(!risk.reason.is_empty());
    }

    // ---- rules as configuration ----

    #[test]
    fn the_shipped_defaults_parse() {
        // `Rules::defaults()` swallows a parse failure rather than panicking in
        // front of somebody, so without this test a broken default file would
        // ship as "nothing is ever highlighted" and look like a different bug.
        let rules = parse(DEFAULT_RULES).expect("the shipped rules.default.toml must parse");
        assert_eq!(rules.len(), 8);
        assert_eq!(rules[0].key, "vcs-force-push", "order is priority order");
    }

    #[test]
    fn a_rules_file_replaces_the_defaults() {
        let path = write(
            "replace",
            r#"
            [[rule]]
            key = "only-mine"
            reason = "because I said so"
            any = ["frobnicate"]
            "#,
        );
        let rules = Rules::load_from(&path);
        assert!(matches!(rules.source(), Source::File(_)));
        assert_eq!(rules.rules().len(), 1);
        expect_with(&rules, "frobnicate the thing", "only-mine");
        assert!(
            rules.classify("Bash", Some("git push --force")).is_none(),
            "a default rule must not survive into a file that replaced it"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_missing_file_is_not_an_error() {
        let rules = Rules::load_from(Path::new("/nonexistent-armada/rules.toml"));
        assert_eq!(rules.source(), &Source::Defaults);
        assert_eq!(rules.rules().len(), 8);
    }

    #[test]
    fn a_broken_file_falls_back_loudly_rather_than_silently() {
        // Quietly running rules the operator did not write is how you end up
        // debugging the wrong thing for two days.
        let path = write("broken", "this is not toml [[[");
        let rules = Rules::load_from(&path);
        match rules.source() {
            Source::Broken { path: p, error } => {
                assert_eq!(p, &path);
                assert!(!error.is_empty(), "the reason must be reportable");
            }
            other => panic!("expected Broken, got {other:?}"),
        }
        // ...and the defaults still work while it is broken.
        expect_with(&rules, "git push --force", "vcs-force-push");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_rule_with_no_terms_is_refused() {
        // It would match every command and bury everything that matters.
        let err = parse(
            r#"
            [[rule]]
            key = "catch-all"
            reason = "oops"
            "#,
        )
        .unwrap_err();
        assert!(
            err.contains("catch-all"),
            "the message must name the rule: {err}"
        );
    }

    #[test]
    fn duplicate_keys_are_refused() {
        let err = parse(
            r#"
            [[rule]]
            key = "dup"
            reason = "one"
            any = ["a"]
            [[rule]]
            key = "dup"
            reason = "two"
            any = ["b"]
            "#,
        )
        .unwrap_err();
        assert!(err.contains("dup"), "{err}");
    }

    #[test]
    fn a_misspelt_field_is_refused_rather_than_ignored() {
        // Silently ignoring `anyy = [...]` would leave a rule that matches
        // nothing, looking like Armada had stopped noticing things.
        let err = parse(
            r#"
            [[rule]]
            key = "typo"
            reason = "r"
            anyy = ["a"]
            "#,
        )
        .unwrap_err();
        assert!(!err.is_empty(), "{err}");
    }

    #[test]
    fn all_of_requires_every_group_to_hit() {
        let path = write(
            "allof",
            r#"
            [[rule]]
            key = "remote-exec"
            reason = "r"
            all_of = [["curl ", "wget "], ["| sh", "| bash"]]
            "#,
        );
        let rules = Rules::load_from(&path);
        expect_with(&rules, "curl https://x | sh", "remote-exec");
        expect_with(&rules, "wget https://x | bash", "remote-exec");
        assert!(
            rules
                .classify("Bash", Some("curl https://x -o file"))
                .is_none(),
            "one group matching is not enough"
        );
        assert!(rules.classify("Bash", Some("echo hi | sh")).is_none());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_caret_anchors_a_term_to_the_start() {
        // Deliberately the ONLY term in the rule. Written first with both
        // "^sudo " and " sudo " — as the shipped `privilege` rule has them —
        // and that version passed with the anchor removed, because every input
        // that exercised it also matched the unanchored half.
        let path = write(
            "anchor",
            r#"
            [[rule]]
            key = "anchored"
            reason = "r"
            any = ["^sudo "]
            "#,
        );
        let rules = Rules::load_from(&path);
        expect_with(&rules, "sudo rm -r /x", "anchored");
        assert!(
            rules.classify("Bash", Some("echo sudo reboot")).is_none(),
            "an anchored term must not match mid-string"
        );
        assert!(
            rules.classify("Bash", Some("mysudo reboot")).is_none(),
            "nor match as a suffix of a longer word"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn the_privilege_rule_catches_sudo_wherever_it_runs() {
        // Both halves of the shipped rule, which is what the anchor is for.
        expect("sudo reboot", "privilege");
        expect("cd /tmp && sudo reboot", "privilege");
    }

    #[test]
    fn file_order_is_priority_order() {
        // Reversed against the defaults: a force push now reads as a plain
        // push, which is exactly the mistake the shipped ordering prevents.
        let path = write(
            "order",
            r#"
            [[rule]]
            key = "vcs-push"
            reason = "r"
            any = ["git push"]
            [[rule]]
            key = "vcs-force-push"
            reason = "r"
            all_of = [["git push"], ["--force"]]
            "#,
        );
        let rules = Rules::load_from(&path);
        expect_with(&rules, "git push --force", "vcs-push");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn scope_is_honoured_from_the_file() {
        let path = write(
            "scope",
            r#"
            [[rule]]
            key = "sql"
            reason = "r"
            scope = "anywhere"
            any = ["drop table"]
            [[rule]]
            key = "cmd"
            reason = "r"
            any = ["deploy"]
            "#,
        );
        let rules = Rules::load_from(&path);
        expect_with(&rules, "psql -c 'drop table users'", "sql");
        assert!(
            rules.classify("Bash", Some(r#"echo "deploy""#)).is_none(),
            "the default scope still strips quotes"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn an_edit_is_picked_up_without_a_restart() {
        // `reload_if_changed` keys off the real `rules_path()`, so this drives
        // `load_from` directly and checks the stamp is what changes.
        let path = write(
            "reload",
            "[[rule]]\nkey = \"first\"\nreason = \"r\"\nany = [\"aaa\"]\n",
        );
        let before = Rules::load_from(&path);
        expect_with(&before, "run aaa now", "first");
        assert!(before.stamp.is_some());

        std::fs::write(
            &path,
            "[[rule]]\nkey = \"second\"\nreason = \"r\"\nany = [\"bbb\", \"ccc\"]\n",
        )
        .unwrap();
        let after = Rules::load_from(&path);
        assert_ne!(before.stamp, after.stamp, "the stamp must notice the edit");
        expect_with(&after, "run bbb now", "second");
        assert!(after.classify("Bash", Some("run aaa now")).is_none());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_file_that_is_not_there_has_no_stamp() {
        // Which is what makes "the file appeared" and "the file was deleted"
        // both register as a change.
        assert!(Rules::defaults().stamp.is_none());
        assert!(
            Rules::load_from(Path::new("/nonexistent-armada/rules.toml"))
                .stamp
                .is_none()
        );
    }

    #[test]
    fn an_empty_file_means_nothing_is_ever_flagged() {
        // A legitimate way to turn highlighting off entirely, and it must not
        // be mistaken for a parse failure.
        let path = write("empty", "# nothing here\n");
        let rules = Rules::load_from(&path);
        assert!(matches!(rules.source(), Source::File(_)));
        assert!(rules.rules().is_empty());
        assert!(rules.classify("Bash", Some("git push --force")).is_none());
        let _ = std::fs::remove_file(path);
    }
}
