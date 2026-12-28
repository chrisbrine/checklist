use super::{
    holder::stage_verified_file,
    installation,
    launch::ObservedCommand,
    linux_broker::{ChannelProof, Launch, Supervisor, VerifiedChannel},
    observation::Capture,
    proof_refused,
};
use checklist_cli_capture::{BoundWorkspace, CaptureSelection, MachineProof, SourceSigner, stage};
use checklist_client::{
    commands::{
        Attestor, BrokerBinding, Installation, Machine, MachineHost, Server,
        mcp::channel::{
            ChannelOptions, SourceCapture, StagedFile, read_frame, read_value,
            serve_with_workspace_and_source,
        },
        validate_origin,
    },
    transport::Trust,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    time::{Instant, timeout},
};
use uuid::Uuid;

const BOOTSTRAP_BYTES: usize = 128 * 1024;
const CHANNEL_PRELUDE: u8 = 1;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Provision {
    origin: String,
    installation: Installation,
    ca_pem: Option<String>,
    attestor_pkcs8: Vec<u8>,
    machine_credentials: Value,
    host: Option<MachineHost>,
    provider_pid: i32,
    workload_uid: u32,
    executable_sha256: String,
    channel_fd: i32,
    capture: Capture,
    allocated_conversations: Vec<Uuid>,
    binding: BrokerBinding,
}

struct VerifiedLaunch {
    proof: Arc<ChannelProof>,
    workspace: BoundWorkspace,
    file_user: (u32, u32),
    provider_pid: i32,
    provider: &'static str,
    command: ObservedCommand,
    profile: Option<PathBuf>,
    executable_sha256: String,
    native_installation: String,
}

impl VerifiedLaunch {
    fn verify(&self) -> io::Result<()> {
        self.proof.verify()?;
        self.workspace.verify()?;
        self.command.verify(self.provider_pid)?;
        installation::verify(
            self.provider_pid,
            self.provider,
            self.profile.as_deref(),
            &self.executable_sha256,
            &self.native_installation,
        )
        .inspect_err(|_| eprintln!("Checklist provider installation could not be verified."))?;
        self.proof.verify_exclusive()
    }

    fn stage_workload_file(
        &self,
        path: &str,
        limit: u64,
        deadline: Instant,
    ) -> io::Result<(std::fs::File, u64, String)> {
        let (uid, gid) = self.file_user;
        self.workspace.stage_file(
            path,
            limit,
            || enter_workload_filesystem(uid, gid),
            || {
                if Instant::now() >= deadline {
                    return Err(io::Error::other("SOURCE_CAPTURE_TIMEOUT"));
                }
                Ok(())
            },
        )
    }
}

struct BrokerSource {
    launch: Arc<VerifiedLaunch>,
    signer: SourceSigner,
    staging: Mutex<()>,
}

impl BrokerSource {
    fn verify_staging(&self) -> io::Result<()> {
        self.launch.verify().map_err(|_| io::Error::other("LAUNCH_CHANGED"))
    }
    fn verify_before(&self, deadline: Instant) -> io::Result<()> {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "SOURCE_CAPTURE_TIMEOUT"));
        }
        self.verify_staging()
    }
}

impl SourceCapture for BrokerSource {
    fn verify_capture(&self) -> io::Result<()> {
        self.verify_staging()
    }

    fn stage(&self, paths: &[String], deadline: Instant) -> io::Result<(StagedFile, Value)> {
        self.stage_scoped(&[], paths, deadline)
    }

    fn stage_scoped(&self, include_paths: &[String], additional_paths: &[String], deadline: Instant) -> io::Result<(StagedFile, Value)> {
        // A timed-out blocking task may still be unwinding a Git scan.
        let _staging = self.staging.try_lock().map_err(|_| io::Error::other("SOURCE_CAPTURE_IN_PROGRESS"))?;
        let sel = CaptureSelection { include_paths, additional_paths };
        let (file, capture) = stage(&self.launch.workspace, sel, || self.verify_before(deadline))?;
        Ok((file.into(), serde_json::to_value(capture).map_err(io::Error::other)?))
    }

    fn stage_file(
        &self,
        path: &str,
        limit: u64,
        deadline: Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        let _staging = self
            .staging
            .try_lock()
            .map_err(|_| io::Error::other("SOURCE_CAPTURE_IN_PROGRESS"))?;
        let staged = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    stage_verified_file(
                        || self.verify_staging(),
                        || self.launch.stage_workload_file(path, limit, deadline),
                    )
                })
                .join()
                .map_err(|_| io::Error::other("FILE_ACCESS_REQUIRED"))?
        })?;
        self.verify_staging()?;
        let (file, size, sha256) = staged;
        Ok((file.into(), size, sha256))
    }

    fn sign(&self, project: &str, command: Uuid, proof: &str, report: Value) -> io::Result<Value> {
        self.signer.registration(project, command, proof, report)
    }
}

pub(super) async fn run() -> io::Result<()> {
    let (supervisor, control) = verified_supervisor_control()?;
    let (reader, _control_writer) = control.into_split();
    let mut control = BufReader::new(reader);
    let mut provision = read_provision(&mut control).await?;
    let socket = checklist_cli_host::inherited_stream(provision.channel_fd)?;
    let file_user = (provision.workload_uid, socket.peer_cred()?.gid());
    let (provider, scope) = provision.capture.provider();
    let observed_profile = provision.capture.profile().map(Path::to_path_buf);
    let command = ObservedCommand::for_capture(&provision.capture);
    let observed = provision.capture.root()?;
    let binding = provision.binding;
    require_root_binding(&binding, provider, scope, observed.conversation)?;
    let setup_path = observed.workspace.to_str().map(str::to_owned);
    let channel = VerifiedChannel::check(
        supervisor,
        socket,
        Launch {
            provider_pid: provision.provider_pid,
            workload_uid: provision.workload_uid,
            executable_sha256: &provision.executable_sha256,
            workspace: observed.workspace.clone(),
        },
    )?;
    let (proof, workspace) = prove_workspace(&channel, &observed.workspace, &binding)?;
    let launch = Arc::new(VerifiedLaunch {
        proof,
        workspace,
        file_user,
        provider_pid: provision.provider_pid,
        provider,
        command,
        profile: observed_profile,
        executable_sha256: provision.executable_sha256,
        native_installation: binding.native_installation.clone(),
    });
    launch.verify()?;
    require_allocation(&provision.allocated_conversations, observed.conversation)?;
    let (mut machine, source) = prepare_conversation(
        &provision.origin,
        provision.ca_pem.as_deref(),
        provision.installation,
        provision.machine_credentials,
        &mut provision.attestor_pkcs8,
        launch,
    )?;
    machine
        .set_host(provision.host.as_ref())
        .map_err(io::Error::other)?;
    let conversation = serve_conversation(
        &mut machine,
        &binding,
        setup_path.as_deref(),
        &provision.origin,
        channel,
        source,
    );
    supervised(&mut control, conversation).await
}

fn enter_workload_filesystem(uid: u32, gid: u32) -> io::Result<()> {
    if uid == 0 {
        return Err(io::Error::other("FILE_ACCESS_REQUIRED"));
    }
    // SAFETY: this dedicated OS thread exits immediately after staging.
    // The raw syscall clears only this thread's supplemental group access.
    let groups = unsafe { libc::syscall(libc::SYS_setgroups, 0, std::ptr::null::<libc::gid_t>()) };
    if groups != 0 {
        return Err(io::Error::other("FILE_ACCESS_REQUIRED"));
    }
    // SAFETY: Linux filesystem credentials are per-thread. The sentinel -1
    // returns the current value without making a change.
    let switched = unsafe {
        libc::setfsgid(gid);
        libc::setfsuid(uid);
        libc::setfsgid(u32::MAX) as u32 == gid && libc::setfsuid(u32::MAX) as u32 == uid
    };
    if !switched {
        return Err(io::Error::other("FILE_ACCESS_REQUIRED"));
    }
    Ok(())
}

async fn supervised(
    control: &mut (impl AsyncBufRead + Unpin),
    conversation: impl std::future::Future<Output = io::Result<()>>,
) -> io::Result<()> {
    // The supervisor owns the source and allocation for the entire channel.
    // A lost control connection ends the authority to forward further calls.
    tokio::select! {
        biased;
        _ = std::future::poll_fn(|cx| std::pin::Pin::new(&mut *control).poll_fill_buf(cx).map(|_| ())) => Err(proof_refused()),
        _result = conversation => _result,
    }
}

fn require_root_binding(
    binding: &BrokerBinding,
    provider: &str,
    scope: &str,
    conversation: Uuid,
) -> io::Result<()> {
    if binding.validate().is_err()
        || binding.provider != provider
        || binding.binding_scope != scope
        || binding.conversation != conversation.hyphenated().to_string()
        || binding.subagent.is_some()
        || binding.parent_session.is_some()
    {
        return Err(proof_refused());
    }
    Ok(())
}

fn prove_workspace(
    channel: &VerifiedChannel,
    observed: &Path,
    binding: &BrokerBinding,
) -> io::Result<(Arc<ChannelProof>, BoundWorkspace)> {
    let proof = channel.proof();
    if binding.root_fingerprint.to_string() != proof.workspace_fingerprint(&binding.root_ref)? {
        return Err(proof_refused());
    }
    let workspace = BoundWorkspace::from_observed_root(observed, binding)?;
    Ok((proof, workspace))
}

fn require_allocation(allocated: &[Uuid], observed: Uuid) -> io::Result<()> {
    if allocated != [observed] {
        eprintln!("Checklist provider allocation requires exactly one observed conversation.");
        return Err(proof_refused());
    }
    Ok(())
}

async fn read_provision(input: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Provision> {
    let mut frame = read_protected_frame(input).await?;
    let provision = serde_json::from_slice(&frame);
    frame.fill(0);
    provision.map_err(|_| proof_refused())
}

fn prepare_conversation(
    origin: &str,
    ca_pem: Option<&str>,
    installation: Installation,
    credentials: Value,
    attestor: &mut [u8],
    launch: Arc<VerifiedLaunch>,
) -> io::Result<(Machine, Arc<BrokerSource>)> {
    let trust = ca_pem.map_or(Trust::Platform, |pem| Trust::PemRoots(pem.as_bytes()));
    let server = Server::new(origin, trust).map_err(io::Error::other)?;
    let key = Attestor::from_pkcs8(attestor);
    let signer = (|| {
        SourceSigner::new(
            MachineProof {
                origin,
                installation,
                machine_id: credentials["issuer_id"]
                    .as_str()
                    .ok_or_else(proof_refused)?,
                machine_generation: credentials["issuer_generation"]
                    .as_str()
                    .ok_or_else(proof_refused)?,
            },
            attestor,
        )
    })();
    attestor.fill(0);
    let machine = Machine::resume(
        server,
        origin,
        installation,
        key.map_err(io::Error::other)?,
        credentials,
    )
    .map_err(io::Error::other)?;
    let source = Arc::new(BrokerSource {
        launch,
        signer: signer?,
        staging: Mutex::new(()),
    });
    Ok((machine, source))
}

async fn serve_conversation(
    machine: &mut Machine,
    binding: &BrokerBinding,
    setup_path: Option<&str>,
    origin: &str,
    channel: VerifiedChannel,
    source: Arc<BrokerSource>,
) -> io::Result<()> {
    let launch = Arc::clone(&source.launch);
    let (mut input, mut writer) = channel.split();
    timeout(Duration::from_secs(2), writer.write_u8(CHANNEL_PRELUDE)).await??;
    let hello = timeout(Duration::from_secs(30), read_value(&mut input)).await??;
    if hello != json!({"origin":origin}) {
        return Err(proof_refused());
    }
    serve_with_workspace_and_source(
        machine,
        binding,
        &mut input,
        &mut writer,
        async |_| {
            launch.verify()?;
            // A lost refresh needs fresh authenticated provisioning. The
            // supervisor can reopen the channel with its current machine credential.
            Ok(None)
        },
        ChannelOptions {
            verified_workspace: setup_path,
            source: Some(source),
        },
    )
    .await
}

fn protect_credentials() -> io::Result<()> {
    let zero: libc::c_ulong = 0;
    // SAFETY: PR_SET_DUMPABLE takes an unsigned long. Disabling dumpability also
    // covers piped core handlers, to which RLIMIT_CORE does not apply.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, zero, zero, zero, zero) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the initialized limit remains valid for the syscall.
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

async fn read_protected_frame(input: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Vec<u8>> {
    let zero: libc::c_ulong = 0;
    // SAFETY: PR_GET_DUMPABLE takes no pointer arguments. An error also refuses.
    if unsafe { libc::prctl(libc::PR_GET_DUMPABLE, zero, zero, zero, zero) } != 0 {
        return Err(proof_refused());
    }
    timeout(Duration::from_secs(15), read_frame(input, BOOTSTRAP_BYTES))
        .await??
        .ok_or_else(proof_refused)
}

fn verified_supervisor_control() -> io::Result<(Supervisor, UnixStream)> {
    // SAFETY: geteuid has no arguments or preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Err(proof_refused());
    }
    protect_credentials()?;
    // FD 0 is a provisioned Unix connection, consumed by the host only.
    // SAFETY: fcntl validates FD 0 and returns an owned close-on-exec duplicate.
    let fd = unsafe { libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3) };
    if fd < 0 {
        return Err(proof_refused());
    }
    let control = checklist_cli_host::inherited_stream(fd)?;
    let supervisor = Supervisor::identify(&control)?;
    Ok((supervisor, control))
}

pub(super) async fn open_shim(
    socket: &Path,
    origin: &str,
) -> io::Result<checklist_cli_host::shim::Channel> {
    validate_origin(origin).map_err(io::Error::other)?;
    if !socket.is_absolute() {
        return Err(proof_refused());
    }
    protect_credentials()?;
    let mut socket = timeout(Duration::from_secs(2), UnixStream::connect(socket)).await??;
    if socket.peer_cred()?.uid() != 0 {
        return Err(proof_refused());
    }
    if timeout(Duration::from_secs(20), socket.read_u8()).await?? != CHANNEL_PRELUDE {
        return Err(proof_refused());
    }
    // Keep the socket close-on-exec and retain the process's dumpability fence.
    Ok(checklist_cli_host::shim::Channel::from_verified_stream(
        socket, origin,
    ))
}

#[cfg(test)]
mod tests;
