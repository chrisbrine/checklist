mod codex_exec;
mod launch;
mod provider;
mod provision;
mod wake;

use checklist_cli_host::shim::supervised::{
    CLI_PATH, bind_supervisor, log_event, private_descriptors, signed_process,
};
use std::{io, path::Path, sync::Arc, time::Duration};
use tokio::{task::JoinSet, time::timeout};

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

fn require_root(uid: u32, gid: u32) -> io::Result<()> {
    if (uid, gid) == (0, 0) {
        Ok(())
    } else {
        Err(io::Error::other("Mac supervisor requires root UID and GID"))
    }
}

async fn listen(store: provision::Store) -> io::Result<()> {
    log_event("supervisor", &"started");
    // The check only logs; the daemon continues whatever the result.
    tokio::spawn(store.check_server());
    store.await_pairing().await?;
    let (_socket, listener) = bind_supervisor()?;
    log_event("supervisor", &"serving workloads");
    let store = Arc::new(store);
    let _hints = wake::start(Arc::clone(&store));
    let mut workers = JoinSet::new();
    loop {
        if workers.len() == 16 {
            let _ = workers.join_next().await;
        }
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                // A failed accept is transient: keep the socket and wait again.
                log_event("workload accept failed", &error);
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let store = Arc::clone(&store);
        workers.spawn(async move {
            if let Err(error) = launch::serve(stream, store).await {
                log_event("workload refused or ended", &error);
            }
        });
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
