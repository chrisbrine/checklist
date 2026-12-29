//! Bounded child-process waiting and stdout collection helpers shared across CLI brokers.

use std::{
    io::{self, Read},
    process::{Child, ExitStatus},
    thread,
    time::{Duration, Instant},
};

const INITIAL_POLL: Duration = Duration::from_millis(1);
const MAX_POLL: Duration = Duration::from_millis(20);

/// Kill and reap a child process, ignoring errors if it has already exited.
pub fn reap_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Wait for `child` to exit before `deadline`, killing and reaping it on timeout or error.
pub fn wait_child_bounded(child: &mut Child, deadline: Instant) -> io::Result<ExitStatus> {
    let mut backoff = INITIAL_POLL;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                reap_child(child);
                return Err(err);
            }
            Ok(None) => {}
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            reap_child(child);
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "child process exceeded its time limit",
            ));
        }
        thread::sleep(backoff.min(remaining));
        backoff = (backoff * 2).min(MAX_POLL);
    }
}

/// Drain a child's piped stdout up to `limit` bytes while waiting up to `deadline`.
/// Always joins the reader thread before returning, including on timeout or failure.
pub fn read_child_stdout_bounded(
    child: &mut Child,
    deadline: Instant,
    limit: usize,
) -> io::Result<(ExitStatus, Vec<u8>)> {
    let Some(stdout) = child.stdout.take() else {
        reap_child(child);
        return Err(io::Error::other("child stdout was not piped"));
    };
    let reader = thread::spawn(move || -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        stdout.take(limit as u64 + 1).read_to_end(&mut out)?;
        (out.len() <= limit).then_some(out).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "child output exceeded the size limit",
            )
        })
    });
    let wait_result = wait_child_bounded(child, deadline);
    let read_result = reader.join();
    let status = wait_result?;
    let bytes = read_result.map_err(|_| io::Error::other("child stdout reader panicked"))??;
    Ok((status, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[cfg(unix)]
    fn spawn_sh(script: &str) -> Child {
        Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn reads_bounded_stdout_for_clean_and_nonzero_exit() {
        let limit = Instant::now() + Duration::from_secs(5);
        let (status, out) =
            read_child_stdout_bounded(&mut spawn_sh("printf 'hello'"), limit, 64).unwrap();
        assert!(status.success());
        assert_eq!(out, b"hello");

        let (status, out) = read_child_stdout_bounded(&mut spawn_sh("exit 7"), limit, 64).unwrap();
        assert_eq!(status.code(), Some(7));
        assert!(out.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn timeout_kills_child_joins_reader_and_rejects_oversized_stdout() {
        let mut slow = spawn_sh("exec sleep 30");
        let err =
            read_child_stdout_bounded(&mut slow, Instant::now() + Duration::from_millis(40), 64)
                .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(slow.try_wait().unwrap().is_some());

        let err = read_child_stdout_bounded(
            &mut spawn_sh("printf '0123456789abcdef'"),
            Instant::now() + Duration::from_secs(5),
            8,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
