use std::process::{Command, Stdio};

/// Send a desktop notification, if the platform offers one.
///
/// Fire-and-forget by design: this runs on the render loop, and a notification
/// that is late, dropped, or unsupported matters far less than a cockpit that
/// stutters. Every failure is silent — there is nothing the user could do about
/// `osascript` being unavailable, and saying so in the status bar would be
/// noise where the actual message should go.
pub fn send(title: &str, body: &str) {
    let _ = spawn(title, body);
}

#[cfg(target_os = "macos")]
fn spawn(title: &str, body: &str) -> std::io::Result<()> {
    // AppleScript string literals take double quotes and backslash escapes.
    let script = format!(
        r#"display notification "{}" with title "{}""#,
        escape(body),
        escape(title)
    );
    Command::new("osascript")
        .arg("-e")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn spawn(title: &str, body: &str) -> std::io::Result<()> {
    Command::new("notify-send")
        .arg(title)
        .arg(body)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

/// Neutralise quotes and backslashes so a message cannot break out of the
/// script literal it is interpolated into.
#[allow(dead_code)]
fn escape(s: &str) -> String {
    s.replace('\\', r"\\")
        .replace('"', "\\\"")
        // CRLF first, so a Windows line ending does not become two spaces.
        .replace("\r\n", " ")
        .replace(['\n', '\r'], " ")
}

/// Trim a message to something a notification bubble will actually show.
pub fn summarise(text: &str, max: usize) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let line = line.trim();
    if line.chars().count() <= max {
        return line.to_string();
    }
    let kept: String = line.chars().take(max.saturating_sub(1)).collect();
    format!("{kept}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_and_backslashes_cannot_escape_the_script_literal() {
        assert_eq!(escape(r#"say "hi""#), r#"say \"hi\""#);
        assert_eq!(escape(r"a\b"), r"a\\b");
    }

    #[test]
    fn newlines_become_spaces() {
        // A notification is one line; an embedded newline would truncate it.
        assert_eq!(escape("a\nb\r\nc"), "a b c");
    }

    #[test]
    fn summaries_take_the_first_non_empty_line() {
        assert_eq!(summarise("\n\n  hello  \nworld", 40), "hello");
    }

    #[test]
    fn long_summaries_are_trimmed() {
        assert_eq!(summarise("abcdefghij", 5), "abcd…");
        assert_eq!(summarise("你好世界你好", 3), "你好…");
    }

    #[test]
    fn an_empty_message_summarises_to_nothing() {
        assert_eq!(summarise("", 10), "");
        assert_eq!(summarise("   \n  ", 10), "");
    }
}
