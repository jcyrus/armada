//! Shared test scaffolding.

#![allow(dead_code)]

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use armada_pty::OutputSink;

/// Run `f` on a worker thread and fail the test if it does not finish in time.
///
/// The Rust test harness has no timeout of its own, so without this a
/// reader-path hang or a missing slave-handle drop would wedge `cargo test`
/// forever instead of reporting a failure. The worker is left running on
/// timeout — the test has already failed and the process is about to die.
pub fn with_timeout<F, T>(label: &str, timeout: Duration, f: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });

    match rx.recv_timeout(timeout) {
        Ok(value) => value,
        // The worker panicked: an assertion inside the test failed. Its own
        // message is the useful one and has already been printed, so do not
        // bury it under a timeout diagnosis that does not apply.
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("`{label}` failed — see the assertion panic above")
        }
        Err(mpsc::RecvTimeoutError::Timeout) => panic!(
            "`{label}` did not finish within {timeout:?}.\n\
             Likely causes: the PTY slave handle was not dropped after spawn \
             (so the master never sees EOF), or something on the reader path \
             is blocking."
        ),
    }
}

#[derive(Debug, Default)]
pub struct Recording {
    pub bytes: Vec<u8>,
    pub chunks: u64,
    pub eof: bool,
}

/// A sink that keeps what it saw so tests can assert on it.
///
/// This takes a lock on the reader thread, which real sinks must never do. It
/// is safe here only because tests have no competing writer.
#[derive(Clone, Default)]
pub struct RecordingSink(Arc<Mutex<Recording>>);

impl RecordingSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> Recording {
        let g = self.0.lock().unwrap();
        Recording {
            bytes: g.bytes.clone(),
            chunks: g.chunks,
            eof: g.eof,
        }
    }

    pub fn saw_eof(&self) -> bool {
        self.0.lock().unwrap().eof
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap().bytes).into_owned()
    }
}

impl OutputSink for RecordingSink {
    fn on_bytes(&mut self, bytes: &[u8]) {
        let mut g = self.0.lock().unwrap();
        g.bytes.extend_from_slice(bytes);
        g.chunks += 1;
    }

    fn on_eof(&mut self) {
        self.0.lock().unwrap().eof = true;
    }
}

/// Poll `cond` until it holds or `timeout` elapses.
pub fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cond()
}
