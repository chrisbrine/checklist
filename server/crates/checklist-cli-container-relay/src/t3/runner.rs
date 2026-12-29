use std::{io, process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

const COMMAND_LIMIT: Duration = Duration::from_secs(20);
const OUTPUT_LIMIT: u64 = 64 * 1024;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RunError {
    NotStarted,
    Failed,
    TimedOut,
}
pub(super) trait Runner {
    async fn run(&self, c: &str, args: &[&str], input: Option<&str>) -> Result<Vec<u8>, RunError>;
}
pub(crate) struct Docker(u32);
impl Docker {
    pub(crate) fn new(uid: u32) -> Self {
        Self(uid)
    }
    fn exec_command(&self, container: &str, args: &[&str], interactive: bool) -> Command {
        let uid = self.0.to_string();
        let mut cmd = Command::new("/usr/bin/docker");
        cmd.args([
            "--host",
            "unix:///var/run/docker.sock",
            "exec",
            "--user",
            &uid,
        ]);
        if interactive {
            cmd.arg("--interactive");
        }
        let t3 = [
            container,
            "/usr/bin/timeout",
            "--kill-after=1s",
            "17s",
            "/usr/local/bin/t3",
        ];
        cmd.args(t3).args(args);
        cmd
    }
}
impl Runner for Docker {
    async fn run(&self, c: &str, args: &[&str], input: Option<&str>) -> Result<Vec<u8>, RunError> {
        let mut cmd = self.exec_command(c, args, input.is_some());
        bounded(&mut cmd, input, COMMAND_LIMIT).await
    }
}
async fn bounded(
    cmd: &mut Command,
    input: Option<&str>,
    lim: Duration,
) -> Result<Vec<u8>, RunError> {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    cmd.stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| RunError::NotStarted)?;
    run_child(&mut child, input, lim).await
}
async fn run_child(
    child: &mut Child,
    input: Option<&str>,
    lim: Duration,
) -> Result<Vec<u8>, RunError> {
    let res = tokio::time::timeout(lim, communicate(child, input))
        .await
        .unwrap_or(Err(RunError::TimedOut));
    if res.is_err() {
        let _ = child.start_kill();
    }
    res
}
async fn communicate(child: &mut Child, input: Option<&str>) -> Result<Vec<u8>, RunError> {
    let stdout = child.stdout.take().ok_or(RunError::Failed)?;
    let write = write_pointer(child.stdin.take(), input);
    let joined = tokio::try_join!(child.wait(), read_bounded(stdout), write);
    let (status, bytes, _) = joined.map_err(|_| RunError::Failed)?;
    match status.code() {
        Some(0) => Ok(bytes),
        Some(124 | 137) => Err(RunError::TimedOut),
        _ => Err(RunError::Failed),
    }
}
async fn read_bounded(stdout: tokio::process::ChildStdout) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    stdout
        .take(OUTPUT_LIMIT + 1)
        .read_to_end(&mut bytes)
        .await?;
    let err = || io::Error::new(io::ErrorKind::InvalidData, "t3 output exceeded limit");
    (bytes.len() as u64 <= OUTPUT_LIMIT)
        .then_some(bytes)
        .ok_or_else(err)
}
async fn write_pointer(
    stdin: Option<tokio::process::ChildStdin>,
    input: Option<&str>,
) -> io::Result<()> {
    if let (Some(mut stdin), Some(input)) = (stdin, input) {
        stdin.write_all(input.as_bytes()).await?;
    }
    Ok(())
}
#[cfg(test)]
mod tests;
