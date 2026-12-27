//! Sibling container-host broker listener for `checklist integration connect|edit --token-stdin` (`CL-751`).

use super::{Host, IO_TIMEOUT, admission_key, log_refusal, peer};
use crate::{
    Refusal,
    admission::{Admission, Policy},
    gate::{Gate, Permit},
    journal::log,
    procfs::Process,
    unavailable,
};
use checklist_cli_container_relay::Registry;
use checklist_cli_native_proof::integration_stdin::{
    error_reply, parse_requested_session, read_bounded_request, select_session_index, write_reply,
};
use checklist_client::commands::{Session, execute_integration_stdin};
use serde_json::Value;
use std::{io, os::unix::net::UnixStream, path::Path, sync::Arc, time::Duration};
use tokio::sync::watch;
use uuid::Uuid;

const EXEC_TIMEOUT: Duration = Duration::from_secs(65);

pub(super) fn start(host: &Arc<Host>, registry: &Registry, gate: &Arc<Gate>, stream: UnixStream) {
    let key = admission_key(&host.proc, &stream);
    let Some(permit) = gate.try_acquire(&key) else {
        log(format_args!("integration_stdin busy ({key:.12})"));
        log_refusal(Refusal::Busy);
        let _ = stream.set_nonblocking(true);
        let _ = write_reply(
            &stream,
            &error_reply(Value::Null, Refusal::Busy.code(), "host busy"),
        );
        return;
    };
    let (host, registry) = (Arc::clone(host), registry.clone());
    if let Err(err) = std::thread::Builder::new()
        .name("checklist-int-stdin".into())
        .spawn(move || handle(&host, &registry, &stream, permit))
    {
        log(format_args!("no integration_stdin thread: {err}"));
    }
}

fn handle(host: &Host, registry: &Registry, stream: &UnixStream, permit: Permit) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let reply = admit_and_run(host, registry, stream, permit).unwrap_or_else(|refusal| {
        log_refusal(refusal);
        error_reply(Value::Null, refusal.code(), refusal.code())
    });
    let _ = write_reply(stream, &reply);
}

fn admit_and_run(
    host: &Host,
    registry: &Registry,
    stream: &UnixStream,
    permit: Permit,
) -> Result<Value, Refusal> {
    let cred = peer::credentials(stream)?;
    if (cred.uid, cred.gid) != (host.config.uid, host.config.gid) {
        return Err(Refusal::WrongUser);
    }
    let pidfd = peer::pidfd(stream)?;
    let (live, providers) = (host.live_containers()?, host.config.provider_paths());
    let policy = Policy {
        uid: host.config.uid,
        gid: host.config.gid,
        shims: &host.shims,
        providers: &providers,
    };
    let admission = policy.admit_ancestor(&host.proc, &live, cred.pid)?;
    if peer::pidfd_pid(&pidfd)? != cred.pid {
        return Err(Refusal::UnknownProcess);
    }
    let _slot = host.slot(&admission.container.name, true)?;
    drop(permit);
    run_admitted(&host.proc, registry, &admission, stream)
}

fn run_admitted(
    proc: &Path,
    registry: &Registry,
    admission: &Admission<'_>,
    mut stream: &UnixStream,
) -> Result<Value, Refusal> {
    let request = match read_bounded_request(&mut stream) {
        Ok(req) => req,
        Err((code, msg)) => return Ok(error_reply(Value::Null, code, msg)),
    };
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let requested = match parse_requested_session(&request) {
        Ok(sid) => sid,
        Err(msg) => return Ok(error_reply(id, "INVALID_INPUT", msg)),
    };
    let cwd = Process::new(proc, admission.shim.0).cwd().ok();
    let sessions = registry.live_sessions_for_provider(
        &admission.container.id,
        admission.parent.0,
        admission.parent.1.start,
    );
    let pairs: Vec<_> = sessions
        .iter()
        .map(|(id, ws, _)| (*id, ws.clone()))
        .collect();
    let idx = match select_session_index(&pairs, cwd.as_deref(), requested, &id) {
        Ok(i) => i,
        Err(reply) => return Ok(reply),
    };
    let (sid, _, live) = &sessions[idx];
    log(format_args!(
        "integration_stdin container={} provider={:?} session={sid}",
        admission.container.name, admission.provider
    ));
    execute_on_runtime(proc, registry, admission, (*sid, live), request, id)
}

fn execute_on_runtime(
    proc: &Path,
    registry: &Registry,
    admission: &Admission<'_>,
    (sid, live): (Uuid, &watch::Receiver<Session>),
    request: Value,
    id: Value,
) -> Result<Value, Refusal> {
    let session = live.borrow().clone();
    let (cid, ppid, pstart) = (
        admission.container.id.clone(),
        admission.parent.0,
        admission.parent.1.start,
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| unavailable(format_args!("integration_stdin runtime: {e}")))?;
    let reply = rt.block_on(async {
        let mut verify = async || {
            admission
                .recheck(proc)
                .map_err(|r| io::Error::other(r.code()))?;
            registry
                .live_sessions_for_provider(&cid, ppid, pstart)
                .iter()
                .any(|(id, _, _)| *id == sid)
                .then_some(())
                .ok_or_else(|| io::Error::other("SESSION_CLOSED"))
        };
        tokio::time::timeout(
            EXEC_TIMEOUT,
            execute_integration_stdin(&session, request, &mut verify),
        )
        .await
        .unwrap_or_else(|_| error_reply(id, "CHECKLIST_UNAVAILABLE", "timed out"))
    });
    rt.shutdown_timeout(Duration::from_millis(100));
    Ok(reply)
}
