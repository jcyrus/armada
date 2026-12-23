//! Detaching from a full-screen agent must give the cockpit back.
//!
//! This is a regression test for a bug found in real use: attaching to a Claude
//! Code session and then detaching left the agent's screen in place with no way
//! back to the fleet view, reachable only with an agent that uses the
//! **alternate screen**.
//!
//! The cause: the renderer diffed against a screen the agent had overwritten
//! without its knowledge, so on detach it repainted almost nothing and the
//! agent's output stayed. The cockpit also normalises the alternate buffer on
//! detach, but mutation testing shows that part is not load-bearing — the
//! forced repaint is what this test actually guards.
//!
//! The cockpit is driven here as a vessel through Armada's own PTY layer, which
//! is the only way to exercise the real terminal handling.

use std::time::{Duration, Instant};

use armada_pty::{Geometry, SharedGrid, Vessel, VesselSpec};

const COLS: u16 = 100;
const ROWS: u16 = 30;
const DETACH: &[u8] = b"\x1d";

/// A home and hook socket of its own.
///
/// Without this the cockpit under test would show the developer's real sessions
/// and take over the hooks of the cockpit they are using.
struct Sandbox(std::path::PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::path::PathBuf::from(format!("/tmp/armada-it-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create a sandbox");
        Self(dir)
    }

    fn cockpit(&self) -> VesselSpec {
        VesselSpec::new(env!("CARGO_BIN_EXE_armada"))
            .geometry(Geometry::new(COLS, ROWS))
            .env("HOME", self.0.to_string_lossy())
            .env("ARMADA_SOCKET_DIR", self.0.join("s").to_string_lossy())
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Wait for `needle` to appear on the cockpit's screen.
fn wait_for(grid: &SharedGrid, needle: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if grid.contents().contains(needle) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    grid.contents().contains(needle)
}

fn settle() {
    // Long enough for the cockpit to draw several frames.
    std::thread::sleep(Duration::from_millis(250));
}

#[test]
fn detaching_from_an_alternate_screen_agent_restores_the_cockpit() {
    let sandbox = Sandbox::new();
    let spec = sandbox.cockpit();
    let (mut cockpit, grid) = Vessel::spawn_with_grid(spec).expect("spawn the cockpit");

    assert!(
        wait_for(&grid, "FLEET", Duration::from_secs(10)),
        "cockpit never drew its fleet pane:\n{}",
        grid.contents()
    );

    // Start a plain shell: `n`, tab to the command field, replace the default,
    // then launch. No directory filter, so whichever candidate is first is
    // fine — this test is about attach and detach, not about the picker.
    cockpit.write_input(b"n").unwrap();
    assert!(
        wait_for(&grid, "START A VESSEL", Duration::from_secs(5)),
        "spawn modal never opened:\n{}",
        grid.contents()
    );
    cockpit.write_input(b"\t").unwrap();
    settle();
    cockpit.write_input(b"\x7f\x7f\x7f\x7f\x7f\x7f").unwrap(); // clear "claude"
    settle();
    cockpit.write_input(b"sh").unwrap();
    settle();
    cockpit.write_input(b"\r").unwrap();

    // Wait on the preview pane's title rather than a shell prompt: the prompt
    // is `$` for a normal user and `#` for root, and CI runs as root.
    assert!(
        wait_for(&grid, "\u{b7} sh \u{b7}", Duration::from_secs(10)),
        "the vessel never appeared in the preview pane:\n{}",
        grid.contents()
    );
    settle();

    // Attach, then make the vessel select the alternate screen — the condition
    // that broke this. Typing it into the attached shell avoids depending on
    // any particular full-screen program being installed.
    cockpit.write_input(b"\r").unwrap();
    settle();
    cockpit
        .write_input(b"printf '\\033[?1049hARMADA-ALT-SCREEN'\r")
        .unwrap();
    assert!(
        wait_for(&grid, "ARMADA-ALT-SCREEN", Duration::from_secs(10)),
        "the attached vessel never reached the alternate screen:\n{}",
        grid.contents()
    );
    assert!(
        !grid.contents().contains("FLEET"),
        "the cockpit should have handed the terminal over on attach:\n{}",
        grid.contents()
    );

    cockpit.write_input(DETACH).unwrap();

    assert!(
        wait_for(&grid, "FLEET", Duration::from_secs(10)),
        "the cockpit did not come back after detaching — this is the reported \
         bug: the agent's screen stays and there is no way back:\n{}",
        grid.contents()
    );
    // A partial repaint is the other half of the bug: the fleet pane can
    // reappear while the rest of the screen still belongs to the agent.
    let screen = grid.contents();
    for pane in ["ACTIVITY", "ARTIFACTS"] {
        assert!(
            screen.contains(pane),
            "{pane} pane was not repainted after detach:\n{screen}"
        );
    }

    cockpit.write_input(b"q").unwrap();
    let _ = cockpit.wait(Duration::from_secs(5));
}

#[test]
fn the_cockpit_starts_and_quits_cleanly() {
    let sandbox = Sandbox::new();
    let spec = sandbox.cockpit();
    let (mut cockpit, grid) = Vessel::spawn_with_grid(spec).expect("spawn the cockpit");

    assert!(
        wait_for(&grid, "ARMADA", Duration::from_secs(10)),
        "cockpit never rendered:\n{}",
        grid.contents()
    );

    cockpit.write_input(b"q").unwrap();
    let reason = cockpit
        .wait(Duration::from_secs(5))
        .expect("cockpit should exit on q");
    assert!(reason.is_clean(), "cockpit exited badly: {reason:?}");
}
