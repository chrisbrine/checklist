#[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
mod desktop;

use checklist_client::commands::mcp::channel::{read_frame, read_value, serve, write_frame};
use checklist_client::{
    commands::{Attestor, BrokerBinding, Installation, Machine, Server},
    transport::Trust,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io,
    os::fd::{FromRawFd, OwnedFd, RawFd},
    time::Duration,
};
use tokio::{io::BufReader, net::UnixStream, time::timeout};

const PROVISION_BYTES: usize = 128 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Provisioning {
    origin: String,
    installation: Installation,
    ca_pem: Option<String>,
    attestor_pkcs8: Vec<u8>,
    enrollment: Enrollment,
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Enrollment {
    Pair { approval_id: String, code: String },
    Resume { credentials: Value },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Pair,
    Refresh,
    Serve {
        channel_fd: RawFd,
        peer_uid: u32,
        peer_pid: i32,
        binding: Box<BrokerBinding>,
        handoff: Option<crate::codex_handoff::Source>,
    },
    #[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
    Desktop {
        registration: Box<desktop::Registration>,
    },
}

/// The signed, isolated supervisor provides this control channel. The worker
/// never starts the broker or provides its config, key, and verified binding.
pub async fn run(origin: &str) -> Result<(), Box<dyn std::error::Error>> {
    restrict_core_dumps()?;
    // The trusted supervisor passes its connected control socket as stdin.
    let control = connected_stream(0).map_err(|_| {
        io::Error::other("Checklist machine host requires a private supervisor socket")
    })?;
    // SAFETY: geteuid takes no arguments and has no error case.
    let owner = unsafe { libc::geteuid() };
    if !matches!(control.peer_cred()?.uid(), uid if uid == owner || uid == 0) {
        return Err(io::Error::other("unverified machine supervisor peer").into());
    }
    let (input, mut control_output) = control.into_split();
    let mut input = BufReader::new(input);
    let frame = timeout(
        Duration::from_secs(5),
        read_frame(&mut input, PROVISION_BYTES),
    )
    .await??
    .ok_or_else(|| io::Error::other("no machine host provisioning received"))?;
    let config: Provisioning = serde_json::from_slice(&frame)
        .map_err(|_| io::Error::other("invalid machine host provisioning"))?;
    drop(frame);
    if config.origin != origin {
        return Err(io::Error::other("machine provisioning belongs to a different origin").into());
    }
    if matches!(config.action, Action::Pair) != matches!(config.enrollment, Enrollment::Pair { .. })
    {
        return Err(
            io::Error::other("machine pairing requires a new approval and a pair action").into(),
        );
    }

    let trust = config
        .ca_pem
        .as_deref()
        .map_or(Trust::Platform, |pem| Trust::PemRoots(pem.as_bytes()));
    let server = Server::new(origin, trust)?;
    let key = Attestor::from_pkcs8(&config.attestor_pkcs8)?;
    let mut machine = match config.enrollment {
        Enrollment::Pair { approval_id, code } => {
            Machine::pair(server, config.installation, key, &approval_id, &code).await?
        }
        Enrollment::Resume { credentials } => Machine::resume(
            server,
            &config.origin,
            config.installation,
            key,
            credentials,
        )?,
    };

    let result = match config.action {
        Action::Pair => machine.machine_enrollment()?,
        Action::Refresh => {
            machine.refresh().await?;
            machine.machine_enrollment()?
        }
        Action::Serve {
            channel_fd,
            peer_uid,
            peer_pid,
            binding,
            handoff,
        } => {
            let socket = inherited_stream(channel_fd)?;
            let peer = socket.peer_cred()?;
            // The provider supervisor verifies start time, executable, lineage
            // and isolation before passing this exact connection to us.
            let fixture = handoff
                .as_ref()
                .is_some_and(|source| source.fixture(origin, &binding));
            if (!fixture && (peer_uid == 0 || peer_uid == owner))
                || peer.uid() != peer_uid
                || peer_pid <= 0
                || peer.pid() != Some(peer_pid)
            {
                return Err(io::Error::other("unverified broker channel peer").into());
            }
            let (reader, mut writer) = socket.into_split();
            let mut reader = BufReader::new(reader);
            let hello = timeout(Duration::from_secs(30), read_value(&mut reader)).await??;
            if hello != json!({"origin":origin}) {
                return Err(io::Error::other("broker channel origin mismatch").into());
            }
            let mut binding = *binding;
            binding
                .capabilities
                .remove(crate::codex_handoff::CAPABILITY);
            let protected = match handoff {
                Some(source) => source.qualify(origin, &binding).await,
                None => None,
            };
            if protected.is_some() {
                binding
                    .capabilities
                    .insert(crate::codex_handoff::CAPABILITY.into());
            }
            serve(
                &mut machine,
                &binding,
                &mut reader,
                &mut writer,
                async |reenroll| {
                    let request = json!({"verify_binding":true,"reenroll":reenroll});
                    write_frame(&mut control_output, &request).await?;
                    let mut verified = read_value(&mut input).await?;
                    let mut current: BrokerBinding =
                        serde_json::from_value(verified["verified_binding"].take())
                            .map_err(io::Error::other)?;
                    current
                        .capabilities
                        .remove(crate::codex_handoff::CAPABILITY);
                    if let Some(protected) = &protected {
                        if !protected.is_current() {
                            return Err(io::Error::other("Codex handoff source changed"));
                        }
                        current
                            .capabilities
                            .insert(crate::codex_handoff::CAPABILITY.into());
                    }
                    if current != binding {
                        return Err(io::Error::other(
                            "supervisor could not confirm the conversation binding",
                        ));
                    }
                    let credentials = verified.get_mut("machine_credentials").map(Value::take);
                    Ok(credentials)
                },
            )
            .await?;
            return Ok(());
        }
        #[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
        Action::Desktop { registration } => {
            desktop::run(&mut machine, *registration, &mut input, &mut control_output).await?;
            return Ok(());
        }
    };
    // One-shot machine replies go to the trusted supervisor control channel.
    timeout(
        Duration::from_secs(10),
        write_frame(&mut control_output, &result),
    )
    .await??;
    Ok(())
}

pub(crate) fn inherited_stream(fd: RawFd) -> io::Result<UnixStream> {
    if fd < 3 {
        return Err(io::Error::other(
            "expected a dedicated Unix broker descriptor",
        ));
    }
    let stream = connected_stream(fd)?;
    // SAFETY: fcntl validated the FD. The supervisor transfers ownership of
    // this dedicated descriptor. Keep only the close-on-exec duplicate.
    drop(unsafe { OwnedFd::from_raw_fd(fd) });
    Ok(stream)
}

fn connected_stream(fd: RawFd) -> io::Result<UnixStream> {
    // SAFETY: fcntl validates the supplied descriptor and returns a new owned FD.
    let duplicate = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if duplicate < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: duplicate is an owned descriptor. Check its family and socket type
    // before treating it as a connected Unix byte stream.
    let socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(duplicate) };
    let mut kind: libc::c_int = 0;
    let mut size = std::mem::size_of_val(&kind) as libc::socklen_t;
    // SAFETY: the supplied buffer has the declared size and remains alive.
    if unsafe {
        libc::getsockopt(
            duplicate,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&mut kind as *mut libc::c_int).cast(),
            &mut size,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    if kind != libc::SOCK_STREAM {
        return Err(io::Error::other(
            "expected a Unix byte-stream broker socket",
        ));
    }
    socket.peer_addr()?;
    socket.set_nonblocking(true)?;
    UnixStream::from_std(socket)
}

fn restrict_core_dumps() -> io::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: setrlimit reads the initialized limit for the calling process.
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
