//! Process-group containment.
//!
//! An agent that shells out to `npm run dev` or `pytest` leaves a grandchild in
//! its process group. Terminating only the direct child would leave that
//! process running forever — a leak the user cannot see and did not ask for.
//!
//! Armada therefore signals the *group*. This is only sound because
//! `portable-pty` makes the child a session leader via `setsid()`, so its pgid
//! equals its pid; `Vessel::spawn` verifies that at runtime.

mod common;

use std::time::Duration;

use armada_pty::{Vessel, VesselSpec};
use common::{wait_until, with_timeout};

const LIMIT: Duration = Duration::from_secs(30);

fn unique_path(tag: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("armada-test-{tag}-{}-{nanos}", std::process::id()))
}

/// Read a pid the child wrote to a file, waiting for it to appear.
fn read_pid(path: &std::path::Path) -> Option<i32> {
    let mut found = None;
    wait_until(Duration::from_secs(5), || {
        match std::fs::read_to_string(path) {
            Ok(s) => match s.trim().parse::<i32>() {
                Ok(pid) if pid > 0 => {
                    found = Some(pid);
                    true
                }
                _ => false,
            },
            Err(_) => false,
        }
    });
    found
}

#[test]
fn terminating_a_vessel_kills_its_grandchildren() {
    with_timeout(
        "terminating_a_vessel_kills_its_grandchildren",
        LIMIT,
        || {
            let pidfile = unique_path("orphan");
            let _ = std::fs::remove_file(&pidfile);

            // The grandchild ignores SIGHUP, and that detail is the whole test.
            //
            // When a session leader dies the kernel SIGHUPs the foreground
            // process group, so a naive `sleep 300 &` grandchild dies even if
            // we only signal the direct child — the test would pass while
            // proving nothing. Trapping HUP removes that free cleanup, so the
            // grandchild survives unless we genuinely signal the group.
            //
            // This is also the realistic shape: dev servers and process
            // managers routinely ignore SIGHUP. Ignored dispositions survive
            // exec, so the `sleep` inherits it.
            let script = format!(
                "sh -c 'trap \"\" HUP; sleep 300' & echo $! > {}; sleep 300",
                pidfile.to_string_lossy()
            );
            let mut vessel =
                Vessel::spawn(VesselSpec::new("sh").arg("-c").arg(&script), |_: &[u8]| {})
                    .expect("spawn");

            let grandchild = read_pid(&pidfile).expect("grandchild never reported its pid");
            assert!(
                armada_pty::is_alive(grandchild),
                "grandchild {grandchild} was not alive before termination"
            );

            vessel.terminate().expect("terminate");

            assert!(
                wait_until(Duration::from_secs(5), || !armada_pty::is_alive(grandchild)),
                "grandchild {grandchild} survived termination of the vessel — \
             the process group leaked"
            );

            let _ = std::fs::remove_file(&pidfile);
        },
    );
}

#[test]
fn dropping_a_vessel_also_kills_grandchildren() {
    // Drop is the path taken when a vessel goes out of scope on an error path.
    // It must contain the group just as thoroughly as an explicit terminate.
    with_timeout("dropping_a_vessel_also_kills_grandchildren", LIMIT, || {
        let pidfile = unique_path("orphan-drop");
        let _ = std::fs::remove_file(&pidfile);

        // Same SIGHUP-ignoring grandchild as above, for the same reason.
        let script = format!(
            "sh -c 'trap \"\" HUP; sleep 300' & echo $! > {}; sleep 300",
            pidfile.to_string_lossy()
        );
        let vessel = Vessel::spawn(VesselSpec::new("sh").arg("-c").arg(&script), |_: &[u8]| {})
            .expect("spawn");

        let grandchild = read_pid(&pidfile).expect("grandchild never reported its pid");
        assert!(armada_pty::is_alive(grandchild));

        drop(vessel);

        assert!(
            wait_until(Duration::from_secs(5), || !armada_pty::is_alive(grandchild)),
            "grandchild {grandchild} survived the vessel being dropped"
        );

        let _ = std::fs::remove_file(&pidfile);
    });
}
