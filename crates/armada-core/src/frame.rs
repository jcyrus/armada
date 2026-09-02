/// What a terminal frame carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FrameKind {
    /// A complete screen. Self-contained: a client can start from this alone.
    Keyframe,
    /// A screen-to-screen difference. Only meaningful applied to the frame
    /// immediately before it.
    Delta,
}

/// One unit of terminal output delivered to a client.
///
/// Frames are the *lossy* half of Armada's stream. The parse path that produces
/// them is lossless — dropping bytes before the emulator corrupts grid state
/// irrecoverably — but frames themselves may be dropped freely, because any gap
/// is repaired by sending the client a fresh [`FrameKind::Keyframe`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TermFrame {
    /// Monotonic per vessel. Gaps are meaningful: they mean frames were
    /// dropped and the client needs a resync.
    pub seq: u64,
    pub kind: FrameKind,
    /// Whether the vessel was in the alternate screen buffer when this frame
    /// was produced. Clients use it to decide whether scrollback applies.
    pub alt_screen: bool,
    /// ANSI bytes, ready to write straight to a terminal.
    pub payload: Vec<u8>,
}

impl TermFrame {
    pub fn keyframe(seq: u64, alt_screen: bool, payload: Vec<u8>) -> Self {
        Self {
            seq,
            kind: FrameKind::Keyframe,
            alt_screen,
            payload,
        }
    }

    pub fn delta(seq: u64, alt_screen: bool, payload: Vec<u8>) -> Self {
        Self {
            seq,
            kind: FrameKind::Delta,
            alt_screen,
            payload,
        }
    }

    /// Whether this frame can be applied without any preceding frame.
    pub const fn is_self_contained(&self) -> bool {
        matches!(self.kind, FrameKind::Keyframe)
    }

    pub fn len(&self) -> usize {
        self.payload.len()
    }

    pub fn is_empty(&self) -> bool {
        self.payload.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframes_are_self_contained_and_deltas_are_not() {
        assert!(TermFrame::keyframe(1, false, vec![b'x']).is_self_contained());
        assert!(!TermFrame::delta(2, false, vec![b'x']).is_self_contained());
    }

    #[test]
    fn length_reflects_payload() {
        let f = TermFrame::keyframe(1, true, vec![0x1b, b'[', b'2', b'J']);
        assert_eq!(f.len(), 4);
        assert!(!f.is_empty());
        assert!(TermFrame::delta(2, false, Vec::new()).is_empty());
    }

    #[test]
    fn alt_screen_flag_round_trips() {
        assert!(TermFrame::keyframe(1, true, Vec::new()).alt_screen);
        assert!(!TermFrame::keyframe(1, false, Vec::new()).alt_screen);
    }
}
