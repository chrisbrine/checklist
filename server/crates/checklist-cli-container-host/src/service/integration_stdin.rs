//! Sibling container-host broker listener for `checklist integration connect|edit --token-stdin`.
use super::{Host, IO_TIMEOUT, admission_key, log_refusal, peer};
use crate::admission::{Admission, Policy, ProviderKind};
use crate::container::LiveContainer;
use crate::gate::{Gate, Permit};
use crate::journal::log;
use crate::procfs::{Process, Stat};
use crate::{Refusal, unavailable};
use checklist_cli_container_relay::Registry;
use checklist_cli_host::shim::container::run_live_session;
use checklist_cli_native_proof::integration_stdin::{
    error_reply, prepare_guarded_request, write_reply,
};
use checklist_client::commands::Session;
use serde_json::Value;
use std::io;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::sync::Arc;
use std::time::Duration;
use tokio::{net::UnixStream, sync::watch};
use uuid::Uuid;

const EXEC_TIMEOUT: Duration = Duration::from_secs(65);
struct Prepared {
    container: LiveContainer,
    provider: ProviderKind,
    shim: (i32, Stat),
    parent: (i32, Stat),
    sid: Uuid,
    id: Value,
    req: Value,
    live: watch::Receiver<Session>,
    _slot: Permit,
}
pub(super) fn start(host: &Arc<Host>, reg: &Registry, gate: &Arc<Gate>, stream: UnixStream) {
    let key = admission_key(&host.proc, &stream);
    let Some(permit) = gate.try_acquire(&key) else {
        log(format_args!("integration_stdin busy ({key:.12})"));
        log_refusal(Refusal::Busy);
        if let Ok(s) = stream.into_std() {
            let _ = s.set_nonblocking(true);
            let _ = write_reply(
                &s,
                &error_reply(Value::Null, Refusal::Busy.code(), "host busy"),
            );
        }
        return;
    };
    let (host, reg) = (Arc::clone(host), reg.clone());
    tokio::spawn(async move { serve_connection(host, reg, stream, permit).await });
}
async fn serve_connection(host: Arc<Host>, reg: Registry, stream: UnixStream, permit: Permit) {
    let Ok(s) = stream.into_std() else {
        return;
    };
    let (h, r) = (Arc::clone(&host), reg.clone());
    let Ok((s, outcome)) = tokio::task::spawn_blocking(move || {
        let _ = (
            s.set_nonblocking(false),
            s.set_read_timeout(Some(IO_TIMEOUT)),
            s.set_write_timeout(Some(IO_TIMEOUT)),
        );
        let res = admit_and_prepare(&h, &r, &s, permit);
        (s, res)
    })
    .await
    else {
        return;
    };
    let reply = match outcome {
        Ok(Ok(prep)) => execute_prepared(host, reg, prep).await,
        Ok(Err(early)) => early,
        Err(r) => {
            log_refusal(r);
            error_reply(Value::Null, r.code(), r.code())
        }
    };
    let _ = tokio::task::spawn_blocking(move || write_reply(&s, &reply)).await;
}
fn admit_and_prepare(
    host: &Host,
    reg: &Registry,
    mut stream: &StdUnixStream,
    permit: Permit,
) -> Result<Result<Prepared, Value>, Refusal> {
    let cred = peer::credentials(stream)?;
    if (cred.uid, cred.gid) != (host.config.uid, host.config.gid) {
        return Err(Refusal::WrongUser);
    }
    let (pidfd, live, providers) = (
        peer::pidfd(stream)?,
        host.live_containers_for(Some(cred.pid))?,
        host.config.provider_paths(),
    );
    let policy = Policy {
        uid: host.config.uid,
        gid: host.config.gid,
        shims: &host.shims,
        providers: &providers,
    };
    let adm = policy.admit_ancestor(&host.proc, &live, cred.pid)?;
    if peer::pidfd_pid(&pidfd)? != cred.pid {
        return Err(Refusal::UnknownProcess);
    }
    let _slot = host.slot(&adm.container.name, true)?;
    drop(permit);
    let cwd = Process::new(&host.proc, adm.shim.0).cwd().ok();
    let sessions =
        reg.live_sessions_for_provider(&adm.container.id, adm.parent.0, adm.parent.1.start);
    let pairs: Vec<_> = sessions.iter().map(|(s, w, _)| (*s, w.clone())).collect();
    let (mut guard, id, idx) = match prepare_guarded_request(&mut stream, &pairs, cwd.as_deref()) {
        Ok(ok) => ok,
        Err(reply) => return Ok(Err(reply)),
    };
    let (sid, _, live) = &sessions[idx];
    log(format_args!(
        "integration_stdin container={} provider={:?} session={sid}",
        adm.container.name, adm.provider
    ));
    Ok(Ok(Prepared {
        container: adm.container.clone(),
        provider: adm.provider,
        shim: adm.shim,
        parent: adm.parent,
        sid: *sid,
        id,
        req: guard.take(),
        live: live.clone(),
        _slot,
    }))
}
fn verify_prepared(
    proc: &std::path::Path,
    c: &LiveContainer,
    (provider, shim, parent, sid): (ProviderKind, (i32, Stat), (i32, Stat), Uuid),
    reg: &Registry,
) -> io::Result<()> {
    Admission {
        container: c,
        provider,
        shim,
        parent,
    }
    .recheck(proc)
    .map_err(|e| io::Error::other(e.code()))?;
    reg.live_sessions_for_provider(&c.id, parent.0, parent.1.start)
        .iter()
        .any(|(s, _, _)| *s == sid)
        .then_some(())
        .ok_or_else(|| io::Error::other("SESSION_CLOSED"))
}
async fn execute_prepared(host: Arc<Host>, reg: Registry, p: Prepared) -> Value {
    let (id, c, meta) = (
        p.id.clone(),
        p.container,
        (p.provider, p.shim, p.parent, p.sid),
    );
    let mut verify = move || {
        let (proc, c, r) = (host.proc.clone(), c.clone(), reg.clone());
        async move {
            tokio::task::spawn_blocking(move || verify_prepared(&proc, &c, meta, &r))
                .await
                .unwrap_or_else(|e| Err(io::Error::other(unavailable(e).code())))
        }
    };
    let fut = run_live_session(
        &p.live,
        p.req,
        &mut verify,
        |req, s| async move { req.stage(&s).await },
        |st, s| async move { st.submit(&s).await },
    );
    tokio::time::timeout(EXEC_TIMEOUT, fut)
        .await
        .unwrap_or_else(|_| error_reply(id, "CHECKLIST_UNAVAILABLE", "timed out"))
}
