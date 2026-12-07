#[path = "mac_exec/process.rs"]
mod process;

use checklist_cli_native_proof::{cli::canonical_id, macos::stdio::OutputPipe};
use checklist_client::commands::mcp::channel::read_frame;
use serde::Deserialize;
use std::{
    fs::File,
    io::{self, Read},
    os::fd::{AsFd, AsRawFd},
    path::{Path, PathBuf},
    process::ExitStatus,
};
use tokio::{
    io::{AsyncWriteExt, BufReader},
    process::{Child, ChildStdout},
};
use uuid::Uuid;

pub use process::Launch;

#[derive(Clone, PartialEq, Eq)]
pub struct Account {
    pub uid: u32,
    pub gid: u32,
    pub workspace: PathBuf,
}

pub struct Running {
    child: Child,
    stdout: BufReader<ChildStdout>,
}

impl Running {
    pub async fn wait(mut self) -> io::Result<ExitStatus> {
        tokio::io::copy(&mut self.stdout, &mut tokio::io::sink()).await?;
        self.child.wait().await
    }
}

/// The trusted caller checks the executable pin and supplies the selected
/// workspace and server from protected provisioning before calling this entry.
pub async fn start(
    account: &Account,
    binary: &Path,
    cli: &str,
    origin: &str,
    prompt: &[u8],
) -> io::Result<(Launch, Running)> {
    let mut child = process::spawn(account, binary, cli, origin)?;
    let mut stdout = BufReader::new(child.stdout.take().ok_or_else(refused)?);
    let mut stdin = child.stdin.take().ok_or_else(refused)?;
    stdin.write_all(prompt).await?;
    stdin.shutdown().await?;
    drop(stdin);
    let pid = child.id().ok_or_else(refused)?;
    let output_fd = stdout.get_ref().as_raw_fd();
    let output = OutputPipe::observe(output_fd, pid).ok_or_else(refused)?;
    let provider = process::observe(pid, binary, account)?;
    let event = read_frame(&mut stdout, 1024).await?.ok_or_else(refused)?;
    if process::observe(pid, binary, account)? != provider
        || OutputPipe::observe(output_fd, pid).as_ref() != Some(&output)
    {
        return Err(refused());
    }
    let launch = Launch {
        thread: thread_started(&event)?,
        provider,
        account: account.clone(),
    };
    Ok((launch, Running { child, stdout }))
}

const MAX_PROMPT_BYTES: u64 = 16 * 1024;

pub fn read_prompt() -> io::Result<Vec<u8>> {
    let input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    if !input.metadata()?.is_file() {
        return Err(io::Error::other(
            "Mac Codex exec needs a prompt file on stdin",
        ));
    }
    let mut prompt = Vec::new();
    input.take(MAX_PROMPT_BYTES + 1).read_to_end(&mut prompt)?;
    if prompt.len() as u64 > MAX_PROMPT_BYTES
        || std::str::from_utf8(&prompt)
            .map_err(|_| refused())?
            .trim()
            .is_empty()
    {
        return Err(refused());
    }
    Ok(prompt)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Started {
    r#type: String,
    thread_id: String,
}

fn thread_started(frame: &[u8]) -> io::Result<Uuid> {
    let event: Started = serde_json::from_slice(frame).map_err(|_| refused())?;
    if event.r#type != "thread.started" {
        return Err(refused());
    }
    canonical_id(&event.thread_id)
}

fn refused() -> io::Error {
    io::Error::other("Mac Codex exec launch or native thread could not be verified")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_codex_exec_requires_the_exact_native_thread_started_event() {
        let expected = Uuid::parse_str("01912345-1234-7000-8000-123456789abc").unwrap();
        let event = |kind, id| {
            serde_json::to_vec(&serde_json::json!({"type": kind, "thread_id": id})).unwrap()
        };
        let id = expected.to_string();
        assert_eq!(
            thread_started(&event("thread.started", &id)).unwrap(),
            expected
        );
        assert!(thread_started(&event("item.completed", &id)).is_err());
        assert!(thread_started(&event("thread.started", &id.to_uppercase())).is_err());
        let repeated =
            format!(r#"{{"type":"thread.started","thread_id":"{id}","thread_id":"{id}"}}"#);
        assert!(thread_started(repeated.as_bytes()).is_err());
    }
}
