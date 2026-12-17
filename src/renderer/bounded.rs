//! Short-lived helper processes with a time budget and an output cap.
//!
//! Each child runs in its own process group, so wrapper scripts and their
//! children are killed together when the budget runs out.
use std::{
    io::{self, Read},
    os::{
        fd::OwnedFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub(crate) enum RunError {
    /// The program could not be started, for example because it is missing.
    Spawn(io::Error),
    TimedOut,
    TooLarge,
    Io(io::Error),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(error) => write!(f, "cannot start: {error}"),
            Self::TimedOut => f.write_str("no answer in time"),
            Self::TooLarge => f.write_str("output exceeded the size limit"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for RunError {}

pub(crate) struct Finished {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
}

struct Group {
    child: Child,
    reader: UnixStream,
}

impl Group {
    fn spawn(mut command: Command) -> Result<Self, RunError> {
        let (reader, writer) = UnixStream::pair().map_err(RunError::Io)?;
        command
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(OwnedFd::from(writer))
            .process_group(0);
        let child = command.spawn().map_err(RunError::Spawn)?;
        // Drop the parent's copy of the write end so EOF can arrive.
        drop(command);
        Ok(Self { child, reader })
    }

    /// Reads until EOF or the deadline; `stop` may bring the deadline
    /// forward after each read. Returns whether EOF arrived.
    fn read_until(
        &mut self,
        deadline: Instant,
        cap: usize,
        out: &mut Vec<u8>,
        mut stop: impl FnMut(&[u8]) -> Option<Instant>,
    ) -> Result<bool, RunError> {
        let mut chunk = [0; 4096];
        let mut deadline = deadline;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(false);
            }
            self.reader
                .set_read_timeout(Some(remaining))
                .map_err(RunError::Io)?;
            match self.reader.read(&mut chunk) {
                Ok(0) => return Ok(true),
                Ok(size) => {
                    if out.len() + size > cap {
                        return Err(RunError::TooLarge);
                    }
                    out.extend_from_slice(&chunk[..size]);
                    if let Some(next) = stop(out) {
                        deadline = deadline.min(next);
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(false);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(RunError::Io(error)),
            }
        }
    }

    fn kill(&mut self) {
        // SAFETY: the group belongs only to this invocation.
        unsafe {
            libc::kill(-(self.child.id() as libc::pid_t), libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

/// Runs `command` to completion within `budget`, capturing at most `cap`
/// bytes of standard output.
pub(crate) fn run(command: Command, budget: Duration, cap: usize) -> Result<Finished, RunError> {
    let deadline = Instant::now() + budget;
    let mut group = Group::spawn(command)?;
    let mut stdout = Vec::new();
    let result = (|| {
        if !group.read_until(deadline, cap, &mut stdout, |_| None)? {
            return Err(RunError::TimedOut);
        }
        while Instant::now() < deadline {
            if let Some(status) = group.child.try_wait().map_err(RunError::Io)? {
                return Ok(status);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err(RunError::TimedOut)
    })();
    match result {
        Ok(status) => Ok(Finished { status, stdout }),
        Err(error) => {
            group.kill();
            Err(error)
        }
    }
}

/// Reads a continuous stream from `command`: waits up to `first` for output,
/// then collects for `window` after the first bytes, and stops the process.
/// Returns an empty buffer when nothing arrived in time.
pub(crate) fn sample(
    command: Command,
    first: Duration,
    window: Duration,
    cap: usize,
) -> Result<Vec<u8>, RunError> {
    let mut group = Group::spawn(command)?;
    let mut out = Vec::new();
    let mut started = false;
    let result = group.read_until(Instant::now() + first + window, cap, &mut out, |_| {
        (!std::mem::replace(&mut started, true)).then(|| Instant::now() + window)
    });
    group.kill();
    match result {
        Ok(_) => Ok(out),
        // A full buffer is still a valid sample.
        Err(RunError::TooLarge) => Ok(out),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    fn gone(pid: &str) -> bool {
        // An orphan killed by the group signal may linger briefly as a zombie.
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end {
            match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                Err(_) => return true,
                Ok(stat)
                    if stat
                        .rsplit_once(") ")
                        .is_some_and(|(_, rest)| rest.starts_with('Z')) =>
                {
                    return true;
                }
                Ok(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        false
    }

    #[test]
    fn run_returns_output_and_status() {
        let finished = run(sh("printf hello; exit 3"), Duration::from_secs(5), 64).unwrap();
        assert_eq!(finished.stdout, b"hello");
        assert_eq!(finished.status.code(), Some(3));
    }

    #[test]
    fn run_kills_the_whole_group_when_the_budget_runs_out() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("grandchild");
        // The grandchild ignores SIGTERM and holds stdout open.
        let script = format!(
            "trap '' TERM; (trap '' TERM; exec sleep 30) & echo $! > '{}'; exec sleep 30",
            marker.display()
        );
        let start = Instant::now();
        let error = run(sh(&script), Duration::from_millis(300), 64)
            .err()
            .unwrap();
        assert!(matches!(error, RunError::TimedOut), "{error}");
        assert!(start.elapsed() < Duration::from_secs(2));
        let pid = std::fs::read_to_string(&marker).unwrap();
        assert!(gone(pid.trim()), "grandchild {pid} survived");
    }

    #[test]
    fn run_rejects_oversized_output_and_missing_programs() {
        let error = run(sh("head -c 70000 /dev/zero"), Duration::from_secs(5), 65536)
            .err()
            .unwrap();
        assert!(matches!(error, RunError::TooLarge), "{error}");
        let missing = Command::new("/nonexistent/wpe-gallery-test-tool");
        let error = run(missing, Duration::from_secs(5), 64).err().unwrap();
        assert!(
            matches!(&error, RunError::Spawn(e) if e.kind() == io::ErrorKind::NotFound),
            "{error}"
        );
    }

    #[test]
    fn sample_collects_a_window_after_the_first_bytes() {
        let start = Instant::now();
        let bytes = sample(
            sh("sleep 0.2; while :; do echo x; sleep 0.01; done"),
            Duration::from_secs(2),
            Duration::from_millis(100),
            1 << 20,
        )
        .unwrap();
        assert!(!bytes.is_empty());
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(250) && elapsed < Duration::from_secs(1),
            "{elapsed:?}"
        );
        // A full buffer is a sample, not an error.
        let capped = sample(
            sh("exec yes"),
            Duration::from_secs(2),
            Duration::from_secs(1),
            4096,
        )
        .unwrap();
        assert!(capped.len() <= 4096);
    }

    #[test]
    fn sample_is_empty_when_nothing_arrives() {
        let start = Instant::now();
        let bytes = sample(
            sh("exec sleep 30"),
            Duration::from_millis(200),
            Duration::from_millis(100),
            64,
        )
        .unwrap();
        assert!(bytes.is_empty());
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
