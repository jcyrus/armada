//! Cross-platform exit detection.
//!
//! This is the regression test for the single easiest mistake in PTY handling:
//! keeping the slave handle alive after spawn. When that happens the master
//! never observes EOF, the reader thread never finishes, and a vessel never
//! reaches a terminal state — invisibly, until something waits on it.
//!
//! It is also where the macOS/Linux split is pinned down: `read()` on the
//! master returns `Ok(0)` on macOS but fails with `EIO` on Linux. Both mean the
//! child is gone. CI runs this file on both platforms for exactly that reason.

mod common;

use std::time::Duration;

use armada_pty::{ExitReason, Vessel, VesselSpec};
use common::{RecordingSink, with_timeout};

const LIMIT: Duration = Duration::from_secs(10);
const WAIT: Duration = Duration::from_secs(5);

fn sh(script: &str) -> VesselSpec {
    VesselSpec::new("sh").arg("-c").arg(script)
}

#[test]
fn clean_exit_is_detected() {
    with_timeout("clean_exit_is_detected", LIMIT, || {
        let sink = RecordingSink::new();
        let vessel = Vessel::spawn(sh("exit 0"), sink.clone()).expect("spawn");

        let reason = vessel.wait(WAIT).expect("vessel should have exited");
        assert_eq!(reason, ExitReason::Code(0));
        assert!(reason.is_clean());
        assert!(sink.saw_eof(), "sink should have been told about EOF");
    });
}

#[test]
fn nonzero_exit_code_is_preserved() {
    with_timeout("nonzero_exit_code_is_preserved", LIMIT, || {
        let vessel = Vessel::spawn(sh("exit 42"), RecordingSink::new()).expect("spawn");

        let reason = vessel.wait(WAIT).expect("vessel should have exited");
        assert_eq!(reason, ExitReason::Code(42));
        assert!(!reason.is_clean());
    });
}

#[test]
fn termination_by_signal_reports_the_signal_number() {
    // portable-pty would report this as the string "Terminated: 15", which is
    // locale-dependent and unparseable. We go to waitpid instead, so we get 15.
    with_timeout(
        "termination_by_signal_reports_the_signal_number",
        LIMIT,
        || {
            let vessel = Vessel::spawn(sh("kill -TERM $$"), RecordingSink::new()).expect("spawn");

            let reason = vessel.wait(WAIT).expect("vessel should have exited");
            assert_eq!(reason, ExitReason::Signal(15));
        },
    );
}

#[test]
fn sigkill_is_distinguishable_from_sigterm() {
    with_timeout("sigkill_is_distinguishable_from_sigterm", LIMIT, || {
        let vessel = Vessel::spawn(sh("kill -KILL $$"), RecordingSink::new()).expect("spawn");

        let reason = vessel.wait(WAIT).expect("vessel should have exited");
        assert_eq!(reason, ExitReason::Signal(9));
    });
}

#[test]
fn terminate_stops_a_running_vessel() {
    with_timeout("terminate_stops_a_running_vessel", LIMIT, || {
        let mut vessel = Vessel::spawn(sh("sleep 30"), RecordingSink::new()).expect("spawn");
        assert!(vessel.is_running());

        let reason = vessel.terminate().expect("terminate");
        assert!(
            matches!(reason, ExitReason::Signal(15) | ExitReason::Killed),
            "expected SIGTERM or Killed, got {reason:?}"
        );
        assert!(!vessel.is_running());
    });
}

#[test]
fn terminate_is_idempotent() {
    with_timeout("terminate_is_idempotent", LIMIT, || {
        let mut vessel = Vessel::spawn(sh("exit 7"), RecordingSink::new()).expect("spawn");
        vessel.wait(WAIT).expect("vessel should have exited");

        // Terminating an already-dead vessel must report the original status,
        // not invent a new one or hang waiting for a process that is gone.
        let reason = vessel.terminate().expect("terminate");
        assert_eq!(reason, ExitReason::Code(7));
    });
}

#[test]
fn output_reaches_the_sink_before_exit() {
    with_timeout("output_reaches_the_sink_before_exit", LIMIT, || {
        let sink = RecordingSink::new();
        let vessel = Vessel::spawn(sh("printf 'armada-marker'"), sink.clone()).expect("spawn");

        vessel.wait(WAIT).expect("vessel should have exited");
        assert!(
            sink.text().contains("armada-marker"),
            "sink never saw the child's output; got {:?}",
            sink.text()
        );
    });
}

#[test]
fn dropping_a_running_vessel_does_not_hang() {
    // Drop terminates the process group and joins the reader thread. If either
    // step could block indefinitely, this test would sit here forever.
    with_timeout("dropping_a_running_vessel_does_not_hang", LIMIT, || {
        let vessel = Vessel::spawn(sh("sleep 30"), RecordingSink::new()).expect("spawn");
        let pid = vessel.pid();
        assert!(armada_pty::is_alive(pid));

        drop(vessel);

        assert!(
            common::wait_until(Duration::from_secs(3), || !armada_pty::is_alive(pid)),
            "pid {pid} survived the vessel being dropped"
        );
    });
}

#[test]
fn spawning_a_missing_command_fails_cleanly() {
    with_timeout("spawning_a_missing_command_fails_cleanly", LIMIT, || {
        let result = Vessel::spawn(
            VesselSpec::new("armada-definitely-not-a-real-binary"),
            RecordingSink::new(),
        );
        assert!(
            result.is_err(),
            "expected spawn of a missing binary to fail"
        );
    });
}

#[test]
fn a_vessel_without_an_explicit_cwd_inherits_ours() {
    // portable-pty otherwise resolves relative paths against $HOME, which would
    // silently start a project's agent in the wrong directory.
    with_timeout(
        "a_vessel_without_an_explicit_cwd_inherits_ours",
        LIMIT,
        || {
            let expected = std::env::current_dir().expect("cwd");
            let sink = RecordingSink::new();
            let vessel = Vessel::spawn(sh("pwd"), sink.clone()).expect("spawn");
            vessel.wait(WAIT).expect("exit");

            let out = sink.text();
            let home = std::env::var("HOME").unwrap_or_default();
            assert!(
                out.contains(&*expected.to_string_lossy()),
                "expected cwd {} in output, got {out:?}",
                expected.display()
            );
            assert_ne!(
                out.trim(),
                home,
                "vessel ran in $HOME instead of the caller's directory"
            );
        },
    );
}
