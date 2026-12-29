//! Bounded child-process waiting and stdout collection helpers shared across CLI brokers.

use std::{
    io::{self, Read},
    process::{Child, ExitStatus},
    thread,
    time::{Duration, Instant},
};

const INITIAL_POLL: Duration = Duration::from_millis(1);
const MAX_POLL: Duration = Duration::from_millis(20);

/// Overwrite sensitive bytes in memory using volatile writes and a compiler fence.
pub fn zeroize_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: `byte` is a valid, aligned, exclusively borrowed mutable reference.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Overwrite and clear a sensitive `String` in place.
pub fn zeroize_string(secret: &mut String) {
    let mut owned = std::mem::take(secret).into_bytes();
    zeroize_bytes(&mut owned);
}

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

    fn spawn_echo(text: &str) -> Child {
        #[cfg(unix)]
        let mut cmd = {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", &format!("printf '{text}'")]);
            c
        };
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.args(["/C", &format!("set /p ={text}<nul&exit /B 0")]);
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn spawn_exit(code: i32) -> Child {
        #[cfg(unix)]
        let mut cmd = {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", &format!("exit {code}")]);
            c
        };
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.args(["/C", &format!("exit /B {code}")]);
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn spawn_slow() -> Child {
        #[cfg(unix)]
        let mut cmd = {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", "exec sleep 30"]);
            c
        };
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("powershell.exe");
            c.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"]);
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[test]
    fn reads_bounded_stdout_for_clean_and_nonzero_exit() {
        let limit = Instant::now() + Duration::from_secs(5);
        let (status, out) = read_child_stdout_bounded(&mut spawn_echo("hello"), limit, 64).unwrap();
        assert!(status.success());
        assert_eq!(out, b"hello");

        let (status, out) = read_child_stdout_bounded(&mut spawn_exit(7), limit, 64).unwrap();
        assert_eq!(status.code(), Some(7));
        assert!(out.is_empty());
    }

    #[test]
    fn timeout_kills_child_joins_reader_and_rejects_oversized_stdout() {
        let mut slow = spawn_slow();
        let err =
            read_child_stdout_bounded(&mut slow, Instant::now() + Duration::from_millis(80), 64)
                .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(slow.try_wait().unwrap().is_some());

        let err = read_child_stdout_bounded(
            &mut spawn_echo("0123456789abcdef"),
            Instant::now() + Duration::from_secs(5),
            8,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
