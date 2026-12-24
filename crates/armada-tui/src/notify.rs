//! Telling you on the desktop, when you are not looking at the cockpit.

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::fleet::Selection;
use crate::redact::redact;
use crate::timeline::Kind;

/// The end of one turn can be learnt twice, from a hook and from the
/// transcript. It is told once.
const SAME_NEWS: Duration = Duration::from_secs(10);

/// As much as a notification shows.
const LENGTH: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// How long without a keystroke before you are taken to be away. Until
    /// then the fleet says the same thing, louder.
    pub after: Duration,
    pub asks: bool,
    pub finished: bool,
    /// Agents to stay quiet about.
    pub mute: Vec<&'static str>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            after: Duration::from_secs(30),
            asks: true,
            finished: true,
            mute: Vec::new(),
        }
    }
}

/// Something that happened to a session.
pub struct News<'a> {
    pub kind: Kind,
    pub key: &'a Selection,
    pub label: &'a str,
    pub agent: &'a str,
    /// The directory it works in, if that is not its label already.
    pub project: Option<&'a str>,
    /// Whether it said so, rather than seeming to.
    pub observed: bool,
    pub note: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Message {
    pub title: String,
    pub subtitle: String,
    pub body: String,
}

#[derive(Default)]
pub struct Notifier {
    last: HashMap<Selection, (Kind, Instant)>,
}

impl Notifier {
    /// What to say about `news` to somebody who last typed `quiet` ago, if
    /// anything.
    pub fn message(&mut self, on: &Settings, news: &News, quiet: Duration) -> Option<Message> {
        let wanted = match news.kind {
            Kind::Asked => on.asks,
            Kind::Finished => on.finished,
            _ => false,
        };
        if !wanted || quiet < on.after || on.mute.contains(&news.agent) {
            return None;
        }
        let now = Instant::now();
        self.last
            .retain(|_, (_, at)| now.duration_since(*at) < SAME_NEWS);
        if self.last.get(news.key).is_some_and(|l| l.0 == news.kind) {
            return None;
        }
        self.last.insert(news.key.clone(), (news.kind, now));

        let does = match (news.kind, news.observed) {
            (Kind::Finished, _) => "has finished",
            (_, true) => "needs you",
            (_, false) => "seems to need you",
        };
        let mut subtitle = format!("{} {does}", news.agent);
        if let Some(project) = news.project {
            subtitle += &format!(" in {project}");
        }
        Some(Message {
            title: news.label.to_string(),
            subtitle,
            body: summarise(&redact(news.note), LENGTH),
        })
    }
}

/// Send a desktop notification, if the platform offers one.
///
/// Fire-and-forget by design: a notification that is late, dropped, or
/// unsupported matters far less than a cockpit that stutters, and there is
/// nothing the user could do about it.
pub fn send(message: Message) {
    std::thread::spawn(move || deliver(&message));
}

/// The same, waiting to hear whether it could be handed over. That it is shown
/// is up to the system's settings.
pub fn deliver(message: &Message) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        use crate::sender;

        let lines = [&message.title, &message.subtitle, &message.body].map(String::as_str);
        let dir = std::path::Path::new(&home).join(".armada");
        if sender::app(&dir)
            .and_then(|app| sender::show(&app, lines))
            .is_ok()
        {
            return Ok(());
        }
    }
    let status = command(message)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(status.to_string()))
    }
}

/// For when Armada's own app cannot be made. The text is passed as arguments,
/// never as part of the script.
#[cfg(target_os = "macos")]
fn command(message: &Message) -> Command {
    let mut command = Command::new("osascript");
    for line in [
        "on run argv",
        "display notification (item 3 of argv) with title (item 1 of argv) \
         subtitle (item 2 of argv)",
        "end run",
    ] {
        command.args(["-e", line]);
    }
    command
        .arg("--")
        .args([&message.title, &message.subtitle, &message.body]);
    command
}

#[cfg(not(target_os = "macos"))]
fn command(message: &Message) -> Command {
    // The body may hold markup, which this is not.
    let body = message.body.replace('&', "&amp;").replace('<', "&lt;");
    let title = format!("{} — {}", message.title, message.subtitle);
    let mut command = Command::new("notify-send");
    command.args(["--app-name=Armada", "--", &title, &body]);
    command
}

/// The first line of a message that says anything, no longer than `max`.
fn summarise(text: &str, max: usize) -> String {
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

    const AWAY: Duration = Duration::from_secs(60);

    fn news(key: &Selection, kind: Kind) -> News<'_> {
        News {
            kind,
            key,
            label: "fix the tide table",
            agent: "claude",
            project: Some("harbour"),
            observed: true,
            note: "\nBash: PGPASSWORD=hunter2 psql\nmore",
        }
    }

    #[test]
    fn it_says_who_where_and_what_but_no_secrets() {
        let key = Selection::Discovered("a".into());
        let on = Settings::default();
        let said = |news: &News| Notifier::default().message(&on, news, AWAY).unwrap();
        let asked = said(&news(&key, Kind::Asked));
        assert_eq!(asked.title, "fix the tide table");
        assert_eq!(asked.subtitle, "claude needs you in harbour");
        assert_eq!(asked.body, "Bash: PGPASSWORD=[redacted] psql");

        let guess = News {
            observed: false,
            project: None,
            ..news(&key, Kind::Asked)
        };
        assert_eq!(said(&guess).subtitle, "claude seems to need you");
    }

    #[test]
    fn it_is_quiet_when_you_are_here_or_said_so() {
        let key = Selection::Discovered("a".into());
        let said = |on: &Settings, kind, quiet| {
            let news = news(&key, kind);
            Notifier::default().message(on, &news, quiet).is_some()
        };
        let on = Settings::default();
        assert!(said(&on, Kind::Finished, AWAY));
        assert!(!said(&on, Kind::Finished, Duration::from_secs(5)));
        assert!(!said(&on, Kind::Working, AWAY));
        let muted = Settings {
            mute: vec!["claude"],
            ..on.clone()
        };
        assert!(!said(&muted, Kind::Asked, AWAY));
        let asks_only = Settings {
            finished: false,
            ..on
        };
        assert!(!said(&asks_only, Kind::Finished, AWAY));
        assert!(said(&asks_only, Kind::Asked, AWAY));
    }

    #[test]
    fn the_same_news_is_told_once() {
        let (a, b) = (
            Selection::Discovered("a".into()),
            Selection::Discovered("b".into()),
        );
        let on = Settings::default();
        let mut notifier = Notifier::default();
        let mut told = |key, kind| notifier.message(&on, &news(key, kind), AWAY).is_some();
        assert!(told(&a, Kind::Finished));
        assert!(!told(&a, Kind::Finished));
        assert!(told(&b, Kind::Finished));
        assert!(told(&a, Kind::Asked), "that is other news");
    }

    #[test]
    fn summaries_are_one_short_line() {
        assert_eq!(summarise("\n\n  hello  \nworld", 40), "hello");
        assert_eq!(summarise("abcdefghij", 5), "abcd…");
        assert_eq!(summarise("你好世界你好", 3), "你好…");
        assert_eq!(summarise("   \n  ", 10), "");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn text_reaches_the_script_as_it_is() {
        // The same way of passing it, but returning it rather than showing it.
        let odd = "-e \"quit\" & \\ é\u{2026}";
        let out = Command::new("osascript")
            .args(["-e", "on run argv", "-e", "return item 1 of argv"])
            .args(["-e", "end run", "--", odd])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), odd);
    }
}
