/// Receives bytes as they come off a vessel's PTY.
///
/// # The contract
///
/// **Implementations must not block.** They run on the PTY reader thread, which
/// is a hard-realtime path: while `on_bytes` is executing, nothing is draining
/// the PTY. Stall here and the kernel buffer fills, the child blocks in
/// `write()`, and the supervised agent freezes mid-tool-call.
///
/// A sink may drop data, but it may not wait. Anything that needs to reach a
/// slow consumer belongs behind a bounded queue that discards on overflow —
/// never behind a lock held by that consumer, a blocking channel send, or a
/// socket write.
///
/// Rust cannot express "does not block" in the type system, so this is a
/// documented invariant enforced by review and by the hang test.
pub trait OutputSink: Send + 'static {
    /// Called with each chunk read from the PTY. Chunks are arbitrary slices —
    /// not lines, and not aligned to escape-sequence boundaries.
    fn on_bytes(&mut self, bytes: &[u8]);

    /// Called once, after the final chunk, when the PTY reaches end of file.
    fn on_eof(&mut self) {}
}

impl<F> OutputSink for F
where
    F: FnMut(&[u8]) + Send + 'static,
{
    fn on_bytes(&mut self, bytes: &[u8]) {
        self(bytes)
    }
}

/// A sink that discards everything, counting what it saw.
///
/// Useful for tests and for vessels nobody is currently watching.
#[derive(Debug, Default)]
pub struct NullSink {
    pub bytes: u64,
    pub chunks: u64,
    pub eof: bool,
}

impl OutputSink for NullSink {
    fn on_bytes(&mut self, bytes: &[u8]) {
        self.bytes += bytes.len() as u64;
        self.chunks += 1;
    }

    fn on_eof(&mut self) {
        self.eof = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn closures_are_sinks() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        let mut sink = move |b: &[u8]| s.lock().unwrap().extend_from_slice(b);
        sink.on_bytes(b"hello");
        sink.on_bytes(b" world");
        assert_eq!(&*seen.lock().unwrap(), b"hello world");
    }

    #[test]
    fn null_sink_counts_without_retaining() {
        let mut sink = NullSink::default();
        sink.on_bytes(b"abc");
        sink.on_bytes(b"de");
        sink.on_eof();
        assert_eq!(sink.bytes, 5);
        assert_eq!(sink.chunks, 2);
        assert!(sink.eof);
    }
}
