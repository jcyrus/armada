//! Putting text on the clipboard.

use std::io::{Result, Write};
use std::process::{Command, Stdio};

/// Programs that do it, best first.
const HELPERS: &[&[&str]] = if cfg!(target_os = "macos") {
    &[&["pbcopy"]]
} else {
    &[
        &["wl-copy"],
        &["xclip", "-selection", "clipboard"],
        &["xsel", "--input", "--clipboard"],
    ]
};

/// Hand the text to a program on this machine. Returns whether one took it.
///
/// Over SSH none is asked: the clipboard they reach is not the one in front of
/// whoever is typing.
pub fn copy(text: &str) -> bool {
    let remote = ["SSH_CONNECTION", "SSH_TTY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()));
    !remote && HELPERS.iter().any(|helper| give(helper, text).is_ok())
}

fn give(helper: &[&str], text: &str) -> Result<()> {
    let mut child = Command::new(helper[0])
        .args(&helper[1..])
        // Without a locale pbcopy takes the text for something other than UTF-8.
        .env("LC_CTYPE", "UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // The pipe is closed before waiting, or the helper would wait as well.
    let written = match child.stdin.take() {
        Some(mut stdin) => stdin.write_all(text.as_bytes()),
        None => Ok(()),
    };
    let status = child.wait()?;
    written?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("the clipboard was not reached"))
    }
}

/// What asks the terminal itself to do it (OSC 52). Terminals do not say
/// whether they did.
pub fn request(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", base64(text.as_bytes()))
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let at = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let bits = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                DIGITS[(bits >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_terminal_is_asked_in_base64() {
        for (text, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("你好\n", "5L2g5aW9Cg=="),
        ] {
            assert_eq!(request(text), format!("\x1b]52;c;{encoded}\x07"));
        }
    }
}
