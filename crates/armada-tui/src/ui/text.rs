//! Fitting words into columns.

use std::path::Path;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Shorten to at most `width` columns, on one line.
pub fn clip(text: &str, width: usize) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let line = line.trim();
    if line.width() <= width {
        return line.to_string();
    }
    let mut kept = String::new();
    let mut used = 0;
    for c in line.chars() {
        used += c.width().unwrap_or(0);
        if used + 1 > width {
            break;
        }
        kept.push(c);
    }
    if width > 0 {
        kept.push('…');
    }
    kept
}

/// Exactly `width` columns: shortened, or filled with spaces.
pub fn fit(text: &str, width: usize) -> String {
    let mut text = clip(text, width);
    text.extend(std::iter::repeat_n(' ', width.saturating_sub(text.width())));
    text
}

/// Shorten from the front, since the end of a path says the most.
pub fn clip_path(path: &str, width: usize) -> String {
    let mut used = path.width();
    if used <= width {
        return path.to_string();
    }
    let mut rest = path.chars();
    while used + 1 > width {
        match rest.next() {
            Some(c) => used -= c.width().unwrap_or(0),
            None => return String::new(),
        }
    }
    format!("…{}", rest.as_str())
}

/// `~/Projects/armada` rather than `/Users/someone/Projects/armada`.
pub fn home_relative(path: &Path) -> String {
    let inside = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .and_then(|home| path.strip_prefix(home).ok());
    match inside {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// Large counts as `1.2k` / `4.8M`: a token total is nine digits wide and
/// nobody reads the last six.
pub fn compact(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}k", n as f64 / 1_000.0),
        1_000_000..=999_999_999 => format!("{:.1}M", n as f64 / 1_000_000.0),
        _ => format!("{:.1}B", n as f64 / 1_000_000_000.0),
    }
}

/// One character per value, as tall as its share of the largest.
pub fn sparkline(values: &[u64]) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let most = values.iter().copied().max().unwrap_or(0).max(1);
    values
        .iter()
        .map(|v| match v {
            0 => '·',
            // Anything at all can be told from nothing.
            v => BARS[((v * 8).div_ceil(most) - 1).min(7) as usize],
        })
        .collect()
}

/// A bar `width` columns long, filled in proportion: the full part and the rest.
pub fn meter(part: u64, whole: u64, width: usize) -> (String, String) {
    let part = part.min(whole);
    let full = match whole {
        0 => 0,
        _ => (part * width as u64).div_ceil(whole) as usize,
    };
    ("━".repeat(full), "─".repeat(width - full))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_keeps_within_its_columns() {
        assert_eq!(clip("short", 10), "short");
        assert_eq!(clip("abcdefghij", 5), "abcd…");
        assert_eq!(clip("你好世界", 5), "你好…");
        assert_eq!(clip("\n  first \nsecond", 10), "first");
        assert_eq!(clip("abc", 0), "");
        assert_eq!(fit("你好世界", 4), "你… ");
        assert_eq!(fit("ab", 4), "ab  ");
        assert_eq!(clip_path("src/ui/mod.rs", 8), "…/mod.rs");
        assert_eq!(clip_path("a.rs", 8), "a.rs");
        assert_eq!(clip_path("abc", 0), "");
    }

    #[test]
    fn counts_compact_predictably() {
        assert_eq!(compact(999), "999");
        assert_eq!(compact(1_500), "1.5k");
        assert_eq!(compact(1_826_449_744), "1.8B");
    }

    #[test]
    fn charts_are_in_proportion() {
        assert_eq!(sparkline(&[0, 1, 50, 100]), "·▁▄█");
        assert_eq!(sparkline(&[0, 0]), "··");
        assert_eq!(meter(1, 2, 4), ("━━".into(), "──".into()));
        assert_eq!(meter(9, 2, 4).0, "━━━━");
        assert_eq!(meter(1, 0, 4).0, "");
    }
}
