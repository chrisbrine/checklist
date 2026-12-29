//! The root host service: accept shim connections and admit them.
//!
//! Each connection gets its own thread. The host reads the peer from `SO_PEERCRED`,
//! pins it with `SO_PEERPIDFD`, resolves the live containers for this connection,
//! admits the shim and its provider parent, receives stdin and stdout (pipes or Unix
//! stream sockets), checks their holders and the provider workspace, and then gives
//! the channel to `serve`.

mod integration_stdin;
mod peer;
mod read_only;
pub mod serving;
mod workspace;

use crate::{
    Refusal, unavailable, admission::{Admission, Policy, ProviderKind, admit, admit_read_only},
    config::{Config, Issuer}, container::{LiveContainer, docker_id, inspect_all, members},
    gate::{Gate, Permit}, journal::log, passing::receive_stdio, procfs::{Process, Stat}, stdio::Stdio,
};
use crate::shim::{answer, answer_with_pin};
use checklist_cli_container_relay::{
    Registry, accept_loop, read_only_socket_path, retry_transient_holder, spawn_accept,
};
use checklist_cli_native_proof::integration_stdin::integration_socket_path;
use std::{
    io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::{fs::FileTypeExt, fs::PermissionsExt, net::{UnixListener, UnixStream}},
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const CONTAINER_LIMIT: usize = 256;
const TOTAL_LIMIT: usize = 512;
const RO_CONTAINER_LIMIT: usize = 64;
const RO_TOTAL_LIMIT: usize = 128;
/// Connection threads that may be in admission at one time.
const ADMISSION_LIMIT: usize = 32;
/// Connection threads of one container (or of all peers outside a container) in admission.
const CONTAINER_ADMISSION_LIMIT: usize = 16;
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
    /// True when admitted over the read-only CLI socket.
    pub read_only: bool,
    pub(crate) t3_container: bool,
    workspace: Option<workspace::Workspace>,
    configured: Vec<(String, String)>,
    /// The shim's stdin, which carries the provider's MCP requests.
    pub requests: Stdio,
    /// The shim's stdout, which carries replies to the provider.
    pub replies: Stdio,
    shim: (i32, Stat),
    parent: (i32, Stat),
    user: (u32, u32),
    ends: [peer::End; 2],
    net: OwnedFd,
    proc: PathBuf,
    entry: Issuer,
    dynamic: std::sync::atomic::AtomicBool,
    conflict: Option<workspace::RouteConflict>,
    pub(crate) reconnected: bool,
}

impl Channel {
    pub(crate) fn channel_key(&self) -> Option<String> {
        (!self.read_only).then(|| {
            checklist_cli_container_relay::channel_key(
                &self.container.id,
                (self.shim.0, self.shim.1.start),
                (self.parent.0, self.parent.1.start),
            )
        })
    }
    pub(crate) fn is_dynamic(&self) -> bool { self.dynamic.load(std::sync::atomic::Ordering::Relaxed) }
    pub(crate) fn mark_dynamic(&self, on: bool) { self.dynamic.fetch_or(on, std::sync::atomic::Ordering::Relaxed); }
    /// Shim and provider keep their start times and alone with the host hold both stdio objects (`peer::verify_ends`, `container::members`).
    /// CL-586: the cwd still selects the admitted route (`workspace::matching`), and a dynamic folder stays bindable for every provider here.
    pub fn recheck(&self) -> Result<(), Refusal> {
        let admission = Admission {
            container: &self.container,
            provider: self.provider,
            shim: self.shim,
            parent: self.parent,
        };
        let host = std::process::id().cast_signed();
        let net = self.net.as_fd();
        retry_transient_holder(|| {
            let mut scope = members(&self.proc, Path::new(CGROUPS), &self.container)?;
            scope.push(host);
            peer::verify_ends(&self.ends, &admission, (&self.proc, &scope), host, net)
        })?;
        let Some(ws) = self.workspace.as_ref().filter(|_| !self.read_only) else { return Ok(()) };
        let process = self.cwd_process(ws);
        let folder = |cwd| ws.folder(cwd, &self.container.id, &self.configured);
        if self.is_dynamic() && workspace::Cwd::read(&process).and_then(folder).is_err() { return Err(Refusal::FolderRouteChanged) }
        let same = |f: workspace::Workspace| f.path == ws.path && f.identity == ws.identity && f.observed_path == ws.observed_path && f.observed_identity == ws.observed_identity && f.repo_bound == ws.repo_bound;
        workspace::matching(&process, &self.entry).ok().flatten().is_some_and(same).then_some(()).ok_or(Refusal::FolderRouteChanged)
    }

    /// The process whose cwd routes `ws`: the shim for shared Codex, else the provider.
    fn cwd_process(&self, ws: &workspace::Workspace) -> Process {
        Process::new(&self.proc, if ws.shared.is_some() { self.shim.0 } else { self.parent.0 })
    }
}

struct Host {
    config: Config,
    proc: PathBuf,
    shims: Vec<(u64, u64)>,
    live: Arc<Gate>,
    live_ro: Arc<Gate>,
}

/// Run the host until the listener fails. `serve` owns each admitted channel and
/// returns when the channel ends; the host then closes the shim socket.
pub fn run(
    config: Config,
    serve: impl Fn(&Arc<Channel>) -> Result<(), Refusal> + Send + Sync + 'static,
) -> io::Result<()> {
    run_with_registry(config, Registry::default(), serve)
}

/// Run the host with a shared `Registry` so sibling `checklist-host-integration.sock`
/// requests can dispatch `--token-stdin` using an enrolled provider's live session.
pub fn run_with_registry(
    config: Config,
    registry: Registry,
    serve: impl Fn(&Arc<Channel>) -> Result<(), Refusal> + Send + Sync + 'static,
) -> io::Result<()> {
    let shims = peer::pinned_shims(&config)?;
    let (listener, ro_listener, int_listener) = (
        bind(&config.socket)?,
        bind(&read_only_socket_path(&config.socket)?)?,
        bind(&integration_socket_path(&config.socket)?)?,
    );
    let host = Arc::new(Host {
        config, proc: PathBuf::from("/proc"), shims,
        live: Gate::new(TOTAL_LIMIT, CONTAINER_LIMIT),
        live_ro: Gate::new(RO_TOTAL_LIMIT, RO_CONTAINER_LIMIT),
    });
    match host.live_containers() {
        Ok(live) => eprintln!("checklist-container-host: {} configured containers live with a private PID namespace", live.len()),
        Err(refusal) => eprintln!("checklist-container-host: containers {}", refusal.code()),
    }
    let (serve, gate, ro_gate, int_gate) = (
        Arc::new(serve), Gate::new(ADMISSION_LIMIT, CONTAINER_ADMISSION_LIMIT),
        Gate::new(ADMISSION_LIMIT, CONTAINER_ADMISSION_LIMIT),
        Gate::new(ADMISSION_LIMIT, CONTAINER_ADMISSION_LIMIT),
    );
    let (rh, rs, ih) = (Arc::clone(&host), Arc::clone(&serve), Arc::clone(&host));
    spawn_accept("checklist-ro-accept", ro_listener, ACCEPT_PAUSE, move |s| start(&rh, &rs, &ro_gate, s, true))?;
    spawn_accept("checklist-int-accept", int_listener, ACCEPT_PAUSE, move |s| integration_stdin::start(&ih, &registry, &int_gate, s))?;
    accept_loop(&listener, ACCEPT_PAUSE, &|s| start(&host, &serve, &gate, s, false));
    Ok(())
}

/// Start a connection thread under an admission permit. Refuse at once when none is free.
fn start<S>(host: &Arc<Host>, serve: &Arc<S>, gate: &Arc<Gate>, stream: UnixStream, read_only: bool)
where S: Fn(&Arc<Channel>) -> Result<(), Refusal> + Send + Sync + 'static {
    let key = admission_key(&host.proc, &stream);
    let Some(permit) = gate.try_acquire(&key) else {
        log(format_args!("no free place in admission (peer container {key:.12}, read-only {read_only})"));
        log_refusal(Refusal::Busy);
        let _ = stream.set_nonblocking(true);
        let _ = answer(&stream, Err(Refusal::Busy));
        return;
    };
    let (host, serve) = (Arc::clone(host), Arc::clone(serve));
    if let Err(error) = std::thread::Builder::new().name("checklist-channel".into())
        .spawn(move || host.connection(&stream, permit, read_only, &*serve))
    {
        log(format_args!("no connection thread: {error}"));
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
        read_only: bool,
        serve: &impl Fn(&Arc<Channel>) -> Result<(), Refusal>,
    ) {
        let timeouts = stream
            .set_read_timeout(Some(IO_TIMEOUT))
            .and_then(|()| stream.set_write_timeout(Some(IO_TIMEOUT)));
        let admitted = timeouts
            .map_err(|error| unavailable(format_args!("no time limit on a shim socket: {error}")))
            .and_then(|()| self.admit(stream, read_only));
        let mut permit = Some(permit);
        let outcome = admitted.and_then(|channel| {
            let _slot = self.slot(&channel.container.name, channel.read_only)?;
            drop(permit.take());
            log(format_args!(
                "admitted container={} provider={:?} issuer={} ro={}",
                channel.container.name, channel.provider, channel.issuer, channel.read_only
            ));
            serve(&Arc::new(channel))
        });
        if let Err(refusal) = outcome {
            log_refusal(refusal);
        }
        let pin = (!read_only).then_some(self.config.shim_sha256.as_str());
        let _ = answer_with_pin(stream, outcome, pin);
        drop(permit);
    }

    fn admit(&self, stream: &UnixStream, read_only: bool) -> Result<Channel, Refusal> {
        let cred = peer::credentials(stream)?;
        if (cred.uid, cred.gid) != (self.config.uid, self.config.gid) {
            return Err(Refusal::WrongUser);
        }
        let pidfd = peer::pidfd(stream)?;
        let (live, providers) = (self.live_containers()?, self.config.provider_paths());
        let policy = Policy {
            uid: self.config.uid, gid: self.config.gid, shims: &self.shims, providers: &providers,
        };
        let mut admission = self.admit_peer(&policy, &live, cred.pid, read_only)?;
        if peer::pidfd_pid(&pidfd)? != cred.pid {
            return Err(Refusal::UnknownProcess);
        }
        let (issuer, preset) = self.resolve_issuer(&mut admission, cred.pid, read_only)?;
        self.channel(stream, &admission, issuer, preset, read_only)
    }

    fn admit_peer<'a>(&self, policy: &Policy<'_>, live: &'a [LiveContainer], pid: i32, read_only: bool) -> Result<Admission<'a>, Refusal> {
        if read_only { admit_read_only(&self.proc, policy, live, pid) } else { admit(&self.proc, policy, live, pid) }
    }

    fn resolve_issuer<'a>(&'a self, admission: &mut Admission<'_>, pid: i32, read_only: bool) -> Result<(&'a Issuer, Option<workspace::Workspace>), Refusal> {
        if read_only {
            let (iss, ws) = read_only::select_issuer_workspace(&self.proc, &self.config, pid, &admission.container.name)?;
            admission.provider = iss.provider;
            return Ok((iss, Some(ws)));
        }
        Ok((self.config.issuer(&admission.container.name, admission.provider).ok_or(Refusal::UnknownProcess)?, None))
    }

    fn channel(&self, stream: &UnixStream, admission: &Admission<'_>, issuer: &Issuer, preset: Option<workspace::Workspace>, read_only: bool) -> Result<Channel, Refusal> {
        let (requests, replies, reconnected) = receive_stdio(stream)?;
        let net = peer::network(&self.proc, (admission.shim.0, admission.parent.0), admission.container)?;
        let ends = [peer::End::of(&requests, net.as_fd())?, peer::End::of(&replies, net.as_fd())?];
        let mut channel = Channel {
            container: admission.container.clone(), provider: admission.provider,
            issuer: issuer.name.clone(), read_only,
            t3_container: admission.container.name == self.config.t3_container,
            workspace: preset, configured: self.configured_workspaces(&admission.container.name),
            requests, replies,
            shim: admission.shim, parent: admission.parent, user: (self.config.uid, self.config.gid),
            ends, net, proc: self.proc.clone(), entry: issuer.clone(), dynamic: Default::default(),
            conflict: None, reconnected: reconnected && !read_only,
        };
        channel.recheck()?;
        if !read_only {
            channel.workspace = workspace::select(&self.proc, admission, issuer)?;
            channel.conflict = self.route_conflict(&channel);
        }
        admission.recheck(&self.proc)?;
        Ok(channel)
    }

    /// CL-606: log, never refuse, a directory that providers here route to different approved
    /// workspaces. CL-626: serving also sends it once when this channel participates in it.
    fn route_conflict(&self, channel: &Channel) -> Option<workspace::RouteConflict> {
        let ws = channel.workspace.as_ref()?;
        let issuers: Vec<_> = self
            .config
            .container_issuers(&channel.container.name)
            .collect();
        let (dir, routes) = workspace::route_conflict(&channel.cwd_process(ws), &issuers)?;
        let ctx = (
            channel.container.name.as_str(),
            ws.repo_bound,
            channel.issuer.as_str(),
            ws.path.as_str(),
        );
        checklist_cli_container_relay::route_conflict::log_and_filter(ctx, dir, routes)
    }

    fn configured_workspaces(&self, container: &str) -> Vec<(String, String)> {
        self.config.container_issuers(container)
            .flat_map(|issuer| {
                issuer.workspaces.iter().map(|path| (issuer.name.clone(), path.clone()))
            })
            .collect()
    }

    fn live_containers(&self) -> Result<Vec<LiveContainer>, Refusal> {
        let names: Vec<&str> = self.config.containers().into_iter().collect();
        inspect_all(&self.proc, &names)
    }

    fn slot(&self, container: &str, read_only: bool) -> Result<Permit, Refusal> {
        let pool = if read_only { &self.live_ro } else { &self.live };
        pool.acquire(container)
            .map_err(|_| unavailable("the channel slots are not usable"))?
            .ok_or_else(|| {
                log(format_args!("no free channel place (container={container} ro={read_only})"));
                Refusal::Busy
            })
    }
}

/// The last line of a refused connection. The line before it names the reason of a code that has several.
fn log_refusal(refusal: Refusal) { log(format_args!("refused {}", refusal.code())); }

/// Diagnostics mode: recheck the admitted channel, log it and refuse to serve MCP.
pub fn diagnostics(channel: &Channel) -> Result<(), Refusal> {
    channel.recheck()?;
    Err(Refusal::DiagnosticsOnly)
}

#[cfg(test)]
mod exit_tests;
