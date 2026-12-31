//! A pie, in braille: two by four dots to a character, which makes them about
//! as far apart across as down.

use std::f64::consts::TAU;

/// A character of a pie, and whether any of it is in the slice.
pub type Cell = (char, bool);

/// A pie with a slice of `percent`, clockwise from the top. The rest of it is
/// an outline, so that the two can be told apart without colour.
pub fn pie(percent: u8, cols: u16, rows: u16) -> Vec<Vec<Cell>> {
    /// The bit of each dot, by its row and column within a character.
    const BITS: [[u32; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
    let (width, height) = (f64::from(cols) * 2.0, f64::from(rows) * 4.0);
    let radius = width.min(height) / 2.0;
    let slice = f64::from(percent.min(100)) / 100.0;

    let cell = |col: u16, row: u16| {
        let (mut bits, mut sliced) = (0, false);
        for (down, line) in (0u8..).zip(BITS) {
            for (across, bit) in (0u8..).zip(line) {
                let x = f64::from(col) * 2.0 + f64::from(across) + 0.5 - width / 2.0;
                let y = f64::from(row) * 4.0 + f64::from(down) + 0.5 - height / 2.0;
                let from_centre = x.hypot(y);
                let turn = x.atan2(-y).rem_euclid(TAU) / TAU;
                let in_slice = from_centre <= radius && turn < slice;
                if in_slice || (radius - 1.0..=radius).contains(&from_centre) {
                    bits |= bit;
                }
                sliced |= in_slice;
            }
        }
        let braille = char::from_u32(0x2800 + bits).unwrap_or(' ');
        (if bits == 0 { ' ' } else { braille }, sliced)
    };
    (0..rows)
        .map(|row| (0..cols).map(|col| cell(col, row)).collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dots(pie: &[Vec<Cell>], sliced: bool) -> u32 {
        let cells = pie.iter().flatten().filter(|c| c.1 == sliced && c.0 != ' ');
        cells.map(|c| (c.0 as u32 - 0x2800).count_ones()).sum()
    }

    #[test]
    fn the_slice_is_in_proportion() {
        let whole = dots(&pie(100, 12, 6), true);
        assert_eq!(dots(&pie(100, 12, 6), false), 0);
        assert_eq!(dots(&pie(0, 12, 6), true), 0);
        assert!(dots(&pie(0, 12, 6), false) > 0, "an outline is left");
        assert!(dots(&pie(1, 12, 6), true) > 0, "a little is still seen");

        let half = pie(50, 12, 6);
        assert_eq!(dots(&half, true) * 2, whole);
        for row in &half {
            assert!(row[..6].iter().all(|c| !c.1), "it starts to the right");
            assert!(row[6..].iter().any(|c| c.1));
        }
        assert!(dots(&pie(99, 12, 6), true) >= whole * 9 / 10);
        for percent in 0..100 {
            let (less, more) = (pie(percent, 12, 6), pie(percent + 1, 12, 6));
            assert!(dots(&less, true) <= dots(&more, true));
        }
    }

    #[test]
    fn it_can_be_any_size() {
        for (cols, rows) in [(0, 0), (1, 0), (0, 3), (1, 1), (30, 2)] {
            let pie = pie(40, cols, rows);
            assert_eq!(pie.len(), usize::from(rows));
            assert!(pie.iter().all(|row| row.len() == usize::from(cols)));
        }
    }
}
