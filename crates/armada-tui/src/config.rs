//! `~/.armada/config.toml`: what the operator would rather have otherwise.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Deserialize;

use crate::notify::Settings;
use crate::palette::Keys;
use crate::risk::{Source, stamp_of};
use crate::spawn::known_agent;
use crate::ui::theme::Colours;

/// Every setting with its default, all commented out, to be edited.
pub const DEFAULT_CONFIG: &str = include_str!("../config.default.toml");

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub projects: Vec<PathBuf>,
    /// The agent offered first.
    pub agent: Option<&'static str>,
    pub notify: Settings,
    pub keys: Keys,
    pub colours: Colours,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            projects: home().map(|h| h.join("Projects")).into_iter().collect(),
            agent: None,
            notify: Settings::default(),
            keys: Keys::default(),
            colours: Colours::default(),
        }
    }
}

/// The file as written. A name it does not know is an error rather than
/// ignored, so that a misspelt setting is not mistaken for one that works.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    projects: Option<Vec<String>>,
    agent: Option<String>,
    #[serde(default)]
    notify: NotifyTable,
    #[serde(default)]
    keys: BTreeMap<String, String>,
    #[serde(default)]
    theme: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct NotifyTable {
    after: Option<u32>,
    asks: Option<bool>,
    finished: Option<bool>,
    mute: Option<Vec<String>>,
}

pub fn parse(text: &str) -> Result<Config, String> {
    let file: File = toml::from_str(text).map_err(|e| {
        let line = e.span().map(|s| text[..s.start].lines().count().max(1));
        match line {
            Some(n) => format!("near line {n}: {}", e.message()),
            None => e.message().to_string(),
        }
    })?;
    let mut config = Config {
        keys: Keys::with(&file.keys)?,
        colours: Colours::with(&file.theme)?,
        ..Config::default()
    };
    if let Some(projects) = file.projects {
        config.projects = projects
            .iter()
            .map(|p| directory(p))
            .collect::<Result<_, _>>()?;
    }
    if let Some(name) = file.agent {
        config.agent = Some(agent(&name)?);
    }
    let notify = &mut config.notify;
    if let Some(seconds) = file.notify.after {
        notify.after = Duration::from_secs(seconds.into());
    }
    notify.asks = file.notify.asks.unwrap_or(notify.asks);
    notify.finished = file.notify.finished.unwrap_or(notify.finished);
    for name in file.notify.mute.unwrap_or_default() {
        notify.mute.push(agent(&name)?);
    }
    Ok(config)
}

fn agent(name: &str) -> Result<&'static str, String> {
    known_agent(name).ok_or_else(|| format!("no agent \"{name}\": use claude, codex or agy"))
}

fn directory(written: &str) -> Result<PathBuf, String> {
    let path = match (written.strip_prefix('~'), home()) {
        (Some(""), Some(home)) => home,
        (Some(rest), Some(home)) if rest.starts_with('/') => home.join(&rest[1..]),
        _ => PathBuf::from(written),
    };
    // Relative to what, for a cockpit that can be started anywhere?
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!("\"{written}\" must start with / or ~/"))
    }
}

/// The settings in force, and where they came from.
pub struct Loaded {
    pub config: Config,
    source: Source,
    stamp: Option<(SystemTime, u64)>,
}

impl Loaded {
    pub fn defaults() -> Self {
        Self {
            config: Config::default(),
            source: Source::Defaults,
            stamp: None,
        }
    }

    pub fn load() -> Self {
        let mut loaded = Self::defaults();
        if let Some(path) = path() {
            loaded.read(&path);
        }
        loaded
    }

    /// Read the file again if it has changed. Returns whether it had.
    pub fn reload_if_changed(&mut self) -> bool {
        path().is_some_and(|path| self.read(&path))
    }

    /// A file with a mistake in it changes nothing: halfway through an edit is
    /// no time for every key to jump back to its default.
    fn read(&mut self, path: &Path) -> bool {
        let stamp = stamp_of(path);
        if stamp == self.stamp {
            return false;
        }
        self.stamp = stamp;
        let parsed = match std::fs::read_to_string(path) {
            Ok(text) => parse(&text),
            Err(_) if stamp.is_none() => {
                self.config = Config::default();
                self.source = Source::Defaults;
                return true;
            }
            Err(e) => Err(e.to_string()),
        };
        let path = path.to_path_buf();
        self.source = match parsed {
            Ok(config) => {
                self.config = config;
                Source::File(path)
            }
            Err(error) => Source::Broken { path, error },
        };
        true
    }

    pub fn source(&self) -> &Source {
        &self.source
    }
}

pub fn path() -> Option<PathBuf> {
    Some(home()?.join(".armada/config.toml"))
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Key;
    use crate::palette::Command;

    #[test]
    fn the_file_written_for_editing_shows_the_defaults() {
        assert_eq!(parse(DEFAULT_CONFIG).unwrap(), Config::default());
        // And with every setting switched on, they are still the defaults.
        let on: String = DEFAULT_CONFIG
            .lines()
            .map(|l| match l.strip_prefix('#') {
                Some(setting) if !setting.starts_with(' ') => format!("{setting}\n"),
                _ => format!("{l}\n"),
            })
            .collect();
        let expected = Config {
            agent: Some("claude"),
            ..Config::default()
        };
        assert_eq!(parse(&on).unwrap(), expected);
        assert!(on.matches(" = ").count() > 30);
    }

    #[test]
    fn what_is_set_is_changed_and_the_rest_is_not() {
        let config = parse(
            "projects = [\"/srv/work\", \"~/code\"]\nagent = \"codex\"\n\
             [notify]\nafter = 0\nfinished = false\nmute = [\"agy\"]\n\
             [keys]\nwall = \"v\"\n",
        )
        .unwrap();
        assert_eq!(config.projects[0], PathBuf::from("/srv/work"));
        assert_eq!(config.projects[1], home().unwrap().join("code"));
        assert_eq!(config.agent, Some("codex"));
        assert!(config.notify.asks && !config.notify.finished);
        assert_eq!(config.notify.mute, ["agy"]);
        let wall = config.keys.command_for(&Key::Char('v'));
        assert_eq!(wall, Some(Command::Wall));
        assert_eq!(config.colours, Colours::default());
    }

    #[test]
    fn mistakes_are_named() {
        for (text, says) in [
            ("colour = 1", "colour"),
            ("\n\nagent = 3", "line 3"),
            ("agent = \"cluade\"", "cluade"),
            ("projects = [\"code\"]", "must start with"),
            ("[notify]\nmuted = []", "muted"),
            ("[keys]\nwalls = \"v\"", "walls"),
            ("[theme]\naccent = \"teal\"", "teal"),
        ] {
            let error = parse(text).unwrap_err();
            assert!(error.contains(says), "{text}: {error}");
        }
    }

    #[test]
    fn a_mistake_while_editing_keeps_what_was_in_force() {
        let file = std::env::temp_dir().join(format!("armada-config-{}", std::process::id()));
        let mut loaded = Loaded::defaults();
        assert!(!loaded.read(&file), "nothing there, nothing to do");

        std::fs::write(&file, "agent = \"agy\"").unwrap();
        assert!(loaded.read(&file));
        assert!(!loaded.read(&file));
        std::fs::write(&file, "agent = \"agy").unwrap();
        assert!(loaded.read(&file));
        assert!(matches!(loaded.source(), Source::Broken { .. }));
        assert_eq!(loaded.config.agent, Some("agy"));

        std::fs::remove_file(&file).unwrap();
        assert!(loaded.read(&file));
        assert_eq!(loaded.config, Config::default());
    }
}
