use std::{io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
};

const COMMAND_LIMIT: Duration = Duration::from_secs(20);
const OUTPUT_LIMIT: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RunError {
    NotStarted,
    Failed,
    TimedOut,
}

pub(super) trait Runner {
    async fn run(
        &self,
        container: &str,
        args: &[&str],
        input: Option<&str>,
    ) -> Result<Vec<u8>, RunError>;
}

pub(crate) struct Docker;

impl Runner for Docker {
    async fn run(
        &self,
        container: &str,
        args: &[&str],
        input: Option<&str>,
    ) -> Result<Vec<u8>, RunError> {
        let mut command = Command::new("/usr/bin/docker");
        command.args([
            "--host",
            "unix:///var/run/docker.sock",
            "exec",
            "--user",
            "1000",
        ]);
        if input.is_some() {
            command.arg("--interactive");
        }
        command
            .args([
                container,
                "/usr/bin/timeout",
                "--kill-after=1s",
                "17s",
                "/usr/local/bin/t3",
            ])
            .args(args);
        bounded(&mut command, input, COMMAND_LIMIT).await
    }
}

async fn bounded(
    command: &mut Command,
    input: Option<&str>,
    limit: Duration,
) -> Result<Vec<u8>, RunError> {
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| RunError::NotStarted)?;
    run_child(&mut child, input, limit).await
}

async fn run_child(
    child: &mut Child,
    input: Option<&str>,
    limit: Duration,
) -> Result<Vec<u8>, RunError> {
    match tokio::time::timeout(limit, communicate(child, input)).await {
        Ok(result) => result,
        Err(_) => {
            let _ = child.start_kill();
            Err(RunError::TimedOut)
        }
    }
}

async fn communicate(child: &mut Child, input: Option<&str>) -> Result<Vec<u8>, RunError> {
    let mut stdout = child
        .stdout
        .take()
        .ok_or(RunError::Failed)?
        .take(OUTPUT_LIMIT + 1);
    let mut bytes = Vec::new();
    let write = write_pointer(child.stdin.take(), input);
    let (status, _, _) = tokio::try_join!(child.wait(), stdout.read_to_end(&mut bytes), write)
        .map_err(|_| RunError::Failed)?;
    match status.code() {
        Some(0) if bytes.len() as u64 <= OUTPUT_LIMIT => Ok(bytes),
        Some(124 | 137) => Err(RunError::TimedOut),
        _ => Err(RunError::Failed),
    }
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
