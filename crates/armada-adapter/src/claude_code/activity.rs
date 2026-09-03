use std::collections::BTreeMap;

use super::transcript::TranscriptEvent;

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

        if name == "Skill" {
            if let Some(skill) = input.get("skill").and_then(|s| s.as_str()) {
                return Self::Skill(skill.to_string());
            }
        }

        Self::Builtin
    }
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
}

impl std::ops::AddAssign for Usage {
    fn add_assign(&mut self, rhs: Self) {
        self.input_tokens += rhs.input_tokens;
        self.output_tokens += rhs.output_tokens;
        self.cache_read_input_tokens += rhs.cache_read_input_tokens;
        self.cache_creation_input_tokens += rhs.cache_creation_input_tokens;
    }
}

/// Running totals for one agent session — what the ACTIVITY panel renders.
#[derive(Debug, Clone, Default)]
pub struct Activity {
    /// Every tool call by name, including MCP tools under their full name.
    pub tools: BTreeMap<String, u64>,
    /// Skill invocations by skill name.
    pub skills: BTreeMap<String, u64>,
    /// MCP calls by server, so you can see which servers an agent leans on.
    pub mcp_servers: BTreeMap<String, u64>,
    pub usage: Usage,
    /// Assistant turns seen, i.e. how many times the model has replied.
    pub turns: u64,
    /// The most recent tool call, for the "what is it doing right now" line.
    pub last_tool: Option<String>,
}

impl Activity {
    pub fn apply(&mut self, event: &TranscriptEvent) {
        match event {
            TranscriptEvent::ToolUse { name, kind } => {
                *self.tools.entry(name.clone()).or_default() += 1;
                self.last_tool = Some(name.clone());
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
            TranscriptEvent::Usage(u) => {
                self.usage += *u;
                self.turns += 1;
            }
        }
    }

    /// Record a tool call reported by a hook rather than a transcript.
    ///
    /// Hooks are the only reliable source for interactive sessions: a Claude
    /// Code session started on a PTY writes no transcript to
    /// `~/.claude/projects` at all — verified, including after a clean exit and
    /// a long wait. Transcripts appear for `-p` runs and harness-managed
    /// sessions, so the reader still earns its place, but it cannot be what the
    /// activity panel depends on.
    ///
    /// `skill` carries the skill name for the built-in `Skill` tool, which is
    /// the one classification that cannot be made from the name alone.
    pub fn record_tool(&mut self, name: &str, skill: Option<&str>) {
        *self.tools.entry(name.to_string()).or_default() += 1;
        self.last_tool = Some(name.to_string());

        if let Some(rest) = name.strip_prefix("mcp__") {
            let server = rest.split_once("__").map_or(rest, |(s, _)| s);
            *self.mcp_servers.entry(server.to_string()).or_default() += 1;
        } else if name == "Skill"
            && let Some(skill) = skill.map(str::trim).filter(|s| !s.is_empty())
        {
            *self.skills.entry(skill.to_string()).or_default() += 1;
        }
    }

    pub fn apply_all(&mut self, events: &[TranscriptEvent]) {
        for event in events {
            self.apply(event);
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
    fn hook_reported_tools_are_classified_like_transcript_ones() {
        let mut a = Activity::default();
        a.record_tool("Bash", None);
        a.record_tool("Bash", None);
        a.record_tool("mcp__claude-in-chrome__navigate", None);
        a.record_tool("Skill", Some("dataviz"));

        assert_eq!(a.total_tool_calls(), 4);
        assert_eq!(a.tools.get("Bash"), Some(&2));
        assert_eq!(a.mcp_servers.get("claude-in-chrome"), Some(&1));
        assert_eq!(a.skills.get("dataviz"), Some(&1));
        assert_eq!(a.last_tool.as_deref(), Some("Skill"));
    }

    #[test]
    fn a_hook_skill_call_without_a_name_is_still_counted_as_a_tool() {
        let mut a = Activity::default();
        a.record_tool("Skill", None);
        a.record_tool("Skill", Some("  "));
        assert_eq!(a.tools.get("Skill"), Some(&2));
        assert!(a.skills.is_empty(), "no skill name to attribute it to");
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
