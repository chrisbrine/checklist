//! Sibling container-host broker listener for `checklist integration connect|edit --token-stdin`.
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
use checklist_client::commands::{ParsedIntegrationStdin, channel_verification_error};
use serde_json::Value;
use std::{io, os::unix::net::UnixStream, path::Path, sync::Arc, time::Duration};
use tokio::sync::watch;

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
    let (host, reg) = (Arc::clone(host), registry.clone());
    let res = std::thread::Builder::new()
        .name("checklist-int-stdin".into())
        .spawn(move || {
            let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
            let reply = admit_and_run(&host, &reg, &stream, permit).unwrap_or_else(|r| {
                log_refusal(r);
                error_reply(Value::Null, r.code(), r.code())
            });
            let _ = write_reply(&stream, &reply);
        });
    if let Err(err) = res {
        log(format_args!("no integration_stdin thread: {err}"));
    }
}
fn admit_and_run(
    host: &Host,
    reg: &Registry,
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
    run_admitted(&host.proc, reg, &admission, stream)
}
fn run_admitted(
    proc: &Path,
    reg: &Registry,
    adm: &Admission<'_>,
    mut stream: &UnixStream,
) -> Result<Value, Refusal> {
    let cwd = Process::new(proc, adm.shim.0).cwd().ok();
    let (cid, ppid, pstart) = (&adm.container.id, adm.parent.0, adm.parent.1.start);
    let sessions = reg.live_sessions_for_provider(cid, ppid, pstart);
    let pairs: Vec<_> = sessions.iter().map(|(s, w, _)| (*s, w.clone())).collect();
    let (mut guard, id, idx) = match prepare_guarded_request(&mut stream, &pairs, cwd.as_deref()) {
        Ok(ok) => ok,
        Err(reply) => return Ok(reply),
    };
    let (sid, _, live) = &sessions[idx];
    log(format_args!(
        "integration_stdin container={} provider={:?} session={sid}",
        adm.container.name, adm.provider
    ));
    let sid = *sid;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| unavailable(format_args!("integration_stdin runtime: {e}")))?;
    let req = guard.take();
    let reply = rt.block_on(async {
        let mut verify = async || {
            adm.recheck(proc).map_err(|r| io::Error::other(r.code()))?;
            reg.live_sessions_for_provider(cid, ppid, pstart)
                .iter()
                .any(|(s, _, _)| *s == sid)
                .then_some(())
                .ok_or_else(|| io::Error::other("SESSION_CLOSED"))
        };
        let fut = run_live_session(
            live,
            req,
            &mut verify,
            |p, s| async move { p.stage(&s).await },
            |st, s| async move { st.submit(&s).await },
        );
        tokio::time::timeout(EXEC_TIMEOUT, fut)
            .await
            .unwrap_or_else(|_| error_reply(id, "CHECKLIST_UNAVAILABLE", "timed out"))
    });
    rt.shutdown_timeout(Duration::from_millis(100));
    Ok(reply)
}
async fn run_live_session<
    S: Clone,
    St,
    F1: Future<Output = Result<St, Value>>,
    F2: Future<Output = Value>,
>(
    live: &watch::Receiver<S>,
    request: Value,
    verify: &mut impl AsyncFnMut() -> io::Result<()>,
    mut stage: impl FnMut(ParsedIntegrationStdin, S) -> F1,
    mut submit: impl FnMut(St, S) -> F2,
) -> Value {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let parsed = match ParsedIntegrationStdin::parse(request) {
        Ok(p) => p,
        Err(reply) => return reply,
    };
    if let Err(err) = verify().await {
        return channel_verification_error(parsed.into_id(), &err.to_string());
    }
    let session = live.borrow().clone();
    let staged = match stage(parsed, session).await {
        Ok(st) => st,
        Err(reply) => return reply,
    };
    if let Err(err) = verify().await {
        return channel_verification_error(id, &err.to_string());
    }
    let session = live.borrow().clone();
    submit(staged, session).await
}
#[cfg(test)]
mod tests {
    use super::*;
    use checklist_client::commands::INTEGRATION_STDIN_METHOD;
    use serde_json::json;
    use std::{future::ready, sync::Mutex};
    type Log = Mutex<Vec<(&'static str, String)>>;
    fn req(id: i64) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": INTEGRATION_STDIN_METHOD,
               "params": {"action": "connect", "provider_id": "gitea", "secret_payload": "sample"}})
    }
    fn rec_stage(log: &Log, tx: &watch::Sender<String>, s: String) -> Result<(), Value> {
        log.lock().unwrap().push(("stage", s));
        tx.send("token-v3".into()).unwrap();
        Ok(())
    }
    fn rec_submit(log: &Log, s: String) -> Value {
        log.lock().unwrap().push(("submit", s));
        json!({"jsonrpc": "2.0", "id": 42, "result": {"ok": true}})
    }
    fn fail_second(calls: &mut usize) -> io::Result<()> {
        *calls += 1;
        (*calls != 2)
            .then_some(())
            .ok_or_else(|| io::Error::other("SESSION_CLOSED"))
    }
    #[tokio::test]
    async fn reads_fresh_bearer_session_and_aborts_on_verify_failure() {
        let (tx, rx) = watch::channel("token-v1".to_owned());
        let seen = Mutex::new(Vec::new());
        tx.send("token-v2".into()).unwrap();
        let (mut ok, mut calls) = (async || Ok(()), 0usize);
        let st = |_, s| ready(rec_stage(&seen, &tx, s));
        let sub = |(), s| ready(rec_submit(&seen, s));
        let reply = run_live_session(&rx, req(42), &mut ok, st, sub).await;
        assert_eq!(reply["result"]["ok"], true);
        let want = [("stage", "token-v2".into()), ("submit", "token-v3".into())];
        assert_eq!(*seen.lock().unwrap(), want);
        let mut verify = async || fail_second(&mut calls);
        let (st2, sub2) = (|_, _| ready(Ok(())), |(), _| ready(json!({"bad": true})));
        let aborted = run_live_session(&rx, req(7), &mut verify, st2, sub2).await;
        assert_eq!(aborted["id"], 7);
        assert_eq!(
            aborted["result"]["error"]["code"],
            "CHANNEL_VERIFICATION_FAILED"
        );
    }
}
