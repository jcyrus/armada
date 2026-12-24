//! Telling from its screen that an agent is asking something.
//!
//! Not every agent says so: `agy` offers no safe way to be told, and Codex says
//! nothing until its hooks are trusted. Their transcripts just stop, which
//! looks the same as a command that takes long. On screen it does not: they all
//! ask by offering a numbered list with a cursor in it.
//!
//! It remains a guess, and is shown as one.

/// How far up from the bottom a question may be.
const NEAR_THE_END: usize = 16;

/// What the screen asks, if it ends in a list to choose from.
pub fn question(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let lines = &lines[lines.len().saturating_sub(NEAR_THE_END)..];

    let options: Vec<(usize, Choice)> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| Some((i, choice(line)?)))
        .collect();
    // The last list on screen, if there are several.
    let first = options.iter().rposition(|(_, c)| c.number == 1)?;
    let list = &options[first..];
    let counts_up = list.iter().zip(1..).all(|((_, c), n)| c.number == n);
    let cursors = list.iter().filter(|(_, c)| c.chosen).count();
    if list.len() < 2 || !counts_up || cursors != 1 {
        return None;
    }
    let before = list[0].0.checked_sub(1).map(|i| lines[i]);
    let asks = before.filter(|line| line.chars().any(char::is_alphabetic));
    Some(asks.unwrap_or("a choice").to_string())
}

struct Choice {
    number: u32,
    /// Whether the cursor is on it.
    chosen: bool,
}

fn choice(line: &str) -> Option<Choice> {
    let rest = line.strip_prefix(['>', '❯', '›']);
    let (number, text) = rest.unwrap_or(line).trim_start().split_once(". ")?;
    (!text.trim().is_empty()).then_some(Choice {
        number: number.parse().ok()?,
        chosen: rest.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_with_a_cursor_in_it_is_a_question() {
        let agy = "  git commit -m x\n\nRun this command?\n> 1. Yes, run command\n  \
                   2. Yes, and always allow\n  3. Yes, for commands that start with 'git\n  add'\n  \
                   4. No, cancel\n\n  \u{2191}/\u{2193} Navigate\nesc to cancel   auto";
        assert_eq!(question(agy).as_deref(), Some("Run this command?"));
        let moved = "Would you like to run it?\n\n  1. Yes\n\u{203a} 2. No\n";
        assert_eq!(
            question(moved).as_deref(),
            Some("Would you like to run it?")
        );
        assert_eq!(question("\u{276f} 1. a\n2. b").as_deref(), Some("a choice"));
    }

    #[test]
    fn a_list_in_an_answer_is_not() {
        for screen in [
            "",
            "Steps:\n1. Build\n2. Test\n> ",
            "> 1. only one",
            "Quoted:\n> 1. Build\n> 2. Test",
            "> 1. x\n3. y",
        ] {
            assert_eq!(question(screen), None, "{screen}");
        }
        let long_ago = format!("Sure?\n> 1. Yes\n2. No\n{}", "more\n".repeat(20));
        assert_eq!(question(&long_ago), None);
    }
}
