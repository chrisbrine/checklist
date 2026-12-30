use std::{
    io,
    os::{fd::OwnedFd, unix::net::UnixStream as StdStream, unix::process::CommandExt},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    time::{sleep, timeout},
};

const OUTPUT_LIMIT: u64 = 64 * 1024;
const DEADLINE: Duration = Duration::from_secs(15);

pub(super) enum Failure {
    NotSpawned,
    PermitExpired,
    Incomplete,
}

pub(super) async fn run(
    mut command: Command,
    prompt: Option<&str>,
    launch_deadline: Option<Instant>,
    still_fenced: impl Fn() -> bool,
) -> Result<Vec<u8>, Failure> {
    let (output, output_fd) = socket_pair().map_err(|_| Failure::NotSpawned)?;
    command
        .stdout(output_fd)
        .stderr(Stdio::null())
        .process_group(0);
    let mut input = None;
    if prompt.is_some() {
        let (stream, fd) = socket_pair().map_err(|_| Failure::NotSpawned)?;
        command.stdin(fd);
        input = Some(stream);
    } else {
        command.stdin(Stdio::null());
    }
    let permit_live =
        || launch_deadline.is_none_or(|deadline| Instant::now() < deadline) && still_fenced();
    if !permit_live() {
        return Err(Failure::PermitExpired);
    }
    let child = command.spawn().map_err(|_| Failure::NotSpawned)?;
    // Command owns its stdio handles even after a successful spawn.
    drop(command);
    let mut child = Running {
        child,
        reaped: false,
    };
    if !permit_live() {
        return Err(Failure::PermitExpired);
    }
    let transfer = async {
        let ((), bytes) = tokio::try_join!(send_prompt(input.zip(prompt)), read_output(output))?;
        let status = wait_child_exit(&mut child).await?;
        if !status.success() {
            return Err(io::Error::other("T3 command did not complete successfully"));
        }
        Ok(bytes)
    };
    timeout(DEADLINE, transfer)
        .await
        .map_err(|_| Failure::Incomplete)?
        .map_err(|_| Failure::Incomplete)
}

async fn send_prompt(input: Option<(UnixStream, &str)>) -> io::Result<()> {
    if let Some((mut input, prompt)) = input {
        input.write_all(prompt.as_bytes()).await?;
        input.shutdown().await?;
    }
    Ok(())
}

async fn read_output(output: UnixStream) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    output
        .take(OUTPUT_LIMIT + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > OUTPUT_LIMIT {
        return Err(io::Error::other("T3 output exceeded its limit"));
    }
    Ok(bytes)
}

fn socket_pair() -> io::Result<(UnixStream, OwnedFd)> {
    let (local, child) = StdStream::pair()?;
    local.set_nonblocking(true)?;
    Ok((UnixStream::from_std(local)?, child.into()))
}

struct Running {
    child: Child,
    reaped: bool,
}

async fn wait_child_exit(child: &mut Running) -> io::Result<std::process::ExitStatus> {
    let status = loop {
        if let Some(status) = child.child.try_wait()? {
            break status;
        }
        sleep(Duration::from_millis(10)).await;
    };
    child.reaped = true;
    Ok(status)
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.reaped {
            // A private process group is created above for this single CLI invocation.
            // Until wait reaps the leader its PID cannot be reused for another group.
            // SAFETY: kill takes numeric arguments, and the child owns this group.
            unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
            let _ = self.child.wait();
        }
    }
}
