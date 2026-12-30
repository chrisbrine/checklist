use super::*;
pub(super) struct Revision {
    detail: Value,
    form: Value,
    form_revision: i64,
    state: &'static str,
    snooze: bool,
    target: Target,
}
pub(super) struct Change<'a, 'proof> {
    pub(super) method: &'a str,
    pub(super) args: &'a Value,
    pub(super) request: &'a Request,
    pub(super) hooks: Option<&'a ApprovalContext<'proof>>,
}
pub(super) async fn prepare(
    db: &mut PgConnection,
    project: &str,
    request: &Request,
) -> Result<Revision, Fault> {
    let detail = request.details.clone();
    let form = request.form.clone();
    let form_revision = request.form_revision;
    let state = "pending";
    let snooze = false;
    let target: Target = sqlx::query_as(
        "SELECT target_attachment_id::text AS attachment,target_manifest_id::text AS manifest,
                target_digest::bytea AS digest,NULL::text AS review
         FROM checklist.human_requests WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(&request.id)
    .fetch_one(&mut *db)
    .await?;
    Ok(Revision {
        detail,
        form,
        form_revision,
        state,
        snooze,
        target,
    })
}
pub(super) async fn change(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    input: Change<'_, '_>,
    state: &mut Revision,
) -> Result<&'static str, Fault> {
    let Change {
        method,
        args,
        request,
        hooks,
    } = input;
    let event = match method {
        "human_request_cancel" => {
            release(db, work.project, request, hooks).await?;
            state.state = "canceled";
            state.detail["cancellation_reason"] =
                json!(optional_text(args, "reason", 8000)?.unwrap_or_default());
            "human_request_canceled"
        }
        "human_request_snooze" => {
            state.snooze = flag(args, "snoozed", true)?;
            "human_request_visibility_changed"
        }
        "human_request_revise" => {
            revise(db, work, request, args, state, hooks).await?;
            "human_request_revised"
        }
        _ => return Err(Fault::code("METHOD_NOT_FOUND")),
    };
    Ok(event)
}
async fn revise(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    request: &Request,
    args: &Value,
    state: &mut Revision,
    hooks: Option<&ApprovalContext<'_>>,
) -> Result<(), Fault> {
    let patch = args["patch"]
        .as_object()
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if patch.is_empty()
        || !patch
            .keys()
            .all(|key| FORM_FIELDS.split(' ').any(|f| f == key))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    remember_form(
        &mut state.detail,
        &state.form,
        state.form_revision,
        &state.target,
        args,
    )?;
    state.form = build_form(std::mem::take(&mut state.form), &args["patch"])?;
    let task = request
        .task
        .as_deref()
        .ok_or_else(|| Fault::code("NOT_FOUND"))?;
    messages::ticket(db, work.project, task).await?;
    release(db, work.project, request, hooks).await?;
    clear_patched_target_fields(&mut state.form, patch)?;
    state.target = bind_target(db, work.project, task, &state.form).await?;
    state.detail["target_inspection"] = state
        .target
        .capture_inspection(db, work.project, task)
        .await?;
    for key in [
        "review_request_id",
        "approval_question_id",
        "gate_outcome",
        "gate_verdict_id",
    ] {
        state
            .detail
            .as_object_mut()
            .ok_or(Error::Conflict)?
            .remove(key);
    }
    check_blocking(db, work.project, task, Some(&request.id), &state.form).await?;
    state.form_revision += 1;
    state.detail["form_identity"] = json!(form_identity(&state.form)?);
    Ok(())
}
fn clear_patched_target_fields(
    form: &mut Value,
    patch: &serde_json::Map<String, Value>,
) -> Result<(), Error> {
    let patched_target = [
        "target_attachment_id",
        "target_manifest_id",
        "review_request_id",
    ]
    .iter()
    .any(|key| patch.contains_key(*key));
    if !patched_target {
        return Ok(());
    }
    for key in ["review_request_id", "target_manifest_id"] {
        if !patch.contains_key(key) {
            form.as_object_mut().ok_or(Error::Conflict)?.remove(key);
        }
    }
    Ok(())
}
pub(super) async fn persist(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    request: &Request,
    state: &Revision,
    event: &str,
    hooks: Option<&ApprovalContext<'_>>,
) -> Result<(), Fault> {
    sqlx::query("UPDATE checklist.human_requests SET revision=revision+1,form_revision=$3,form=$4,state=$5,
                  owner_snoozed=$6,blocking=($4::jsonb->>'blocking')::boolean,details=$7,updated_at=clock_timestamp(),
                  target_attachment_id=$8,target_manifest_id=$9,target_digest=$10
                 WHERE project_id=$1 AND id=$2")
        .bind(work.project).bind(&request.id).bind(state.form_revision).bind(&state.form).bind(state.state).bind(state.snooze)
        .bind(&state.detail).bind(state.target.attachment.as_deref()).bind(state.target.manifest.as_deref())
        .bind(state.target.digest.as_deref()).execute(&mut *db).await?;
    state
        .target
        .bind(db, work.project, &request.id, hooks)
        .await?;
    work.emit(
        &request.id,
        event,
        "request",
        request.revision + 1,
        json!({"form_revision":state.form_revision}),
    );
    Ok(())
}
