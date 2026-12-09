//! The root host service: accept shim connections and admit them.
//!
//! Each connection gets its own thread. The host reads the peer from `SO_PEERCRED`,
//! pins it with `SO_PEERPIDFD`, resolves the live containers for this connection,
//! admits the shim and its provider parent, receives stdin and stdout (pipes or Unix
//! stream sockets), checks their holders and the provider workspace, and then gives
//! the channel to `serve`.

mod peer;
pub mod serving;

use crate::{
    Refusal,
    admission::{Admission, Policy, ProviderKind, admit},
    config::{Config, Issuer},
    contained,
    container::{LiveContainer, docker_id, inspect_all, members},
    gate::{Gate, Permit},
    passing::receive_stdio,
    procfs::{Process, Stat},
    shim::answer,
    stdio::Stdio,
};
use std::{
    collections::BTreeMap,
    io,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

const CONTAINER_LIMIT: usize = 32;
const TOTAL_LIMIT: usize = 64;
/// Connection threads that may be in admission at one time.
const ADMISSION_LIMIT: usize = 16;
/// Connection threads of one container (or of all peers outside a container) in admission.
const CONTAINER_ADMISSION_LIMIT: usize = 4;
/// The longest time one read or write on a shim socket may take.
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// The cgroup v2 tree that lists each container's processes.
const CGROUPS: &str = "/sys/fs/cgroup";
/// The pause after a failed `accept`, for example when the host has no free descriptor.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

/// One admitted channel. The host rechecks it before each dispatch.
pub struct Channel {
    /// The live container.
    pub container: LiveContainer,
    /// The provider of the shim's parent.
    pub provider: ProviderKind,
    /// The issuer name for this container and provider.
    pub issuer: String,
    /// The approved workspace root that is the provider's working directory.
    pub workspace: String,
    /// The shim's stdin, which carries the provider's MCP requests.
    pub requests: Stdio,
    /// The shim's stdout, which carries replies to the provider.
    pub replies: Stdio,
    shim: (i32, Stat),
    parent: (i32, Stat),
    ends: [peer::End; 2],
    net: OwnedFd,
    proc: PathBuf,
    /// The device and inode of the workspace root that admission matched.
    workspace_id: (u64, u64),
}

impl Channel {
    /// The shim and provider still run with the same start time, and only they and the
    /// host hold both stdio objects (see `peer::verify_ends`). The holder pass reads only
    /// the container's processes and the host: see `container::members`.
    pub fn recheck(&self) -> Result<(), Refusal> {
        let admission = Admission {
            container: &self.container,
            provider: self.provider,
            shim: self.shim,
            parent: self.parent,
        };
        let host = std::process::id().cast_signed();
        let mut scope = members(&self.proc, Path::new(CGROUPS), &self.container)?;
        scope.push(host);
        let net = self.net.as_fd();
        peer::verify_ends(&self.ends, &admission, (&self.proc, &scope), host, net)
    }
}

struct Host {
    config: Config,
    proc: PathBuf,
    shims: Vec<(u64, u64)>,
    live: Mutex<BTreeMap<String, usize>>,
}

/// Run the host until the listener fails. `serve` owns each admitted channel and
/// returns when the channel ends; the host then closes the shim socket.
pub fn run(
    config: Config,
    serve: impl Fn(&Channel) -> Result<(), Refusal> + Send + Sync + 'static,
) -> io::Result<()> {
    let shims = peer::pinned_shims(&config)?;
    let listener = bind(&config.socket)?;
    let host = Arc::new(Host {
        config,
        proc: PathBuf::from("/proc"),
        shims,
        live: Mutex::new(BTreeMap::new()),
    });
    match host.live_containers() {
        Ok(live) => eprintln!(
            "checklist-container-host: {} configured containers live with a private PID namespace",
            live.len()
        ),
        Err(refusal) => eprintln!("checklist-container-host: containers {}", refusal.code()),
    }
    let (serve, gate) = (
        Arc::new(serve),
        Gate::new(ADMISSION_LIMIT, CONTAINER_ADMISSION_LIMIT),
    );
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => start(&host, &serve, &gate, stream),
            Err(error) => {
                eprintln!("checklist-container-host: accept failed: {error}");
                std::thread::sleep(ACCEPT_PAUSE);
            }
        }
    }
    Ok(())
}

/// Start a connection thread under an admission permit. Refuse at once when none is free.
fn start<S>(host: &Arc<Host>, serve: &Arc<S>, gate: &Arc<Gate>, stream: UnixStream)
where
    S: Fn(&Channel) -> Result<(), Refusal> + Send + Sync + 'static,
{
    let Some(permit) = gate.try_acquire(&admission_key(&host.proc, &stream)) else {
        // The reply line fits in an empty socket buffer; a full buffer drops the answer.
        let _ = stream.set_nonblocking(true);
        let _ = answer(&stream, Err(Refusal::Busy));
        return;
    };
    let (host, serve) = (Arc::clone(host), Arc::clone(serve));
    let spawned = std::thread::Builder::new()
        .name("checklist-channel".into())
        .spawn(move || host.connection(&stream, permit, &*serve));
    if let Err(error) = spawned {
        eprintln!("checklist-container-host: no connection thread: {error}");
    }
}

/// The Docker ID of the peer's cgroup, read without Docker; empty outside a container.
/// It only shares out admission permits: admission itself checks the container.
fn admission_key(proc: &Path, stream: &UnixStream) -> String {
    peer::credentials(stream)
        .ok()
        .and_then(|cred| Process::new(proc, cred.pid).cgroup().ok())
        .and_then(|cgroup| docker_id(&cgroup).map(str::to_owned))
        .unwrap_or_default()
}

fn bind(path: &Path) -> io::Result<UnixListener> {
    if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket()) {
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    Ok(listener)
}

impl Host {
    fn connection(
        &self,
        stream: &UnixStream,
        permit: Permit,
        serve: &impl Fn(&Channel) -> Result<(), Refusal>,
    ) {
        let timeouts = stream
            .set_read_timeout(Some(IO_TIMEOUT))
            .and_then(|()| stream.set_write_timeout(Some(IO_TIMEOUT)));
        let admitted = timeouts
            .map_err(Refusal::from)
            .and_then(|()| self.admit(stream));
        // A refusal keeps the permit until `answer` returns, so a slow peer stays inside
        // the admission gate. An admitted channel frees it once it holds a slot.
        let mut permit = Some(permit);
        let outcome = admitted.and_then(|channel| {
            let _slot = self.slot(&channel.container.name)?;
            drop(permit.take());
            eprintln!(
                "checklist-container-host: admitted container={} provider={:?} issuer={}",
                channel.container.name, channel.provider, channel.issuer
            );
            serve(&channel)
        });
        if let Err(refusal) = outcome {
            eprintln!("checklist-container-host: refused {}", refusal.code());
        }
        let _ = answer(stream, outcome);
        drop(permit);
    }

    fn admit(&self, stream: &UnixStream) -> Result<Channel, Refusal> {
        let cred = peer::credentials(stream)?;
        if (cred.uid, cred.gid) != (self.config.uid, self.config.gid) {
            return Err(Refusal::WrongUser);
        }
        let pidfd = peer::pidfd(stream)?;
        let live = self.live_containers()?;
        let providers = self.config.provider_paths();
        let policy = Policy {
            uid: self.config.uid,
            shims: &self.shims,
            providers: &providers,
        };
        let admission = admit(&self.proc, &policy, &live, cred.pid)?;
        if peer::pidfd_pid(&pidfd)? != cred.pid {
            return Err(Refusal::UnknownProcess);
        }
        let issuer = self
            .config
            .issuer(&admission.container.name, admission.provider)
            .ok_or(Refusal::UnknownProcess)?;
        self.channel(stream, &admission, issuer)
    }

    fn channel(
        &self,
        stream: &UnixStream,
        admission: &Admission<'_>,
        issuer: &Issuer,
    ) -> Result<Channel, Refusal> {
        let (requests, replies) = receive_stdio(stream)?;
        let pids = (admission.shim.0, admission.parent.0);
        let net = peer::network(&self.proc, pids, admission.container)?;
        let ends = [
            peer::End::of(&requests, net.as_fd())?,
            peer::End::of(&replies, net.as_fd())?,
        ];
        let mut channel = Channel {
            container: admission.container.clone(),
            provider: admission.provider,
            issuer: issuer.name.clone(),
            workspace: String::new(),
            requests,
            replies,
            shim: admission.shim,
            parent: admission.parent,
            ends,
            net,
            proc: self.proc.clone(),
            workspace_id: (0, 0),
        };
        channel.recheck()?;
        (channel.workspace, channel.workspace_id) =
            workspace(&self.proc, admission.parent.0, issuer)?;
        admission.recheck(&self.proc)?;
        Ok(channel)
    }

    fn live_containers(&self) -> Result<Vec<LiveContainer>, Refusal> {
        let names: Vec<&str> = self.config.containers().into_iter().collect();
        inspect_all(&self.proc, &names)
    }

    fn slot(&self, container: &str) -> Result<Slot<'_>, Refusal> {
        let mut live = self.live.lock().map_err(|_| Refusal::Unavailable)?;
        let total: usize = live.values().sum();
        let count = live.entry(container.to_owned()).or_default();
        if *count >= CONTAINER_LIMIT || total >= TOTAL_LIMIT {
            return Err(Refusal::Busy);
        }
        *count += 1;
        Ok(Slot {
            host: self,
            container: container.to_owned(),
        })
    }
}

struct Slot<'a> {
    host: &'a Host,
    container: String,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if let Ok(mut live) = self.host.live.lock()
            && let Some(count) = live.get_mut(&self.container)
        {
            *count = count.saturating_sub(1);
        }
    }
}

/// The provider's working directory must be exactly one approved workspace root. The
/// result is that root and its device and inode.
fn workspace(proc: &Path, provider: i32, issuer: &Issuer) -> Result<(String, (u64, u64)), Refusal> {
    let process = Process::new(proc, provider);
    let cwd = std::fs::metadata(proc.join(provider.to_string()).join("cwd"))?;
    let root = process.root();
    let same = |path: &&String| match contained::open_dir(&root, path) {
        Ok(dir) => peer::identity(dir.as_raw_fd()).is_ok_and(|id| id == (cwd.dev(), cwd.ino())),
        Err(error) => {
            eprintln!("checklist-container-host: workspace {path} does not open: {error}");
            false
        }
    };
    let mut matches = issuer.workspaces.iter().filter(same);
    match (matches.next(), matches.next()) {
        (Some(path), None) => Ok((path.clone(), (cwd.dev(), cwd.ino()))),
        _ => Err(Refusal::NoWorkspace),
    }
}

/// Diagnostics mode: recheck the admitted channel, log it and refuse to serve MCP.
pub fn diagnostics(channel: &Channel) -> Result<(), Refusal> {
    channel.recheck()?;
    Err(Refusal::DiagnosticsOnly)
}
