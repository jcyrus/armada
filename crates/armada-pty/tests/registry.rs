//! Vessel registry behaviour.

mod common;

use std::time::Duration;

use armada_pty::{ExitReason, VesselRegistry, VesselSpec};
use common::{wait_until, with_timeout};

const LIMIT: Duration = Duration::from_secs(30);

fn sh(script: &str) -> VesselSpec {
    VesselSpec::new("sh").arg("-c").arg(script)
}

#[test]
fn vessels_can_be_spawned_and_looked_up() {
    with_timeout("vessels_can_be_spawned_and_looked_up", LIMIT, || {
        let mut reg = VesselRegistry::new();
        assert!(reg.is_empty());

        let a = reg.spawn(sh("sleep 30"), |_: &[u8]| {}).expect("spawn a");
        let b = reg.spawn(sh("sleep 30"), |_: &[u8]| {}).expect("spawn b");

        assert_eq!(reg.len(), 2);
        assert!(reg.get(&a).is_some());
        assert!(reg.get(&b).is_some());
        assert_ne!(a, b, "each vessel must get a distinct id");

        reg.terminate_all();
        assert!(reg.is_empty());
    });
}

#[test]
fn ids_are_listed_in_creation_order() {
    with_timeout("ids_are_listed_in_creation_order", LIMIT, || {
        let mut reg = VesselRegistry::new();
        let mut spawned = Vec::new();
        for _ in 0..5 {
            spawned.push(reg.spawn(sh("sleep 30"), |_: &[u8]| {}).expect("spawn"));
        }

        // VesselId sorts by creation time, so a process table has a stable
        // ordering rather than HashMap's arbitrary one.
        assert_eq!(reg.ids(), spawned);

        reg.terminate_all();
    });
}

#[test]
fn finished_vessels_are_reaped_with_their_exit_reason() {
    with_timeout(
        "finished_vessels_are_reaped_with_their_exit_reason",
        LIMIT,
        || {
            let mut reg = VesselRegistry::new();
            let quick = reg.spawn(sh("exit 3"), |_: &[u8]| {}).expect("spawn quick");
            let slow = reg
                .spawn(sh("sleep 30"), |_: &[u8]| {})
                .expect("spawn slow");

            assert!(wait_until(Duration::from_secs(5), || {
                reg.get(&quick).map(|v| !v.is_running()).unwrap_or(false)
            }));

            let reaped = reg.reap_exited();
            assert_eq!(reaped.len(), 1, "only the finished vessel should be reaped");
            assert_eq!(reaped[0].0, quick);
            assert_eq!(reaped[0].1, ExitReason::Code(3));

            // The running one is untouched.
            assert_eq!(reg.len(), 1);
            assert_eq!(reg.running(), vec![slow.clone()]);
            assert!(reg.get(&slow).is_some());

            reg.terminate_all();
        },
    );
}

#[test]
fn reaping_an_empty_or_all_running_registry_returns_nothing() {
    with_timeout(
        "reaping_an_empty_or_all_running_registry_returns_nothing",
        LIMIT,
        || {
            let mut reg = VesselRegistry::new();
            assert!(reg.reap_exited().is_empty());

            reg.spawn(sh("sleep 30"), |_: &[u8]| {}).expect("spawn");
            assert!(reg.reap_exited().is_empty());
            assert_eq!(reg.len(), 1);

            reg.terminate_all();
        },
    );
}

#[test]
fn removing_a_vessel_hands_over_ownership() {
    with_timeout("removing_a_vessel_hands_over_ownership", LIMIT, || {
        let mut reg = VesselRegistry::new();
        let id = reg.spawn(sh("sleep 30"), |_: &[u8]| {}).expect("spawn");

        let vessel = reg.remove(&id).expect("removed");
        let pid = vessel.pid();
        assert!(reg.is_empty());
        assert!(
            armada_pty::is_alive(pid),
            "removing must not kill the vessel; the caller owns it now"
        );

        // Dropping the owned handle is what terminates it.
        drop(vessel);
        assert!(wait_until(
            Duration::from_secs(5),
            || !armada_pty::is_alive(pid)
        ));
    });
}

#[test]
fn terminate_all_stops_every_vessel() {
    with_timeout("terminate_all_stops_every_vessel", LIMIT, || {
        let mut reg = VesselRegistry::new();
        let mut pids = Vec::new();
        for _ in 0..4 {
            let id = reg.spawn(sh("sleep 30"), |_: &[u8]| {}).expect("spawn");
            pids.push(reg.get(&id).expect("present").pid());
        }

        reg.terminate_all();
        assert!(reg.is_empty());

        for pid in pids {
            assert!(
                wait_until(Duration::from_secs(5), || !armada_pty::is_alive(pid)),
                "pid {pid} survived terminate_all"
            );
        }
    });
}

#[test]
fn dropping_the_registry_stops_every_vessel() {
    with_timeout("dropping_the_registry_stops_every_vessel", LIMIT, || {
        let mut pids = Vec::new();
        {
            let mut reg = VesselRegistry::new();
            for _ in 0..3 {
                let id = reg.spawn(sh("sleep 30"), |_: &[u8]| {}).expect("spawn");
                pids.push(reg.get(&id).expect("present").pid());
            }
        }

        for pid in pids {
            assert!(
                wait_until(Duration::from_secs(5), || !armada_pty::is_alive(pid)),
                "pid {pid} survived the registry being dropped"
            );
        }
    });
}

#[test]
fn a_registry_vessel_can_carry_a_grid() {
    with_timeout("a_registry_vessel_can_carry_a_grid", LIMIT, || {
        let mut reg = VesselRegistry::new();
        let (id, grid) = reg
            .spawn_with_grid(sh("printf 'registry-marker'; sleep 30"))
            .expect("spawn");

        assert!(wait_until(Duration::from_secs(5), || grid
            .contents()
            .contains("registry-marker")));
        assert!(reg.get(&id).is_some());

        reg.terminate_all();
    });
}

#[test]
fn an_externally_spawned_vessel_can_be_adopted() {
    with_timeout("an_externally_spawned_vessel_can_be_adopted", LIMIT, || {
        use armada_pty::Vessel;

        let (vessel, grid) =
            Vessel::spawn_with_grid(sh("printf adopted; sleep 30")).expect("spawn");
        let pid = vessel.pid();

        let mut reg = VesselRegistry::new();
        let id = reg.adopt(vessel);

        assert_eq!(reg.len(), 1);
        assert_eq!(reg.get(&id).expect("present").pid(), pid);
        // The caller keeps its own handle on the grid.
        assert!(wait_until(Duration::from_secs(5), || grid
            .contents()
            .contains("adopted")));

        reg.terminate_all();
        assert!(wait_until(
            Duration::from_secs(5),
            || !armada_pty::is_alive(pid)
        ));
    });
}
