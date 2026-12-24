//! Colours: a night sea, lit by a few instruments.
//!
//! Amber is kept for one thing, a session that needs you, so that it can be
//! seen from across the room.

use std::collections::BTreeMap;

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
    colours: Colours,
}

type Rgb = (u8, u8, u8);

// Which colour is which, in `COLOURS`.
const ABYSS: usize = 0;
const SHELF: usize = 1;
const LINE: usize = 2;
const FOAM: usize = 3;
const MIST: usize = 4;
const HAZE: usize = 5;
const TEAL: usize = 6;
const AMBER: usize = 7;
const KELP: usize = 8;
const FLARE: usize = 9;
const CLAUDE: usize = 10;
const CODEX: usize = 11;
const AGY: usize = 12;

/// Each colour by the name it has in `config.toml`.
const COLOURS: [(&str, Rgb); 13] = [
    ("background", (0x08, 0x12, 0x1f)),
    ("selection", (0x12, 0x25, 0x3a)),
    ("line", (0x24, 0x3d, 0x57)),
    ("strong", (0xdc, 0xe8, 0xf2)),
    ("text", (0x9f, 0xb4, 0xc8)),
    ("faint", (0x6b, 0x84, 0x9e)),
    ("accent", (0x3f, 0xd0, 0xc4)),
    ("needs-you", (0xff, 0xb5, 0x47)),
    ("good", (0x86, 0xd1, 0x7a)),
    ("bad", (0xf0, 0x6a, 0x6f)),
    ("claude", (0xec, 0x8f, 0x84)),
    ("codex", (0x86, 0xd1, 0x7a)),
    ("agy", (0x9a, 0xa5, 0xff)),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colours([Rgb; COLOURS.len()]);

impl Default for Colours {
    fn default() -> Self {
        Self(COLOURS.map(|(_, rgb)| rgb))
    }
}

impl Colours {
    /// The usual colours, but for those named.
    pub fn with(changes: &BTreeMap<String, String>) -> Result<Self, String> {
        let mut colours = Self::default();
        for (name, value) in changes {
            let slot = COLOURS
                .iter()
                .position(|(known, _)| known == name)
                .ok_or_else(|| format!("no colour is called \"{name}\""))?;
            colours.0[slot] = hex(value)
                .ok_or_else(|| format!("{name}: \"{value}\" is not a colour like \"#3fd0c4\""))?;
        }
        Ok(colours)
    }
}

fn hex(text: &str) -> Option<Rgb> {
    let digits = text.strip_prefix('#').filter(|d| d.len() == 6)?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let n = u32::from_str_radix(digits, 16).ok()?;
    let [_, r, g, b] = n.to_be_bytes();
    Some((r, g, b))
}

impl Theme {
    pub fn new(depth: Depth) -> Self {
        Self {
            depth,
            colours: Colours::default(),
        }
    }

    pub fn coloured(self, colours: Colours) -> Self {
        Self { colours, ..self }
    }

    /// What the terminal says it can do, unless colour was declined altogether.
    pub fn detect() -> Self {
        let var = |name| std::env::var(name).unwrap_or_default();
        Self::new(depth_for(&var("NO_COLOR"), &var("COLORTERM"), &var("TERM")))
    }

    fn colour(&self, slot: usize) -> Color {
        let rgb = self.colours.0[slot];
        match self.depth {
            Depth::True => Color::Rgb(rgb.0, rgb.1, rgb.2),
            Depth::Indexed => Color::Indexed(nearest(rgb)),
            Depth::None => Color::Reset,
        }
    }

    fn fg(&self, slot: usize) -> Style {
        Style::new().fg(self.colour(slot))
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
            "claude" => CLAUDE,
            "codex" => CODEX,
            "agy" => AGY,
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
    fn a_named_colour_can_be_changed() {
        let changes = [("needs-you".to_string(), "#FF00aa".to_string())].into();
        let theme = Theme::new(Depth::True).coloured(Colours::with(&changes).unwrap());
        assert_eq!(theme.alert().fg, Some(Color::Rgb(0xff, 0, 0xaa)));
        assert_eq!(theme.accent(), Theme::new(Depth::True).accent());
        for (name, value) in [("sea", "#000000"), ("text", "#00000"), ("text", "#+00000")] {
            assert!(Colours::with(&[(name.into(), value.into())].into()).is_err());
        }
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
        let contrast =
            |a: usize, b: usize| (light(COLOURS[a].1) + 0.05) / (light(COLOURS[b].1) + 0.05);
        for fg in [FOAM, MIST, TEAL, AMBER, KELP, FLARE, CLAUDE, CODEX, AGY] {
            assert!(contrast(fg, ABYSS) >= 4.5 && contrast(fg, SHELF) >= 4.5);
        }
        assert!(contrast(HAZE, ABYSS) >= 4.5, "faint, but still text");
    }
}
