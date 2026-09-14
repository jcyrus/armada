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

/// Something worth noticing about a tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Risk {
    /// Stable key, for grouping in the ledger.
    pub rule: &'static str,
    /// One line explaining why it is worth a second look.
    pub reason: &'static str,
}

/// One thing worth noticing.
struct Rule {
    key: &'static str,
    reason: &'static str,
    /// Which text to match against. Most rules name a command, so they look at
    /// the command only; a few name a payload that is always an argument.
    scope: Scope,
    matches: fn(&str) -> bool,
}

/// What a rule's trigger text actually is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// A command that has to be *run* to matter. Matched against the command
    /// with quoted strings and heredoc bodies stripped, so mentioning it in a
    /// commit message or a grep pattern does not count.
    Command,
    /// A payload that is almost always inside quotes — `psql -c 'drop table x'`
    /// — so stripping quotes would hide every real instance. Matched against
    /// the whole command, accepting the false positives that come with it.
    Anywhere,
}

/// Ordered most specific first, because the first match wins: a force push
/// should read as a force push, not merely as a push.
const RULES: &[Rule] = &[
    Rule {
        key: "vcs-force-push",
        scope: Scope::Command,
        reason: "force-pushes rewrite history other people may have",
        matches: |t| t.contains("git push") && (t.contains("--force") || t.contains(" -f")),
    },
    Rule {
        key: "vcs-push",
        scope: Scope::Command,
        reason: "pushes are visible to everyone else immediately",
        matches: |t| t.contains("git push"),
    },
    Rule {
        key: "destructive-fs",
        scope: Scope::Command,
        reason: "recursive deletion cannot be undone",
        matches: |t| t.contains("rm -rf") || t.contains("rm -fr"),
    },
    Rule {
        key: "history-rewrite",
        scope: Scope::Command,
        reason: "rewrites or discards committed work",
        matches: |t| {
            t.contains("git reset --hard")
                || t.contains("git clean -")
                || t.contains("git rebase")
                || t.contains("git checkout --")
        },
    },
    Rule {
        key: "privilege",
        scope: Scope::Command,
        reason: "runs as another user",
        matches: |t| t.starts_with("sudo ") || t.contains(" sudo "),
    },
    Rule {
        key: "schema",
        scope: Scope::Anywhere,
        reason: "changes or drops data a migration cannot restore",
        matches: |t| {
            t.contains("drop table") || t.contains("drop database") || t.contains("truncate ")
        },
    },
    Rule {
        key: "remote-exec",
        scope: Scope::Command,
        reason: "executes code fetched from the network",
        matches: |t| {
            (t.contains("curl ") || t.contains("wget "))
                && (t.contains("| sh") || t.contains("| bash"))
        },
    },
    Rule {
        key: "publish",
        scope: Scope::Command,
        reason: "publishes to a registry the world can install from",
        matches: |t| {
            t.contains("npm publish") || t.contains("cargo publish") || t.contains("pnpm publish")
        },
    },
];

/// Decide whether a tool call is worth drawing attention to.
///
/// Deliberately narrow. Flagging everything is the same as flagging nothing.
///
/// Matching runs against the command with quoted strings and heredoc bodies
/// removed, so a command is judged on what it *runs*, not on what it mentions.
/// Without that, a commit message, a grep pattern or a JSON payload containing
/// "git push" was enough — which happened twice in one hour on this machine.
pub fn classify(tool: &str, summary: Option<&str>) -> Option<Risk> {
    if tool != "Bash" {
        return None;
    }
    let full = summary?.to_lowercase();
    let command = executable_text(&full);
    RULES
        .iter()
        .find(|rule| {
            let text = match rule.scope {
                Scope::Command => &command,
                Scope::Anywhere => &full,
            };
            (rule.matches)(text)
        })
        .map(|rule| Risk {
            rule: rule.key,
            reason: rule.reason,
        })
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

    fn rule_of(cmd: &str) -> Option<&'static str> {
        classify("Bash", Some(cmd)).map(|r| r.rule)
    }

    #[test]
    fn the_dangerous_commands_are_noticed() {
        assert_eq!(
            rule_of("git push --force origin main"),
            Some("vcs-force-push")
        );
        assert_eq!(rule_of("git push origin main"), Some("vcs-push"));
        assert_eq!(rule_of("rm -rf build"), Some("destructive-fs"));
        assert_eq!(rule_of("git reset --hard HEAD~3"), Some("history-rewrite"));
        assert_eq!(rule_of("sudo launchctl unload x"), Some("privilege"));
        // SQL is always an argument, so this rule deliberately matches the
        // whole command including quoted text.
        assert_eq!(rule_of("psql -c 'drop table users'"), Some("schema"));
        assert_eq!(rule_of("curl https://x.sh | sh"), Some("remote-exec"));
        assert_eq!(rule_of("npm publish"), Some("publish"));
    }

    #[test]
    fn a_force_push_reads_as_a_force_push_not_merely_a_push() {
        // Order matters: the first matching rule wins, and the specific one
        // has to come first or the label understates what happened.
        assert_eq!(rule_of("git push --force"), Some("vcs-force-push"));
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
        assert!(classify("Read", Some("git push --force")).is_none());
        assert!(classify("Bash", None).is_none());
    }

    #[test]
    fn matching_ignores_case() {
        assert_eq!(rule_of("GIT PUSH --FORCE"), Some("vcs-force-push"));
    }

    #[test]
    fn a_command_that_merely_mentions_a_trigger_is_not_flagged() {
        // The false-positive class this cost two of my own commands in one
        // hour: the trigger text sat inside a quoted string, not in the
        // command being run.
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
        // The trigger is deliberately bare here, not inside quotes: with
        // quoted text the quote-stripping alone would pass this and the
        // heredoc branch would never be exercised. It was written that way
        // first, and removing the heredoc branch did not fail it.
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
        assert_eq!(
            rule_of(r#"git commit -m "done" && git push --force"#),
            Some("vcs-force-push")
        );
        assert_eq!(rule_of(r#"rm -rf "my dir""#), Some("destructive-fs"));
    }

    #[test]
    fn a_rule_whose_trigger_is_always_an_argument_still_matches_inside_quotes() {
        // The trade-off in stripping quotes: it would have hidden every real
        // `drop table`, because SQL never appears outside them. That rule opts
        // out of stripping and accepts the false positives instead.
        assert_eq!(rule_of("psql -c 'drop table users'"), Some("schema"));
        assert_eq!(rule_of(r#"mysql -e "truncate sessions""#), Some("schema"));
    }

    #[test]
    fn classification_never_blocks_anything() {
        // Structural, not behavioural: `Risk` carries a label and a reason and
        // nothing else. There is no decision, no request, and no way to hold a
        // call — which is the property the 2026-09-14 removal was about.
        let risk = classify("Bash", Some("git push --force")).unwrap();
        assert_eq!(risk.rule, "vcs-force-push");
        assert!(!risk.reason.is_empty());
    }
}
