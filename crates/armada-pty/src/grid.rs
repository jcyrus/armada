use armada_core::{Geometry, TermFrame};

/// How many scrolled-off rows each vessel retains.
pub const DEFAULT_SCROLLBACK: usize = 2000;

/// Select the alternate screen buffer, saving the cursor.
const ENTER_ALT_SCREEN: &[u8] = b"\x1b[?1049h";
/// Return to the primary screen buffer, restoring the cursor.
const LEAVE_ALT_SCREEN: &[u8] = b"\x1b[?1049l";

/// A vessel's terminal state, and the frame codec built on top of it.
///
/// # Lossless in, lossy out
///
/// [`process`](Self::process) must receive **every** byte the child writes.
/// A terminal is a state machine; dropping bytes mid-escape-sequence corrupts
/// the grid permanently, and no later frame can repair it.
///
/// Frames going *out* are a different matter. They may be dropped, coalesced,
/// or rate-limited freely, because any gap is repaired by sending a fresh
/// [`keyframe`](Self::keyframe). That asymmetry is the whole reason the parser
/// lives on the reader thread while frame emission does not.
///
/// # Frame stream
///
/// Frames form one linear, sequence-numbered stream per vessel. A delta is
/// meaningful only against the frame immediately before it, so a client that
/// misses one needs a keyframe rather than the next delta.
pub struct Grid {
    parser: vt100::Parser,
    /// The screen as of the last emitted frame. `None` means the next frame
    /// must be a keyframe: either nothing has been sent yet, or a resize
    /// invalidated the previous screen's dimensions.
    prev: Option<vt100::Screen>,
    seq: u64,
    geometry: Geometry,
    /// Every byte ever fed to the parser. The cockpit watches this to tell a
    /// vessel that is producing output from one that has gone quiet — the only
    /// liveness signal available without hooks.
    bytes_processed: u64,
}

impl Grid {
    pub fn new(geometry: Geometry) -> Self {
        Self::with_scrollback(geometry, DEFAULT_SCROLLBACK)
    }

    pub fn with_scrollback(geometry: Geometry, scrollback: usize) -> Self {
        Self {
            parser: vt100::Parser::new(geometry.rows, geometry.cols, scrollback),
            prev: None,
            seq: 0,
            geometry,
            bytes_processed: 0,
        }
    }

    /// Feed bytes from the PTY. Never drop bytes before this call.
    pub fn process(&mut self, bytes: &[u8]) {
        self.bytes_processed += bytes.len() as u64;
        self.parser.process(bytes);
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    /// Total bytes fed to the parser since the vessel started.
    pub fn bytes_processed(&self) -> u64 {
        self.bytes_processed
    }

    /// The visible screen as lines, for rendering a viewport into it.
    pub fn rows(&self) -> Vec<String> {
        self.parser.screen().rows(0, self.geometry.cols).collect()
    }

    pub fn geometry(&self) -> Geometry {
        self.geometry
    }

    pub fn alt_screen(&self) -> bool {
        self.parser.screen().alternate_screen()
    }

    pub fn cursor_position(&self) -> (u16, u16) {
        self.parser.screen().cursor_position()
    }

    /// The visible screen as plain text, for tests and logging.
    pub fn contents(&self) -> String {
        self.parser.screen().contents()
    }

    /// The rendered state of the visible screen, without the buffer-selection
    /// prefix and without touching the frame stream.
    ///
    /// This is "what the screen looks like", not a wire payload — see
    /// [`keyframe`](Self::keyframe) for the form a client can actually apply.
    /// Useful for assertions and debugging.
    pub fn snapshot(&self) -> Vec<u8> {
        self.parser.screen().state_formatted()
    }

    /// A self-contained frame that reproduces the whole screen.
    ///
    /// Two things beyond the raw screen contents:
    ///
    /// - `state_formatted` rather than `contents_formatted`, so input modes
    ///   (bracketed paste, application cursor keys, mouse reporting) travel
    ///   with it. A client attaching mid-session needs those to behave, not
    ///   just to look right.
    /// - An explicit alternate-screen selection prefix. **`vt100` does not
    ///   encode the alternate-screen mode in either `state_formatted` or
    ///   `state_diff`** — verified: a client fed the output of a screen that is
    ///   in the alternate buffer lands in the primary one and paints alt
    ///   content over the user's shell history. Without this prefix a keyframe
    ///   is not self-contained, which is the one thing a keyframe must be.
    pub fn keyframe(&mut self) -> TermFrame {
        let screen = self.parser.screen();
        let alt = screen.alternate_screen();

        let mut payload = Vec::new();
        payload.extend_from_slice(if alt {
            ENTER_ALT_SCREEN
        } else {
            LEAVE_ALT_SCREEN
        });
        payload.extend_from_slice(&screen.state_formatted());

        self.prev = Some(screen.clone());
        self.seq += 1;
        TermFrame::keyframe(self.seq, alt, payload)
    }

    /// The next frame in the stream, or `None` if nothing changed.
    ///
    /// Yields a keyframe rather than a delta when a delta could not express the
    /// change: on the first call, after a resize, and across an
    /// alternate-screen transition.
    pub fn next_frame(&mut self) -> Option<TermFrame> {
        // A diff cannot cross a buffer switch: `state_diff` does not encode the
        // mode change, and diffing the alternate buffer's contents against the
        // primary buffer's is meaningless even where it is well-defined.
        let must_keyframe = match &self.prev {
            None => true,
            Some(prev) => self.parser.screen().alternate_screen() != prev.alternate_screen(),
        };
        if must_keyframe {
            return Some(self.keyframe());
        }

        let payload = {
            let prev = self.prev.as_ref().expect("checked immediately above");
            self.parser.screen().state_diff(prev)
        };
        if payload.is_empty() {
            return None;
        }

        let screen = self.parser.screen();
        let alt = screen.alternate_screen();
        let snapshot = screen.clone();
        self.prev = Some(snapshot);
        self.seq += 1;
        Some(TermFrame::delta(self.seq, alt, payload))
    }

    /// Resize the emulator's grid.
    ///
    /// This drops the previous screen: a diff between two different geometries
    /// is meaningless, so the next frame is forced to be a keyframe. Callers
    /// must serialise this against [`process`](Self::process) — which the
    /// borrow checker enforces, since both take `&mut self`.
    pub fn resize(&mut self, geometry: Geometry) {
        if geometry == self.geometry {
            return;
        }
        self.parser
            .screen_mut()
            .set_size(geometry.rows, geometry.cols);
        self.geometry = geometry;
        self.prev = None;
    }

    /// Sequence number of the most recently emitted frame.
    pub fn seq(&self) -> u64 {
        self.seq
    }
}

impl std::fmt::Debug for Grid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grid")
            .field("geometry", &self.geometry)
            .field("seq", &self.seq)
            .field("alt_screen", &self.alt_screen())
            .field("has_prev", &self.prev.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> Grid {
        Grid::with_scrollback(Geometry::new(40, 10), 100)
    }

    #[test]
    fn first_frame_is_always_a_keyframe() {
        let mut g = grid();
        g.process(b"hello");
        let f = g.next_frame().expect("a first frame");
        assert!(f.is_self_contained());
        assert_eq!(f.seq, 1);
    }

    #[test]
    fn an_unchanged_screen_emits_nothing() {
        let mut g = grid();
        g.process(b"hello");
        g.next_frame().expect("first frame");
        assert!(
            g.next_frame().is_none(),
            "an idle vessel must not produce frames"
        );
    }

    #[test]
    fn subsequent_frames_are_deltas() {
        let mut g = grid();
        g.process(b"hello");
        g.next_frame().expect("keyframe");
        g.process(b" world");
        let f = g.next_frame().expect("delta");
        assert!(!f.is_self_contained());
        assert_eq!(f.seq, 2);
    }

    #[test]
    fn a_delta_is_smaller_than_a_keyframe() {
        // The entire point of deltas: bandwidth. If this inverts, the codec is
        // costing more than it saves.
        let mut g = grid();
        g.process("x".repeat(300).as_bytes());
        g.next_frame().expect("keyframe");
        g.process(b"y");
        let delta = g.next_frame().expect("delta");
        let keyframe = g.keyframe();
        assert!(
            delta.len() < keyframe.len(),
            "delta {} bytes was not smaller than keyframe {} bytes",
            delta.len(),
            keyframe.len()
        );
    }

    #[test]
    fn resize_forces_the_next_frame_to_be_a_keyframe() {
        let mut g = grid();
        g.process(b"hello");
        g.next_frame().expect("keyframe");
        g.process(b" world");
        g.next_frame().expect("delta");

        g.resize(Geometry::new(80, 24));
        assert_eq!(g.geometry(), Geometry::new(80, 24));

        let f = g.next_frame().expect("frame after resize");
        assert!(
            f.is_self_contained(),
            "a delta across a geometry change is meaningless"
        );
    }

    #[test]
    fn resizing_to_the_same_geometry_is_a_no_op() {
        let mut g = grid();
        g.process(b"hello");
        g.next_frame().expect("keyframe");
        g.resize(g.geometry());
        assert!(
            g.next_frame().is_none(),
            "a no-op resize must not invalidate the delta chain"
        );
    }

    #[test]
    fn alt_screen_is_tracked() {
        let mut g = grid();
        assert!(!g.alt_screen());
        g.process(b"\x1b[?1049h");
        assert!(g.alt_screen());
        let f = g.keyframe();
        assert!(f.alt_screen);
        g.process(b"\x1b[?1049l");
        assert!(!g.alt_screen());
    }

    #[test]
    fn a_degenerate_geometry_does_not_panic_the_parser() {
        // vt100 0.16 panics with an arithmetic overflow below 2x2. Geometry
        // clamps so this should be unreachable — but the PTY reader thread is
        // the worst imaginable place to find out that it is not, since the
        // panic would silently end parsing for the vessel.
        for (cols, rows) in [(0, 0), (1, 1), (1, 2), (2, 1), (2, 2), (3, 2)] {
            let mut g = Grid::with_scrollback(Geometry::new(cols, rows), 10);
            g.process(b"ARMADA\r\nthis line wraps around and around\r\n");
            g.process("wide \u{4f60}\u{597d} \u{1f680} and an emoji\r\n".as_bytes());
            g.process(b"\x1b[5;20Hout of range cursor move");
            let _ = g.keyframe();
            let _ = g.next_frame();
        }
    }

    #[test]
    fn resizing_down_to_a_degenerate_geometry_does_not_panic() {
        let mut g = Grid::with_scrollback(Geometry::new(80, 24), 50);
        g.process(b"some content that is wider than two columns\r\n");
        g.resize(Geometry::new(0, 0));
        g.process(b"more content after shrinking\r\n");
        let _ = g.keyframe();
    }

    #[test]
    fn keyframe_advances_the_sequence() {
        let mut g = grid();
        assert_eq!(g.seq(), 0);
        g.keyframe();
        assert_eq!(g.seq(), 1);
        g.keyframe();
        assert_eq!(g.seq(), 2);
    }
}
