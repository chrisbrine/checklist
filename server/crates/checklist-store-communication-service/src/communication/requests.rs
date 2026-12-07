mod forms;
mod revision;
use forms::{build_form, covered_answers, form_identity};
mod answers;
use super::{messages, *};
use answers::answer;
use checklist_domain::{communication::ProtectedNotice, identity::Digest};
use checklist_store_projects::ReadError;
use std::collections::{BTreeMap, BTreeSet};

/// Prepared evidence for the exact approval target.
pub struct ApprovalContext<'a> {
    pub store: &'a DirectionProof<'a>,
    pub inspected: Option<InspectedAttachment<'a>>,
    pub archives: checklist_store_review_mutations::review::Archives,
}

/// Internal proof from the trusted exact-object preparation path.
pub struct InspectedAttachment<'a> {
    pub project: &'a str,
    pub task: &'a str,
    pub attachment: &'a str,
    pub digest: &'a [u8],
}

fn review_fault(error: ReadError) -> Fault {
    match error {
        ReadError::Rule(code, details) => Fault::Rule(code, details),
        ReadError::Auth(error) => Fault::Store(error.into()),
    }
}

#[derive(Default, sqlx::FromRow)]
struct Target {
    attachment: Option<String>,
    manifest: Option<String>,
    review: Option<String>,
    digest: Option<Vec<u8>>,
}

impl Target {
    async fn capture_inspection(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
    ) -> Result<Value, Fault> {
        let snapshot = self.recorded_inspection()?;
        if snapshot.is_null() {
            return Ok(snapshot);
        }
        let mut exact = checklist_store_projects::inspection_snapshot::capture(
            db,
            project,
            task,
            &json!([snapshot]),
        )
        .await?;
        Ok(exact.pop().unwrap_or(snapshot))
    }

    fn recorded_inspection(&self) -> Result<Value, Error> {
        let Some((attachment, digest)) = self.attachment.as_ref().zip(self.digest.as_deref())
        else {
            return Ok(Value::Null);
        };
        Ok(json!({"artifact_id":attachment,"name":attachment,
            "sha256":Digest::from_slice(digest).map_err(|_| Error::Conflict)?}))
    }

    async fn bind(
        &self,
        db: &mut PgConnection,
        project: &str,
        request: &str,
        approval: Option<&ApprovalContext<'_>>,
    ) -> Result<(), Fault> {
        if let Some(review) = &self.review {
            let approval = approval.ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))?;
            checklist_store_review_mutations::review::bind_human_gate_with_archives(
                db,
                project,
                request,
                review,
                &approval.archives,
            )
            .await
            .map_err(review_fault)?;
        }
        Ok(())
    }
}

async fn release(
    db: &mut PgConnection,
    project: &str,
    request: &Request,
    approval: Option<&ApprovalContext<'_>>,
) -> Result<(), Fault> {
    if request.details["review_request_id"].is_string() {
        approval.ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))?;
        checklist_store_review_mutations::review::cancel_human_gate(db, project, &request.id)
            .await
            .map_err(review_fault)?;
    }
    Ok(())
}

const FORM_FIELDS: &[&str] = &[
    "title",
    "explanation",
    "questions",
    "file_requests",
    "blocking",
    "command",
    "target_attachment_id",
    "review_request_id",
    "target_manifest_id",
];

#[derive(sqlx::FromRow)]
struct Request {
    id: String,
    task: Option<String>,
    session: Option<String>,
    generation: Option<i64>,
    revision: i64,
    form_revision: i64,
    form: Value,
    details: Value,
    state: String,
}

async fn request_row(
    db: &mut PgConnection,
    project: &str,
    request: &str,
    lock: bool,
) -> Result<Request, Fault> {
    let clause = if lock { " FOR UPDATE" } else { "" };
    let query = format!("SELECT id::text,task_id::text AS task,requester_session_id::text AS session,
        requester_generation::bigint AS generation,revision::bigint,form_revision::bigint,form,details,state
        FROM checklist.human_requests WHERE project_id=$1 AND id=$2{clause}");
    sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(project)
        .bind(request)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| Fault::code("NOT_FOUND"))
}

pub(super) async fn view(
    db: &mut PgConnection,
    project: &str,
    request: &str,
) -> Result<Value, Fault> {
    let query = "SELECT r.form || r.details || jsonb_build_object('id',r.id,'project_id',r.project_id,
        'task_id',r.task_id,'revision',r.revision,'form_revision',r.form_revision,'state',r.state,'blocking',r.blocking,
        'owner_snoozed',r.owner_snoozed,'requester',r.requester_label,
        'requester_session_id',r.requester_session_id,'requester_authorization_generation',r.requester_generation::text,
        'target_sha256',CASE WHEN r.target_digest IS NULL THEN NULL ELSE encode(r.target_digest,'hex') END,
        'created_at',r.created_at,'responses',COALESCE((
           SELECT jsonb_agg(rr.payload || jsonb_build_object('id',rr.id,'form_revision',rr.form_revision,
                'origin',CASE WHEN rr.origin IN ('owner_verified','legacy_human') THEN 'human_ui' ELSE 'historical' END,
                'created_at',rr.created_at)
             ORDER BY rr.created_at,rr.id) FROM checklist.request_responses rr
              WHERE rr.project_id=r.project_id AND rr.request_id=r.id),'[]'::jsonb))
        FROM checklist.human_requests r WHERE r.project_id=$1 AND r.id=$2";
    sqlx::query_scalar(query)
        .bind(project)
        .bind(request)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| Fault::code("NOT_FOUND"))
}

pub(super) async fn apply(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    method: &str,
    args: &Value,
    owner: Option<&VerifiedOwner>,
    hooks: Option<&ApprovalContext<'_>>,
) -> Result<Value, Fault> {
    if method == "human_request_create" {
        return create(db, work, args, hooks).await;
    }
    let request = request_row(db, work.project, required_id(args, "request_id")?, true).await?;
    checklist_store_projects::revision(args, request.revision)?;
    if request.state != "pending" {
        return Err(Fault::code("REQUEST_CHANGED"));
    }
    if owner.is_some()
        && matches!(
            method,
            "human_request_answer" | "human_request_snooze" | "human_request_cancel"
        )
    {
        checklist_store_owner::request_detail::validate_form(db, work.project, &request.id, args)
            .await
            .map_err(review_fault)?;
    }
    if method == "human_request_answer" {
        return answer(db, work, &request, args, owner, hooks).await;
    }
    if method == "human_request_snooze" {
        work.settings_edit(db).await?;
    } else if work.actor.proof.is_none() {
        let (session, generation) = work.actor.worker()?;
        if request.session.as_deref() != Some(session) || request.generation != Some(generation) {
            return Err(Fault::code("FORBIDDEN"));
        }
    }

    let mut change = revision::prepare(db, work.project, &request).await?;
    let event = revision::change(
        db,
        work,
        revision::Change {
            method,
            args,
            request: &request,
            hooks,
        },
        &mut change,
    )
    .await?;
    revision::persist(db, work, &request, &change, event, hooks).await?;
    view(db, work.project, &request.id).await
}

async fn create(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    args: &Value,
    hooks: Option<&ApprovalContext<'_>>,
) -> Result<Value, Fault> {
    let (session, generation) = work.actor.worker()?;
    let task = required_id(args, "task_id")?;
    messages::ticket(db, work.project, task).await?;
    let request = Uuid::new_v4().to_string();
    let form = build_form(
        json!({"title":"Needs your input","questions":[],"file_requests":[],"blocking":true}),
        args,
    )?;
    let target = bind_target(db, work.project, task, &form).await?;
    let mut detail = covered_answers(db, work.project, task, &form, args).await?;
    detail["form_identity"] = json!(form_identity(&form)?);
    detail["target_inspection"] = target.capture_inspection(db, work.project, task).await?;
    check_blocking(db, work.project, task, None, &form).await?;
    checklist_store_core::lock_record_order(db).await?;
    sqlx::query("INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
                   requester_session_id,requester_generation,form_revision,blocking,state,created_at,form,details,
                   target_attachment_id,target_manifest_id,target_digest)
                VALUES($1,$2,1,$3,'worker',$4,$5,$6,1,$7,'pending',clock_timestamp(),$8,$9,$10,$11,$12)")
        .bind(work.project).bind(&request).bind(task).bind(&work.actor.principal).bind(session).bind(generation)
        .bind(form["blocking"].as_bool()).bind(&form).bind(detail)
        .bind(target.attachment.as_deref()).bind(target.manifest.as_deref())
        .bind(target.digest.as_deref()).execute(&mut *db).await?;
    target.bind(db, work.project, &request, hooks).await?;
    work.emit(
        &request,
        "human_request_created",
        "request",
        1,
        json!({"request_id":request,"task_id":task,"form_revision":1}),
    );
    view(db, work.project, &request).await
}

async fn check_blocking(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    existing: Option<&str>,
    form: &Value,
) -> Result<(), Fault> {
    if form["blocking"] != true {
        return Ok(());
    }
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM checklist.human_requests WHERE project_id=$1 AND task_id=$2
           AND blocking AND state='pending' AND id IS DISTINCT FROM $3)",
    )
    .bind(project)
    .bind(task)
    .bind(existing)
    .fetch_one(db)
    .await?;
    if found {
        Err(Fault::code("BLOCKING_REQUEST_EXISTS"))
    } else {
        Ok(())
    }
}

async fn bind_target(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    form: &Value,
) -> Result<Target, Fault> {
    let requested_review = optional_id(form, "review_request_id")?;
    let requested_manifest = optional_id(form, "target_manifest_id")?;
    let attachment = optional_id(form, "target_attachment_id")?;
    let approvals = form["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|q| q["type"] == "approval")
        .count();
    let mut target = Target {
        attachment: attachment.map(str::to_owned),
        ..Target::default()
    };
    if let Some(attachment) = attachment {
        target.digest = attachment_digest(db, project, task, attachment).await?;
        if target.digest.is_none() {
            return Err(Fault::code("TARGET_CHANGED"));
        }
    }
    if requested_review.is_some()
        || requested_manifest.is_some()
        || (approvals != 0 && attachment.is_some())
    {
        let mut matches: Vec<(String, String)> = sqlx::query_as(
            "SELECT r.id::text,r.manifest_id::text FROM checklist.review_requests r
             JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.task_id
               AND t.current_manifest_id=r.manifest_id
             WHERE r.project_id=$1 AND r.task_id=$2 AND r.state='queued' AND r.gate='human_approval'
               AND ($3::text IS NULL OR r.id=$3) AND ($4::text IS NULL OR r.manifest_id=$4)
             LIMIT 2",
        )
        .bind(project)
        .bind(task)
        .bind(requested_review)
        .bind(requested_manifest)
        .fetch_all(db)
        .await?;
        if matches.len() == 1 {
            if approvals != 1 || attachment.is_none() {
                return Err(Fault::code("INVALID_INPUT"));
            }
            let (review, manifest) = matches.pop().expect("exactly one eligible target");
            target.review = Some(review);
            target.manifest = Some(manifest);
        } else if requested_review.is_some() || requested_manifest.is_some() {
            return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
        }
    }
    Ok(target)
}

async fn attachment_digest(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    attachment: &str,
) -> Result<Option<Vec<u8>>, Fault> {
    Ok(sqlx::query_scalar::<_,Option<Vec<u8>>>(
        "SELECT sha256::bytea FROM checklist.attachments
         WHERE project_id=$1 AND task_id=$2 AND id=$3 AND mode='managed' AND availability='available' FOR SHARE",
    ).bind(project).bind(task).bind(attachment).fetch_optional(db).await?.flatten())
}

fn remember_form(
    detail: &mut Value,
    form: &Value,
    revision: i64,
    target: &Target,
    args: &Value,
) -> Result<(), Fault> {
    let mut old = form.clone();
    old["target_inspection"] = match detail.get("target_inspection") {
        Some(recorded) => recorded.clone(),
        None => target.recorded_inspection()?,
    };
    old["form_revision"] = json!(revision);
    old["form_identity"] = detail["form_identity"].clone();
    old["reason"] = json!(optional_text(args, "reason", 8000)?.unwrap_or_default());
    old["replaced_at"] = json!(time::OffsetDateTime::now_utc().unix_timestamp());
    let mut history = detail["form_history"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    history.push(old);
    detail["form_history"] = json!(history);

    Ok(())
}
