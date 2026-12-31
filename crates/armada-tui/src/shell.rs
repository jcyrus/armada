//! The operator's own shell, below the fleet: one for the whole cockpit.
//!
//! It is on Armada's tmux server like the agents, so it outlives the cockpit
//! too. It is no agent, though, and is never listed as one.

use std::path::Path;

use armada_core::Geometry;
use armada_pty::{SharedGrid, Vessel, VesselSpec};
use armada_tmux::{NewSession, Server, Target};

/// What its session is called on Armada's server.
pub const NAME: &str = "armada-shell";

pub struct Shell {
    /// What draws it: a client of its session, or else the shell itself.
    client: Vessel,
    pub grid: SharedGrid,
    server: Option<Server>,
    /// Whether it is wanted below the selected session.
    pub visible: bool,
    /// Lines scrolled back from its live screen.
    pub back: usize,
    seen_bytes: u64,
}

impl Shell {
    /// Show the shell that is running, or start one in `cwd`.
    pub fn open(
        server: Option<Server>,
        cwd: &Path,
        geometry: Geometry,
        on_output: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let program = std::env::var("SHELL")
            .ok()
            .filter(|shell| !shell.is_empty())
            .unwrap_or_else(|| "/bin/sh".into());
        let spec = match &server {
            Some(server) => {
                if !is_running(server) {
                    let tmux = format!("TMUX={}", users_tmux(server));
                    let argv = ["-u", "TMUX_PANE", &tmux, &program, "-l"];
                    server
                        .start(&NewSession {
                            name: NAME,
                            label: "shell",
                            // None, which keeps it out of the listing of agents.
                            command: "",
                            agent_session: None,
                            cwd,
                            argv: &argv.map(String::from),
                            geometry,
                            stays: false,
                        })
                        .map_err(|e| e.to_string())?;
                }
                server.client(NAME, geometry)
            }
            None => VesselSpec::new(program)
                .arg("-l")
                .cwd(cwd)
                .geometry(geometry),
        };
        let (client, grid) = Vessel::spawn_with_grid(spec).map_err(|e| e.to_string())?;
        grid.on_output(on_output);
        Ok(Self {
            client,
            grid,
            server,
            visible: false,
            back: 0,
            seen_bytes: 0,
        })
    }

    /// One that shows `grid`, and that nobody can tell anything.
    #[cfg(test)]
    pub fn staged(grid: SharedGrid) -> Self {
        let (client, _) = Vessel::spawn_with_grid(VesselSpec::new("cat")).unwrap();
        Self {
            client,
            grid,
            server: None,
            visible: true,
            back: 0,
            seen_bytes: 0,
        }
    }

    /// Whether it ends when the cockpit does.
    pub fn is_bound(&self) -> bool {
        self.server.is_none()
    }

    pub fn has_ended(&self) -> bool {
        self.client.try_exit().is_some()
    }

    /// Whether it has written anything since this was last asked.
    pub fn has_news(&mut self) -> bool {
        let bytes = self.grid.bytes_processed();
        let news = bytes != self.seen_bytes;
        self.seen_bytes = bytes;
        news
    }

    pub fn write(&mut self, bytes: &[u8]) {
        // It may have just exited, which the next look finds out.
        let _ = self.client.write_input(bytes);
    }

    pub fn resize(&mut self, geometry: Geometry) {
        if self.client.geometry() != geometry {
            let _ = self.client.resize(geometry);
        }
    }

    /// Where its past can be read, while that is what is wanted.
    pub fn past(&self) -> Option<Target> {
        let server = self.server.clone().filter(|_| self.back > 0)?;
        Some(Target {
            server,
            pane: format!("={NAME}:"),
            back: self.back,
        })
    }
}

/// What `$TMUX` is to be in the shell: the operator's own server.
///
/// Not Armada's, as `tmux kill-server` would take every agent with it. Nor
/// nothing, as many a `.zshrc` starts tmux unless it is in one already.
fn users_tmux(own: &Server) -> String {
    use std::os::unix::fs::MetadataExt;

    let here = std::env::var("TMUX").unwrap_or_default();
    if !here.is_empty() && !own.is_in(&here) {
        return here;
    }
    let dir = std::env::var("TMUX_TMPDIR").unwrap_or_else(|_| "/tmp".into());
    let home = std::env::var_os("HOME").and_then(|home| std::fs::metadata(home).ok());
    let uid = home.map_or(0, |home| home.uid());
    format!("{dir}/tmux-{uid}/default,0,0")
}

/// Whether there is a shell, whichever cockpit started it.
pub fn is_running(server: &Server) -> bool {
    server.tty(NAME).is_some()
}
