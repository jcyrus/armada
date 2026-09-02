//! Resize arbitration.
//!
//! Geometry is daemon-authoritative. A vessel has one logical size, and clients
//! render a viewport into it — a phone attaching at 40 columns must not reflow
//! the agent's TUI.
//!
//! Two things have to hold. The resize must actually reach the child, or the
//! agent keeps laying out for the old width. And the emulator must be resized
//! before the PTY, because `SIGWINCH` can be answered with new-width output
//! immediately, and an emulator still on the old geometry would wrap it wrongly.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use armada_pty::{Geometry, SharedGrid, Vessel, VesselSpec};
use common::{wait_until, with_timeout};

const LIMIT: Duration = Duration::from_secs(30);

#[test]
fn a_resize_reaches_the_child_and_the_grid() {
    with_timeout("a_resize_reaches_the_child_and_the_grid", LIMIT, || {
        let start = Geometry::new(120, 40);
        let (mut vessel, grid) =
            Vessel::spawn_with_grid(VesselSpec::new("sh").geometry(start)).expect("spawn");

        // `stty size` prints "rows cols" as the child's terminal reports them,
        // which is the only trustworthy evidence the resize actually landed.
        vessel.write_input(b"stty size\n").expect("write");
        assert!(
            wait_until(Duration::from_secs(5), || grid
                .contents()
                .contains("40 120")),
            "child never reported the initial size; saw:\n{}",
            grid.contents()
        );

        let resized = Geometry::new(100, 30);
        vessel.resize(resized).expect("resize");
        assert_eq!(vessel.geometry(), resized);
        assert_eq!(grid.geometry(), resized, "grid must track the vessel");

        vessel.write_input(b"stty size\n").expect("write");
        assert!(
            wait_until(Duration::from_secs(5), || grid
                .contents()
                .contains("30 100")),
            "child never saw the new size; saw:\n{}",
            grid.contents()
        );
    });
}

#[test]
fn resizing_forces_a_keyframe_on_the_stream() {
    with_timeout("resizing_forces_a_keyframe_on_the_stream", LIMIT, || {
        let (mut vessel, grid) =
            Vessel::spawn_with_grid(VesselSpec::new("sh").geometry(Geometry::new(80, 24)))
                .expect("spawn");

        vessel.write_input(b"printf hello\n").expect("write");
        assert!(wait_until(Duration::from_secs(5), || grid
            .contents()
            .contains("hello")));

        // Drain the stream so the next frame is unambiguous.
        while grid.next_frame().is_some() {}

        vessel.resize(Geometry::new(100, 30)).expect("resize");
        let frame = grid.next_frame().expect("a frame after resize");
        assert!(
            frame.is_self_contained(),
            "a delta cannot span a geometry change"
        );
    });
}

#[test]
fn resizing_during_heavy_output_does_not_corrupt_or_panic() {
    // The reader thread is parsing continuously while resizes land. Because
    // SharedGrid::resize takes the same lock the parser holds, a resize can
    // never be applied mid-chunk — this asserts that structurally rather than
    // hoping for it.
    with_timeout(
        "resizing_during_heavy_output_does_not_corrupt_or_panic",
        LIMIT,
        || {
            let (mut vessel, grid) = Vessel::spawn_with_grid(
                VesselSpec::new("yes")
                    .arg("armada")
                    .geometry(Geometry::new(80, 24)),
            )
            .expect("spawn");

            // A second thread pulls frames at the same time, so the emitter and
            // the resizer and the reader all contend for the grid.
            let stop = Arc::new(AtomicBool::new(false));
            let emitter = {
                let grid = grid.clone();
                let stop = Arc::clone(&stop);
                std::thread::spawn(move || {
                    let mut frames = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        if grid.next_frame().is_some() {
                            frames += 1;
                        }
                        std::thread::sleep(Duration::from_millis(16));
                    }
                    frames
                })
            };

            let sizes = [
                Geometry::new(80, 24),
                Geometry::new(200, 50),
                Geometry::new(40, 12),
                Geometry::new(132, 43),
                Geometry::new(100, 30),
            ];
            for _ in 0..8 {
                for g in sizes {
                    vessel.resize(g).expect("resize");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }

            let final_geometry = Geometry::new(120, 40);
            vessel.resize(final_geometry).expect("final resize");

            stop.store(true, Ordering::Relaxed);
            let frames = emitter.join().expect("emitter thread");

            assert_eq!(vessel.geometry(), final_geometry);
            assert_eq!(
                grid.geometry(),
                final_geometry,
                "grid and vessel geometry diverged after concurrent resizing"
            );
            assert!(frames > 0, "emitter never produced a frame");

            let _ = vessel.terminate();
        },
    );
}

#[test]
fn a_vessel_without_a_grid_still_resizes() {
    with_timeout("a_vessel_without_a_grid_still_resizes", LIMIT, || {
        let mut vessel = Vessel::spawn(
            VesselSpec::new("sh").geometry(Geometry::new(80, 24)),
            |_: &[u8]| {},
        )
        .expect("spawn");

        let resized = Geometry::new(100, 30);
        vessel.resize(resized).expect("resize");
        assert_eq!(vessel.geometry(), resized);
        assert!(vessel.grid().is_none());
    });
}

#[test]
fn a_standalone_grid_can_be_resized() {
    // SharedGrid is usable without a vessel, e.g. for a client-side mirror.
    let grid = SharedGrid::new(Geometry::new(80, 24));
    grid.sink();
    assert_eq!(grid.geometry(), Geometry::new(80, 24));
    grid.resize(Geometry::new(120, 40));
    assert_eq!(grid.geometry(), Geometry::new(120, 40));
}
