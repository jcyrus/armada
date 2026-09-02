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

    /// Build a geometry, clamping each axis to at least 1.
    ///
    /// A zero-sized terminal is never meaningful and every caller would have to
    /// clamp anyway, so this does it once here rather than returning a `Result`
    /// that would be `.unwrap()`ed at every call site.
    pub const fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols: if cols == 0 { 1 } else { cols },
            rows: if rows == 0 { 1 } else { rows },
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
    fn zero_axes_are_clamped_to_one() {
        assert_eq!(Geometry::new(0, 0), Geometry { cols: 1, rows: 1 });
        assert_eq!(Geometry::new(0, 24), Geometry { cols: 1, rows: 24 });
        assert_eq!(Geometry::new(80, 0), Geometry { cols: 80, rows: 1 });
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
