use std::io::Result;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use armada_core::Geometry;
use armada_pty::SharedGrid;

use crate::keys::{KeyInput, Step, steps};
use crate::server::Server;

/// Polling while someone is typing, while a pane is changing, and once nothing
/// has for a while. Looking costs a process, however many panes are looked at.
const TYPING: Duration = Duration::from_millis(30);
const LIVELY: Duration = Duration::from_millis(150);
const STILL: Duration = Duration::from_millis(500);
const ASLEEP: Duration = Duration::from_secs(1);

/// Many panes are for keeping an eye on, not for reading as they are written.
const LIVELY_MANY: Duration = Duration::from_millis(300);

/// A pane to look at, and how far back in its history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub server: Server,
    /// Anything tmux accepts as a pane: `%3`, or `=session:`.
    pub pane: String,
    /// Lines above the live screen; 0 is live.
    pub back: usize,
}

impl Target {
    /// Whether both are the same pane, however far back.
    pub fn same_pane(&self, other: &Self) -> bool {
        self.pane == other.pane && self.server == other.server
    }
}

/// What the lens has to report.
#[derive(Debug, Clone)]
pub enum LensEvent {
    /// `grid` now shows this target, and is where it will go on being shown.
    /// `oldest` means more history was asked for than there is, and
    /// `target.back` is how much there was.
    Shown {
        target: Target,
        grid: SharedGrid,
        oldest: bool,
    },
    /// The pane cannot be read any more; most likely it has closed.
    Lost(Target),
}

enum Request {
    Look(Vec<Target>),
    Type(Server, String, Vec<KeyInput>),
}

/// Shows panes by taking pictures of them, and types into them.
///
/// It is not a tmux client, so whoever has a pane open sees nothing change: not
/// its size, not its selected window, not its scroll position.
pub struct Lens {
    requests: Sender<Request>,
    wanted: Vec<Target>,
}

/// One pane being looked at.
struct View {
    target: Target,
    grid: SharedGrid,
    last: Vec<u8>,
}

impl Lens {
    pub fn spawn(report: impl Fn(LensEvent) + Send + 'static) -> Result<Self> {
        let (requests, inbox) = mpsc::channel();
        std::thread::Builder::new()
            .name("armada:lens".into())
            .spawn(move || {
                let mut views: Vec<View> = Vec::new();
                let mut changed = Instant::now();
                let mut typed: Option<Instant> = None;
                loop {
                    let wait = if views.is_empty() {
                        Duration::from_secs(3600)
                    } else if typed.is_some_and(|t| t.elapsed() < Duration::from_millis(500)) {
                        TYPING
                    } else {
                        match changed.elapsed().as_secs() {
                            0..5 if views.len() > 1 => LIVELY_MANY,
                            0..5 => LIVELY,
                            5..30 => STILL,
                            _ => ASLEEP,
                        }
                    };
                    let mut next = match inbox.recv_timeout(wait) {
                        Ok(request) => Some(request),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    };
                    while let Some(request) = next {
                        match request {
                            Request::Look(targets) => {
                                views = turn_to(views, targets);
                                changed = Instant::now();
                            }
                            Request::Type(server, pane, input) => {
                                send(&server, &pane, &input);
                                typed = Some(Instant::now());
                            }
                        }
                        next = inbox.try_recv().ok();
                    }

                    let pictures = pictures(&views);
                    let mut found = pictures.into_iter();
                    views.retain_mut(|view| {
                        let Some(picture) = found.next().flatten() else {
                            report(LensEvent::Lost(view.target.clone()));
                            return false;
                        };
                        if picture.bytes != view.last {
                            view.target.back = picture.back;
                            view.grid.resize(picture.geometry);
                            view.grid.sink_bytes(&picture.bytes);
                            view.last = picture.bytes;
                            changed = Instant::now();
                            report(LensEvent::Shown {
                                target: view.target.clone(),
                                grid: view.grid.clone(),
                                oldest: picture.oldest,
                            });
                        }
                        true
                    });
                }
            })?;
        Ok(Self {
            requests,
            wanted: Vec::new(),
        })
    }

    /// Choose what to show. Cheap to call repeatedly with the same targets.
    pub fn look(&mut self, targets: Vec<Target>) {
        if targets != self.wanted {
            self.wanted.clone_from(&targets);
            let _ = self.requests.send(Request::Look(targets));
        }
    }

    /// Type into a pane, in order, without waiting for it.
    pub fn send(&self, server: &Server, pane: &str, input: Vec<KeyInput>) {
        let _ = self
            .requests
            .send(Request::Type(server.clone(), pane.into(), input));
    }
}

/// Look at `targets`, going on drawing where a pane was drawn already.
fn turn_to(mut views: Vec<View>, targets: Vec<Target>) -> Vec<View> {
    targets
        .into_iter()
        .map(|target| {
            let known = views.iter().position(|v| v.target.same_pane(&target));
            let grid = match known {
                Some(i) => views.swap_remove(i).grid,
                None => SharedGrid::with_scrollback(Geometry::DEFAULT, 0),
            };
            View {
                target,
                grid,
                // Whoever asked has yet to be told, even if nothing changed.
                last: Vec::new(),
            }
        })
        .collect()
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
    /// How far back this is: no more than there was history for.
    back: usize,
    oldest: bool,
}

const FORMAT: &str = "#{pane_width} #{pane_height} #{cursor_x} #{cursor_y} #{cursor_flag} \
    #{history_size} #{mouse_any_flag} #{mouse_sgr_flag}";

/// Printed after each picture, to tell where the next begins.
const END: &str = ">>armada-end-of-picture<<";

/// Capture every view, in order. `None` for one that cannot be read.
fn pictures(views: &[View]) -> Vec<Option<Picture>> {
    let mut found: Vec<Option<Picture>> = views.iter().map(|_| None).collect();
    let mut left: Vec<usize> = (0..views.len()).collect();
    while let Some(first) = left.first() {
        let server = &views[*first].target.server;
        let (batch, rest): (Vec<usize>, Vec<usize>) = left
            .into_iter()
            .partition(|i| &views[*i].target.server == server);
        left = rest;
        let targets: Vec<&Target> = batch.iter().map(|i| &views[*i].target).collect();
        match capture(server, &targets) {
            Some(pictures) => {
                for (i, picture) in batch.into_iter().zip(pictures) {
                    found[i] = Some(picture);
                }
            }
            // One pane that has closed fails them all, so ask for each alone.
            None if batch.len() > 1 => {
                for i in batch {
                    let alone = capture(server, &[&views[i].target]);
                    found[i] = alone.and_then(|mut p| p.pop());
                }
            }
            None => {}
        }
    }
    found
}

/// Capture panes of one server with a single command.
fn capture(server: &Server, targets: &[&Target]) -> Option<Vec<Picture>> {
    let from: Vec<String> = targets.iter().map(|t| format!("-{}", t.back)).collect();
    let mut args = Vec::new();
    for (target, from) in targets.iter().zip(&from) {
        if !args.is_empty() {
            args.push(";");
        }
        args.extend(["display-message", "-p", "-t", &target.pane, FORMAT, ";"]);
        args.extend(["capture-pane", "-e", "-p", "-t", &target.pane]);
        if target.back > 0 {
            args.extend(["-S", from]);
        }
        args.extend([";", "display-message", "-p", END]);
    }
    let out = server.run(&args).ok()?;

    let lines: Vec<&[u8]> = out.split(|b| *b == b'\n').collect();
    let mut each = lines.split(|line| *line == END.as_bytes());
    targets
        .iter()
        .map(|target| develop(each.next()?, target.back))
        .collect()
}

/// Turn what tmux printed about one pane into something to draw.
fn develop(lines: &[&[u8]], back: usize) -> Option<Picture> {
    let (head, screen) = lines.split_first()?;
    let head = std::str::from_utf8(head).ok()?;
    let fields: Vec<usize> = head.split(' ').filter_map(|f| f.parse().ok()).collect();
    let [width, height, x, y, cursor, history, mouse, sgr] = fields[..] else {
        return None;
    };
    let oldest = back > history;
    let back = back.min(history);

    let mut bytes = b"\x1bc".to_vec();
    // From `back` lines up, the capture runs to the bottom of the live screen,
    // so only its first screenful is wanted.
    for (i, line) in screen.iter().take(height).enumerate() {
        if i > 0 {
            bytes.extend_from_slice(b"\r\n");
        }
        bytes.extend_from_slice(line);
    }
    if back > 0 || cursor == 0 {
        bytes.extend_from_slice(b"\x1b[?25l");
    } else {
        bytes.extend_from_slice(format!("\x1b[{};{}H", y + 1, x + 1).as_bytes());
    }
    // Whoever shows the picture has to know that the program wants the mouse.
    if mouse != 0 {
        bytes.extend_from_slice(b"\x1b[?1000h");
    }
    if sgr != 0 {
        bytes.extend_from_slice(b"\x1b[?1006h");
    }
    Some(Picture {
        geometry: Geometry::new(
            width.try_into().unwrap_or(u16::MAX),
            height.try_into().unwrap_or(u16::MAX),
        ),
        bytes,
        back,
        oldest,
    })
}
