use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::SystemTime;

/// One thing worth knowing that happened in a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptEvent {
    /// The agent invoked a tool.
    ToolUse { name: String, kind: ToolKind },
    /// What the tool just invoked was given to work on.
    Doing(String),
    /// The agent changed this file with one of its own tools.
    Edited(PathBuf),
    /// When the usage that follows was spent.
    At(SystemTime),
    /// Token accounting for one reply, reported once.
    Usage(Usage),
    /// Further tokens on a reply already counted: not a new turn.
    UsageMore(Usage),
    /// The model that is answering.
    Model(String),
    /// How much of the model's context is in use, out of how much.
    Context { used: u64, window: Option<u64> },
    /// How much of the account's allowance is spent.
    Limits(Vec<Limit>),
    /// Whose turn it is.
    Phase(Phase),
}

/// Whose turn it is, going by what the agent has written down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Working,
    /// It finished answering.
    Idle,
    /// It was stopped. Worth telling apart because no hook reports it, so a
    /// question asked just before would otherwise appear to stand for ever.
    Interrupted,
}

/// Usage of the account an agent runs on, over a rolling window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limit {
    /// The length of the window, after what it is for if there are several.
    pub name: String,
    pub used_percent: u8,
    /// When the window ends and use starts from nothing.
    pub resets_at: Option<SystemTime>,
}

/// What kind of thing a tool call was.
///
/// All three are derived from the tool *name* alone, which is why the activity
/// panel needs no MCP proxy and no separate skill instrumentation:
///
/// - MCP tools are named `mcp__<server>__<tool>`, so the server falls out of
///   the name.
/// - Skills arrive as the built-in `Skill` tool with the skill in its input.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ToolKind {
    /// A built-in tool: Bash, Read, Edit, Write, and friends.
    Builtin,
    /// A skill invocation, by skill name.
    Skill(String),
    /// An MCP tool, split into its server and the tool on that server.
    Mcp { server: String, tool: String },
}

impl ToolKind {
    /// Classify a tool call from its name and input.
    pub fn classify(name: &str, input: &serde_json::Value) -> Self {
        if let Some(rest) = name.strip_prefix("mcp__") {
            // `mcp__<server>__<tool>`; the tool half may itself contain `__`,
            // so split only on the first separator after the server.
            if let Some((server, tool)) = rest.split_once("__") {
                return Self::Mcp {
                    server: server.to_string(),
                    tool: tool.to_string(),
                };
            }
            // Malformed but unmistakably MCP: keep the server, leave the tool
            // empty rather than silently filing it as a built-in.
            return Self::Mcp {
                server: rest.to_string(),
                tool: String::new(),
            };
        }

        if name == "Skill"
            && let Some(skill) = input.get("skill").and_then(|s| s.as_str())
        {
            return Self::Skill(skill.to_string());
        }

        Self::Builtin
    }
}

/// What a tool is about to work on, in one line.
///
/// The interesting field differs per tool, and the point is a line a human can
/// judge at a glance — `git push --force`, not a JSON blob.
pub fn tool_target(input: &serde_json::Value) -> Option<String> {
    ["command", "file_path", "path", "pattern", "url", "skill"]
        .iter()
        .filter_map(|key| input.get(key)?.as_str())
        .map(str::trim)
        .find(|v| !v.is_empty())
        .map(String::from)
}

/// Token accounting for a single assistant turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
}

impl Usage {
    /// Every token the model actually had to read for this turn.
    ///
    /// Cache reads are counted: they are cheaper, not free, and leaving them
    /// out makes a long cached session look impossibly small.
    pub fn total_input(&self) -> u64 {
        self.input_tokens + self.cache_read_input_tokens + self.cache_creation_input_tokens
    }

    pub fn total(&self) -> u64 {
        self.total_input() + self.output_tokens
    }

    /// What this has over an earlier reading of the same reply.
    pub(crate) fn beyond(&self, before: &Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_sub(before.input_tokens),
            output_tokens: self.output_tokens.saturating_sub(before.output_tokens),
            cache_read_input_tokens: self
                .cache_read_input_tokens
                .saturating_sub(before.cache_read_input_tokens),
            cache_creation_input_tokens: self
                .cache_creation_input_tokens
                .saturating_sub(before.cache_creation_input_tokens),
        }
    }
}

impl std::ops::AddAssign for Usage {
    fn add_assign(&mut self, rhs: Self) {
        self.input_tokens += rhs.input_tokens;
        self.output_tokens += rhs.output_tokens;
        self.cache_read_input_tokens += rhs.cache_read_input_tokens;
        self.cache_creation_input_tokens += rhs.cache_creation_input_tokens;
    }
}

/// How much of the recent past is kept hour by hour.
pub const HOURS: usize = 24;

fn hour_of(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 3600)
}

/// Running totals for one agent session — what the ACTIVITY panel renders.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Activity {
    /// Every tool call by name, including MCP tools under their full name.
    pub tools: BTreeMap<String, u64>,
    /// Skill invocations by skill name.
    pub skills: BTreeMap<String, u64>,
    /// MCP calls by server, so you can see which servers an agent leans on.
    pub mcp_servers: BTreeMap<String, u64>,
    pub usage: Usage,
    /// Files it changed with its own tools. What a command it ran changed is
    /// not recorded anywhere.
    pub edited: BTreeSet<PathBuf>,
    /// The latest of those.
    pub last_edited: Option<PathBuf>,
    /// Tokens written, by hour since 1970, over the last day it was active.
    pub hourly: BTreeMap<u64, u64>,
    /// The hour that usage is being counted under.
    hour: Option<u64>,
    /// Assistant turns seen, i.e. how many times the model has replied.
    pub turns: u64,
    /// The most recent tool call, for the "what is it doing right now" line.
    pub last_tool: Option<String>,
    /// What that was given to work on, if it can be said in a line.
    pub doing: Option<String>,
    pub model: Option<String>,
    /// Tokens in the model's context, and how many fit if the agent says.
    pub context: Option<(u64, Option<u64>)>,
    pub limits: Vec<Limit>,
    pub phase: Option<Phase>,
    /// How many times it has been interrupted.
    pub interruptions: u64,
    /// When the last of this happened.
    pub changed: Option<SystemTime>,
}

impl Activity {
    pub fn apply(&mut self, event: &TranscriptEvent) {
        match event {
            TranscriptEvent::ToolUse { name, kind } => {
                *self.tools.entry(name.clone()).or_default() += 1;
                self.last_tool = Some(name.clone());
                self.doing = None;
                match kind {
                    ToolKind::Skill(skill) => {
                        *self.skills.entry(skill.clone()).or_default() += 1;
                    }
                    ToolKind::Mcp { server, .. } => {
                        *self.mcp_servers.entry(server.clone()).or_default() += 1;
                    }
                    ToolKind::Builtin => {}
                }
            }
            TranscriptEvent::Doing(target) => self.doing = Some(target.clone()),
            TranscriptEvent::Edited(file) => {
                self.edited.insert(file.clone());
                self.last_edited = Some(file.clone());
            }
            TranscriptEvent::At(at) => {
                self.hour = Some(hour_of(*at));
            }
            TranscriptEvent::Usage(u) => {
                self.spend(*u);
                self.turns += 1;
            }
            TranscriptEvent::UsageMore(u) => self.spend(*u),
            TranscriptEvent::Model(model) => self.model = Some(model.clone()),
            TranscriptEvent::Context { used, window } => {
                let known = self.context.and_then(|(_, window)| window);
                self.context = Some((*used, window.or(known)));
            }
            TranscriptEvent::Limits(limits) => self.limits = limits.clone(),
            TranscriptEvent::Phase(phase) => {
                self.phase = Some(*phase);
                self.interruptions += u64::from(*phase == Phase::Interrupted);
            }
        }
    }

    fn spend(&mut self, usage: Usage) {
        self.usage += usage;
        let Some(hour) = self.hour else { return };
        *self.hourly.entry(hour).or_default() += usage.output_tokens;
        while let Some(first) = self.hourly.first_entry() {
            if first.key() + HOURS as u64 > hour {
                break;
            }
            first.remove();
        }
    }

    /// Tokens written in each of the last [`HOURS`] hours, the current one last.
    pub fn last_day(&self, now: SystemTime) -> [u64; HOURS] {
        let now = hour_of(now);
        std::array::from_fn(|i| {
            let hour = (now + 1 + i as u64).checked_sub(HOURS as u64);
            hour.and_then(|h| self.hourly.get(&h)).copied().unwrap_or(0)
        })
    }

    pub fn apply_all(&mut self, events: &[TranscriptEvent]) {
        for event in events {
            self.apply(event);
        }
    }

    /// What it seems to be doing, for agents that do not say.
    pub fn progress(&self) -> Option<String> {
        match self.phase? {
            Phase::Working => Some("working".into()),
            Phase::Idle | Phase::Interrupted => {
                let idle = self.changed.and_then(|at| at.elapsed().ok())?;
                Some(format!("idle {}", crate::short_duration(idle)))
            }
        }
    }

    pub fn total_tool_calls(&self) -> u64 {
        self.tools.values().sum()
    }

    /// Tools by frequency, most used first, for a panel with limited rows.
    pub fn top_tools(&self, limit: usize) -> Vec<(&str, u64)> {
        let mut v: Vec<_> = self.tools.iter().map(|(k, c)| (k.as_str(), *c)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        v.truncate(limit);
        v
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use serde_json::json;

    #[test]
    fn builtin_tools_are_classified_as_builtin() {
        for name in ["Bash", "Read", "Edit", "Write", "TaskCreate"] {
            assert_eq!(ToolKind::classify(name, &json!({})), ToolKind::Builtin);
        }
    }

    #[test]
    fn mcp_tools_are_split_into_server_and_tool() {
        assert_eq!(
            ToolKind::classify("mcp__claude-in-chrome__navigate", &json!({})),
            ToolKind::Mcp {
                server: "claude-in-chrome".into(),
                tool: "navigate".into()
            }
        );
    }

    #[test]
    fn mcp_tool_names_may_contain_further_separators() {
        // Only the first `__` after the prefix separates server from tool.
        assert_eq!(
            ToolKind::classify("mcp__plugin_vercel_vercel__complete__auth", &json!({})),
            ToolKind::Mcp {
                server: "plugin_vercel_vercel".into(),
                tool: "complete__auth".into()
            }
        );
    }

    #[test]
    fn a_malformed_mcp_name_is_still_mcp() {
        // Better to report an odd server than to file it as a built-in tool.
        assert_eq!(
            ToolKind::classify("mcp__lonely", &json!({})),
            ToolKind::Mcp {
                server: "lonely".into(),
                tool: String::new()
            }
        );
    }

    #[test]
    fn skills_are_classified_by_their_skill_name() {
        assert_eq!(
            ToolKind::classify("Skill", &json!({"skill": "artifact-design"})),
            ToolKind::Skill("artifact-design".into())
        );
    }

    #[test]
    fn a_skill_call_without_a_name_falls_back_to_builtin() {
        assert_eq!(ToolKind::classify("Skill", &json!({})), ToolKind::Builtin);
    }

    #[test]
    fn usage_counts_cache_reads_as_input() {
        let u = Usage {
            input_tokens: 100,
            output_tokens: 50,
            cache_read_input_tokens: 900,
            cache_creation_input_tokens: 10,
        };
        assert_eq!(u.total_input(), 1010);
        assert_eq!(u.total(), 1060);
    }

    #[test]
    fn activity_aggregates_across_categories() {
        let mut a = Activity::default();
        a.apply_all(&[
            TranscriptEvent::ToolUse {
                name: "Bash".into(),
                kind: ToolKind::Builtin,
            },
            TranscriptEvent::ToolUse {
                name: "Bash".into(),
                kind: ToolKind::Builtin,
            },
            TranscriptEvent::ToolUse {
                name: "mcp__chrome__navigate".into(),
                kind: ToolKind::Mcp {
                    server: "chrome".into(),
                    tool: "navigate".into(),
                },
            },
            TranscriptEvent::ToolUse {
                name: "Skill".into(),
                kind: ToolKind::Skill("dataviz".into()),
            },
            TranscriptEvent::Usage(Usage {
                input_tokens: 10,
                output_tokens: 5,
                ..Default::default()
            }),
        ]);

        assert_eq!(a.total_tool_calls(), 4);
        assert_eq!(a.tools.get("Bash"), Some(&2));
        assert_eq!(a.mcp_servers.get("chrome"), Some(&1));
        assert_eq!(a.skills.get("dataviz"), Some(&1));
        assert_eq!(a.usage.output_tokens, 5);
        assert_eq!(a.turns, 1);
        assert_eq!(a.last_tool.as_deref(), Some("Skill"));
    }

    #[test]
    fn a_day_of_tokens_is_kept_by_the_hour() {
        let at = |hour: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(hour * 3600 + 5);
        let mut a = Activity::default();
        let mut spend = |hour, output_tokens| {
            a.apply(&TranscriptEvent::At(at(hour)));
            a.apply(&TranscriptEvent::Usage(Usage {
                output_tokens,
                ..Default::default()
            }));
        };
        spend(100, 1);
        spend(101, 2);
        spend(101, 3);
        spend(124, 4);
        assert_eq!(a.usage.output_tokens, 10, "totals cover everything");
        assert_eq!(a.hourly.len(), 2, "hour 100 is more than a day old");
        let day = a.last_day(at(124));
        assert_eq!((day[0], day[23], day.iter().sum::<u64>()), (5, 4, 9));
        assert_eq!(a.last_day(at(500)), [0; HOURS]);
    }

    #[test]
    fn top_tools_orders_by_frequency_then_name() {
        let mut a = Activity::default();
        for (name, n) in [("Read", 3), ("Bash", 9), ("Edit", 3)] {
            for _ in 0..n {
                a.apply(&TranscriptEvent::ToolUse {
                    name: name.into(),
                    kind: ToolKind::Builtin,
                });
            }
        }
        assert_eq!(a.top_tools(2), vec![("Bash", 9), ("Edit", 3)]);
    }
}
