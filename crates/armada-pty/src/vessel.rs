use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use armada_core::{ExitReason, Geometry, VesselId};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use rustix::process::Signal;

use crate::error::{Result, VesselError};
use crate::proc;
use crate::shared::SharedGrid;
use crate::sink::OutputSink;

/// Size of each PTY read. Large enough that a chatty child does not cost us a
/// syscall per line, small enough that a slow sink cannot sit on much data.
const READ_CHUNK: usize = 64 * 1024;

/// How long `terminate` waits for a polite SIGTERM before escalating to SIGKILL.
const TERM_GRACE: Duration = Duration::from_millis(2000);

/// How long `Drop` is willing to block. Much shorter than [`TERM_GRACE`] —
/// dropping a vessel should not stall the caller for seconds.
const DROP_GRACE: Duration = Duration::from_millis(250);

/// What to run in a vessel.
#[derive(Debug, Clone)]
pub struct VesselSpec {
    pub cmd: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub geometry: Geometry,
}

impl VesselSpec {
    pub fn new(cmd: impl Into<String>) -> Self {
        Self {
            cmd: cmd.into(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
            geometry: Geometry::DEFAULT,
        }
    }

    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    pub fn geometry(mut self, geometry: Geometry) -> Self {
        self.geometry = geometry;
        self
    }
}

/// Holds the exit status once known, and lets callers block for it.
#[derive(Default)]
struct ExitSlot {
    reason: Mutex<Option<ExitReason>>,
    changed: Condvar,
}

impl ExitSlot {
    fn set(&self, reason: ExitReason) {
        let mut guard = self.reason.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            *guard = Some(reason);
            self.changed.notify_all();
        }
    }

    fn get(&self) -> Option<ExitReason> {
        *self.reason.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait_timeout(&self, timeout: Duration) -> Option<ExitReason> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.reason.lock().unwrap_or_else(|e| e.into_inner());
        while guard.is_none() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (g, _) = self
                .changed
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
        *guard
    }
}

/// A supervised agent session running on its own PTY.
pub struct Vessel {
    id: VesselId,
    pid: i32,
    geometry: Geometry,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    /// Kept alive purely so nothing else reaps the child out from under
    /// [`proc::wait_for_exit`]. We never call its `wait`.
    _child: Box<dyn portable_pty::Child + Send + Sync>,
    reader: Option<JoinHandle<()>>,
    exit: Arc<ExitSlot>,
    /// Present when the vessel was created by [`Vessel::spawn_with_grid`], so
    /// that [`Vessel::resize`] can keep the emulator and the PTY in step.
    grid: Option<SharedGrid>,
}

impl Vessel {
    /// Spawn a child on a fresh PTY and start streaming its output to `sink`.
    pub fn spawn(spec: VesselSpec, sink: impl OutputSink) -> Result<Self> {
        let pty = native_pty_system();
        let pair = pty
            .openpty(PtySize {
                rows: spec.geometry.rows,
                cols: spec.geometry.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| VesselError::OpenPty(format!("{e:#}")))?;

        let mut cmd = CommandBuilder::new(&spec.cmd);
        for arg in &spec.args {
            cmd.arg(arg);
        }
        // portable-pty resolves a relative program path and the child's working
        // directory against the *home* directory when no cwd is set, not
        // against ours. Inheriting the caller's cwd is what every shell does
        // and what callers expect; without this a vessel started for a project
        // would silently run in $HOME.
        match &spec.cwd {
            Some(cwd) => cmd.cwd(cwd),
            None => {
                if let Ok(cwd) = std::env::current_dir() {
                    cmd.cwd(cwd);
                }
            }
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| VesselError::Spawn {
                cmd: spec.cmd.clone(),
                message: format!("{e:#}"),
            })?;

        let pid = child.process_id().ok_or(VesselError::NoPid)? as i32;

        // Required on Linux. While a slave fd stays open in this process, the
        // master never observes EOF when the child exits, so the vessel never
        // reaches a terminal state and its reader thread never finishes.
        //
        // Verified, not assumed: replacing this with `mem::forget(pair.slave)`
        // fails 8 of the 9 tests in `tests/exit.rs` on Linux. The same mutation
        // passes on macOS, whose BSD pty semantics deliver EOF once the session
        // leader exits regardless of fds we still hold. So this line looks
        // unnecessary if you only ever test on a Mac — which is precisely why
        // CI runs the suite on both platforms.
        drop(pair.slave);

        // We assume pgid == pid because portable-pty calls setsid() in the
        // child's pre_exec. Verify rather than trust: if it ever stops holding,
        // killpg silently stops reaching grandchildren.
        match proc::verify_group_leader(pid) {
            Ok(pgid) if pgid == pid => {}
            Ok(pgid) => tracing::warn!(
                pid,
                pgid,
                "child is not its own process-group leader; killpg will not reach grandchildren"
            ),
            Err(e) => tracing::warn!(pid, error = %e, "could not read child process group"),
        }

        let reader_handle = pair
            .master
            .try_clone_reader()
            .map_err(|e| VesselError::PtyHandle {
                what: "reader",
                message: format!("{e:#}"),
            })?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| VesselError::PtyHandle {
                what: "writer",
                message: format!("{e:#}"),
            })?;

        let id = VesselId::generate();
        let exit = Arc::new(ExitSlot::default());
        let reader = spawn_reader_thread(id.clone(), pid, reader_handle, sink, Arc::clone(&exit));

        Ok(Self {
            id,
            pid,
            geometry: spec.geometry,
            master: pair.master,
            writer,
            _child: child,
            reader: Some(reader),
            exit,
            grid: None,
        })
    }

    /// Spawn a vessel with a terminal emulator already wired to its output.
    ///
    /// The returned [`SharedGrid`] is fed losslessly from the reader thread and
    /// can be read from anywhere to produce frames. Prefer this over
    /// [`spawn`](Self::spawn) whenever the vessel needs a screen, because it is
    /// what lets [`resize`](Self::resize) order the emulator and PTY correctly.
    pub fn spawn_with_grid(spec: VesselSpec) -> Result<(Self, SharedGrid)> {
        let grid = SharedGrid::new(spec.geometry);
        let mut vessel = Self::spawn(spec, grid.sink())?;
        vessel.grid = Some(grid.clone());
        Ok((vessel, grid))
    }

    /// The emulator attached to this vessel, if it was spawned with one.
    pub fn grid(&self) -> Option<&SharedGrid> {
        self.grid.as_ref()
    }

    pub fn id(&self) -> &VesselId {
        &self.id
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }

    pub fn geometry(&self) -> Geometry {
        self.geometry
    }

    /// Exit status if the vessel has finished, `None` while it is still running.
    pub fn try_exit(&self) -> Option<ExitReason> {
        self.exit.get()
    }

    /// Block up to `timeout` for the vessel to finish.
    pub fn wait(&self, timeout: Duration) -> Option<ExitReason> {
        self.exit.wait_timeout(timeout)
    }

    pub fn is_running(&self) -> bool {
        self.exit.get().is_none()
    }

    /// Write bytes to the child's terminal input.
    pub fn write_input(&mut self, bytes: &[u8]) -> Result<()> {
        self.writer.write_all(bytes)?;
        self.writer.flush()?;
        Ok(())
    }

    /// Deliver SIGINT to the child's *foreground* process group.
    ///
    /// This writes the interrupt character and lets the terminal line
    /// discipline decide who receives it. Signalling the child directly would
    /// miss whatever it is currently running — an agent's `pytest` or `npm
    /// run dev` is the foreground job, not the agent itself.
    pub fn interrupt(&mut self) -> Result<()> {
        self.write_input(&[0x03])
    }

    /// Resize the PTY, and the attached emulator with it.
    ///
    /// Geometry is daemon-authoritative: this is the vessel's logical size, not
    /// whatever any particular attached client happens to be. A phone attaching
    /// at 40 columns must not reflow the agent's TUI.
    ///
    /// Geometry lives in two places — the emulator and the PTY — and they are
    /// updated **atomically with respect to the parser**, not merely in a
    /// chosen order. `SharedGrid::resize_locked` holds the grid lock across
    /// both, so the reader thread cannot parse a single byte while the two
    /// disagree. See its docs for why no ordering alone is sufficient.
    pub fn resize(&mut self, geometry: Geometry) -> Result<()> {
        let master = &self.master;
        let apply_to_pty = || {
            master
                .resize(PtySize {
                    rows: geometry.rows,
                    cols: geometry.cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|e| VesselError::PtyHandle {
                    what: "resize",
                    message: format!("{e:#}"),
                })
        };

        match &self.grid {
            Some(grid) => grid.resize_locked(geometry, apply_to_pty)?,
            None => apply_to_pty()?,
        }

        self.geometry = geometry;
        Ok(())
    }

    /// Stop the vessel and everything in its process group.
    ///
    /// SIGTERM first, then SIGKILL if the group is still alive after
    /// [`TERM_GRACE`]. Signals go to the group so that grandchildren — build
    /// servers, test runners, anything the agent shelled out to — die with it.
    pub fn terminate(&mut self) -> Result<ExitReason> {
        self.terminate_within(TERM_GRACE)
    }

    fn terminate_within(&mut self, grace: Duration) -> Result<ExitReason> {
        if let Some(reason) = self.exit.get() {
            return Ok(reason);
        }

        // A failure here usually means the group is already gone; fall through
        // and let the wait below observe that.
        let _ = proc::signal_group(self.pid, Signal::TERM);

        if let Some(reason) = self.exit.wait_timeout(grace) {
            return Ok(reason);
        }

        tracing::warn!(
            pid = self.pid,
            "vessel ignored SIGTERM, escalating to SIGKILL"
        );
        let _ = proc::signal_group(self.pid, Signal::KILL);

        Ok(self.exit.wait_timeout(grace).unwrap_or(ExitReason::Killed))
    }
}

impl Drop for Vessel {
    fn drop(&mut self) {
        if self.is_running() {
            let _ = self.terminate_within(DROP_GRACE);
        }
        // Join so a dropped vessel leaves no thread behind. The reader exits
        // once the PTY closes, which termination above guarantees.
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

impl std::fmt::Debug for Vessel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vessel")
            .field("id", &self.id)
            .field("pid", &self.pid)
            .field("geometry", &self.geometry)
            .field("exit", &self.exit.get())
            .finish()
    }
}

/// The PTY reader thread.
///
/// This is the hard-realtime path described in the crate docs. It reads, hands
/// bytes to the sink, and does nothing else that could block. Once the PTY
/// closes it reaps the child and records the exit status, so joining this
/// thread means the vessel is fully cleaned up.
fn spawn_reader_thread(
    id: VesselId,
    pid: i32,
    mut reader: Box<dyn Read + Send>,
    mut sink: impl OutputSink,
    exit: Arc<ExitSlot>,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name(format!("armada-pty:{id}"))
        .spawn(move || {
            let mut buf = vec![0u8; READ_CHUNK];
            loop {
                match reader.read(&mut buf) {
                    // macOS reports child exit as a clean EOF.
                    Ok(0) => break,
                    Ok(n) => sink.on_bytes(&buf[..n]),
                    // Linux reports it as EIO on the master. Same meaning.
                    Err(e) if is_pty_eof(&e) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        tracing::warn!(%id, error = %e, "pty read failed");
                        break;
                    }
                }
            }

            sink.on_eof();

            match proc::wait_for_exit(pid) {
                Ok(reason) => exit.set(reason),
                Err(e) => {
                    tracing::warn!(%id, error = %e, "waitpid failed");
                    exit.set(ExitReason::Eof);
                }
            }
        })
        .expect("failed to spawn pty reader thread")
}

/// Whether this read error means "the child is gone" rather than a real fault.
///
/// Linux returns EIO from `read()` on a PTY master whose slave has closed;
/// macOS returns `Ok(0)`. Both must be treated as end of stream, or vessels
/// never reach a terminal state on one of the two platforms.
fn is_pty_eof(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error())
}
