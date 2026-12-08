//! The process steps of a self-update: one start of the verified copy, then the exec.

use std::{
    io::{self, Read},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// The verified copy must finish `--version` within this time.
const START_LIMIT: Duration = Duration::from_secs(10);
/// clap prints the package name and version.
const VERSION_PREFIX: &[u8] = b"checklist-cli ";

/// Run a verified copy once with `--version` and an empty environment. Require a
/// clean exit within the time limit and the CLI's own version line.
pub(super) fn start_check(path: &Path) -> io::Result<()> {
    let mut child = Command::new(path)
        .arg("--version")
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + START_LIMIT;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            // The child is this process's own; stop it and collect its status.
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("no exit within the time limit"));
        }
        thread::sleep(Duration::from_millis(20));
    };
    let mut output = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout.read_to_end(&mut output)?;
    }
    if status.success() && output.starts_with(VERSION_PREFIX) {
        Ok(())
    } else {
        Err(io::Error::other(format!("{status}, no version line")))
    }
}

/// Replace this process image with the installed CLI and the same arguments.
pub(super) fn exec_in_place(path: &Path) -> io::Error {
    Command::new(path).args(std::env::args_os().skip(1)).exec()
}
