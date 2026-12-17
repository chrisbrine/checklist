use super::super::answer_content::{ContinuationInput, continuation_payload};
use super::*;
pub(super) async fn verified_target(
    db: &mut PgConnection,
    work: &Write<'_>,
    context: &AnswerContext<'_, '_>,
) -> Result<Option<VerifiedTarget>, Fault> {
    let AnswerContext {
        request,
        args,
        hooks,
        task,
        input,
        ..
    } = *context;
    let Some(attachment) = request.form["target_attachment_id"]
        .as_str()
        .filter(|_| input.complete)
    else {
        return Ok(None);
    };
    let expected: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT target_digest::bytea FROM checklist.human_requests WHERE project_id=$1 AND id=$2",
    )
    .bind(work.project)
    .bind(&request.id)
    .fetch_one(&mut *db)
    .await?;
    let expected = expected.ok_or_else(|| Fault::code("TARGET_CHANGED"))?;
    let digest = Digest::from_slice(&expected)?.to_string();
    let (actual, details) = managed_attachment(db, work.project, task, attachment)
        .await?
        .ok_or_else(|| Fault::code("TARGET_CHANGED"))?;
    if args["target_sha256"].as_str() != Some(digest.as_str())
        || actual.as_deref() != Some(expected.as_slice())
    {
        return Err(Fault::code("TARGET_CHANGED"));
    }
    hooks
        .and_then(|hooks| hooks.inspected.as_ref())
        .filter(|proof| {
            (proof.project, proof.task, proof.attachment, proof.digest)
                == (work.project, task, attachment, expected.as_slice())
        })
        .ok_or_else(|| {
            Fault::stale_evidence(
                "inspection_changed",
                json!({"attachment_id":attachment,"sha256":digest,"state":"verified"}),
                json!({"state":"inspection_proof_not_matched"}),
                "Open the current request and inspect its current attachment.",
            )
        })?;
    Ok(Some(VerifiedTarget::from_details(digest, &details)))
}
pub(super) async fn save_response(
    db: &mut PgConnection,
    work: &Write<'_>,
    context: &AnswerContext<'_, '_>,
    proof: Uuid,
    verified: Option<&VerifiedTarget>,
) -> Result<String, Fault> {
    let request = context.request;
    let input = context.input;
    let action = input.action;
    let complete = input.complete;
    let explanation = input.explanation;
    let answers = &input.answers;
    let files = context.files;
    let current_identity = &input.current_identity;
    let response = Uuid::new_v4().to_string();
    let images = super::inspection::marks(context, verified)?;
    let payload = json!({"source_session_id":"human","source_authorization_generation":"human","author_display":"You",
        "form_identity":current_identity,"answers":answers,"files":files,"explanation":explanation,
        "action":action,"complete":complete,"target_sha256":verified.map(|target| &target.digest),"inspected_images":images});
    sqlx::query(
        "INSERT INTO checklist.request_responses(project_id,id,request_id,revision,form_revision,
                    origin,proof_id,created_at,payload)
                 VALUES ($1,$2,$3,1,$4,'owner_verified',$5,clock_timestamp(),$6)",
    )
    .bind(work.project)
    .bind(&response)
    .bind(&request.id)
    .bind(request.form_revision)
    .bind(proof)
    .bind(payload)
    .execute(&mut *db)
    .await?;
    Ok(response)
}
pub(super) async fn continuation_note(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    context: &AnswerContext<'_, '_>,
    ticket: &Value,
    response: &str,
) -> Result<Value, Fault> {
    let request = context.request;
    let task = context.task;
    let (body, details) = continuation_payload(&ContinuationInput {
        ticket_key: ticket["key"].as_str().unwrap_or_default(),
        request_id: &request.id,
        form_revision: request.form_revision,
        form: &request.form,
        response_id: response,
        action: context.input.action,
        complete: context.input.complete,
        partial: context.input.partial,
        explanation: context.input.explanation,
        answers: &context.input.answers,
        files: context.files,
    });
    let note = messages::protected_note(
        db,
        work,
        messages::ProtectedNote {
            task,
            body: &body,
            kind: ProtectedNotice::HumanAnswer,
            details,
            requester: request.session.as_deref().zip(request.generation),
        },
    )
    .await?;
    Ok(note)
}
pub(super) async fn gate(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    context: &AnswerContext<'_, '_>,
    response: &str,
) -> Result<Option<Value>, Fault> {
    let AnswerContext {
        request,
        args,
        owner,
        hooks,
        input,
        ..
    } = *context;
    let complete = input.complete;
    let gate = if complete && request.details["review_request_id"].is_string() {
        let hooks = hooks.ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))?;
        let decision = checklist_store_review_mutations::review::apply_human_answer_with_context(
            db,
            work.project,
            &request.id,
            response,
            owner,
            checklist_store_review_mutations::review::HumanAnswerContext {
                store: hooks.store,
                args,
                archives: &hooks.archives,
            },
        )
        .await
        .map_err(review_fault)?;
        work.events.extend(decision.events);
        Some(decision.outcome)
    } else {
        None
    };
    Ok(gate)
}
pub(super) async fn finish(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    context: &AnswerContext<'_, '_>,
    response: &str,
    note: Value,
    gate: Option<Value>,
) -> Result<Value, Fault> {
    let request = context.request;
    let task = context.task;
    let complete = context.input.complete;
    let mut deliveries = note["deliveries"].as_array().cloned().unwrap_or_default();
    deliveries.extend(
        note["delivery_omissions"]
            .as_array()
            .into_iter()
            .flatten()
            .cloned(),
    );
    let mut continuation = json!({"continuation_message_id":note["id"],"continuation_deliveries":deliveries,
        "continuation_delivery":if note["delivery_status"]=="queued" { "queued_for_pickup" } else { "available_for_current_handlers_or_next_pickup" }});
    if let Some(decision) = gate {
        continuation["gate_outcome"] = decision["verdict"].clone();
        continuation["gate_verdict_id"] = decision["id"].clone();
    }
    sqlx::query(
        "UPDATE checklist.human_requests SET revision=revision+1,state=$3,
                  owner_snoozed=false,updated_at=clock_timestamp(),details=details || $4::jsonb
                 WHERE project_id=$1 AND id=$2",
    )
    .bind(work.project)
    .bind(&request.id)
    .bind(if complete { "answered" } else { "pending" })
    .bind(continuation)
    .execute(&mut *db)
    .await?;
    work.emit(task,"human_request_answered","request",request.revision+1,
        json!({"request_id":request.id,"response_id":response,"form_revision":request.form_revision,"complete":complete}));
    let mut result = view(db, work.project, &request.id).await?;
    result["message"] = note;
    Ok(result)
}
