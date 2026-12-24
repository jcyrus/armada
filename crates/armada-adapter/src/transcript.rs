use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::activity::TranscriptEvent;

/// Where one agent keeps a session's records, and how to read them.
///
/// None of these formats is documented and all of them grow new records, so an
/// implementation skips whatever it does not recognise.
pub trait Format: Send {
    /// The session's file, once it exists.
    fn locate(&self, session: &str) -> Option<PathBuf>;

    /// Read one record.
    fn parse(&mut self, line: &str, out: &mut Vec<TranscriptEvent>);

    /// The file was replaced and is about to be read again from the start.
    fn restart(&mut self) {}
}

/// Tails the record an agent keeps of a session.
///
/// Every agent appends a line of JSON per event. That is the complete history
/// with token usage, whenever it is opened: a cockpit started halfway through
/// still sees what came before, which no live event stream could offer.
pub struct TranscriptReader {
    session_id: String,
    format: Box<dyn Format>,
    path: Option<PathBuf>,
    offset: u64,
    changed: Option<SystemTime>,
}

impl TranscriptReader {
    pub fn new(session_id: impl Into<String>, format: impl Format + 'static) -> Self {
        Self {
            session_id: session_id.into(),
            format: Box::new(format),
            path: None,
            offset: 0,
            changed: None,
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The transcript file, once it exists.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Whether the agent has written anything yet.
    pub fn is_live(&self) -> bool {
        self.path.is_some()
    }

    /// When what has been read so far was written.
    pub fn changed(&self) -> Option<SystemTime> {
        self.changed
    }

    /// Read everything appended since the last call.
    ///
    /// Returns an empty vector, not an error, while the session is still
    /// starting up and the file does not exist.
    pub fn poll(&mut self) -> Vec<TranscriptEvent> {
        let mut events = Vec::new();
        // Failing partway leaves the offset after the last whole record read,
        // so the next call simply carries on from there.
        let _ = self.read_new(&mut events);
        events
    }

    fn read_new(&mut self, events: &mut Vec<TranscriptEvent>) -> std::io::Result<()> {
        if self.path.is_none() {
            self.path = self.format.locate(&self.session_id);
        }
        let Some(path) = &self.path else {
            return Ok(());
        };
        let file = File::open(path)?;
        let meta = file.metadata()?;

        // Append-only. If it ever shrinks, something replaced it (a session
        // reset, a manual edit) and our offset is meaningless.
        if meta.len() < self.offset {
            self.offset = 0;
            self.format.restart();
        }
        if meta.len() == self.offset {
            return Ok(());
        }
        self.changed = meta.modified().ok();

        let mut reader = BufReader::with_capacity(1 << 16, file);
        reader.seek(SeekFrom::Start(self.offset))?;

        // A line at a time, because these files reach hundreds of megabytes.
        // As bytes, because a record caught mid-write can end inside a
        // character, which `read_line` would refuse.
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = reader.read_until(b'\n', &mut line)?;
            // A record without its newline is still being written. Left
            // unconsumed, it is read again once it is complete.
            if line.last() != Some(&b'\n') {
                return Ok(());
            }
            self.offset += n as u64;
            let text = String::from_utf8_lossy(&line);
            let text = text.trim_end();
            if !text.is_empty() {
                self.format.parse(text, events);
            }
        }
    }
}
