use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use armada_core::{Geometry, TermFrame};

use crate::grid::{DEFAULT_SCROLLBACK, Grid};
use crate::sink::OutputSink;

/// A [`Grid`] shared between the PTY reader thread and a frame emitter.
///
/// # Why a mutex is acceptable here
///
/// [`OutputSink`] implementations must not block, and a mutex can block — so
/// this needs justifying rather than assuming.
///
/// The lock is held for exactly two things, neither of which performs I/O:
///
/// - **Parsing**, on the reader thread. This is mandatory work on that thread
///   regardless: the parse path is lossless, so it cannot be moved behind a
///   queue that might drop bytes.
/// - **Frame emission**, on whichever thread drives the stream. Measured at
///   ~44 µs per delta on a 200×50 grid, so at 60 Hz it occupies ~0.26% of the
///   time — contention with the reader is negligible.
///
/// The invariant that matters is therefore preserved: the reader never waits on
/// a *consumer*. It can wait microseconds for an emitter, which is not the same
/// thing. This does assume frame emission is rate-limited; an emitter spinning
/// on [`next_frame`](Self::next_frame) in a tight loop would starve the reader.
#[derive(Clone)]
pub struct SharedGrid(Arc<Inner>);

struct Inner {
    grid: Mutex<Grid>,
    /// Called after new output has been parsed. See [`SharedGrid::on_output`].
    notify: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl Inner {
    /// A poisoned lock here means a thread panicked mid-parse. The grid may be
    /// mid-escape-sequence but is structurally intact, and refusing to serve it
    /// would take the whole vessel down over a recoverable glitch. Worst case
    /// the next keyframe repairs the display.
    fn lock(&self) -> MutexGuard<'_, Grid> {
        self.grid.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl SharedGrid {
    pub fn new(geometry: Geometry) -> Self {
        Self::with_scrollback(geometry, DEFAULT_SCROLLBACK)
    }

    pub fn with_scrollback(geometry: Geometry, scrollback: usize) -> Self {
        Self(Arc::new(Inner {
            grid: Mutex::new(Grid::with_scrollback(geometry, scrollback)),
            notify: OnceLock::new(),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, Grid> {
        self.0.lock()
    }

    /// Be told when there is something new to draw, rather than polling for it.
    ///
    /// Runs on the PTY reader thread, outside the grid lock, so it must not
    /// block. Only the first callback is kept.
    pub fn on_output(&self, notify: impl Fn() + Send + Sync + 'static) {
        let _ = self.0.notify.set(Box::new(notify));
    }

    /// A sink that feeds this grid. Hand it to [`crate::Vessel::spawn`].
    pub fn sink(&self) -> GridSink {
        GridSink(Arc::clone(&self.0))
    }

    /// Feed output that did not come from a PTY, all at once: nobody can see a
    /// half-applied screen.
    pub fn sink_bytes(&self, bytes: &[u8]) {
        self.sink().on_bytes(bytes);
    }

    /// Read the screen cell by cell, for a renderer. Output waits while `f`
    /// runs, so it should do no more than copy.
    pub fn read<T>(&self, f: impl FnOnce(&vt100::Screen) -> T) -> T {
        f(self.lock().screen())
    }

    pub fn next_frame(&self) -> Option<TermFrame> {
        self.lock().next_frame()
    }

    pub fn keyframe(&self) -> TermFrame {
        self.lock().keyframe()
    }

    /// Resize the emulator's grid.
    ///
    /// Prefer [`crate::Vessel::resize`] when a PTY is attached; see
    /// [`resize_locked`](Self::resize_locked) for why. Call this directly only
    /// for a grid with no vessel.
    pub fn resize(&self, geometry: Geometry) {
        self.lock().resize(geometry);
    }

    /// Resize the grid and run `f` before releasing the lock.
    ///
    /// This exists to close a real gap. A vessel's geometry lives in two
    /// places — the emulator and the PTY — and resizing them as two independent
    /// steps leaves a window in which the reader thread can parse bytes while
    /// the two disagree. **Neither order avoids it:**
    ///
    /// - grid first → the child is still writing at the old width, and those
    ///   bytes get laid out against the new one;
    /// - PTY first → `SIGWINCH` lands, the child answers at the new width, and
    ///   those bytes get laid out against the old one.
    ///
    /// Either way lines wrap in the wrong place and the grid is corrupted until
    /// something repaints. Holding the lock across both removes the window
    /// entirely rather than picking the less-bad ordering: the reader cannot
    /// parse anything in between, so no byte is ever interpreted against a
    /// geometry that is half-applied.
    ///
    /// `f` must be short and must not touch this grid — it runs under the lock.
    pub fn resize_locked<T>(&self, geometry: Geometry, f: impl FnOnce() -> T) -> T {
        let mut guard = self.lock();
        guard.resize(geometry);
        f()
    }

    pub fn geometry(&self) -> Geometry {
        self.lock().geometry()
    }

    pub fn alt_screen(&self) -> bool {
        self.lock().alt_screen()
    }

    pub fn cursor_position(&self) -> (u16, u16) {
        self.lock().cursor_position()
    }

    pub fn snapshot(&self) -> Vec<u8> {
        self.lock().snapshot()
    }

    pub fn contents(&self) -> String {
        self.lock().contents()
    }

    pub fn bytes_processed(&self) -> u64 {
        self.lock().bytes_processed()
    }

    /// The visible screen as lines. Used by the preview pane, which renders a
    /// viewport onto the tail of the screen.
    pub fn rows(&self) -> Vec<String> {
        self.lock().rows()
    }

    pub fn seq(&self) -> u64 {
        self.lock().seq()
    }
}

impl std::fmt::Debug for SharedGrid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&*self.lock(), f)
    }
}

/// Feeds PTY bytes into a [`SharedGrid`], losslessly, on the reader thread.
pub struct GridSink(Arc<Inner>);

impl OutputSink for GridSink {
    fn on_bytes(&mut self, bytes: &[u8]) {
        self.0.lock().process(bytes);
        if let Some(notify) = self.0.notify.get() {
            notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sink_feeds_the_shared_grid() {
        let grid = SharedGrid::with_scrollback(Geometry::new(40, 10), 50);
        let mut sink = grid.sink();
        sink.on_bytes(b"hello from the reader thread");
        assert!(grid.contents().contains("hello from the reader thread"));
    }

    #[test]
    fn output_is_announced_once_it_can_be_read() {
        let grid = SharedGrid::with_scrollback(Geometry::new(40, 10), 50);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (g, s) = (grid.clone(), Arc::clone(&seen));
        // Reading the grid here also proves the lock is not held.
        grid.on_output(move || s.lock().unwrap().push(g.contents()));
        grid.sink().on_bytes(b"ready");
        assert_eq!(*seen.lock().unwrap(), vec!["ready".to_string()]);
    }

    #[test]
    fn clones_observe_the_same_grid() {
        let a = SharedGrid::with_scrollback(Geometry::new(40, 10), 50);
        let b = a.clone();
        a.sink().on_bytes(b"written through a");
        assert!(b.contents().contains("written through a"));
    }

    #[test]
    fn frames_flow_through_the_shared_handle() {
        let grid = SharedGrid::with_scrollback(Geometry::new(40, 10), 50);
        grid.sink().on_bytes(b"first");
        let f = grid.next_frame().expect("first frame");
        assert!(f.is_self_contained());
        assert!(grid.next_frame().is_none(), "nothing changed");

        grid.sink().on_bytes(b" second");
        let d = grid.next_frame().expect("delta");
        assert!(!d.is_self_contained());
    }
}
