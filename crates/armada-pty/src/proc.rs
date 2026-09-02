//! Process-group level operations.
//!
//! Armada signals process *groups*, never bare pids. An agent that has shelled
//! out to `npm run dev` has a grandchild in its group; killing only the direct
//! child would leave that build server running forever.
//!
//! This is safe because `portable-pty` calls `setsid()` in the child's
//! `pre_exec` (see its `unix.rs`), making the child a session leader whose
//! process group id equals its pid. [`verify_group_leader`] checks that at
//! runtime rather than trusting it.

use std::io;

use armada_core::ExitReason;
use rustix::process::{Pid, Signal, WaitOptions, waitpid};

/// Wrap a raw pid, rejecting values that cannot be a process id.
///
/// The `raw <= 0` check is not redundant: `Pid::from_raw` *panics* on negative
/// input rather than returning `None`, and 0 would mean "my own process group"
/// to `kill` — which is the last thing we want a stray value to select.
fn pid_of(raw: i32) -> io::Result<Pid> {
    if raw <= 0 {
        return Err(io::Error::other(format!("invalid pid {raw}")));
    }
    Pid::from_raw(raw).ok_or_else(|| io::Error::other(format!("invalid pid {raw}")))
}

/// Confirm the child really is its own process-group leader.
///
/// Returns the observed pgid. A mismatch is not fatal — we still have a valid
/// pid to signal — but it means `killpg` will not reach grandchildren, so the
/// caller should say so loudly.
pub(crate) fn verify_group_leader(pid: i32) -> io::Result<i32> {
    let pgid = rustix::process::getpgid(Some(pid_of(pid)?))?;
    Ok(pgid.as_raw_nonzero().get())
}

/// Send a signal to the vessel's entire process group.
pub(crate) fn signal_group(pid: i32, sig: Signal) -> io::Result<()> {
    rustix::process::kill_process_group(pid_of(pid)?, sig)?;
    Ok(())
}

/// Is this process still *running*?
///
/// Signal 0 performs the permission and existence checks without delivering
/// anything, which is the standard liveness probe — but on its own it is not
/// enough. A zombie (exited, not yet reaped by its parent) still answers signal
/// 0, so a naive probe reports a process that has already died as alive. In the
/// daemon that would surface as "agent still running" for a finished agent,
/// which is precisely the kind of confidently-wrong state Armada must not show.
///
/// On Linux we therefore also check the process state. On macOS there is no
/// `/proc`; in practice orphans are reparented to `launchd`, which reaps them
/// promptly, so the window is negligible.
///
/// Public because the orphaned-process-group test needs to probe a *grandchild*
/// pid that no `Vessel` handle owns.
pub fn is_alive(pid: i32) -> bool {
    let Ok(p) = pid_of(pid) else {
        return false;
    };
    if rustix::process::test_kill_process(p).is_err() {
        return false;
    }
    !is_zombie(pid)
}

/// Has this process exited but not yet been reaped?
#[cfg(target_os = "linux")]
fn is_zombie(pid: i32) -> bool {
    // /proc/<pid>/stat is "pid (comm) state ...". `comm` may itself contain
    // spaces and parentheses, so the state field is found relative to the LAST
    // ')' rather than by splitting on whitespace from the left.
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(after_comm) = stat.rfind(')').map(|i| &stat[i + 1..]) else {
        return false;
    };
    after_comm.split_whitespace().next() == Some("Z")
}

#[cfg(not(target_os = "linux"))]
fn is_zombie(_pid: i32) -> bool {
    false
}

/// Block until the child is reaped, returning the authoritative exit status.
///
/// We deliberately do not use `portable_pty::Child::wait`: its `ExitStatus`
/// exposes signals only as a `strsignal` *name* string, which is
/// locale-dependent and cannot be turned back into a signal number. `waitpid`
/// gives us `Signal(15)` instead of `Some("Terminated: 15")`.
pub(crate) fn wait_for_exit(pid: i32) -> io::Result<ExitReason> {
    let pid = pid_of(pid)?;
    loop {
        match waitpid(Some(pid), WaitOptions::empty())? {
            Some((_, status)) => {
                if let Some(code) = status.exit_status() {
                    return Ok(ExitReason::Code(code));
                }
                if let Some(sig) = status.terminating_signal() {
                    return Ok(ExitReason::Signal(sig));
                }
                // Stopped or continued: the child is not gone, keep waiting.
                continue;
            }
            // Already reaped by someone else; we cannot recover the status.
            None => return Ok(ExitReason::Eof),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_own_process_is_alive() {
        assert!(is_alive(std::process::id() as i32));
    }

    #[test]
    fn invalid_pids_are_not_alive() {
        assert!(!is_alive(0));
        assert!(!is_alive(-1));
    }

    #[test]
    fn we_can_read_our_own_process_group() {
        let pgid = verify_group_leader(std::process::id() as i32).expect("getpgid");
        assert!(pgid > 0);
    }
}
