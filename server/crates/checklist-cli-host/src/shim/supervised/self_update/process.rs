//! The process steps of a self-update: one start of the verified copy, then the exec.

use checklist_client::transport::process::read_child_stdout_bounded;
use std::{
    io,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// The verified copy must finish `--version` within this time.
const START_LIMIT: Duration = Duration::from_secs(10);
/// Bounded stdout capture for the `--version` line.
const VERSION_OUTPUT_LIMIT: usize = 4096;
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
    let (status, output) = read_child_stdout_bounded(
        &mut child,
        Instant::now() + START_LIMIT,
        VERSION_OUTPUT_LIMIT,
    )
    .map_err(|err| {
        if err.kind() == io::ErrorKind::TimedOut {
            io::Error::other("no exit within the time limit")
        } else {
            err
        }
    })?;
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
