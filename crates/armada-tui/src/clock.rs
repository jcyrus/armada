//! The time of day.
//!
//! The standard library does not know the local time zone. `date` does.

use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

pub struct Clock {
    /// Seconds east of Greenwich, and the hour in which that was looked up. It
    /// changes twice a year in many places.
    offset: i64,
    checked: u64,
}

impl Clock {
    pub fn new(now: SystemTime) -> Self {
        Self {
            offset: local_offset().unwrap_or(0),
            checked: secs(now) / 3600,
        }
    }

    /// Until it is known where you are.
    pub fn utc() -> Self {
        Self {
            offset: 0,
            checked: 0,
        }
    }

    /// Look the offset up again if the hour has changed since it last was.
    pub fn refresh(&mut self, now: SystemTime) {
        if secs(now) / 3600 != self.checked {
            *self = Self::new(now);
        }
    }

    /// Such as `21:04`.
    pub fn time(&self, at: SystemTime) -> String {
        let local = (secs(at) as i64 + self.offset).rem_euclid(86_400);
        format!("{:02}:{:02}", local / 3600, local % 3600 / 60)
    }
}

fn secs(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

fn local_offset() -> Option<i64> {
    let out = Command::new("date")
        .arg("+%z")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    parse_offset(String::from_utf8_lossy(&out.stdout).trim())
}

/// Read an offset such as `+0545`.
fn parse_offset(text: &str) -> Option<i64> {
    let sign = match text.get(..1)? {
        "-" => -1,
        "+" => 1,
        _ => return None,
    };
    let hours: i64 = text.get(1..3)?.parse().ok()?;
    let minutes: i64 = text.get(3..5)?.parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_shown_where_you_are() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(86_400 + 3 * 3600 + 5 * 60);
        assert_eq!(Clock::utc().time(at), "03:05");
        for (offset, shown) in [("+0545", "08:50"), ("-0500", "22:05")] {
            let clock = Clock {
                offset: parse_offset(offset).unwrap(),
                checked: 0,
            };
            assert_eq!(clock.time(at), shown);
        }
        assert_eq!(parse_offset("UTC"), None);
    }
}
