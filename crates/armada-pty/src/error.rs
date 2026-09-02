/// Anything that can go wrong bringing a vessel up or tearing it down.
#[derive(Debug, thiserror::Error)]
pub enum VesselError {
    /// `openpty` failed. The message carries portable-pty's full error chain.
    #[error("failed to open pty: {0}")]
    OpenPty(String),

    /// The child could not be started — usually a bad command or cwd.
    #[error("failed to spawn `{cmd}`: {message}")]
    Spawn { cmd: String, message: String },

    /// The PTY master could not be split for reading or writing.
    #[error("failed to acquire pty {what}: {message}")]
    PtyHandle { what: &'static str, message: String },

    /// portable-pty spawned a child but reported no pid. Without one we cannot
    /// signal the process group or reap the child, so the vessel is unusable.
    #[error("child process reported no pid")]
    NoPid,

    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, VesselError>;
