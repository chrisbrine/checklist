use super::super::LiveBinding;
use super::super::source_upload::{StagedCapture, prepare_source_upload, send_put};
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
    selection: &SourceSelection,
    session: &Session,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, CaptureFailure> {
    let path = [
        "v1",
        "projects",
        &selection.project_id,
        "tickets",
        selection.ticket_id(),
    ];
    let request = session.request_with_query(
        reqwest::Method::GET,
        &path,
        &[("source_attempt".into(), "true".into())],
    );
    let ticket: Value = check
        .send(crate::commands::read_success(request))
        .await
        .map_err(selection::lookup_failure)?;
    selection.validate_ticket(&ticket)?;
    Ok(ticket)
}

pub(in crate::commands::mcp::channel) async fn run_source(
    mut sessions: watch::Receiver<Session>,
    binding: BrokerBinding,
    source: Arc<dyn SourceCapture>,
    selection: SourceSelection,
    registration: Admission,
    deadline: Instant,
) -> (Value, Option<PendingCapture>) {
    let command = registration.command_id;
    let mut pending = None;
    let work = upload_and_register(
        &mut sessions,
        &binding,
        &source,
        (selection, registration),
        deadline,
        &mut pending,
    );
    let result = tokio::time::timeout_at(deadline, work)
        .await
        .unwrap_or_else(|_| {
            if pending.is_some() {
                Err(Error::Unknown(command).into())
            } else {
                Err(refusal("SOURCE_CAPTURE_TIMEOUT"))
            }
        });
    let replay = if retryable(&result) { pending } else { None };
    (result_content(result), replay)
}

async fn upload_and_register(
    sessions: &mut watch::Receiver<Session>,
    binding: &BrokerBinding,
    source: &Arc<dyn SourceCapture>,
    args: (SourceSelection, Admission),
    deadline: Instant,
    pending: &mut Option<PendingCapture>,
) -> Result<Value, CaptureFailure> {
    let command = args.1.command_id;
    let mut verify = |_| std::future::ready(source.verify_capture().map(|()| None));
    let mut check = LiveBinding::new(None, &mut verify);
    let mut live = LiveSession::Watched(sessions);
    stage_and_upload(&mut live, source, args, deadline, pending, &mut check).await?;
    let pending = pending.as_mut().expect("uploaded source");
    let result = register_source(
        &mut live,
        binding,
        source.as_ref(),
        pending,
        deadline,
        &mut check,
    )
    .await;
    settled_result(result, command)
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
    let capture = Arc::clone(source);
    let paths = selection.additional_paths.clone();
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
    let staged = staged
        .await
        .map_err(|_| refusal("SOURCE_CAPTURE_FAILED"))??;

    let command = registration.command_id;
    let session = sessions.current();
    let (upload, put) = prepare_source_upload(
        &session,
        &selection.project_id,
        selection.ticket_id(),
        staged,
        deadline,
        check,
    )
    .await?;
    *pending = Some(PendingCapture {
        selection,
        registration,
        upload,
        signed: None,
        expires_at: Instant::now() + REPLAY_WINDOW,
    });
    // Retain the admitted commit before the PUT starts. Its reply can be lost.
    let Some(put) = put else {
        return Ok(());
    };
    match send_put(put, "SOURCE_UPLOAD_REFUSED", check).await {
        Ok(()) => Ok(()),
        Err(CaptureFailure::Upstream(error)) if error.uncertain() => {
            Err(Error::Unknown(command).into())
        }
        Err(CaptureFailure::PutRefused(_, status)) if status.is_server_error() => {
            Err(Error::Unknown(command).into())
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
