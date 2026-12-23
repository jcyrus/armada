use std::io::Result;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use armada_core::Geometry;
use armada_pty::SharedGrid;

use crate::keys::{KeyInput, Step, steps};
use crate::server::Server;

/// Polling while someone is typing, while the pane is changing, and once it has
/// been still for a while. A capture costs a few milliseconds.
const TYPING: Duration = Duration::from_millis(30);
const LIVELY: Duration = Duration::from_millis(120);
const STILL: Duration = Duration::from_millis(500);

/// A pane to look at, and how far back in its history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub server: Server,
    /// Anything tmux accepts as a pane: `%3`, or `=session:`.
    pub pane: String,
    /// Lines above the live screen; 0 is live.
    pub back: usize,
}

/// What the lens has to report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LensEvent {
    /// The grid now shows this target. `oldest` means more history was asked for
    /// than there is, and `target.back` is how much there was.
    Shown { target: Target, oldest: bool },
    /// The pane cannot be read any more; most likely it has closed.
    Lost(Target),
}

enum Request {
    Look(Option<Target>),
    Type(Server, String, Vec<KeyInput>),
}

/// Shows one pane at a time by taking pictures of it, and types into panes.
///
/// It is not a tmux client, so whoever has the pane open sees nothing change:
/// not its size, not its selected window, not its scroll position.
pub struct Lens {
    requests: Sender<Request>,
    grid: SharedGrid,
    wanted: Option<Target>,
}

impl Lens {
    pub fn spawn(report: impl Fn(LensEvent) + Send + 'static) -> Result<Self> {
        let (requests, inbox) = mpsc::channel();
        let grid = SharedGrid::with_scrollback(Geometry::DEFAULT, 0);
        let screen = grid.clone();
        std::thread::Builder::new()
            .name("armada:lens".into())
            .spawn(move || {
                let mut target: Option<Target> = None;
                let mut last: Vec<u8> = Vec::new();
                let mut changed = Instant::now();
                let mut typed: Option<Instant> = None;
                loop {
                    let wait = match (&target, typed) {
                        (None, _) => Duration::from_secs(3600),
                        (_, Some(t)) if t.elapsed() < Duration::from_millis(500) => TYPING,
                        _ if changed.elapsed() < Duration::from_secs(5) => LIVELY,
                        _ => STILL,
                    };
                    let mut next = match inbox.recv_timeout(wait) {
                        Ok(request) => Some(request),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    };
                    while let Some(request) = next {
                        match request {
                            Request::Look(new) => {
                                target = new;
                                last.clear();
                                changed = Instant::now();
                            }
                            Request::Type(server, pane, input) => {
                                send(&server, &pane, &input);
                                typed = Some(Instant::now());
                            }
                        }
                        next = inbox.try_recv().ok();
                    }

                    let Some(looking) = &mut target else { continue };
                    match picture(looking) {
                        Some(picture) => {
                            if picture.bytes != last {
                                screen.resize(picture.geometry);
                                screen.sink_bytes(&picture.bytes);
                                last = picture.bytes;
                                changed = Instant::now();
                                report(LensEvent::Shown {
                                    target: looking.clone(),
                                    oldest: picture.oldest,
                                });
                            }
                        }
                        None => {
                            report(LensEvent::Lost(looking.clone()));
                            target = None;
                        }
                    }
                }
            })?;
        Ok(Self {
            requests,
            grid,
            wanted: None,
        })
    }

    /// Choose what to show. Cheap to call repeatedly with the same target.
    pub fn look(&mut self, target: Option<Target>) {
        if target != self.wanted {
            self.wanted = target.clone();
            let _ = self.requests.send(Request::Look(target));
        }
    }

    /// Type into a pane, in order, without waiting for it.
    pub fn send(&self, server: &Server, pane: &str, input: Vec<KeyInput>) {
        let _ = self
            .requests
            .send(Request::Type(server.clone(), pane.into(), input));
    }

    /// The picture last [`Shown`](LensEvent::Shown).
    pub fn grid(&self) -> &SharedGrid {
        &self.grid
    }
}

fn send(server: &Server, pane: &str, input: &[KeyInput]) {
    for step in steps(pane, input) {
        // A pane that has just closed refuses input. The next picture says so.
        let _ = match step {
            Step::Keys(args) => server
                .run(&args.iter().map(String::as_str).collect::<Vec<_>>())
                .map(drop),
            Step::Paste(text) => {
                let buffer = format!("armada-{}", std::process::id());
                server
                    .run_with_input(&["load-buffer", "-b", &buffer, "-"], text.as_bytes())
                    // `-p` marks it as a paste if the program asked for that,
                    // `-r` keeps newlines as they are, `-d` leaves no trace in
                    // the user's paste buffers.
                    .and_then(|()| {
                        server
                            .run(&["paste-buffer", "-p", "-r", "-d", "-b", &buffer, "-t", pane])
                            .map(drop)
                    })
            }
        };
    }
}

struct Picture {
    geometry: Geometry,
    /// Terminal output that draws the whole screen from nothing.
    bytes: Vec<u8>,
    oldest: bool,
}

/// Capture the target, clamping `back` to the history there is.
fn picture(target: &mut Target) -> Option<Picture> {
    const FORMAT: &str = "#{pane_width} #{pane_height} #{cursor_x} #{cursor_y} #{cursor_flag} \
        #{history_size}";
    let pane = target.pane.clone();
    let from = format!("-{}", target.back);
    let mut args = vec![
        "display-message",
        "-p",
        "-t",
        &pane,
        FORMAT,
        ";",
        "capture-pane",
        "-e",
        "-p",
        "-t",
        &pane,
    ];
    if target.back > 0 {
        args.extend(["-S", &from]);
    }
    let out = target.server.run(&args).ok()?;

    let split = out.iter().position(|b| *b == b'\n')?;
    let head = std::str::from_utf8(&out[..split]).ok()?;
    let fields: Vec<usize> = head.split(' ').filter_map(|f| f.parse().ok()).collect();
    let [width, height, x, y, cursor, history] = fields[..] else {
        return None;
    };
    let oldest = target.back > history;
    target.back = target.back.min(history);

    let mut bytes = b"\x1bc".to_vec();
    // From `back` lines up, the capture runs to the bottom of the live screen,
    // so only its first screenful is wanted.
    for (i, line) in out[split + 1..]
        .split(|b| *b == b'\n')
        .take(height)
        .enumerate()
    {
        if i > 0 {
            bytes.extend_from_slice(b"\r\n");
        }
        bytes.extend_from_slice(line);
    }
    if target.back > 0 || cursor == 0 {
        bytes.extend_from_slice(b"\x1b[?25l");
    } else {
        bytes.extend_from_slice(format!("\x1b[{};{}H", y + 1, x + 1).as_bytes());
    }
    Some(Picture {
        geometry: Geometry::new(
            width.try_into().unwrap_or(u16::MAX),
            height.try_into().unwrap_or(u16::MAX),
        ),
        bytes,
        oldest,
    })
}
