use checklist_client::{
    commands::{
        Attestor, Installation, Machine, MachineHost, Server,
        mcp::channel::{read_frame, write_frame},
    },
    transport::Trust,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    io,
    os::fd::{FromRawFd, OwnedFd, RawFd},
    time::Duration,
};
use tokio::{
    io::BufReader,
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    time::timeout,
};

const PROVISION_BYTES: usize = 128 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Provisioning<A> {
    origin: String,
    installation: Installation,
    ca_pem: Option<String>,
    attestor_pkcs8: Vec<u8>,
    enrollment: Enrollment,
    host: Option<MachineHost>,
    action: A,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Enrollment {
    Pair { approval_id: String, code: String },
    Resume { credentials: Value },
}

pub struct Control {
    pub input: BufReader<OwnedReadHalf>,
    pub output: OwnedWriteHalf,
    pub owner: u32,
}

impl Control {
    fn connect() -> io::Result<Self> {
        restrict_core_dumps()?;
        // The trusted supervisor passes its connected control socket as stdin.
        let socket = connected_stream(0).map_err(|_| {
            io::Error::other("Checklist machine host requires a private supervisor socket")
        })?;
        // SAFETY: geteuid takes no arguments and has no error case.
        let owner = unsafe { libc::geteuid() };
        if !matches!(socket.peer_cred()?.uid(), uid if uid == owner || uid == 0) {
            return Err(io::Error::other("unverified machine supervisor peer"));
        }
        let (input, output) = socket.into_split();
        Ok(Self {
            input: BufReader::new(input),
            output,
            owner,
        })
    }

    async fn provisioning<A: DeserializeOwned>(&mut self) -> io::Result<Provisioning<A>> {
        let frame = timeout(
            Duration::from_secs(5),
            read_frame(&mut self.input, PROVISION_BYTES),
        )
        .await??
        .ok_or_else(|| io::Error::other("no machine host provisioning received"))?;
        serde_json::from_slice(&frame)
            .map_err(|_| io::Error::other("invalid machine host provisioning"))
    }

    pub async fn reply(&mut self, result: &Value) -> io::Result<()> {
        // One-shot machine replies go to the trusted supervisor control channel.
        timeout(
            Duration::from_secs(10),
            write_frame(&mut self.output, result),
        )
        .await??;
        Ok(())
    }
}

pub struct ProvisionedHost<A> {
    pub control: Control,
    pub machine: Machine,
    pub action: A,
}

impl<A: DeserializeOwned> ProvisionedHost<A> {
    /// Accept provisioning only from the trusted control socket and check the
    /// action before any enrollment request is made.
    pub async fn connect(
        origin: &str,
        is_pair: impl FnOnce(&A) -> bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut control = Control::connect()?;
        let config = control.provisioning::<A>().await?;
        if config.origin != origin {
            return Err(
                io::Error::other("machine provisioning belongs to a different origin").into(),
            );
        }
        if is_pair(&config.action) != matches!(config.enrollment, Enrollment::Pair { .. }) {
            return Err(io::Error::other(
                "machine pairing requires a new approval and a pair action",
            )
            .into());
        }
        if config
            .host
            .as_ref()
            .is_some_and(|host| host.validate().is_err())
        {
            return Err(io::Error::other("invalid provisioned machine host report").into());
        }

        let trust = config
            .ca_pem
            .as_deref()
            .map_or(Trust::Platform, |pem| Trust::PemRoots(pem.as_bytes()));
        let server = Server::new(origin, trust)?;
        let key = Attestor::from_pkcs8(&config.attestor_pkcs8)?;
        let mut machine = match config.enrollment {
            Enrollment::Pair { approval_id, code } => {
                Machine::pair_fenced(
                    server,
                    config.installation,
                    key,
                    &approval_id,
                    &code,
                    |_| Ok(()),
                )
                .await?
            }
            Enrollment::Resume { credentials } => Machine::resume(
                server,
                &config.origin,
                config.installation,
                key,
                credentials,
            )?,
        };
        machine.set_host(config.host.as_ref())?;
        Ok(Self {
            control,
            machine,
            action: config.action,
        })
    }
}

pub fn inherited_stream(fd: RawFd) -> io::Result<UnixStream> {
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

pub(crate) fn broker_stream(fd: RawFd) -> io::Result<UnixStream> {
    let socket = inherited_stream(fd)?;
    verify_broker_peer(socket.peer_cred()?.uid())?;
    Ok(socket)
}

fn verify_broker_peer(uid: u32) -> io::Result<()> {
    // The isolated workload must not select its broker through an environment
    // descriptor alone. Only the root supervisor owns the broker endpoint.
    if uid != 0 {
        return Err(io::Error::other("unverified Checklist broker peer"));
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::{AsRawFd, IntoRawFd};

    #[test]
    fn supervisor_provisioning_accepts_optional_typed_host_data() {
        let mut provisioning = serde_json::json!({
            "origin": "https://checklist.test",
            "installation": {
                "server_id": "00000000-0000-4000-8000-000000000001",
                "incarnation": "00000000-0000-4000-8000-000000000002"
            },
            "attestor_pkcs8": [], "enrollment": {"kind": "resume", "credentials": {}},
            "action": "broker"
        });
        let old = serde_json::from_value::<Provisioning<String>>(provisioning.clone()).unwrap();
        assert!(old.host.is_none());
        provisioning["host"] = serde_json::json!({
            "computer_id": "00000000-0000-4000-8000-000000000003",
            "name": "Nalgrove", "platform": "linux"
        });
        let report = serde_json::from_value::<Provisioning<String>>(provisioning.clone())
            .unwrap()
            .host
            .unwrap();
        assert_eq!(report.name, "Nalgrove");
        assert_eq!(report.platform.as_str(), "linux");
        provisioning["host"]["platform"] = serde_json::json!("unrecognized");
        assert!(serde_json::from_value::<Provisioning<String>>(provisioning).is_err());
    }

    #[test]
    fn broker_peer_requires_root_identity() {
        assert!(verify_broker_peer(0).is_ok());
        for uid in [1, 501, 1000, u32::MAX] {
            assert!(verify_broker_peer(uid).is_err(), "uid {uid}");
        }
    }

    #[tokio::test]
    async fn broker_stream_checks_kernel_peer_before_protocol_io() {
        let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let result = broker_stream(socket.into_raw_fd());
        // SAFETY: geteuid has no arguments or error case.
        assert_eq!(result.is_ok(), unsafe { libc::geteuid() } == 0);
    }

    #[tokio::test]
    async fn inherited_workload_stream_does_not_require_a_root_peer() {
        let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(inherited_stream(socket.into_raw_fd()).is_ok());
    }

    #[test]
    fn broker_stream_refuses_standard_and_invalid_descriptors() {
        for fd in [-1, 0, 1, 2, i32::MAX] {
            assert!(broker_stream(fd).is_err(), "fd {fd}");
        }
    }

    #[tokio::test]
    async fn broker_stream_refuses_nonstream_descriptors() {
        let file = std::fs::File::open("/dev/null").unwrap();
        assert!(broker_stream(file.as_raw_fd()).is_err());
        let (socket, _peer) = std::os::unix::net::UnixDatagram::pair().unwrap();
        assert!(broker_stream(socket.as_raw_fd()).is_err());
    }
}
