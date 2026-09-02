use std::fmt;

/// Terminal dimensions for a vessel, in character cells.
///
/// Armada is authoritative over vessel geometry: a vessel has one logical size
/// and clients render a viewport into it. Geometry is deliberately *not*
/// last-attacher-wins, because a phone attaching at 40 columns would otherwise
/// reflow the agent's TUI and mangle it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Geometry {
    pub cols: u16,
    pub rows: u16,
}

impl Geometry {
    /// A conventional default for a vessel nobody has sized yet.
    pub const DEFAULT: Self = Self {
        cols: 120,
        rows: 40,
    };

    /// The smallest value either axis may take.
    ///
    /// Two, not one, because `vt100` 0.16 panics with an arithmetic overflow on
    /// any grid with an axis below two — verified: 1×1, 1×2 and 2×1 all panic,
    /// 2×2 is fine. That panic would land on the PTY reader thread and silently
    /// end all parsing for the vessel, so it has to be impossible to reach.
    ///
    /// The clamp lives here rather than inside the emulator deliberately. If
    /// the grid clamped on its own, a vessel asked for 1×40 would keep 1×40
    /// while its grid held 2×40, and the two would disagree about geometry —
    /// precisely the divergence `Vessel::resize` goes to some trouble to
    /// prevent. One authoritative minimum, applied once.
    pub const MIN_AXIS: u16 = 2;

    /// Build a geometry, clamping each axis to at least [`MIN_AXIS`](Self::MIN_AXIS).
    ///
    /// A degenerate terminal is never meaningful and every caller would have to
    /// clamp anyway, so this does it once here rather than returning a `Result`
    /// that would be `.unwrap()`ed at every call site.
    ///
    /// Note that a `0` usually means "size unknown" rather than "very small" —
    /// `crossterm::terminal::size()` reports `(0, 0)` when stdout is not a
    /// terminal. Callers who can tell the difference should substitute a
    /// sensible default instead of relying on this clamp.
    pub const fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols: if cols < Self::MIN_AXIS {
                Self::MIN_AXIS
            } else {
                cols
            },
            rows: if rows < Self::MIN_AXIS {
                Self::MIN_AXIS
            } else {
                rows
            },
        }
    }

    /// Total cell count. Useful for sizing grid buffers.
    pub const fn cells(&self) -> u32 {
        self.cols as u32 * self.rows as u32
    }
}

impl Default for Geometry {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl fmt::Display for Geometry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}", self.cols, self.rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn degenerate_axes_are_clamped_to_the_minimum() {
        // Below MIN_AXIS the terminal emulator panics, and that panic would
        // happen on the reader thread. It must be unreachable.
        assert_eq!(Geometry::new(0, 0), Geometry { cols: 2, rows: 2 });
        assert_eq!(Geometry::new(1, 1), Geometry { cols: 2, rows: 2 });
        assert_eq!(Geometry::new(0, 24), Geometry { cols: 2, rows: 24 });
        assert_eq!(Geometry::new(80, 1), Geometry { cols: 80, rows: 2 });
    }

    #[test]
    fn the_minimum_is_at_least_two_on_both_axes() {
        let g = Geometry::new(0, 0);
        assert!(g.cols >= Geometry::MIN_AXIS && g.rows >= Geometry::MIN_AXIS);
    }

    #[test]
    fn normal_geometry_passes_through() {
        let g = Geometry::new(200, 50);
        assert_eq!(g.cols, 200);
        assert_eq!(g.rows, 50);
        assert_eq!(g.cells(), 10_000);
    }

    #[test]
    fn cells_does_not_overflow_at_max() {
        // u16::MAX squared exceeds u16 but must fit u32.
        let g = Geometry::new(u16::MAX, u16::MAX);
        assert_eq!(g.cells(), 65_535 * 65_535);
    }

    #[test]
    fn display_is_cols_by_rows() {
        assert_eq!(Geometry::new(120, 40).to_string(), "120x40");
    }
}
