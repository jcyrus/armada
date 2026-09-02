//! The reader-path hang invariant.
//!
//! This guards the single most dangerous failure mode in Armada: if anything
//! downstream of the PTY `read()` can block, the kernel PTY buffer fills, the
//! child blocks in `write()`, and the supervised agent freezes mid-tool-call.
//!
//! The shape being tested is the real one. The sink is *fast* — it appends into
//! a bounded ring that discards its oldest bytes. The slow party is a separate
//! consumer thread standing in for a laggy WebSocket client. The invariant is
//! that a slow consumer costs you *data*, never *throughput*.

mod common;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use armada_pty::{OutputSink, RingBuffer, Vessel, VesselSpec};
use common::with_timeout;

/// Small on purpose, so a consumer that cannot keep up definitely overflows it.
const RING_CAP: usize = 64 * 1024;

const SAMPLE_EARLY: Duration = Duration::from_millis(500);
const SAMPLE_LATE: Duration = Duration::from_millis(3500);
const LIMIT: Duration = Duration::from_secs(30);

/// The production shape of a sink: bounded, lossy, and never blocking.
#[derive(Clone)]
struct RingSink(Arc<Mutex<RingBuffer>>);

impl OutputSink for RingSink {
    fn on_bytes(&mut self, bytes: &[u8]) {
        // Held only for the append. Nothing slow happens under this lock.
        self.0.lock().unwrap().write(bytes);
    }
}

#[test]
fn a_slow_consumer_costs_data_not_throughput() {
    with_timeout("a_slow_consumer_costs_data_not_throughput", LIMIT, || {
        let ring = Arc::new(Mutex::new(RingBuffer::new(RING_CAP)));
        let sink = RingSink(Arc::clone(&ring));

        // `yes` writes as fast as the terminal will take it.
        let mut vessel =
            Vessel::spawn(VesselSpec::new("yes").arg("armada"), sink).expect("spawn yes");

        // A deliberately laggy client: drains briefly, then sleeps a long time
        // *outside* the lock, exactly as a slow socket writer would.
        let stop = Arc::new(AtomicBool::new(false));
        let drained = Arc::new(AtomicU64::new(0));
        let consumer = {
            let ring = Arc::clone(&ring);
            let stop = Arc::clone(&stop);
            let drained = Arc::clone(&drained);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let chunk = {
                        let mut g = ring.lock().unwrap();
                        let c = g.contents();
                        g.clear();
                        c
                    };
                    drained.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                    std::thread::sleep(Duration::from_millis(50));
                }
            })
        };

        std::thread::sleep(SAMPLE_EARLY);
        let (early_total, _) = sample(&ring);

        std::thread::sleep(SAMPLE_LATE - SAMPLE_EARLY);
        let (late_total, late_dropped) = sample(&ring);

        // Capacity must hold at every observation, not just at the end.
        {
            let g = ring.lock().unwrap();
            assert!(
                g.len() <= g.capacity(),
                "ring retained {} bytes with capacity {}",
                g.len(),
                g.capacity()
            );
        }

        stop.store(true, Ordering::Relaxed);
        let _ = vessel.terminate();
        let _ = consumer.join();

        let produced = late_total - early_total;

        // (a) The child kept writing. A stalled reader would flatline here.
        assert!(
            produced > 2 * 1024 * 1024,
            "child produced only {produced} bytes in {:?} — the reader path stalled",
            SAMPLE_LATE - SAMPLE_EARLY
        );

        // (b) The lossy path actually engaged. Without this assertion the test
        // passes vacuously whenever the consumer happens to keep up, proving
        // nothing about what happens when it cannot.
        assert!(
            late_dropped > 0,
            "nothing was ever dropped, so the overflow path was never exercised"
        );
    });
}

fn sample(ring: &Arc<Mutex<RingBuffer>>) -> (u64, u64) {
    let g = ring.lock().unwrap();
    (g.total_written(), g.dropped())
}

#[test]
fn many_concurrent_vessels_all_keep_producing() {
    // Thread-per-vessel is the design; make sure a handful of noisy vessels do
    // not starve one another.
    with_timeout("many_concurrent_vessels_all_keep_producing", LIMIT, || {
        let mut vessels = Vec::new();
        let mut rings = Vec::new();

        for _ in 0..6 {
            let ring = Arc::new(Mutex::new(RingBuffer::new(RING_CAP)));
            let v = Vessel::spawn(
                VesselSpec::new("yes").arg("armada"),
                RingSink(Arc::clone(&ring)),
            )
            .expect("spawn");
            rings.push(ring);
            vessels.push(v);
        }

        std::thread::sleep(Duration::from_secs(2));

        for (i, ring) in rings.iter().enumerate() {
            let total = ring.lock().unwrap().total_written();
            assert!(
                total > 256 * 1024,
                "vessel {i} produced only {total} bytes; it was starved"
            );
        }

        for v in &mut vessels {
            let _ = v.terminate();
        }
    });
}
