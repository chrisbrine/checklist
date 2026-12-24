use super::super::LiveBinding;
use super::super::source_upload::{StagedCapture, UploadedSource, prepare_source_upload, send_put};
use super::*;
use checklist_client_transport::source::selection;
use tokio::sync::watch;

pub(super) enum LiveSession<'a> {
    Fixed(&'a Session),
    Watched(&'a mut watch::Receiver<Session>),
}

impl LiveSession<'_> {
    pub(super) fn current(&mut self) -> Session {
        match self {
            Self::Fixed(session) => (*session).clone(),
            Self::Watched(rx) => rx.borrow_and_update().clone(),
        }
    }

    pub(super) fn rotated(&mut self) -> Option<Session> {
        let Self::Watched(rx) = self else { return None };
        rx.has_changed()
            .ok()
            .filter(|&changed| changed)
            .map(|_| rx.borrow_and_update().clone())
    }
}

pub(super) async fn send_with_refresh<T, Fut: Future<Output = Result<T, Error>>>(
    sessions: &mut LiveSession<'_>,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    mut effect: impl FnMut(Session) -> Fut,
) -> Result<T, Error> {
    check.verify().await?;
    let first = effect(sessions.current()).await;
    if matches!(first, Err(Error::Http(StatusCode::UNAUTHORIZED)))
        && let Some(fresh) = sessions.rotated()
    {
        check.verify().await?;
        return check.observe_issuer(effect(fresh).await);
    }
    check.observe_issuer(first)
}

pub(in crate::commands::mcp::channel) async fn read_ticket(
    sel: &SourceSelection,
    session: &Session,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, CaptureFailure> {
    let path = [
        "v1",
        "projects",
        &sel.project_id,
        "tickets",
        sel.ticket_id(),
    ];
    let query = [("source_attempt".into(), "true".into())];
    let req = session.request_with_query(reqwest::Method::GET, &path, &query);
    let ticket: Value = check
        .send(crate::commands::read_success(req))
        .await
        .map_err(selection::lookup_failure)?;
    sel.validate_ticket(&ticket)?;
    Ok(ticket)
}

pub(in crate::commands::mcp::channel) async fn run_source(
    mut s: watch::Receiver<Session>,
    b: BrokerBinding,
    src: Arc<dyn SourceCapture>,
    sel: SourceSelection,
    reg: Admission,
    dl: Instant,
) -> (Value, Option<PendingCapture>) {
    let (cmd, mut pend) = (reg.command_id, None);
    let work = upload_and_register(&mut s, &b, &src, (sel, reg), dl, &mut pend);
    let result = tokio::time::timeout_at(dl, work).await.unwrap_or_else(|_| {
        let err = if pend.is_some() {
            Error::Unknown(cmd).into()
        } else {
            refusal("SOURCE_CAPTURE_TIMEOUT")
        };
        Err(err)
    });
    let replay = if retryable(&result) { pend } else { None };
    (result_content(result), replay)
}

async fn upload_and_register(
    s: &mut watch::Receiver<Session>,
    b: &BrokerBinding,
    src: &Arc<dyn SourceCapture>,
    args: (SourceSelection, Admission),
    dl: Instant,
    pend: &mut Option<PendingCapture>,
) -> Result<Value, CaptureFailure> {
    let cmd = args.1.command_id;
    let mut verify = |_| std::future::ready(src.verify_capture().map(|()| None));
    let mut check = LiveBinding::new(None, &mut verify);
    let mut live = LiveSession::Watched(s);
    stage_and_upload(&mut live, src, args, dl, pend, &mut check).await?;
    let p = pend.as_mut().expect("uploaded source");
    let res = register_source(&mut live, b, src.as_ref(), p, dl, &mut check).await;
    settled_result(res, cmd)
}

async fn stage_capture(
    source: &Arc<dyn SourceCapture>,
    additional_paths: &[String],
    deadline: Instant,
) -> Result<StagedCapture, CaptureFailure> {
    let (capture, paths) = (Arc::clone(source), additional_paths.to_vec());
    let (ready, staged) = tokio::sync::oneshot::channel();
    // A child helper can outlive its channel while it ends and is reaped.
    std::thread::Builder::new()
        .name("checklist-source-stage".into())
        .spawn(move || {
            let result = capture
                .stage(&paths, deadline)
                .map_err(stage_failure)
                .and_then(|(file, details)| StagedCapture::from_file(file, details));
            let _ = ready.send(result);
        })
        .map_err(stage_failure)?;
    staged.await.map_err(|_| refusal("SOURCE_CAPTURE_FAILED"))?
}

async fn prepare_with_refresh(
    sessions: &mut LiveSession<'_>,
    source: &Arc<dyn SourceCapture>,
    sel: &SourceSelection,
    dl: Instant,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<(UploadedSource, Option<reqwest::RequestBuilder>), CaptureFailure> {
    let staged = stage_capture(source, &sel.additional_paths, dl).await?;
    let (p, t, s) = (&sel.project_id, sel.ticket_id(), sessions.current());
    match prepare_source_upload(&s, p, t, staged, dl, check).await {
        Err(CaptureFailure::Upstream(Error::Http(StatusCode::UNAUTHORIZED))) => {
            let unauth = Error::Http(StatusCode::UNAUTHORIZED);
            let fresh = sessions.rotated().ok_or(unauth)?;
            check.clear_rotated_auth();
            check.verify().await?;
            let retry = stage_capture(source, &sel.additional_paths, dl).await?;
            prepare_source_upload(&fresh, p, t, retry, dl, check).await
        }
        outcome => outcome,
    }
}

async fn stage_and_upload(
    sessions: &mut LiveSession<'_>,
    source: &Arc<dyn SourceCapture>,
    (selection, registration): (SourceSelection, Admission),
    deadline: Instant,
    pending: &mut Option<PendingCapture>,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<(), CaptureFailure> {
    check.verify().await?;
    let cmd = registration.command_id;
    let (upload, put) = prepare_with_refresh(sessions, source, &selection, deadline, check).await?;
    *pending = Some(PendingCapture {
        selection,
        registration,
        upload,
        signed: None,
        expires_at: Instant::now() + REPLAY_WINDOW,
    });
    // Retain the admitted commit before the PUT starts. Its reply can be lost.
    let Some(put) = put else { return Ok(()) };
    match send_put(put, "SOURCE_UPLOAD_REFUSED", check).await {
        Ok(()) => Ok(()),
        Err(CaptureFailure::Upstream(e)) if e.uncertain() => Err(Error::Unknown(cmd).into()),
        Err(CaptureFailure::PutRefused(_, s)) if s.is_server_error() => {
            Err(Error::Unknown(cmd).into())
        }
        Err(failure) => Err(failure),
    }
}

pub(super) fn registration_receipt(reply: Value, command: Uuid) -> Result<Value, CaptureFailure> {
    match known_outcome(&reply, command) {
        Some("succeeded" | "committed") => Ok(reply),
        Some("failed" | "rejected") if reply["error"]["code"] == "SOURCE_ATTESTATION_REFUSED" => {
            // The journal hashes the full signed body. A new signature changes that intent.
            Err(refusal(RESTART_REQUIRED))
        }
        _ => Err(receipt_failure(&reply, "SOURCE_REGISTRATION_REFUSED")),
    }
}
