//! How much of a subscription is used up, as agents tell a status line.
//!
//! Claude Code and `agy` write this down nowhere, but hand it to the command
//! that draws their status line. Codex keeps it in its rollouts instead.

use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::activity::Limit;
use crate::time::parse_utc;

/// Read what `agent` says of its limits: Claude Code's `rate_limits`, or the
/// `quota` of `agy`. What is missing is left out rather than taken for unused.
pub fn read(agent: &str, said: &Value) -> Vec<Limit> {
    match agent {
        "claude" => [("five_hour", "5h"), ("seven_day", "7d")]
            .into_iter()
            .filter_map(|(key, name)| {
                let window = said.get(key)?;
                Some(Limit {
                    name: name.into(),
                    used_percent: percent(window.get("used_percentage")?.as_f64()?),
                    resets_at: window.get("resets_at").and_then(from_unix),
                })
            })
            .collect(),
        "agy" => said
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, bucket)| bucket.get("disabled").and_then(Value::as_bool) != Some(true))
            .filter_map(|(id, bucket)| {
                let left = bucket.get("remaining_fraction")?.as_f64()?;
                let resets_at = bucket.get("reset_time").and_then(Value::as_str);
                Some(Limit {
                    name: bucket_name(id),
                    used_percent: percent((1.0 - left) * 100.0),
                    resets_at: resets_at.and_then(parse_utc),
                })
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `gemini-weekly` as `gemini 7d`, in line with how the others are named.
fn bucket_name(id: &str) -> String {
    match id.strip_suffix("-weekly") {
        Some(models) => format!("{models} 7d"),
        None => id.replace('-', " "),
    }
}

/// How a window of this length is named.
pub fn window_name(window: Duration) -> String {
    match window.as_secs() / 3600 {
        hours @ 0..48 => format!("{hours}h"),
        hours => format!("{}d", hours / 24),
    }
}

pub fn percent(used: f64) -> u8 {
    used.round().clamp(0.0, 100.0) as u8
}

/// A time given in seconds since the epoch.
pub fn from_unix(seconds: &Value) -> Option<SystemTime> {
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds.as_u64()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn brief(agent: &str, said: Value) -> Vec<(String, u8, Option<u64>)> {
        let unix = |at: SystemTime| at.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
        read(agent, &said)
            .into_iter()
            .map(|l| (l.name, l.used_percent, l.resets_at.map(unix)))
            .collect()
    }

    #[test]
    fn claude_code_tells_two_windows() {
        // As version 2.1.358 sent it.
        let said = json!({
            "five_hour": {"used_percentage": 16, "resets_at": 1798705800},
            "seven_day": {"used_percentage": 2, "resets_at": 1799276400}
        });
        let both = [
            ("5h".into(), 16, Some(1_798_705_800)),
            ("7d".into(), 2, Some(1_799_276_400)),
        ];
        assert_eq!(brief("claude", said), both);
        let one = json!({"seven_day": {"used_percentage": 23.5}});
        assert_eq!(brief("claude", one), [("7d".into(), 24, None)]);
    }

    #[test]
    fn agy_tells_what_is_left_of_each_bucket() {
        // As sent on 2026-12-31, but for the last two.
        let said = json!({
            "3p-5h": {"remaining_fraction": 1},
            "gemini-5h": {"remaining_fraction": 1, "reset_time": "2026-12-31T09:00:25Z"},
            "gemini-weekly": {"remaining_fraction": 0.748258, "reset_time": "2027-01-04T05:32:36Z"},
            "off": {"remaining_fraction": 0, "disabled": true},
            "unknown": {"remaining_amount": 3}
        });
        let expected = [
            ("3p 5h".into(), 0, None),
            ("gemini 5h".into(), 0, Some(1_798_707_625)),
            ("gemini 7d".into(), 25, Some(1_799_040_756)),
        ];
        assert_eq!(brief("agy", said), expected);
    }

    #[test]
    fn nonsense_says_nothing() {
        for said in [json!(null), json!([]), json!({"five_hour": 3})] {
            assert!(read("claude", &said).is_empty() && read("agy", &said).is_empty());
        }
    }
}
