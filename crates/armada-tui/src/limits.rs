//! How much of each subscription is used up.
//!
//! That belongs to an account rather than a session, and any session may tell
//! of it, so it is kept by agent. It is kept on disk as well: agents only tell
//! when they have something to do, and a new cockpit should not know nothing
//! until then.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use armada_adapter::activity::Limit;
use serde_json::{Value, json};

use crate::install::{Reports, Target};

/// Resets further apart than this belong to different windows. The same one is
/// told a little differently from one time to the next.
const SAME_WINDOW: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct Limits {
    path: Option<PathBuf>,
    /// Agents used here, and why there may be nothing to show for one.
    agents: Vec<(&'static str, &'static str)>,
    known: BTreeMap<String, Vec<Limit>>,
}

/// A limit as it stands now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing<'a> {
    pub name: &'a str,
    pub used_percent: u8,
    /// How long until it starts afresh.
    pub left: Option<Duration>,
}

impl Limits {
    /// What was last known, from `~/.armada/limits.json`. Failing to read or
    /// write that is silent: it only means knowing less after a restart.
    pub fn open() -> Self {
        let agents = Target::ALL
            .into_iter()
            .filter(|t| t.is_present())
            .map(|t| {
                let why = match t.reports_limits() {
                    Reports::Yes => "no limits yet",
                    Reports::NotInstalled => "armada hooks install",
                    Reports::TurnedOff => "status line is off",
                };
                (t.name(), why)
            })
            .collect();
        let path = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".armada/limits.json"));
        let text = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
        Self {
            known: text.and_then(|t| decode(&t)).unwrap_or_default(),
            path,
            agents,
        }
    }

    #[cfg(test)]
    pub fn staged(agents: &[(&'static str, &'static str)]) -> Self {
        Self {
            agents: agents.to_vec(),
            ..Self::default()
        }
    }

    /// Take in what a session said. Returns whether that was news.
    pub fn update(&mut self, agent: &str, told: Vec<Limit>) -> bool {
        if told.is_empty() {
            return false;
        }
        let known = self.known.entry(agent.into()).or_default();
        let before = known.clone();
        // One without a reset cannot be seen to have run out, so it only lasts
        // for as long as it is told of.
        known.retain(|k| k.resets_at.is_some() || told.iter().any(|t| t.name == k.name));
        for new in told {
            match known.iter_mut().find(|k| k.name == new.name) {
                Some(old) => merge(old, new),
                None => known.push(new),
            }
        }
        let news = *known != before;
        if news {
            let _ = self.save();
        }
        news
    }

    /// The agents to show, and what to say of one that has told nothing.
    pub fn agents(&self) -> &[(&'static str, &'static str)] {
        &self.agents
    }

    /// The limits of an agent, the one nearest to being used up first.
    pub fn of(&self, agent: &str, now: SystemTime) -> Vec<Standing<'_>> {
        let known = self.known.get(agent).into_iter().flatten();
        let mut all: Vec<Standing> = known
            .map(|limit| {
                let left = limit.resets_at.map(|at| at.duration_since(now).ok());
                Standing {
                    name: &limit.name,
                    // Its window is over, and nothing has been said since.
                    used_percent: if left == Some(None) {
                        0
                    } else {
                        limit.used_percent
                    },
                    left: left.flatten(),
                }
            })
            .collect();
        // Of those alike, one that is running says more.
        all.sort_by_key(|s| (std::cmp::Reverse(s.used_percent), s.left.is_none()));
        all
    }

    fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Aside and then renamed, as another cockpit may be reading it.
        let tmp = path.with_extension(format!("json.{}", std::process::id()));
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?
            .write_all(encode(&self.known).as_bytes())?;
        std::fs::rename(&tmp, path)
    }
}

/// A session that has long been idle repeats what it last heard. Within one
/// window use only grows, so of two reports the higher is the newer.
fn merge(old: &mut Limit, new: Limit) {
    if let (Some(was), Some(is)) = (old.resets_at, new.resets_at) {
        if was > is + SAME_WINDOW {
            return;
        }
        if is <= was + SAME_WINDOW {
            old.used_percent = old.used_percent.max(new.used_percent);
            return;
        }
    }
    *old = new;
}

fn encode(known: &BTreeMap<String, Vec<Limit>>) -> String {
    let limits = |all: &Vec<Limit>| -> Value {
        let one = |l: &Limit| {
            let since = |at: SystemTime| at.duration_since(SystemTime::UNIX_EPOCH).ok();
            json!({
                "name": l.name,
                "used_percent": l.used_percent,
                "resets_at": l.resets_at.and_then(since).map(|d| d.as_secs()),
            })
        };
        all.iter().map(one).collect()
    };
    let all: serde_json::Map<_, _> = known.iter().map(|(a, l)| (a.clone(), limits(l))).collect();
    Value::from(all).to_string()
}

fn decode(text: &str) -> Option<BTreeMap<String, Vec<Limit>>> {
    let root: Value = serde_json::from_str(text).ok()?;
    let limit = |l: &Value| {
        Some(Limit {
            name: l.get("name")?.as_str()?.into(),
            used_percent: l.get("used_percent")?.as_u64()?.min(100) as u8,
            resets_at: l
                .get("resets_at")
                .and_then(armada_adapter::limits::from_unix),
        })
    };
    let agents = root.as_object()?.iter();
    let all = agents.map(|(agent, limits)| {
        let limits = limits.as_array().into_iter().flatten();
        (agent.clone(), limits.filter_map(limit).collect())
    });
    Some(all.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn limit(name: &str, used_percent: u8, resets_at: Option<u64>) -> Limit {
        Limit {
            name: name.into(),
            used_percent,
            resets_at: resets_at.map(at),
        }
    }

    fn used(limits: &Limits, now: u64) -> Vec<(&str, u8)> {
        let all = limits.of("claude", at(now)).into_iter();
        all.map(|s| (s.name, s.used_percent)).collect()
    }

    #[test]
    fn an_idle_session_cannot_take_it_back() {
        let mut limits = Limits::default();
        assert!(limits.update("claude", vec![limit("5h", 40, Some(10_000))]));
        // Older news of the same window, though its end is told differently.
        assert!(!limits.update("claude", vec![limit("5h", 30, Some(10_020))]));
        // And of the window before.
        assert!(!limits.update("claude", vec![limit("5h", 90, Some(1_000))]));
        assert_eq!(used(&limits, 5_000), [("5h", 40)]);
        // The next one starts low.
        assert!(limits.update("claude", vec![limit("5h", 1, Some(28_000))]));
        assert_eq!(used(&limits, 11_000), [("5h", 1)]);
    }

    #[test]
    fn a_window_that_is_over_is_unused() {
        let mut limits = Limits::default();
        let both = vec![limit("5h", 80, Some(100)), limit("7d", 20, Some(900))];
        limits.update("claude", both);
        assert_eq!(used(&limits, 50), [("5h", 80), ("7d", 20)]);
        assert_eq!(used(&limits, 200), [("7d", 20), ("5h", 0)]);
        assert_eq!(limits.of("claude", at(200))[0].left.unwrap().as_secs(), 700);
        assert_eq!(limits.of("claude", at(200))[1].left, None);
        // Nor does silence about it take it away.
        limits.update("claude", vec![limit("7d", 21, Some(900))]);
        assert_eq!(used(&limits, 200).len(), 2);
    }

    #[test]
    fn without_a_reset_the_latest_report_counts() {
        let mut limits = Limits::default();
        limits.update("claude", vec![limit("a", 80, None), limit("b", 9, None)]);
        limits.update("claude", vec![limit("a", 10, None)]);
        assert_eq!(used(&limits, 0), [("a", 10)]);
    }

    #[test]
    fn the_next_cockpit_knows_them_too() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("armada-limits-{}", std::process::id()));
        let path = dir.join("limits.json");
        let mut limits = Limits {
            path: Some(path.clone()),
            ..Limits::default()
        };
        let told = vec![limit("5h", 80, Some(100)), limit("3p 5h", 0, None)];
        limits.update("agy", told);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(decode(&text).unwrap(), limits.known);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(decode("{ not json").is_none());
    }
}
