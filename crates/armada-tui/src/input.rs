use std::io::Read;

/// A keystroke, decoded far enough for the cockpit's own bindings.
///
/// Deliberately incomplete. The cockpit only needs to recognise the keys it
/// binds; everything else is passed through to the vessel verbatim, which is
/// why the raw bytes travel alongside the decoded form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Ctrl(char),
    Enter,
    Tab,
    BackTab,
    Backspace,
    Esc,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    ShiftPageUp,
    ShiftPageDown,
    /// Something the mouse did. Never forwarded: it is about Armada's screen,
    /// not the agent's.
    Mouse(Mouse),
    /// Text pasted in one go, without the markers around it.
    Paste(String),
    /// Not a key: the terminal says what its background is. Never forwarded.
    Background(u8, u8, u8),
    /// A recognised sequence we have no name for. Carries its bytes so it can
    /// still be forwarded.
    Other,
}

/// What the mouse did, and where, counting from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mouse {
    pub action: MouseAction,
    pub column: u16,
    pub row: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Click,
    /// Moving with the button held.
    Drag,
    Release,
    WheelUp,
    WheelDown,
    /// Buttons Armada has no use for.
    Other,
}

/// One keystroke: what it means, and the bytes it arrived as.
///
/// Both halves matter. The cockpit dispatches on `key`; attach mode forwards
/// `bytes` untouched, because re-encoding a decoded keystroke back into a byte
/// sequence loses exactly the things a terminal application cares about —
/// modified function keys, bracketed paste, mouse reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    pub key: Key,
    pub bytes: Vec<u8>,
}

/// Turns a byte stream into keystrokes, holding back incomplete sequences.
///
/// A read can land in the middle of an escape sequence or a multi-byte
/// character; both are held until the rest arrives rather than being decoded
/// wrongly.
#[derive(Debug, Default)]
pub struct KeyDecoder {
    buf: Vec<u8>,
    /// Whether the terminal has been asked something it has yet to answer.
    /// Otherwise what starts an answer is Alt-].
    asked: bool,
}

/// Asks the terminal for its background.
pub const ASK_BACKGROUND: &[u8] = b"\x1b]11;?\x1b\\";

/// How it begins to answer.
const ANSWER: &[u8] = b"\x1b]11;";

impl KeyDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether to look out for an answer from the terminal.
    pub fn await_answer(&mut self, asked: bool) {
        self.asked = asked;
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Input> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();

        while !self.buf.is_empty() {
            match self.decode_one() {
                Some(n) => {
                    let raw: Vec<u8> = self.buf.drain(..n).collect();
                    let key = classify(&raw);
                    out.push(Input { key, bytes: raw });
                }
                // Incomplete: wait for more bytes.
                None => break,
            }
        }
        out
    }

    /// How many bytes the next keystroke occupies, or `None` if incomplete.
    fn decode_one(&self) -> Option<usize> {
        let b = *self.buf.first()?;

        if b != 0x1b {
            // A UTF-8 scalar may span up to four bytes.
            let width = utf8_width(b);
            return if self.buf.len() >= width {
                Some(width)
            } else {
                None
            };
        }

        // ESC alone is Esc; ESC + more is a sequence. We cannot tell them apart
        // from bytes alone — a real terminal distinguishes them by timing — so a
        // lone ESC is only reported once something follows it or the caller
        // flushes. Treating a bare trailing ESC as Esc immediately would break
        // every arrow key, which is the far more common case.
        if self.buf.len() == 1 {
            return None;
        }

        if self.buf.starts_with(PASTE_START) {
            // Held until the end marker, however many reads that takes.
            return self
                .buf
                .windows(PASTE_END.len())
                .position(|w| w == PASTE_END)
                .map(|at| at + PASTE_END.len());
        }

        let so_far = self.buf.len().min(ANSWER.len());
        if self.asked && self.buf[..so_far] == ANSWER[..so_far] {
            let bell = self.buf.iter().position(|b| *b == 0x07).map(|at| at + 1);
            let end = self.buf.windows(2).position(|w| w == b"\x1b\\");
            return bell.or(end.map(|at| at + 2));
        }

        match self.buf[1] {
            b'[' | b'O' => {
                // CSI/SS3: parameters, then a final byte in @..~.
                for (i, c) in self.buf.iter().enumerate().skip(2) {
                    if (0x40..=0x7e).contains(c) {
                        return Some(i + 1);
                    }
                }
                None
            }
            // ESC followed by an ordinary byte: Alt-<key>, forwarded as-is.
            _ => Some(2),
        }
    }

    /// Report a lone trailing ESC as `Esc`.
    ///
    /// Called when input has gone quiet, which is the only way to distinguish a
    /// pressed Escape key from the start of an unfinished sequence.
    pub fn flush_pending_escape(&mut self) -> Option<Input> {
        if self.buf.as_slice() == [0x1b] {
            self.buf.clear();
            return Some(Input {
                key: Key::Esc,
                bytes: vec![0x1b],
            });
        }
        None
    }

    pub fn is_pending(&self) -> bool {
        !self.buf.is_empty()
    }
}

/// What a terminal puts around pasted text once asked to.
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

fn utf8_width(first: u8) -> usize {
    match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        // A stray continuation byte: consume it rather than stalling forever.
        _ => 1,
    }
}

fn classify(raw: &[u8]) -> Key {
    if let Some(text) = raw
        .strip_prefix(PASTE_START)
        .and_then(|r| r.strip_suffix(PASTE_END))
    {
        return Key::Paste(String::from_utf8_lossy(text).into_owned());
    }
    if let Some(report) = raw.strip_prefix(b"\x1b[<") {
        return mouse(report).map_or(Key::Other, Key::Mouse);
    }
    if let Some(answer) = raw.strip_prefix(ANSWER) {
        return background(answer).map_or(Key::Other, |(r, g, b)| Key::Background(r, g, b));
    }
    match raw {
        [0x1b] => Key::Esc,
        [0x0d] | [0x0a] => Key::Enter,
        [0x09] => Key::Tab,
        [0x7f] | [0x08] => Key::Backspace,
        [0x1b, b'[', b'A'] => Key::Up,
        [0x1b, b'[', b'B'] => Key::Down,
        [0x1b, b'[', b'C'] => Key::Right,
        [0x1b, b'[', b'D'] => Key::Left,
        [0x1b, b'[', b'H'] => Key::Home,
        [0x1b, b'[', b'F'] => Key::End,
        [0x1b, b'[', b'Z'] => Key::BackTab,
        [0x1b, b'[', b'5', b'~'] => Key::PageUp,
        [0x1b, b'[', b'6', b'~'] => Key::PageDown,
        b"\x1b[5;2~" => Key::ShiftPageUp,
        b"\x1b[6;2~" => Key::ShiftPageDown,
        // C0 controls map to Ctrl-<key>, but not with one offset: 0x01..=0x1a
        // are the letters, while 0x1c..=0x1f are Ctrl-\, ], ^ and _, which sit
        // 0x40 below their printable forms. 0x1b is Esc and is matched above.
        [c @ 0x01..=0x1a] => Key::Ctrl((c + 0x60) as char),
        [c @ 0x1c..=0x1f] => Key::Ctrl((c + 0x40) as char),
        _ => match std::str::from_utf8(raw) {
            Ok(s) => match s.chars().next() {
                Some(c) => Key::Char(c),
                None => Key::Other,
            },
            Err(_) => Key::Other,
        },
    }
}

/// Read `rgb:2e2e/2e2e/3838`, whose parts have one to four digits each.
fn background(answer: &[u8]) -> Option<(u8, u8, u8)> {
    let answer = std::str::from_utf8(answer).ok()?;
    let colour = answer.trim_end_matches(['\x07', '\\', '\x1b']);
    let mut parts = colour.strip_prefix("rgb:")?.split('/').map(|digits| {
        let most = 16u32.checked_pow(digits.len().try_into().ok()?)? - 1;
        let part = u32::from_str_radix(digits, 16).ok()?;
        u8::try_from((part * 255).checked_div(most)?).ok()
    });
    let mut next = || parts.next()?;
    let rgb = (next()?, next()?, next()?);
    parts.next().is_none().then_some(rgb)
}

/// Read a mouse report: `button;column;row`, then `M`, or `m` on letting go.
fn mouse(report: &[u8]) -> Option<Mouse> {
    let report = std::str::from_utf8(report).ok()?;
    let pressed = report.ends_with('M');
    let mut fields = report.get(..report.len().checked_sub(1)?)?.split(';');
    let mut next = || fields.next()?.parse::<u16>().ok();
    let (button, column, row) = (next()?, next()?, next()?);
    Some(Mouse {
        // Shift, Alt and Ctrl are bits 4, 8 and 16, and change nothing here.
        action: match button & !0b1_1100 {
            0 if pressed => MouseAction::Click,
            0 => MouseAction::Release,
            32 if pressed => MouseAction::Drag,
            64 => MouseAction::WheelUp,
            65 => MouseAction::WheelDown,
            _ => MouseAction::Other,
        },
        column: column.saturating_sub(1),
        row: row.saturating_sub(1),
    })
}

/// Something the stdin thread has to say.
#[derive(Debug, PartialEq, Eq)]
pub enum Stdin {
    Bytes(Vec<u8>),
    /// End of file: the terminal is gone and nobody can reach the cockpit.
    ///
    /// Explicit because silence is not evidence of it. A cockpit that could not
    /// tell the two apart was once found spinning, four processes deep, a day
    /// after its terminals had closed.
    Closed,
}

/// Reads stdin on a dedicated thread, forwarding raw bytes.
///
/// One long-lived reader serves both modes. Starting and stopping a thread
/// around attach would not work anyway: a thread blocked in `read` cannot be
/// cancelled, and bytes buffered by a second reader would be lost at the
/// handover.
pub fn read_stdin(send: impl Fn(Stdin) + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("armada:stdin".into())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buf = [0u8; 4096];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => send(Stdin::Bytes(buf[..n].to_vec())),
                    Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            send(Stdin::Closed);
        })?;
    Ok(())
}

/// A notch of the wheel at this row and column, the way the program on `screen`
/// asked to be told of it. `None` if it did not ask.
pub fn wheel(
    screen: &armada_pty::vt100::Screen,
    up: bool,
    (row, column): (u16, u16),
) -> Option<Vec<u8>> {
    use armada_pty::vt100::{MouseProtocolEncoding, MouseProtocolMode};
    if matches!(
        screen.mouse_protocol_mode(),
        MouseProtocolMode::None | MouseProtocolMode::Press
    ) {
        return None;
    }
    let button = if up { 64 } else { 65 };
    let (x, y) = (column + 1, row + 1);
    if screen.mouse_protocol_encoding() == MouseProtocolEncoding::Sgr {
        return Some(format!("\x1b[<{button};{x};{y}M").into_bytes());
    }
    // The old way has one byte for each, and puts nothing past the 223rd. The
    // edge is as good a place for a wheel.
    let byte = |n: u16| (n + 32).min(255) as u8;
    let mut bytes = b"\x1b[M".to_vec();
    bytes.extend([byte(button), byte(x), byte(y)]);
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(input: &[u8]) -> Vec<Key> {
        KeyDecoder::new()
            .feed(input)
            .into_iter()
            .map(|i| i.key)
            .collect()
    }

    #[test]
    fn the_wheel_is_told_only_to_who_asked_and_as_they_asked() {
        let told = |modes: &str, up| {
            let mut parser = armada_pty::vt100::Parser::new(40, 300, 0);
            parser.process(modes.as_bytes());
            wheel(parser.screen(), up, (4, 249))
        };
        assert_eq!(told("", true), None);
        assert_eq!(told("\x1b[?1049h", true), None);
        let sgr = told("\x1b[?1003h\x1b[?1006h", true);
        assert_eq!(sgr.unwrap(), b"\x1b[<64;250;5M");
        let old = told("\x1b[?1000h", false);
        assert_eq!(old.unwrap(), [0x1b, b'[', b'M', 97, 255, 37]);
    }

    #[test]
    fn an_answer_about_the_background_is_told_from_keys() {
        let mut decoder = KeyDecoder::new();
        // Nothing was asked, so this is Alt-] and a digit.
        assert_eq!(decoder.feed(b"\x1b]1").len(), 2);

        for answer in [
            &b"\x1b]11;rgb:2e2e/2e2e/3838\x1b\\"[..],
            b"\x1b]11;rgb:2e/2e/38\x07",
        ] {
            for cut in 1..answer.len() {
                let mut decoder = KeyDecoder::new();
                decoder.await_answer(true);
                assert_eq!(decoder.feed(&answer[..cut]), [], "cut at {cut}");
                let mut rest = answer[cut..].to_vec();
                rest.push(b'n');
                let keys: Vec<Key> = decoder.feed(&rest).into_iter().map(|i| i.key).collect();
                assert_eq!(keys, [Key::Background(0x2e, 0x2e, 0x38), Key::Char('n')]);
            }
        }

        decoder.await_answer(true);
        assert_eq!(decoder.feed(b"\x1b]x").len(), 2, "Alt-] all the same");
        let odd = decoder.feed(b"\x1b]11;rgb:zz/0/0\x07");
        assert_eq!(odd[0].key, Key::Other);
    }

    #[test]
    fn plain_characters_decode() {
        assert_eq!(
            keys(b"abc"),
            vec![Key::Char('a'), Key::Char('b'), Key::Char('c')]
        );
    }

    #[test]
    fn control_keys_decode() {
        assert_eq!(keys(b"\r"), vec![Key::Enter]);
        assert_eq!(keys(b"\n"), vec![Key::Enter]);
        assert_eq!(keys(b"\t"), vec![Key::Tab]);
        assert_eq!(keys(b"\x7f"), vec![Key::Backspace]);
        assert_eq!(keys(b"\x03"), vec![Key::Ctrl('c')]);
        assert_eq!(keys(b"\x1d"), vec![Key::Ctrl(']')]);
    }

    #[test]
    fn arrow_keys_decode() {
        assert_eq!(
            keys(b"\x1b[A\x1b[B\x1b[C\x1b[D"),
            vec![Key::Up, Key::Down, Key::Right, Key::Left]
        );
    }

    #[test]
    fn multi_byte_characters_decode() {
        assert_eq!(keys("é".as_bytes()), vec![Key::Char('é')]);
        assert_eq!(keys("你".as_bytes()), vec![Key::Char('你')]);
        assert_eq!(keys("🚀".as_bytes()), vec![Key::Char('🚀')]);
    }

    #[test]
    fn a_sequence_split_across_reads_is_held_until_complete() {
        // The kernel splits wherever it likes; an escape sequence arriving in
        // two pieces must not decode as Esc followed by garbage.
        let mut d = KeyDecoder::new();
        assert!(d.feed(b"\x1b").is_empty(), "incomplete: nothing yet");
        assert!(d.feed(b"[").is_empty(), "still incomplete");
        let out = d.feed(b"A");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].key, Key::Up);
    }

    #[test]
    fn a_character_split_across_reads_is_held_until_complete() {
        let mut d = KeyDecoder::new();
        let bytes = "你".as_bytes();
        assert!(d.feed(&bytes[..1]).is_empty());
        assert!(d.feed(&bytes[1..2]).is_empty());
        let out = d.feed(&bytes[2..]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].key, Key::Char('你'));
    }

    #[test]
    fn a_lone_escape_is_only_reported_on_flush() {
        // Reporting it immediately would break every arrow key, since they all
        // start with the same byte.
        let mut d = KeyDecoder::new();
        assert!(d.feed(b"\x1b").is_empty());
        assert!(d.is_pending());
        let flushed = d.flush_pending_escape().expect("escape after quiet input");
        assert_eq!(flushed.key, Key::Esc);
        assert!(!d.is_pending());
    }

    #[test]
    fn flush_does_not_fire_on_a_partial_sequence() {
        let mut d = KeyDecoder::new();
        d.feed(b"\x1b[");
        assert!(
            d.flush_pending_escape().is_none(),
            "a partial CSI is not an Escape keypress"
        );
    }

    #[test]
    fn raw_bytes_are_preserved_for_passthrough() {
        // Attach mode forwards these verbatim, so they must survive decoding
        // exactly as they arrived.
        let out = KeyDecoder::new().feed(b"\x1b[1;5Ax");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].bytes, b"\x1b[1;5A");
        assert_eq!(out[1].bytes, b"x");
    }

    #[test]
    fn the_mouse_is_understood() {
        let what = |raw: &[u8]| match &keys(raw)[..] {
            [Key::Mouse(m)] => (m.action, m.column, m.row),
            other => panic!("{other:?}"),
        };
        assert_eq!(what(b"\x1b[<0;1;1M"), (MouseAction::Click, 0, 0));
        assert_eq!(what(b"\x1b[<0;12;3m"), (MouseAction::Release, 11, 2));
        assert_eq!(what(b"\x1b[<32;12;3M"), (MouseAction::Drag, 11, 2));
        assert_eq!(what(b"\x1b[<34;12;3M"), (MouseAction::Other, 11, 2));
        assert_eq!(what(b"\x1b[<68;200;40M"), (MouseAction::WheelUp, 199, 39));
        assert_eq!(what(b"\x1b[<65;1;1M"), (MouseAction::WheelDown, 0, 0));
        assert_eq!(keys(b"\x1b[<0;1M"), vec![Key::Other]);
        assert_eq!(keys(b"\x1b[<M"), vec![Key::Other]);
    }

    #[test]
    fn a_paste_is_one_key_however_it_is_split() {
        let mut d = KeyDecoder::new();
        assert!(d.feed(b"\x1b[200~line 1\nq").is_empty());
        assert!(d.feed(b"\x1b[A \x1b[20").is_empty());
        let out = d.feed(b"1~x");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].key, Key::Paste("line 1\nq\x1b[A ".into()));
        assert_eq!(out[1].key, Key::Char('x'));
    }

    #[test]
    fn a_burst_decodes_in_order() {
        let out = KeyDecoder::new().feed(b"hi\r\x1b[Bq");
        let ks: Vec<_> = out.into_iter().map(|i| i.key).collect();
        assert_eq!(
            ks,
            vec![
                Key::Char('h'),
                Key::Char('i'),
                Key::Enter,
                Key::Down,
                Key::Char('q')
            ]
        );
    }
}
