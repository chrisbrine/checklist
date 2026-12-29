mod codex_exec;
mod launch;
mod provider;
mod provision;
mod wake;

use checklist_cli_host::shim::supervised::{
    CHECK_INTERVAL, CLI_PATH, UpdateOutcome, Updater, bind_supervisor, log_event,
    private_descriptors, signed_process,
};
use std::{io, ops::ControlFlow, path::Path, sync::Arc, time::Duration};
use tokio::time::timeout;

pub enum Mode {
    Listen,
    Initialize,
    Pair,
    CodexExec,
}

pub async fn run(origin: &str, mode: Mode) -> io::Result<()> {
    // SAFETY: these calls operate on the current process.
    require_root(unsafe { libc::geteuid() }, unsafe { libc::getegid() })?;
    signed_process(std::process::id() as i32, Path::new(CLI_PATH))?;
    private_descriptors()?;
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the limit is initialized and remains live throughout the call.
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &limit) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let store = provision::Store::open(origin, matches!(mode, Mode::Initialize))?;
    match mode {
        Mode::Listen => listen(store).await,
        Mode::Initialize => {
            println!("{}", store.fingerprint()?);
            Ok(())
        }
        Mode::Pair => timeout(Duration::from_secs(30), store.pair()).await?,
        Mode::CodexExec => codex_exec::run(store).await,
    }
}

#[doc(hidden)]
pub fn stage_workspace() -> io::Result<()> {
    crate::machine_host::stage_workspace()
}
#[doc(hidden)]
pub fn hash_workspace_entry() -> io::Result<()> {
    checklist_cli_file_proof::helper::run()
}
fn require_root(uid: u32, gid: u32) -> io::Result<()> {
    if (uid, gid) != (0, 0) {
        return Err(io::Error::other("Mac supervisor requires root UID and GID"));
    }
    Ok(())
}

async fn listen(store: provision::Store) -> io::Result<()> {
    log_event("supervisor", &"started");
    let mut updater = Updater::installed();
    update(&mut updater, true);
    tokio::spawn(store.check_server());
    store.await_pairing().await?;
    let (_socket, listener) = bind_supervisor()?;
    log_event("supervisor", &"serving workloads");
    let store = Arc::new(store);
    let _hints = wake::start(Arc::clone(&store));
    let creds = Arc::clone(&store);
    let _file_proofs = checklist_cli_file_proof::mac_socket::spawn_mac_file_proofs(
        store.origin().to_owned(),
        Arc::new(move || {
            let s = Arc::clone(&creds);
            Box::pin(async move { s.credentials().await })
        }),
    );
    crate::mac_worker_pool::run_supervisor_loop(
        crate::mac_worker_pool::MAX_WORKERS,
        CHECK_INTERVAL,
        async move || ControlFlow::Continue(accepted_stream(listener.accept().await).await),
        |stream| serve(stream, Arc::clone(&store)),
        |is_idle| {
            update(&mut updater, is_idle);
            ControlFlow::Continue(())
        },
    )
    .await;
    Ok(())
}

/// A failed accept is transient: keep the socket, wait briefly and accept again.
async fn accepted_stream(
    accepted: io::Result<(tokio::net::UnixStream, tokio::net::unix::SocketAddr)>,
) -> Option<tokio::net::UnixStream> {
    match accepted {
        Ok((stream, _)) => Some(stream),
        Err(error) => {
            log_event("workload accept failed", &error);
            tokio::time::sleep(Duration::from_millis(100)).await;
            None
        }
    }
}

async fn serve(stream: tokio::net::UnixStream, store: Arc<provision::Store>) {
    if let Err(error) = launch::serve(stream, store).await {
        log_event("workload refused or ended", &error);
    }
}

/// Replace the protected CLI from the signed app when a newer verified copy exists and
/// no workload is live, then execute it in place.
fn update(updater: &mut Updater, idle: bool) {
    if updater.check(idle) == UpdateOutcome::Installed {
        updater.restart();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mac_supervisor_root_check_uses_both_ids() {
        assert!(super::require_root(0, 0).is_ok());
        for (uid, gid) in [(501, 0), (0, 20), (501, 20)] {
            assert!(super::require_root(uid, gid).is_err());
        }
    }
}
