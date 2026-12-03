use super::{
    installation,
    linux_broker::{ChannelProof, Launch, Supervisor, VerifiedChannel},
    observation::Capture,
    proof_refused,
};
use checklist_cli_capture::{BoundWorkspace, MachineProof, SourceSigner, stage};
use checklist_client::{
    commands::{
        Attestor, BrokerBinding, Installation, Machine, Server,
        mcp::channel::{
            ChannelOptions, SourceCapture, read_frame, read_value, serve_with_workspace_and_source,
        },
        validate_origin,
    },
    transport::Trust,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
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
    provider_pid: i32,
    provider: &'static str,
    profile: Option<PathBuf>,
    executable_sha256: String,
    native_installation: String,
}

impl VerifiedLaunch {
    fn verify(&self) -> io::Result<()> {
        self.proof.verify()?;
        self.workspace.verify()?;
        installation::verify(
            self.provider_pid,
            self.provider,
            self.profile.as_deref(),
            &self.executable_sha256,
            &self.native_installation,
        )
        .inspect_err(|_| eprintln!("Checklist provider installation could not be verified."))
    }
}

struct BrokerSource {
    launch: Arc<VerifiedLaunch>,
    signer: SourceSigner,
    staging: Mutex<()>,
}

impl SourceCapture for BrokerSource {
    fn stage(&self, paths: &[String], deadline: Instant) -> io::Result<(std::fs::File, Value)> {
        // A timed-out blocking task may still be unwinding a Git scan.
        let _staging = self
            .staging
            .try_lock()
            .map_err(|_| io::Error::other("SOURCE_CAPTURE_IN_PROGRESS"))?;
        let (file, capture) = stage(&self.launch.workspace, paths, || {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "SOURCE_CAPTURE_TIMEOUT",
                ));
            }
            self.verify_launch()
        })?;
        Ok((
            file,
            serde_json::to_value(capture).map_err(io::Error::other)?,
        ))
    }

    fn verify_launch(&self) -> io::Result<()> {
        self.launch
            .verify()
            .map_err(|_| io::Error::other("LAUNCH_CHANGED"))
    }

    fn sign(&self, project: &str, command: Uuid, proof: &str, report: Value) -> io::Result<Value> {
        self.signer.registration(project, command, proof, report)
    }
}

pub(super) async fn run() -> io::Result<()> {
    // SAFETY: geteuid has no arguments or preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Err(proof_refused());
    }
    protect_credentials()?;
    let control = root_control()?;
    let supervisor = Supervisor::identify(&control)?;
    let (reader, _control_writer) = control.into_split();
    let mut control = BufReader::new(reader);
    let mut provision = read_provision(&mut control).await?;
    let socket = checklist_cli_host::inherited_stream(provision.channel_fd)?;
    let (provider, scope) = provision.capture.provider();
    let observed_profile = provision.capture.profile().map(Path::to_path_buf);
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
        provider_pid: provision.provider_pid,
        provider,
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
    launch.verify()?;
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

fn root_control() -> io::Result<UnixStream> {
    // FD 0 is a provisioned Unix connection, consumed by the host only.
    // SAFETY: fcntl validates FD 0 and returns an owned close-on-exec duplicate.
    let fd = unsafe { libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3) };
    if fd < 0 {
        return Err(proof_refused());
    }
    checklist_cli_host::inherited_stream(fd)
}

pub(super) async fn exec_shim(socket: &Path, origin: &str) -> io::Result<()> {
    validate_origin(origin).map_err(io::Error::other)?;
    if !socket.is_absolute() {
        return Err(proof_refused());
    }
    let mut socket = timeout(Duration::from_secs(2), UnixStream::connect(socket)).await??;
    if socket.peer_cred()?.uid() != 0 {
        return Err(proof_refused());
    }
    if timeout(Duration::from_secs(20), socket.read_u8()).await?? != CHANNEL_PRELUDE {
        return Err(proof_refused());
    }
    let fd = socket.as_raw_fd();
    if fd < 3 {
        return Err(proof_refused());
    }
    // SAFETY: socket owns this descriptor through exec. It is the sole
    // descriptor passed to the existing shim through its broker FD interface.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Err(Command::new("/proc/self/exe")
        .args(["--server", origin, "mcp"])
        .env("CHECKLIST_BROKER_FD", fd.to_string())
        .exec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refuses_to_read_credentials_while_dumpable() {
        const CHILD: &str = "CHECKLIST_6A_TEST_DUMPABLE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let result = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "providers::host::tests::refuses_to_read_credentials_while_dumpable",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(result.status.success(), "{result:?}");
            assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
            return;
        }

        let (one, zero): (libc::c_ulong, libc::c_ulong) = (1, 0);
        // SAFETY: the isolated test process changes only its own dumpability.
        assert_eq!(
            unsafe { libc::prctl(libc::PR_SET_DUMPABLE, one, zero, zero, zero) },
            0
        );
        let mut input = &b"synthetic bootstrap frame\n"[..];
        let error = read_protected_frame(&mut input).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(input, b"synthetic bootstrap frame\n");
        protect_credentials().unwrap();
        assert_eq!(
            read_protected_frame(&mut input).await.unwrap(),
            b"synthetic bootstrap frame"
        );
    }
}
