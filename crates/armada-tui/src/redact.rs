//! Taking credentials out of a command before it is written to disk.
//!
//! Best effort, and it leans towards hiding too much: a log line missing a
//! harmless value is a nuisance, one holding a password is a leak.

const HIDDEN: &str = "[redacted]";

/// Token prefixes issued by common services, recognisable wherever they appear.
const TOKEN_PREFIXES: &[&str] = &[
    "sk-",
    "ghp_",
    "gho_",
    "ghs_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "AKIA",
    "AIza",
    "eyJ",
];

/// `command` with anything that looks like a credential replaced.
pub fn redact(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut rest = command;
    // The name just read, while it could still turn out to name a secret.
    let mut hide_next = false;

    while let Some(c) = rest.chars().next() {
        // Decided before looking at what kind of character this is: a password may
        // well begin with punctuation.
        if hide_next && !matches!(c, '=' | ':' | ' ' | '"' | '\'' | '\\') {
            let word = &rest[..rest.find(|c| !is_word(c)).unwrap_or(rest.len())];
            let after = &rest[word.len()..];
            // `Authorization: Bearer <token>`: the scheme is not the secret.
            if ["bearer", "basic", "token"].contains(&word.to_lowercase().as_str())
                && after.starts_with(' ')
            {
                out.push_str(word);
                rest = after;
                continue;
            }
            // The value runs to its closing quote if it was opened by one,
            // since a password may hold any punctuation at all.
            let end = match out.chars().last() {
                Some(q @ ('"' | '\'')) => rest.find(q),
                _ => rest.find(|c: char| c.is_whitespace() || matches!(c, ';' | '"' | '\'')),
            }
            .unwrap_or(rest.len());
            out.push_str(HIDDEN);
            rest = &rest[end..];
            hide_next = false;
            continue;
        }

        if !is_word(c) {
            // `scheme://user:password@host`
            if let Some(after) = rest.strip_prefix("://") {
                out.push_str("://");
                rest = after;
                let authority = &after[..after.find(is_authority_end).unwrap_or(after.len())];
                if let Some(at) = authority.rfind('@')
                    && let Some(colon) = authority[..at].find(':')
                {
                    out.push_str(&authority[..=colon]);
                    out.push_str(HIDDEN);
                    rest = &after[at..];
                }
                continue;
            }
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }

        let word = &rest[..rest.find(|c| !is_word(c)).unwrap_or(rest.len())];
        let after = &rest[word.len()..];

        if TOKEN_PREFIXES
            .iter()
            .any(|p| word.starts_with(p) && word.len() >= p.len() + 12)
        {
            out.push_str(HIDDEN);
        } else {
            out.push_str(word);
            // A flag may be followed by a space; a bare name needs `=` or `:`,
            // or every sentence mentioning a password would lose a word.
            let joined = after
                .trim_start_matches(['"', '\'', '\\'])
                .starts_with(['=', ':']);
            hide_next = names_a_secret(word)
                && (joined || (word.starts_with("--") && after.starts_with(' ')))
                || word.eq_ignore_ascii_case("bearer") && after.starts_with(' ');
        }
        rest = after;
    }
    out
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn is_authority_end(c: char) -> bool {
    c.is_whitespace() || matches!(c, '/' | '"' | '\'' | '?' | '#')
}

fn names_a_secret(name: &str) -> bool {
    name.to_lowercase().split(['_', '-', '.']).any(|part| {
        [
            "password",
            "passwd",
            "passphrase",
            "token",
            "secret",
            "apikey",
        ]
        .iter()
        .any(|s| part.ends_with(s))
            || ["key", "pass", "pat", "credentials", "authorization"].contains(&part)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_hidden_and_the_command_stays_readable() {
        for (input, expected) in [
            (
                "PGPASSWORD=hunter2 psql -c 'drop table x'",
                "PGPASSWORD=[redacted] psql -c 'drop table x'",
            ),
            (
                "export API_KEY='a b;c' && run",
                "export API_KEY='[redacted]' && run",
            ),
            ("DB_PASSWORD=p$w/x@1 go", "DB_PASSWORD=[redacted] go"),
            ("DB_PASSWORD=\"$x!y\" go", "DB_PASSWORD=\"[redacted]\" go"),
            (
                "tool --token abc123 --force",
                "tool --token [redacted] --force",
            ),
            (
                "tool --client-secret=abc --force",
                "tool --client-secret=[redacted] --force",
            ),
            (
                "curl -H 'Authorization: Bearer abc.def' x.io",
                "curl -H 'Authorization: Bearer [redacted]' x.io",
            ),
            (
                "curl -d '{\"password\": \"hunter2\"}'",
                "curl -d '{\"password\": \"[redacted]\"}'",
            ),
            (
                "psql postgres://me:hunter2@db/app",
                "psql postgres://me:[redacted]@db/app",
            ),
            ("echo ghp_abcdefghijklmnop1234", "echo [redacted]"),
        ] {
            assert_eq!(redact(input), expected);
        }
    }

    #[test]
    fn a_value_starting_with_punctuation_is_still_hidden() {
        for input in [
            "PASSWORD=$ecret1 x",
            "PASSWORD=!hunter2 x",
            "PASSWORD='@hunter2' x",
        ] {
            let out = redact(input);
            assert!(!out.contains("hunter2") && !out.contains("ecret1"), "{out}");
            assert!(out.ends_with(" x"), "{out}");
        }
    }

    #[test]
    fn ordinary_commands_are_untouched() {
        for c in [
            "git push --force origin main",
            "rm -rf ./target && cargo build",
            "git clone https://github.com/a/b.git",
            "git clone git@github.com:a/b.git",
            "echo reset the password please",
            "monkey=1 hotkey=2 run",
            "sudo rm /etc/x; echo \"héllo 你好\"",
        ] {
            assert_eq!(redact(c), c);
        }
    }
}
