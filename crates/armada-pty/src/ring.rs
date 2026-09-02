use std::collections::VecDeque;

/// Default raw-byte retention per vessel.
///
/// Deliberately small. This ring exists only for exact-byte replay; a client
/// reattaching is served from the terminal grid and its scrollback, not from
/// here. 30 vessels at 1 MiB is 30 MiB resident, which is a reasonable ceiling
/// for a developer tool.
pub const DEFAULT_CAPACITY: usize = 1024 * 1024;

/// A fixed-capacity byte buffer that discards its oldest content.
///
/// This is the *lossy* tail of the reader path. Dropping old bytes is safe:
/// they are history. Dropping new bytes would not be — and neither would
/// blocking to avoid a drop, which is why this type has no fallible or
/// blocking write.
#[derive(Debug)]
pub struct RingBuffer {
    buf: VecDeque<u8>,
    capacity: usize,
    total_written: u64,
    dropped: u64,
}

impl RingBuffer {
    /// Create a ring holding at most `capacity` bytes. A zero capacity is
    /// promoted to 1; a ring that can hold nothing is never what a caller means.
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            buf: VecDeque::with_capacity(capacity),
            capacity,
            total_written: 0,
            dropped: 0,
        }
    }

    /// Append bytes, evicting from the front to stay within capacity.
    ///
    /// Never fails and never blocks — it runs on the PTY reader thread.
    pub fn write(&mut self, bytes: &[u8]) {
        self.total_written += bytes.len() as u64;

        // A single write larger than the whole ring: keep only its tail.
        if bytes.len() >= self.capacity {
            let keep_from = bytes.len() - self.capacity;
            self.dropped += self.buf.len() as u64 + keep_from as u64;
            self.buf.clear();
            self.buf.extend(&bytes[keep_from..]);
            return;
        }

        let overflow = (self.buf.len() + bytes.len()).saturating_sub(self.capacity);
        if overflow > 0 {
            self.buf.drain(..overflow);
            self.dropped += overflow as u64;
        }
        self.buf.extend(bytes);
    }

    /// Bytes currently retained.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Every byte ever handed to [`write`](Self::write), including dropped ones.
    ///
    /// Consumers use this to detect gaps: if it advances by more than they
    /// consumed, they missed data and need a resync.
    pub fn total_written(&self) -> u64 {
        self.total_written
    }

    /// Bytes evicted to stay within capacity.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Copy out everything retained, oldest first.
    pub fn contents(&self) -> Vec<u8> {
        let (a, b) = self.buf.as_slices();
        let mut out = Vec::with_capacity(self.buf.len());
        out.extend_from_slice(a);
        out.extend_from_slice(b);
        out
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }
}

impl Default for RingBuffer {
    fn default() -> Self {
        Self::new(DEFAULT_CAPACITY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_below_capacity_are_retained_whole() {
        let mut r = RingBuffer::new(16);
        r.write(b"hello");
        r.write(b" world");
        assert_eq!(r.contents(), b"hello world");
        assert_eq!(r.total_written(), 11);
        assert_eq!(r.dropped(), 0);
    }

    #[test]
    fn oldest_bytes_are_evicted_first() {
        let mut r = RingBuffer::new(8);
        r.write(b"abcdefgh");
        r.write(b"ij");
        assert_eq!(r.contents(), b"cdefghij");
        assert_eq!(r.len(), 8);
        assert_eq!(r.dropped(), 2);
        assert_eq!(r.total_written(), 10);
    }

    #[test]
    fn a_single_oversized_write_keeps_only_its_tail() {
        let mut r = RingBuffer::new(4);
        r.write(b"xx");
        r.write(b"abcdefgh");
        assert_eq!(r.contents(), b"efgh");
        assert_eq!(r.len(), 4);
        assert_eq!(r.total_written(), 10);
        // The 2 pre-existing bytes plus the first 4 of the big write.
        assert_eq!(r.dropped(), 6);
    }

    #[test]
    fn exactly_capacity_sized_write_fits() {
        let mut r = RingBuffer::new(4);
        r.write(b"abcd");
        assert_eq!(r.contents(), b"abcd");
        assert_eq!(r.dropped(), 0);
    }

    #[test]
    fn zero_capacity_is_promoted_to_one() {
        let mut r = RingBuffer::new(0);
        assert_eq!(r.capacity(), 1);
        r.write(b"ab");
        assert_eq!(r.contents(), b"b");
    }

    #[test]
    fn empty_write_changes_nothing() {
        let mut r = RingBuffer::new(8);
        r.write(b"abc");
        r.write(b"");
        assert_eq!(r.contents(), b"abc");
        assert_eq!(r.dropped(), 0);
    }

    /// The load-bearing invariants, over many randomised write sizes:
    /// retention never exceeds capacity, and the total counter is exact.
    #[test]
    fn invariants_hold_under_random_writes() {
        const CAP: usize = 64;
        let mut r = RingBuffer::new(CAP);
        let mut expected_total: u64 = 0;

        // Deterministic xorshift; a seeded generator keeps failures reproducible.
        let mut state: u64 = 0x2026_0902_A11A_DA00u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };

        for _ in 0..5_000 {
            let n = (next() % 200) as usize;
            let chunk = vec![b'x'; n];
            r.write(&chunk);
            expected_total += n as u64;

            assert!(
                r.len() <= CAP,
                "retention {} exceeded capacity {CAP}",
                r.len()
            );
            assert_eq!(
                r.total_written(),
                expected_total,
                "total_written must count every byte, dropped or not"
            );
        }

        // Everything that did not fit must be accounted for as dropped.
        assert_eq!(r.total_written() - r.dropped(), r.len() as u64);
    }
}
