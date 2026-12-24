//! Colours: a night sea, lit by a few instruments.
//!
//! Amber is kept for one thing, a session that needs you, so that it can be
//! seen from across the room.

use ratatui::style::{Color, Modifier, Style};

/// How many colours the terminal can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    True,
    Indexed,
    None,
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    depth: Depth,
}

type Rgb = (u8, u8, u8);

const ABYSS: Rgb = (0x08, 0x12, 0x1f);
const SHELF: Rgb = (0x12, 0x25, 0x3a);
const LINE: Rgb = (0x24, 0x3d, 0x57);
const FOAM: Rgb = (0xdc, 0xe8, 0xf2);
const MIST: Rgb = (0x9f, 0xb4, 0xc8);
const HAZE: Rgb = (0x6b, 0x84, 0x9e);
const TEAL: Rgb = (0x3f, 0xd0, 0xc4);
const AMBER: Rgb = (0xff, 0xb5, 0x47);
const KELP: Rgb = (0x86, 0xd1, 0x7a);
const FLARE: Rgb = (0xf0, 0x6a, 0x6f);
const CORAL: Rgb = (0xec, 0x8f, 0x84);
const VIOLET: Rgb = (0x9a, 0xa5, 0xff);

impl Theme {
    pub fn new(depth: Depth) -> Self {
        Self { depth }
    }

    /// What the terminal says it can do, unless colour was declined altogether.
    pub fn detect() -> Self {
        let var = |name| std::env::var(name).unwrap_or_default();
        Self::new(depth_for(&var("NO_COLOR"), &var("COLORTERM"), &var("TERM")))
    }

    fn colour(&self, rgb: Rgb) -> Color {
        match self.depth {
            Depth::True => Color::Rgb(rgb.0, rgb.1, rgb.2),
            Depth::Indexed => Color::Indexed(nearest(rgb)),
            Depth::None => Color::Reset,
        }
    }

    fn fg(&self, rgb: Rgb) -> Style {
        Style::new().fg(self.colour(rgb))
    }

    /// Without colour, weight has to carry the difference.
    fn or(&self, style: Style, modifier: Modifier) -> Style {
        match self.depth {
            Depth::None => style.add_modifier(modifier),
            _ => style,
        }
    }

    /// Everything that is not an agent's own screen sits on this.
    pub fn base(&self) -> Style {
        self.fg(MIST).bg(self.colour(ABYSS))
    }

    /// The background of what is selected.
    pub fn raised(&self) -> Style {
        Style::new().bg(self.colour(SHELF))
    }

    pub fn strong(&self) -> Style {
        self.fg(FOAM).add_modifier(Modifier::BOLD)
    }

    pub fn text(&self) -> Style {
        self.fg(MIST)
    }

    /// Labels and hints, and anything inferred rather than observed. Armada
    /// must never present a guess in the same register as a fact.
    pub fn faint(&self) -> Style {
        self.or(self.fg(HAZE), Modifier::DIM)
    }

    pub fn accent(&self) -> Style {
        self.or(self.fg(TEAL), Modifier::BOLD)
    }

    /// Something needs you.
    pub fn alert(&self) -> Style {
        self.fg(AMBER).add_modifier(Modifier::BOLD)
    }

    pub fn good(&self) -> Style {
        self.fg(KELP)
    }

    pub fn bad(&self) -> Style {
        self.or(self.fg(FLARE), Modifier::BOLD)
    }

    pub fn line(&self) -> Style {
        self.or(self.fg(LINE), Modifier::DIM)
    }

    /// A name on a block of its own colour.
    pub fn badge(&self) -> Style {
        let style = Style::new().add_modifier(Modifier::BOLD);
        match self.depth {
            Depth::None => style.add_modifier(Modifier::REVERSED),
            _ => style.fg(self.colour(ABYSS)).bg(self.colour(TEAL)),
        }
    }

    pub fn agent(&self, name: &str) -> Style {
        self.fg(match name {
            "claude" => CORAL,
            "codex" => KELP,
            "agy" => VIOLET,
            _ => HAZE,
        })
    }
}

fn depth_for(no_color: &str, colorterm: &str, term: &str) -> Depth {
    if !no_color.is_empty() || term == "dumb" {
        Depth::None
    } else if matches!(colorterm, "truecolor" | "24bit") || term.ends_with("-direct") {
        Depth::True
    } else {
        Depth::Indexed
    }
}

/// The closest of the 240 fixed colours in the 256-colour palette. The first 16
/// are whatever the user made them, so they are left out.
fn nearest((r, g, b): Rgb) -> u8 {
    let level = |i: u8| if i == 0 { 0 } else { 55 + 40 * i };
    let distance = |x: Rgb| {
        let d = |a: u8, b: u8| u32::from(a.abs_diff(b)).pow(2);
        d(x.0, r) + d(x.1, g) + d(x.2, b)
    };
    (16..=255u8)
        .min_by_key(|i| {
            distance(if *i >= 232 {
                let grey = 8 + 10 * (i - 232);
                (grey, grey, grey)
            } else {
                let n = i - 16;
                (level(n / 36), level(n / 6 % 6), level(n % 6))
            })
        })
        .unwrap_or(16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_terminal_decides_the_depth_and_no_color_overrules_it() {
        assert_eq!(depth_for("", "truecolor", "xterm"), Depth::True);
        assert_eq!(depth_for("", "", "xterm-256color"), Depth::Indexed);
        assert_eq!(depth_for("1", "truecolor", "xterm"), Depth::None);
        assert_eq!(depth_for("", "", "dumb"), Depth::None);
    }

    #[test]
    fn colours_fall_back_to_their_neighbours() {
        assert_eq!(nearest((255, 0, 0)), 196);
        assert_eq!(nearest((95, 135, 175)), 67);
        assert_eq!(nearest((8, 8, 8)), 232);
    }

    #[test]
    fn text_can_be_read_against_its_background() {
        let light = |(r, g, b): Rgb| {
            let c = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * c(r) + 0.7152 * c(g) + 0.0722 * c(b)
        };
        let contrast = |a, b| (light(a) + 0.05) / (light(b) + 0.05);
        for fg in [FOAM, MIST, TEAL, AMBER, KELP, FLARE, CORAL, VIOLET] {
            assert!(contrast(fg, ABYSS) >= 4.5 && contrast(fg, SHELF) >= 4.5);
        }
        assert!(contrast(HAZE, ABYSS) >= 4.5, "faint, but still text");
    }
}
