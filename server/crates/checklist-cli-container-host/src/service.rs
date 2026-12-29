//! Root container host service on a shared multi-threaded Tokio runtime.
mod channel;
mod integration_stdin;
mod peer;
mod read_only;
pub mod serving;
mod workspace;

use crate::config::Config;
use crate::container::{ContainerCache, LiveContainer, docker_id};
use crate::gate::{Gate, Permit};
use crate::journal::log;
use crate::procfs::Process;
use crate::shim::{answer, answer_with_pin};
use crate::{Refusal, unavailable};
use channel::log_refusal;
pub use channel::{Channel, diagnostics};
use checklist_cli_container_relay::{Registry, accept_loop, read_only_socket_path};
use checklist_cli_host::shim::container::{bind_world_unix_listener as bind, build_host_runtime};
use checklist_cli_native_proof::integration_stdin::integration_socket_path;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UnixStream;

const CONTAINER_LIMIT: usize = 256;
const TOTAL_LIMIT: usize = 512;
const RO_CONTAINER_LIMIT: usize = 64;
const RO_TOTAL_LIMIT: usize = 128;
const ADMISSION_LIMIT: usize = 32;
const CONTAINER_ADMISSION_LIMIT: usize = 16;
const MAX_BLOCKING_THREADS: usize = 64;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

pub(super) struct Host {
    pub(super) config: Config,
    pub(super) proc: PathBuf,
    pub(super) shims: Vec<(u64, u64)>,
    containers: ContainerCache,
    live: Arc<Gate>,
    live_ro: Arc<Gate>,
}

pub fn build_runtime() -> io::Result<tokio::runtime::Runtime> {
    build_host_runtime(MAX_BLOCKING_THREADS)
}

pub fn run_on_runtime<S, Fut>(
    runtime: tokio::runtime::Runtime,
    config: Config,
    registry: Registry,
    serve: S,
) -> io::Result<()>
where
    S: Fn(Arc<Channel>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), Refusal>> + Send + 'static,
{
    let shims = peer::pinned_shims(&config)?;
    let ro_path = read_only_socket_path(&config.socket)?;
    let int_path = integration_socket_path(&config.socket)?;
    let host = Arc::new(Host {
        config,
        proc: PathBuf::from("/proc"),
        shims,
        containers: ContainerCache::default(),
        live: Gate::new(TOTAL_LIMIT, CONTAINER_LIMIT),
        live_ro: Gate::new(RO_TOTAL_LIMIT, RO_CONTAINER_LIMIT),
    });
    match host.live_containers_for(None) {
        Ok(live) => eprintln!(
            "checklist-container-host: {} configured containers live with a private PID namespace",
            live.len()
        ),
        Err(r) => eprintln!("checklist-container-host: containers {}", r.code()),
    }
    runtime.block_on(async move {
        let (l_main, l_ro, l_int) = (
            bind(&host.config.socket)?,
            bind(&ro_path)?,
            bind(&int_path)?,
        );
        let serve = Arc::new(serve);
        let mk = || Gate::new(ADMISSION_LIMIT, CONTAINER_ADMISSION_LIMIT);
        let (gate, ro_gate, int_gate) = (mk(), mk(), mk());
        let (rh, rs, ih) = (Arc::clone(&host), Arc::clone(&serve), Arc::clone(&host));
        tokio::spawn(accept_loop(l_ro, ACCEPT_PAUSE, move |s| {
            start(&rh, &rs, &ro_gate, s, true)
        }));
        tokio::spawn(accept_loop(l_int, ACCEPT_PAUSE, move |s| {
            integration_stdin::start(&ih, &registry, &int_gate, s)
        }));
        accept_loop(l_main, ACCEPT_PAUSE, move |s| {
            start(&host, &serve, &gate, s, false)
        })
        .await;
        Ok(())
    })
}

fn start<S, Fut>(host: &Arc<Host>, serve: &Arc<S>, gate: &Arc<Gate>, s: UnixStream, ro: bool)
where
    S: Fn(Arc<Channel>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), Refusal>> + Send + 'static,
{
    let key = admission_key(&host.proc, &s);
    let Some(permit) = gate.try_acquire(&key) else {
        log(format_args!(
            "no free place in admission (peer container {key:.12}, read-only {ro})"
        ));
        log_refusal(Refusal::Busy);
        if let Ok(std_s) = s.into_std() {
            let _ = std_s.set_nonblocking(true);
            let _ = answer(&std_s, Err(Refusal::Busy));
        }
        return;
    };
    let (host, serve) = (Arc::clone(host), Arc::clone(serve));
    tokio::spawn(async move { host.connection(s, permit, ro, serve).await });
}

fn admission_key(proc: &Path, stream: &UnixStream) -> String {
    peer::credentials(stream)
        .ok()
        .and_then(|c| Process::new(proc, c.pid).cgroup().ok())
        .and_then(|cg| docker_id(&cg).map(str::to_owned))
        .unwrap_or_default()
}

impl Host {
    async fn connection<S, Fut>(
        self: Arc<Self>,
        stream: UnixStream,
        permit: Permit,
        ro: bool,
        serve: Arc<S>,
    ) where
        S: Fn(Arc<Channel>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), Refusal>> + Send + 'static,
    {
        let Ok(std_s) = stream.into_std() else {
            return log_refusal(unavailable("shim stream conversion failed"));
        };
        let host = Arc::clone(&self);
        let admitted = tokio::task::spawn_blocking(move || {
            let res = std_s
                .set_nonblocking(false)
                .and_then(|()| std_s.set_read_timeout(Some(IO_TIMEOUT)))
                .and_then(|()| std_s.set_write_timeout(Some(IO_TIMEOUT)))
                .map_err(|e| unavailable(format_args!("no time limit on a shim socket: {e}")))
                .and_then(|()| host.admit(&std_s, ro));
            (std_s, res)
        })
        .await;
        let Ok((std_s, admitted)) = admitted else {
            return log_refusal(unavailable("admission task failed"));
        };
        let mut permit = Some(permit);
        let outcome = match admitted {
            Ok(ch) => match self.slot(&ch.container.name, ch.read_only) {
                Ok(_slot) => {
                    drop(permit.take());
                    let (cn, pv, iss, r) =
                        (&ch.container.name, ch.provider, &ch.issuer, ch.read_only);
                    log(format_args!(
                        "admitted container={cn} provider={pv:?} issuer={iss} ro={r}"
                    ));
                    serve(Arc::new(ch)).await
                }
                Err(r) => Err(r),
            },
            Err(r) => Err(r),
        };
        if let Err(r) = outcome {
            log_refusal(r);
        }
        let pin = (!ro).then(|| self.config.shim_sha256.clone());
        let _ = tokio::task::spawn_blocking(move || {
            let _ = answer_with_pin(&std_s, outcome, pin.as_deref());
        })
        .await;
        drop(permit);
    }

    pub(super) fn live_containers_for(
        &self,
        pid: Option<i32>,
    ) -> Result<Vec<LiveContainer>, Refusal> {
        let names: Vec<&str> = self.config.containers().into_iter().collect();
        self.containers.live_containers(&self.proc, &names, pid)
    }

    fn slot(&self, container: &str, read_only: bool) -> Result<Permit, Refusal> {
        let pool = if read_only { &self.live_ro } else { &self.live };
        pool.acquire(container)
            .map_err(|_| unavailable("the channel slots are not usable"))?
            .ok_or_else(|| {
                log(format_args!(
                    "no free channel place (container={container} ro={read_only})"
                ));
                Refusal::Busy
            })
    }
}
#[cfg(test)]
mod exit_tests;
