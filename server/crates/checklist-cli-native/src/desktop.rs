use crate::{
    codex_handoff::{Expected, Protected, Source},
    desktop_providers::{Dispatch, DispatchError, Provider, Target, claude, codex},
};
use checklist_cli_native_codex::desktop_providers::CodexHost;
use checklist_client::commands::{
    BrokerBinding, Machine,
    mcp::channel::{read_frame_into, write_frame},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, os::fd::RawFd, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    net::{UnixListener, UnixStream},
    time::timeout,
};
use uuid::Uuid;

#[cfg(all(target_os = "linux", debug_assertions))]
mod fixture;
#[cfg(test)]
mod listener_tests;

const CONTROL_BYTES: usize = 16 * 1024;
const WRITE_BUDGET: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registration {
    binding: BrokerBinding,
    project_id: String,
    session_id: String,
    recipient_generation: i64,
    host: NativeHost,
}

#[derive(Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case", deny_unknown_fields)]
enum NativeHost {
    #[cfg(target_os = "macos")]
    Codex {
        pid: u32,
        start_micros: u64,
        handoff: Option<Source>,
    },
    #[cfg(target_os = "macos")]
    Claude {
        pid: u32,
        start_micros: u64,
        workspace: std::path::PathBuf,
        listener_fd: RawFd,
        reported_uuid: Option<Uuid>,
    },
    #[cfg(all(target_os = "linux", debug_assertions))]
    FixtureCodex { handoff: Option<Source> },
    #[cfg(all(target_os = "linux", debug_assertions))]
    FixtureClaude { listener_fd: RawFd },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Dispatch,
    Lifecycle,
    Handoff { expected: Expected },
    Refresh,
}

impl Registration {
    fn target(&self, provider: Provider) -> io::Result<Target> {
        let binding = &self.binding;
        let expected = match provider {
            Provider::Codex => ("codex", "codex_desktop"),
            Provider::Claude => ("claude", "claude_desktop"),
        };
        let conversation = Uuid::parse_str(&binding.conversation)
            .ok()
            .filter(|id| !id.is_nil() && id.to_string() == binding.conversation);
        if let Some(conversation) = conversation
            && binding.validate().is_ok()
            && (binding.provider.as_str(), binding.binding_scope.as_str()) == expected
            && binding.subagent.is_none()
            && binding.parent_session.is_none()
            && !self.project_id.is_empty()
            && !self.session_id.is_empty()
            && self.recipient_generation > 0
        {
            return Ok(Target {
                project_id: self.project_id.clone(),
                session_id: self.session_id.clone(),
                recipient_generation: self.recipient_generation,
                installation: binding.native_installation.clone(),
                conversation,
                provider,
            });
        }
        Err(io::Error::other("invalid desktop root enrollment"))
    }
}

pub(crate) async fn run(
    machine: &mut Machine,
    registration: Registration,
    input: &mut (impl AsyncBufRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
) -> io::Result<()> {
    match &registration.host {
        #[cfg(target_os = "macos")]
        NativeHost::Codex {
            pid,
            start_micros,
            handoff,
        } => {
            run_codex(
                machine,
                &registration,
                (*pid, *start_micros),
                *handoff,
                input,
                output,
            )
            .await
        }
        #[cfg(target_os = "macos")]
        NativeHost::Claude {
            pid,
            start_micros,
            workspace,
            listener_fd,
            reported_uuid,
        } => {
            let target = registration.target(Provider::Claude)?;
            let (listener, host) = claude_start(*listener_fd, output, |listener| {
                claude::macos::RegisteredHost::bind(
                    target.clone(),
                    *pid,
                    *start_micros,
                    *reported_uuid,
                    workspace,
                    listener,
                )
                .ok_or_else(|| io::Error::other("Claude native registration could not be verified"))
            })
            .await?;
            claude_loop(machine, &target, host, listener, input, output).await
        }
        #[cfg(all(target_os = "linux", debug_assertions))]
        NativeHost::FixtureCodex { handoff } => {
            run_fixture_codex(machine, &registration, *handoff, input, output).await
        }
        #[cfg(all(target_os = "linux", debug_assertions))]
        NativeHost::FixtureClaude { listener_fd } => {
            let target = registration.target(Provider::Claude)?;
            fixture::check(machine, &target)?;
            let (listener, host) =
                claude_start(*listener_fd, output, |_| fixture::Claude::bind(&target)).await?;
            claude_loop(machine, &target, host, listener, input, output).await
        }
    }
}

#[cfg(target_os = "macos")]
async fn run_codex(
    machine: &mut Machine,
    registration: &Registration,
    process: (u32, u64),
    handoff: Option<Source>,
    input: &mut (impl AsyncBufRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
) -> io::Result<()> {
    let (pid, start_micros) = process;
    let target = registration.target(Provider::Codex)?;
    let host = codex::macos::RegisteredHost::bind(target.clone(), pid, start_micros)
        .ok_or_else(|| io::Error::other("Codex native registration could not be verified"))?;
    let protected = match handoff {
        Some(source) if source.matches_launch(pid, start_micros) => {
            source
                .qualify(machine.origin(), &registration.binding)
                .await
        }
        _ => None,
    };
    codex_loop(machine, &target, host, protected, input, output).await
}

#[cfg(all(target_os = "linux", debug_assertions))]
async fn run_fixture_codex(
    machine: &mut Machine,
    registration: &Registration,
    handoff: Option<Source>,
    input: &mut (impl AsyncBufRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
) -> io::Result<()> {
    let target = registration.target(Provider::Codex)?;
    fixture::check(machine, &target)?;
    let protected = match handoff {
        Some(source) if source.fixture(machine.origin(), &registration.binding) => {
            source
                .qualify(machine.origin(), &registration.binding)
                .await
        }
        _ => None,
    };
    codex_loop(machine, &target, fixture::Codex, protected, input, output).await
}

trait Lifecycle {
    async fn closure(&self, machine: &Machine, target: &Target) -> Result<Value, DispatchError>;
}

#[cfg(target_os = "macos")]
impl Lifecycle for codex::macos::RegisteredHost {
    async fn closure(&self, machine: &Machine, _target: &Target) -> Result<Value, DispatchError> {
        self.record_closure(machine).await
    }
}

#[cfg(target_os = "macos")]
impl Lifecycle for claude::macos::RegisteredHost {
    async fn closure(&self, machine: &Machine, _target: &Target) -> Result<Value, DispatchError> {
        self.record_closure(machine).await
    }
}

trait ClaudeRegistration: claude::ClaudeHost + Lifecycle {
    async fn callback(
        &self,
        machine: &Machine,
        receipts: &claude::Receipts,
        stream: UnixStream,
    ) -> Result<bool, DispatchError>;
}

#[cfg(target_os = "macos")]
impl ClaudeRegistration for claude::macos::RegisteredHost {
    async fn callback(
        &self,
        machine: &Machine,
        receipts: &claude::Receipts,
        stream: UnixStream,
    ) -> Result<bool, DispatchError> {
        claude::macos::receive(machine, self, receipts, stream).await
    }
}

async fn codex_loop(
    machine: &mut Machine,
    target: &Target,
    mut host: impl CodexHost + Lifecycle,
    mut protected: Option<Protected>,
    input: &mut (impl AsyncBufRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
) -> io::Result<()> {
    reply(
        output,
        json!({"ready":true,"handoff_qualified":protected.is_some()}),
    )
    .await?;
    let mut frame = Vec::new();
    while let Some(command) = command(input, &mut frame).await? {
        let result = match command {
            Command::Dispatch => codex::dispatch(machine, target, &mut host)
                .await
                .map(dispatch),
            Command::Lifecycle => host.closure(machine, target).await,
            Command::Handoff { expected } => match &mut protected {
                Some(protected) => protected
                    .report(machine, target, expected)
                    .await
                    .map(|receipt| receipt.unwrap_or_else(no_handoff))
                    .map_err(Into::into),
                None => Ok(no_handoff()),
            },
            Command::Refresh => refresh(machine).await,
        };
        reply(output, reply_result(result)).await?;
    }
    Ok(())
}

async fn claude_start<H>(
    fd: RawFd,
    output: &mut (impl AsyncWrite + Unpin),
    bind: impl FnOnce(&UnixListener) -> io::Result<H>,
) -> io::Result<(CallbackListener, H)> {
    let listener = inherited_listener(fd)?;
    let host = bind(&listener.socket)?;
    reply(output, json!({"ready":true})).await?;
    Ok((listener, host))
}

async fn claude_loop(
    machine: &mut Machine,
    target: &Target,
    host: impl ClaudeRegistration,
    mut listener: CallbackListener,
    input: &mut (impl AsyncBufRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
) -> io::Result<()> {
    let receipts = claude::Receipts::default();
    let mut frame = Vec::new();
    loop {
        let Some(command) = ({
            tokio::select! {
                _connection = listener.accept() => {
                    let stream = _connection?;
                    if let Err(error) = host.callback(machine, &receipts, stream).await {
                        eprintln!("Checklist Claude callback: {}", dispatch_error(error));
                    }
                    continue;
                }
                _command = command(input, &mut frame) => _command?,
            }
        }) else {
            return Ok(());
        };
        let result = match command {
            Command::Dispatch => claude::dispatch(machine, target, &host, &receipts)
                .await
                .map(dispatch),
            Command::Lifecycle => host.closure(machine, target).await,
            Command::Handoff { .. } => Ok(no_handoff()),
            Command::Refresh => refresh(machine).await,
        };
        reply(output, reply_result(result)).await?;
    }
}

async fn command(
    input: &mut (impl AsyncBufRead + Unpin),
    frame: &mut Vec<u8>,
) -> io::Result<Option<Command>> {
    read_frame_into(input, CONTROL_BYTES, frame)
        .await?
        .map(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|_| io::Error::other("invalid desktop broker command"))
        })
        .transpose()
}

async fn reply(output: &mut (impl AsyncWrite + Unpin), value: Value) -> io::Result<()> {
    timeout(WRITE_BUDGET, write_frame(output, &value)).await?
}

fn no_handoff() -> Value {
    json!({"published":false})
}

async fn refresh(machine: &mut Machine) -> Result<Value, DispatchError> {
    machine.refresh().await?;
    Ok(machine.machine_enrollment()?)
}

fn dispatch(result: Dispatch) -> Value {
    let outcome = match result {
        Dispatch::NoJob => "no_job",
        Dispatch::Pickup => "pickup",
        Dispatch::Accepted => "accepted",
        Dispatch::TransportWritten => "transport_written",
        Dispatch::Uncertain => "uncertain",
    };
    json!({"dispatch":outcome})
}

fn reply_result(result: Result<Value, DispatchError>) -> Value {
    result.unwrap_or_else(|error| json!({"error":dispatch_error(error).to_string()}))
}

fn dispatch_error(error: DispatchError) -> io::Error {
    match error {
        DispatchError::Client(error) => io::Error::other(error),
        DispatchError::InvalidReceipt => io::Error::other("invalid desktop service receipt"),
    }
}

struct CallbackListener {
    socket: UnixListener,
    pending: Option<UnixStream>,
}

impl CallbackListener {
    async fn accept(&mut self) -> io::Result<UnixStream> {
        match self.pending.take() {
            Some(stream) => Ok(stream),
            None => self.socket.accept().await.map(|(stream, _)| stream),
        }
    }
}

fn inherited_listener(fd: RawFd) -> io::Result<CallbackListener> {
    use std::os::fd::{FromRawFd, OwnedFd};

    if fd < 3 {
        return Err(io::Error::other(
            "expected a dedicated callback listener descriptor",
        ));
    }
    let mut kind: libc::c_int = 0;
    let mut size = std::mem::size_of_val(&kind) as libc::socklen_t;
    // SAFETY: getsockopt validates the descriptor and writes to live outputs.
    if unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&raw mut kind).cast(),
            &mut size,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: getsockopt verified the descriptor is open. The supervisor
    // transfers ownership of this dedicated socket.
    let supplied = unsafe { OwnedFd::from_raw_fd(fd) };
    if kind != libc::SOCK_STREAM {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a Unix stream callback socket",
        ));
    }
    let listener = std::os::unix::net::UnixListener::from(supplied.try_clone()?);
    // local_addr uses getsockname and validates that the address is AF_UNIX.
    listener.local_addr()?;
    listener.set_nonblocking(true)?;
    // Darwin does not expose SO_ACCEPTCONN through getsockopt. A nonblocking
    // accept verifies the listening state and may take the first callback.
    let pending = match listener.accept() {
        Ok((stream, _)) => {
            stream.set_nonblocking(true)?;
            Some(UnixStream::from_std(stream)?)
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => None,
        Err(error) => return Err(error),
    };
    Ok(CallbackListener {
        socket: UnixListener::from_std(listener)?,
        pending,
    })
}
