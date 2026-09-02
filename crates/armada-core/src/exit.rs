use std::fmt;

/// Why a vessel stopped running.
///
/// Note the platform split behind `Eof`: when a PTY child exits, `read()` on
/// the master returns `Ok(0)` on macOS but fails with `EIO` on Linux. Both mean
/// the same thing and both must map here, or vessels never leave the running
/// state on one of the two platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ExitReason {
    /// Child exited normally with this status code.
    Code(i32),
    /// Child was terminated by this signal.
    Signal(i32),
    /// The PTY master reached end of file: the child is gone, but we observed
    /// it through the terminal rather than through `waitpid`.
    Eof,
    /// Armada terminated the vessel deliberately.
    Killed,
}

impl ExitReason {
    /// Whether this represents a clean, intentional shutdown.
    ///
    /// `Killed` counts as clean: Armada asked for it.
    pub const fn is_clean(&self) -> bool {
        matches!(self, Self::Code(0) | Self::Killed)
    }
}

impl fmt::Display for ExitReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Code(c) => write!(f, "exited with code {c}"),
            Self::Signal(s) => write!(f, "killed by signal {s}"),
            Self::Eof => f.write_str("pty closed"),
            Self::Killed => f.write_str("terminated by armada"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_exits_are_code_zero_and_killed() {
        assert!(ExitReason::Code(0).is_clean());
        assert!(ExitReason::Killed.is_clean());
    }

    #[test]
    fn failures_are_not_clean() {
        assert!(!ExitReason::Code(1).is_clean());
        assert!(!ExitReason::Code(42).is_clean());
        assert!(!ExitReason::Signal(15).is_clean());
        assert!(!ExitReason::Eof.is_clean());
    }

    #[test]
    fn display_is_human_readable() {
        assert_eq!(ExitReason::Code(42).to_string(), "exited with code 42");
        assert_eq!(ExitReason::Signal(15).to_string(), "killed by signal 15");
    }
}
