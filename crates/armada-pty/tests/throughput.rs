//! Parser throughput floor.
//!
//! The parse path is lossless, so it runs inline on the PTY reader thread and
//! cannot be moved behind a queue that might drop bytes. That makes parser
//! throughput gate *read* throughput directly: if the emulator cannot keep up
//! with the child, the kernel PTY buffer fills, the child blocks in `write()`,
//! and the supervised agent freezes.
//!
//! A parser regression would therefore not look like a slow benchmark. It would
//! look like agents mysteriously hanging under load, months later, with nothing
//! obviously to blame. This asserts the floor so it fails here instead.
//!
//! Run it as a benchmark with:
//!
//! ```text
//! cargo test --release --test throughput -- --ignored --nocapture
//! ```

mod common;

use std::time::Instant;

use armada_pty::{Geometry, Grid};

/// Measured 85.7 MB/s on Apple silicon at 200x50 against the repaint corpus.
/// The floor is set well below that: CI runners are considerably slower and a
/// tight bound would flake. This is a regression alarm, not a performance
/// target — it catches the 3x cliff, not a 10% drift.
const REPAINT_FLOOR_MBPS: f64 = 25.0;

/// Frame emission budget. At 60 Hz a frame has 16_667 us; measured cost is
/// ~44 us per delta at 200x50. Anything approaching a millisecond means the
/// codec has become the bottleneck rather than the parser.
const FRAME_BUDGET_US: f64 = 1000.0;

const CORPUS_BYTES: usize = 4 * 1024 * 1024;
const REPS: usize = 3;

/// Deterministic xorshift, so a failure is reproducible.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// An Ink-style repaint stream: redraw a live region many times a second, with
/// heavy cursor movement and colour changes. This is the shape Claude Code
/// actually emits, and the most expensive one to parse — escape bytes are
/// roughly 7% of the stream, versus ~0.1% for a plain build log.
fn repaint_corpus() -> Vec<u8> {
    const WORDS: [&str; 8] = [
        "armada", "vessel", "gate", "daemon", "keyframe", "delta", "adapter", "thinking",
    ];
    let mut rng = Rng(0x2026_0902_A11A_DA00);
    let mut out = Vec::with_capacity(CORPUS_BYTES + 4096);
    let spinner = [b'|', b'/', b'-', b'\\'];
    let height = 12;
    let mut frame = 0usize;

    while out.len() < CORPUS_BYTES {
        frame += 1;
        out.extend_from_slice(format!("\x1b[{height}A").as_bytes());
        for row in 0..height {
            out.extend_from_slice(b"\x1b[2K");
            let fg = 30 + (row + frame) % 8;
            let bold = if row % 3 == 0 { "1;" } else { "" };
            out.extend_from_slice(format!("\x1b[{bold}{fg}m").as_bytes());
            if row == 0 {
                out.push(b' ');
                out.push(spinner[frame % 4]);
                out.extend_from_slice(b" Thinking... \x1b[2m(esc to interrupt)\x1b[22m");
            } else {
                out.extend_from_slice(b"  ");
                for _ in 0..6 {
                    out.extend_from_slice(WORDS[(rng.next() % 8) as usize].as_bytes());
                    out.push(b' ');
                }
            }
            out.extend_from_slice(b"\x1b[0m\x1b[K\r\n");
        }
    }
    out
}

fn mb(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn best_throughput_mbps(corpus: &[u8], geometry: Geometry) -> f64 {
    let mut best = 0.0f64;
    for _ in 0..REPS {
        let mut grid = Grid::with_scrollback(geometry, 1000);
        let start = Instant::now();
        grid.process(corpus);
        let rate = mb(corpus.len()) / start.elapsed().as_secs_f64();
        // Keep the grid observably alive so nothing is optimised away.
        assert!(!grid.contents().is_empty());
        if rate > best {
            best = rate;
        }
    }
    best
}

#[test]
#[ignore = "benchmark: asserts a floor only in release; run via `cargo test --release --test throughput -- --ignored --nocapture`"]
fn parser_sustains_the_throughput_floor() {
    let corpus = repaint_corpus();
    let escapes = corpus.iter().filter(|&&b| b == 0x1b).count();
    let density = escapes as f64 * 100.0 / corpus.len() as f64;

    let wide = best_throughput_mbps(&corpus, Geometry::new(200, 50));
    let narrow = best_throughput_mbps(&corpus, Geometry::new(80, 24));

    println!(
        "\nparser throughput ({:.1} MB corpus, {density:.2}% escape density, best of {REPS})\n\
         \x20 200x50: {wide:8.1} MB/s\n\
         \x20  80x24: {narrow:8.1} MB/s\n\
         \x20  floor: {REPAINT_FLOOR_MBPS:8.1} MB/s",
        mb(corpus.len())
    );

    if cfg!(debug_assertions) {
        // A debug build runs roughly an order of magnitude slower, so the
        // release floor is meaningless here. CI asserts it in release; see
        // .github/workflows/ci.yml.
        println!("  (debug build — floor not asserted)\n");
        return;
    }

    assert!(
        wide >= REPAINT_FLOOR_MBPS,
        "parser throughput at 200x50 fell to {wide:.1} MB/s, below the \
         {REPAINT_FLOOR_MBPS:.1} MB/s floor.\n\
         The parse path runs inline on the PTY reader thread, so this does not \
         merely make Armada slower — it makes supervised agents hang under load."
    );
}

#[test]
#[ignore = "benchmark: asserts a floor only in release; run via `cargo test --release --test throughput -- --ignored --nocapture`"]
fn frame_emission_stays_inside_the_refresh_budget() {
    let corpus = repaint_corpus();

    for geometry in [Geometry::new(80, 24), Geometry::new(200, 50)] {
        let mut grid = Grid::with_scrollback(geometry, 1000);
        grid.process(&corpus[..corpus.len() / 2]);
        grid.keyframe(); // establish a delta baseline

        // Alternate a small mutation with a frame so every iteration emits.
        let iters = 500;
        let start = Instant::now();
        let mut emitted = 0usize;
        for i in 0..iters {
            grid.process(format!("\x1b[1;1Hframe {i}").as_bytes());
            if let Some(f) = grid.next_frame() {
                emitted += f.len();
            }
        }
        let per_frame_us = start.elapsed().as_secs_f64() * 1e6 / iters as f64;

        println!(
            "frame emission at {geometry}: {per_frame_us:7.1} us/frame \
             (budget {FRAME_BUDGET_US:.0} us, 60Hz allows 16667 us), \
             {} bytes/frame avg",
            emitted / iters
        );

        if cfg!(debug_assertions) {
            continue;
        }

        assert!(
            per_frame_us < FRAME_BUDGET_US,
            "frame emission at {geometry} took {per_frame_us:.1} us, over the \
             {FRAME_BUDGET_US:.0} us budget — the codec has become the \
             bottleneck rather than the parser"
        );
    }
}

#[test]
#[ignore = "benchmark: asserts a floor only in release; run via `cargo test --release --test throughput -- --ignored --nocapture`"]
fn a_lossless_parse_of_split_chunks_costs_no_more_than_whole_ones() {
    // The reader hands the parser whatever the kernel returns, which is not
    // aligned to anything. If per-call overhead dominated, small chunks would
    // be catastrophically slower and the reader would stall on chatty children.
    let corpus = repaint_corpus();
    let geometry = Geometry::new(200, 50);

    let whole = best_throughput_mbps(&corpus, geometry);

    let mut grid = Grid::with_scrollback(geometry, 1000);
    let start = Instant::now();
    for chunk in corpus.chunks(4096) {
        grid.process(chunk);
    }
    let chunked = mb(corpus.len()) / start.elapsed().as_secs_f64();

    println!("whole: {whole:.1} MB/s   4KB chunks: {chunked:.1} MB/s");

    if cfg!(debug_assertions) {
        return;
    }

    assert!(
        chunked > whole / 3.0,
        "chunked parsing collapsed to {chunked:.1} MB/s against {whole:.1} MB/s \
         for one call — per-call overhead dominates, which would stall the reader"
    );
}
