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
    error_reply, prepare_guarded_request, write_reply,
};
use checklist_client::commands::execute_integration_stdin;
use serde_json::Value;
use std::{io, os::unix::net::UnixStream, path::Path, sync::Arc, time::Duration};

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
        .spawn(move || {
            let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
            let reply = admit_and_run(&host, &registry, &stream, permit).unwrap_or_else(|r| {
                log_refusal(r);
                error_reply(Value::Null, r.code(), r.code())
            });
            let _ = write_reply(&stream, &reply);
        })
    {
        log(format_args!("no integration_stdin thread: {err}"));
    }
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
    let (pidfd, live, providers) = (
        peer::pidfd(stream)?,
        host.live_containers()?,
        host.config.provider_paths(),
    );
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
    let cwd = Process::new(proc, admission.shim.0).cwd().ok();
    let (cid, ppid, pstart) = (
        &admission.container.id,
        admission.parent.0,
        admission.parent.1.start,
    );
    let sessions = registry.live_sessions_for_provider(cid, ppid, pstart);
    let pairs: Vec<_> = sessions.iter().map(|(s, w, _)| (*s, w.clone())).collect();
    let (mut guard, id, idx) = match prepare_guarded_request(&mut stream, &pairs, cwd.as_deref()) {
        Ok(ok) => ok,
        Err(reply) => return Ok(reply),
    };
    let (sid, _, live) = &sessions[idx];
    log(format_args!(
        "integration_stdin container={} provider={:?} session={sid}",
        admission.container.name, admission.provider
    ));
    let (session, sid) = (live.borrow().clone(), *sid);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| unavailable(format_args!("integration_stdin runtime: {e}")))?;
    let req = guard.take();
    let reply = rt.block_on(async {
        let mut verify = async || {
            admission
                .recheck(proc)
                .map_err(|r| io::Error::other(r.code()))?;
            registry
                .live_sessions_for_provider(cid, ppid, pstart)
                .iter()
                .any(|(s, _, _)| *s == sid)
                .then_some(())
                .ok_or_else(|| io::Error::other("SESSION_CLOSED"))
        };
        tokio::time::timeout(
            EXEC_TIMEOUT,
            execute_integration_stdin(&session, req, &mut verify),
        )
        .await
        .unwrap_or_else(|_| error_reply(id, "CHECKLIST_UNAVAILABLE", "timed out"))
    });
    rt.shutdown_timeout(Duration::from_millis(100));
    Ok(reply)
}
