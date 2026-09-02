//! Run a single vessel and mirror it to this terminal.
//!
//! This is the M0 development harness, not a product. It exists to exercise the
//! whole vessel core end to end against real programs — `vim`, `top`, a shell,
//! `claude` — and it renders **through the frame codec** rather than piping the
//! PTY straight to stdout. That is deliberate: if the keyframe/delta stream can
//! drive a real terminal indistinguishably from the real thing, then M1's event
//! bus, M3's attach and M5's browser client are all standing on something that
//! demonstrably works.

use std::io::{self, Read, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use armada_pty::{ExitReason, Geometry, SharedGrid, Vessel, VesselSpec};

/// Ctrl-] — the telnet escape. Chosen because it is not Ctrl-C: Ctrl-C belongs
/// to the child, and a supervisor that swallowed it would be useless.
const QUIT_KEY: u8 = 0x1d;

const DEFAULT_FPS: u64 = 60;

const USAGE: &str = "\
armada-run — run one vessel and mirror it to this terminal

USAGE:
    armada-run [OPTIONS] <command> [args...]

OPTIONS:
    --fps <N>    Frame rate for the render loop (default 60)
    -h, --help   Show this help

KEYS:
    Ctrl-]       Quit, terminating the vessel and its process group

EXAMPLES:
    armada-run vim
    armada-run top
    armada-run claude
    armada-run -- sh -c 'while :; do date; sleep 1; done'
";

fn main() -> ExitCode {
    match run() {
        Ok(Some(reason)) => {
            eprintln!("armada-run: vessel {reason}");
            match reason {
                ExitReason::Code(c) => ExitCode::from((c & 0xff) as u8),
                _ => ExitCode::FAILURE,
            }
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("armada-run: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<Option<ExitReason>, Box<dyn std::error::Error>> {
    let Some(args) = parse_args()? else {
        print!("{USAGE}");
        return Ok(None);
    };

    let geometry = host_geometry().unwrap_or_else(|| {
        eprintln!("armada-run: stdout is not a terminal, assuming 80x24");
        Geometry::new(80, 24)
    });

    let spec = VesselSpec::new(&args.command)
        .args(args.args.iter().cloned())
        .geometry(geometry);
    let (mut vessel, grid) = Vessel::spawn_with_grid(spec)?;

    // Everything below runs with the terminal in raw mode. The guard restores
    // it on the way out, including on panic.
    let _guard = TerminalGuard::new()?;

    let quit = Arc::new(AtomicBool::new(false));
    let input = spawn_stdin_reader(Arc::clone(&quit));

    let frame_interval = Duration::from_micros(1_000_000 / args.fps.max(1));
    let mut stdout = io::stdout();
    let mut current = geometry;

    let reason = loop {
        forward_input(&input, &mut vessel);

        // No SIGWINCH handler: polling the size once a frame is a single cheap
        // ioctl, and it avoids a signal handler in a program whose entire job is
        // to be a faithful test harness. The real cockpit at M3 will use
        // crossterm's event stream instead.
        if let Some(observed) = host_geometry()
            && observed != current
        {
            // Same race as input: resizing a vessel whose child just exited
            // fails, and that is not worth aborting over.
            if vessel.resize(observed).is_ok() {
                current = observed;
            }
        }

        render(&grid, &mut stdout)?;

        if quit.load(Ordering::Relaxed) {
            break vessel.terminate()?;
        }
        if let Some(reason) = vessel.try_exit() {
            // Paint whatever the child produced on its way out.
            render(&grid, &mut stdout)?;
            break reason;
        }

        std::thread::sleep(frame_interval);
    };

    Ok(Some(reason))
}

/// The host terminal's size, or `None` if there isn't one.
///
/// `crossterm` reports `(0, 0)` when stdout is not a terminal — under `script`
/// with output redirected, in CI, through a pipe. That means "unknown", not
/// "zero by zero", and treating it as a size would hand the emulator a
/// degenerate grid. Distinguishing the two here is why the caller can fall back
/// to a sensible default instead of silently supervising a 2×2 terminal.
fn host_geometry() -> Option<Geometry> {
    match crossterm::terminal::size() {
        Ok((0, _)) | Ok((_, 0)) | Err(_) => None,
        Ok((cols, rows)) => Some(Geometry::new(cols, rows)),
    }
}

/// Write every frame the grid has for us, then flush once.
fn render(grid: &SharedGrid, out: &mut io::Stdout) -> io::Result<()> {
    let mut wrote = false;
    while let Some(frame) = grid.next_frame() {
        out.write_all(&frame.payload)?;
        wrote = true;
    }
    if wrote {
        out.flush()?;
    }
    Ok(())
}

/// Forward pending input. Infallible on purpose.
///
/// Writing to the PTY of a child that has already exited fails with `EIO`, and
/// that is a race we lose constantly rather than an error worth reporting: the
/// user's last keystroke lands just after a short-lived command finishes. The
/// loop's own exit check is what decides the vessel is done, so a rejected
/// write is simply dropped.
fn forward_input(input: &Receiver<Vec<u8>>, vessel: &mut Vessel) {
    loop {
        match input.try_recv() {
            Ok(bytes) => {
                if vessel.write_input(&bytes).is_err() {
                    return;
                }
            }
            Err(TryRecvError::Empty) => return,
            // stdin closed; the vessel keeps running until it exits or is quit.
            Err(TryRecvError::Disconnected) => return,
        }
    }
}

/// Read raw bytes from stdin on a dedicated thread.
///
/// Raw bytes rather than decoded key events, because anything this forwards has
/// to reach the child exactly as the user typed it — re-encoding keystrokes back
/// into escape sequences is precisely the kind of lossy translation a passthrough
/// must not do.
fn spawn_stdin_reader(quit: Arc<AtomicBool>) -> Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("armada-run:stdin".into())
        .spawn(move || {
            let mut stdin = io::stdin().lock();
            let mut buf = [0u8; 4096];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        if let Some(at) = chunk.iter().position(|&b| b == QUIT_KEY) {
                            // Forward anything typed before the quit key, then stop.
                            if at > 0 && tx.send(chunk[..at].to_vec()).is_err() {
                                break;
                            }
                            quit.store(true, Ordering::Relaxed);
                            break;
                        }
                        if tx.send(chunk.to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })
        .expect("failed to spawn stdin reader");
    rx
}

struct Args {
    command: String,
    args: Vec<String>,
    fps: u64,
}

fn parse_args() -> Result<Option<Args>, Box<dyn std::error::Error>> {
    let mut it = std::env::args().skip(1).peekable();
    let mut fps = DEFAULT_FPS;

    while let Some(arg) = it.peek().cloned() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--fps" => {
                it.next();
                let v = it.next().ok_or("--fps needs a value")?;
                fps = v.parse().map_err(|_| format!("invalid --fps value: {v}"))?;
            }
            "--" => {
                it.next();
                break;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option: {other}").into());
            }
            _ => break,
        }
    }

    let Some(command) = it.next() else {
        return Ok(None);
    };
    Ok(Some(Args {
        command,
        args: it.collect(),
        fps,
    }))
}

/// Puts the terminal in raw mode and guarantees it is restored.
///
/// Both paths matter. `Drop` covers the normal exit and the `?` early return;
/// the panic hook covers the case that actually ruins someone's afternoon —
/// a crash mid-render leaving the shell in raw mode with no cursor and the
/// alternate screen still selected.
struct TerminalGuard;

impl TerminalGuard {
    fn new() -> io::Result<Self> {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal();
            previous(info);
        }));
        crossterm::terminal::enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

/// Idempotent: safe to call from both `Drop` and the panic hook.
fn restore_terminal() {
    let _ = crossterm::terminal::disable_raw_mode();
    let mut out = io::stdout();
    // Leave the alternate screen the child may have selected, show the cursor
    // again, and drop any lingering attributes.
    let _ = out.write_all(b"\x1b[?1049l\x1b[?25h\x1b[0m\r\n");
    let _ = out.flush();
}
