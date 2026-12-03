use super::{messages, *};
use crate::projects::ReadError;
use checklist_domain::{communication::ProtectedNotice, identity::Digest};
use std::collections::{BTreeMap, BTreeSet};

/// Prepared evidence for the exact approval target.
pub(crate) struct ApprovalContext<'a> {
    pub store: &'a crate::Store,
    pub inspected: Option<InspectedAttachment<'a>>,
    pub archives: crate::review::Archives,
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
    async fn bind(
        &self,
        db: &mut PgConnection,
        project: &str,
        request: &str,
        approval: Option<&ApprovalContext<'_>>,
    ) -> Result<(), Fault> {
        if let Some(review) = &self.review {
            let approval = approval.ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))?;
            crate::review::bind_human_gate_with_archives(db, project, request, review, &approval.archives)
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
        crate::review::cancel_human_gate(db, project, &request.id)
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
    crate::projects::revision(args, request.revision)?;
    if request.state != "pending" {
        return Err(Fault::code("REQUEST_CHANGED"));
    }
    if owner.is_some() && matches!(method, "human_request_answer" | "human_request_snooze" | "human_request_cancel") {
        crate::owner_inbox::validate_form(db, work.project, &request.id, args).await.map_err(review_fault)?;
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

    let mut detail = request.details.clone();
    let mut form = request.form.clone();
    let mut form_revision = request.form_revision;
    let mut state = "pending";
    let mut snooze = false;
    let mut target: Target = sqlx::query_as(
        "SELECT target_attachment_id::text AS attachment,target_manifest_id::text AS manifest,
                target_digest::bytea AS digest,NULL::text AS review
         FROM checklist.human_requests WHERE project_id=$1 AND id=$2",
    )
    .bind(work.project)
    .bind(&request.id)
    .fetch_one(&mut *db)
    .await?;
    let event = match method {
        "human_request_cancel" => {
            release(db, work.project, &request, hooks).await?;
            state = "canceled";
            detail["cancellation_reason"] =
                json!(optional_text(args, "reason", 8000)?.unwrap_or_default());
            "human_request_canceled"
        }
        "human_request_snooze" => {
            snooze = flag(args, "snoozed", true)?;
            "human_request_visibility_changed"
        }
        "human_request_revise" => {
            let patch = args["patch"]
                .as_object()
                .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
            if patch.is_empty() || !patch.keys().all(|key| FORM_FIELDS.contains(&key.as_str())) {
                return Err(Fault::code("INVALID_INPUT"));
            }
            let mut old = form.clone();
            old["form_revision"] = json!(form_revision);
            old["form_identity"] = detail["form_identity"].clone();
            old["reason"] = json!(optional_text(args, "reason", 8000)?.unwrap_or_default());
            old["replaced_at"] = json!(time::OffsetDateTime::now_utc().unix_timestamp());
            let mut history = detail["form_history"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            history.push(old);
            detail["form_history"] = json!(history);
            form = build_form(form, &args["patch"])?;
            let task = request
                .task
                .as_deref()
                .ok_or_else(|| Fault::code("NOT_FOUND"))?;
            messages::ticket(db, work.project, task).await?;
            release(db, work.project, &request, hooks).await?;
            let patched_target = [
                "target_attachment_id",
                "target_manifest_id",
                "review_request_id",
            ]
            .iter()
            .any(|key| patch.contains_key(*key));
            if patched_target {
                for key in ["review_request_id", "target_manifest_id"] {
                    if !patch.contains_key(key) {
                        form.as_object_mut().ok_or(Error::Conflict)?.remove(key);
                    }
                }
            }
            target = bind_target(db, work.project, task, &form).await?;
            for key in [
                "review_request_id",
                "approval_question_id",
                "gate_outcome",
                "gate_verdict_id",
            ] {
                detail.as_object_mut().ok_or(Error::Conflict)?.remove(key);
            }
            check_blocking(db, work.project, task, Some(&request.id), &form).await?;
            form_revision += 1;
            detail["form_identity"] = json!(form_identity(&form)?);
            "human_request_revised"
        }
        _ => return Err(Fault::code("METHOD_NOT_FOUND")),
    };
    sqlx::query("UPDATE checklist.human_requests SET revision=revision+1,form_revision=$3,form=$4,state=$5,
                  owner_snoozed=$6,blocking=($4::jsonb->>'blocking')::boolean,details=$7,updated_at=clock_timestamp(),
                  target_attachment_id=$8,target_manifest_id=$9,target_digest=$10
                 WHERE project_id=$1 AND id=$2")
        .bind(work.project).bind(&request.id).bind(form_revision).bind(form).bind(state).bind(snooze)
        .bind(detail).bind(target.attachment.as_deref()).bind(target.manifest.as_deref())
        .bind(target.digest.as_deref()).execute(&mut *db).await?;
    target.bind(db, work.project, &request.id, hooks).await?;
    work.emit(
        &request.id,
        event,
        "request",
        request.revision + 1,
        json!({"form_revision":form_revision}),
    );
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
    check_blocking(db, work.project, task, None, &form).await?;
    crate::base::lock_record_order(db).await?;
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

fn form_identity(form: &Value) -> Result<String, Fault> {
    Ok(Digest::canonical(form)?.to_string())
}

fn entry_array<'a>(
    value: &'a Value,
    key: &str,
    id_key: &str,
    limit: usize,
) -> Result<Vec<&'a Value>, Fault> {
    match value.get(key) {
        None => Ok(Vec::new()),
        Some(items) => {
            let items = items
                .as_array()
                .filter(|items| items.len() <= limit)
                .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
            let mut seen = BTreeSet::new();
            for item in items {
                if !seen.insert(required_id(item, id_key)?) {
                    return Err(Fault::code("INVALID_INPUT"));
                }
            }
            Ok(items.iter().collect())
        }
    }
}

fn build_form(mut form: Value, patch: &Value) -> Result<Value, Fault> {
    for key in FORM_FIELDS {
        if let Some(value) = patch.get(key) {
            if *key == "target_attachment_id" && (value.is_null() || value == "") {
                if let Some(form) = form.as_object_mut() {
                    form.remove(*key);
                }
            } else {
                form[*key] = value.clone();
            }
        }
    }
    required_text(&form, "title", 4000)?;
    optional_text(&form, "explanation", 16000)?;
    flag(&form, "blocking", true)?;
    if let Some(command) = form.get("command") {
        validate_instruction(command)?;
    }
    let questions = entry_array(&form, "questions", "id", 30)?;
    let files = entry_array(&form, "file_requests", "id", 30)?;
    if questions.is_empty() && files.is_empty() {
        return Err(Fault::code("INVALID_INPUT"));
    }
    for question in questions {
        required_text(question, "prompt", 4000)?;
        let kind = optional_text(question, "type", 32)?.unwrap_or("text");
        if !matches!(kind, "text" | "choice" | "approval" | "check") {
            return Err(Fault::code("INVALID_INPUT"));
        }
        flag(question, "required", true)?;
        flag(question, "multiple", false)?;
        let custom = flag(question, "allow_custom", false)?;
        if kind == "choice" {
            let options = entry_array(question, "options", "id", 100)?;
            if options.is_empty() && !custom {
                return Err(Fault::code("INVALID_INPUT"));
            }
            for option in options {
                required_text(option, "label", 4000)?;
            }
        }
        if let Some(command) = question.get("command") {
            validate_instruction(command)?;
        }
    }
    for file in files {
        required_text(file, "prompt", 4000)?;
        flag(file, "required", true)?;
        flag(file, "multiple", false)?;
        flag(file, "optional_explanation", false)?;
        let kind = optional_text(file, "kind", 32)?
            .or(optional_text(file, "selection", 32)?)
            .unwrap_or("either");
        if !matches!(kind, "file" | "directory" | "either") {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    Ok(form)
}

fn validate_instruction(command: &Value) -> Result<(), Fault> {
    required_text(command, "text", 16000)?;
    for field in ["working_directory", "expected_result", "label"] {
        optional_text(command, field, 4000)?;
    }
    Ok(())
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

fn normalize(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

async fn covered_answers(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    form: &Value,
    args: &Value,
) -> Result<Value, Fault> {
    let current = entry_array(form, "questions", "id", 30)?;
    let texts: BTreeSet<_> = std::iter::once(normalize(&form["title"]))
        .chain(current.iter().map(|q| normalize(&q["prompt"])))
        .collect();
    let approval = current.iter().any(|q| q["type"] == "approval");
    #[derive(sqlx::FromRow)]
    struct PriorAnswer {
        request: String,
        id: String,
        task: Option<String>,
        created_at: time::OffsetDateTime,
        form: Option<Value>,
        answers: Option<Value>,
    }
    const CHUNK: usize = 128;
    let mut matches = Vec::new();
    let mut after: Option<(time::OffsetDateTime, String)> = None;
    loop {
        let page: Vec<PriorAnswer> = sqlx::query_as(
            "WITH page AS MATERIALIZED (
               SELECT rr.request_id,rr.id,rr.created_at,rr.form_revision,rr.payload->'answers' AS answers
               FROM checklist.request_responses rr
               WHERE rr.project_id=$1 AND rr.origin IN ('owner_verified','legacy_human')
                 AND rr.payload->>'action' IN ('send','answered')
                 AND ($2::timestamptz IS NULL OR (rr.created_at,rr.id)>($2,$3))
               ORDER BY rr.created_at,rr.id LIMIT $4
             )
             SELECT rr.request_id::text AS request,rr.id::text,r.task_id::text AS task,rr.created_at,
                CASE WHEN rr.form_revision=r.form_revision THEN
                  jsonb_build_object('title',r.form->'title','questions',r.form->'questions')
                ELSE history.form END AS form,rr.answers
             FROM page rr JOIN checklist.human_requests r ON r.project_id=$1 AND r.id=rr.request_id
             LEFT JOIN LATERAL (
               SELECT jsonb_build_object('title',historical.value->'title','questions',historical.value->'questions') AS form
               FROM jsonb_array_elements(CASE
                 WHEN jsonb_typeof(r.details->'form_history')='array' THEN r.details->'form_history'
                 ELSE '[]'::jsonb END) AS historical(value)
               WHERE rr.form_revision<>r.form_revision
                 AND historical.value->'form_revision'=to_jsonb(rr.form_revision::bigint)
               LIMIT 1
             ) history ON true ORDER BY rr.created_at,rr.id",
        )
        .bind(project)
        .bind(after.as_ref().map(|(created, _)| *created))
        .bind(after.as_ref().map(|(_, id)| id))
        .bind(CHUNK as i64)
        .fetch_all(&mut *db)
        .await?;
        let more = page.len() == CHUNK;
        for PriorAnswer {
            request,
            id,
            task: old_task,
            created_at,
            form: old,
            answers,
        } in page
        {
            after = Some((created_at, id.clone()));
            let (Some(old), Some(Value::Array(answers))) = (old, answers) else {
                continue;
            };
            let title = texts.contains(&normalize(&old["title"]));
            let Some(questions) = old["questions"].as_array() else {
                continue;
            };
            let matching: Vec<_> = questions
                .iter()
                .filter(|q| {
                    let answered = answers
                        .iter()
                        .any(|a| a["question_id"] == q["id"] && a["result"] != "not_checked");
                    answered
                        && (title
                            || texts.contains(&normalize(&q["prompt"]))
                            || (approval
                                && q["type"] == "approval"
                                && old_task.as_deref() == Some(task)))
                })
                .collect();
            if !matching.is_empty() {
                matches.push(json!({"request_id":request,"answer_id":id,"task_id":old_task,"title":old["title"],
                    "matching_question_text":matching.iter().filter_map(|q|q["prompt"].as_str()).collect::<Vec<_>>().join("; "),
                    "answers":answers.iter().filter(|a|matching.iter().any(|q|q["id"]==a["question_id"])).collect::<Vec<_>>()}));
            }
        }
        if !more {
            break;
        }
    }
    if args.get("supersedes_answer_id").is_some() || args.get("supersede_reason").is_some() {
        let id = required_id(args, "supersedes_answer_id")?;
        let reason = required_text(args, "supersede_reason", 4000)?;
        if !matches
            .iter()
            .any(|m| m["request_id"] == id || m["answer_id"] == id)
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        return Ok(json!({"supersedes_answer_id":id,"supersede_reason":reason}));
    }
    if matches.is_empty() {
        Ok(json!({}))
    } else {
        Err(Fault::Rule(
            "COVERED_BY_EARLIER_ANSWER",
            json!({"matches":matches}),
        ))
    }
}

fn answer_text<'a>(entry: &'a Value, keys: &[&str], limit: usize) -> Result<&'a str, Fault> {
    for key in keys {
        if let Some(value) = optional_text(entry, key, limit)? {
            return Ok(value);
        }
    }
    Ok("")
}

fn validated_answers(form: &Value, args: &Value, complete: bool) -> Result<Vec<Value>, Fault> {
    let input = entry_array(args, "answers", "question_id", 30)?;
    let by_id: BTreeMap<_, _> = input
        .iter()
        .map(|item| (item["question_id"].as_str().unwrap(), *item))
        .collect();
    let questions = entry_array(form, "questions", "id", 30)?;
    if by_id
        .keys()
        .any(|id| !questions.iter().any(|q| q["id"] == *id))
    {
        return Err(Fault::code("REQUEST_CHANGED"));
    }
    let mut result = Vec::new();
    for q in questions {
        let qid = q["id"].as_str().unwrap();
        let incomplete = || Fault::Rule("ANSWER_INCOMPLETE", json!({"question_id":qid}));
        let Some(answer) = by_id.get(qid) else {
            if complete && flag(q, "required", true)? {
                return Err(incomplete());
            }
            continue;
        };
        let kind = q["type"].as_str().unwrap_or("text");
        if let Some(claimed) = answer.get("type")
            && claimed != kind
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let allowed: &[&str] = match kind {
            "text" => &["question_id", "type", "text", "value"],
            "choice" => &["question_id", "type", "option_ids", "value", "custom_text"],
            _ => &["question_id", "type", "result", "value"],
        };
        if !answer
            .as_object()
            .is_some_and(|a| a.keys().all(|k| allowed.contains(&k.as_str())))
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let normalized = match kind {
            "text" => {
                let text = answer_text(answer, &["text", "value"], 16000)?;
                if text.trim().is_empty() {
                    return Err(incomplete());
                }
                json!({"question_id":qid,"text":text})
            }
            "choice" => {
                let value = answer_text(answer, &["value"], 4000)?;
                let custom = answer_text(answer, &["custom_text"], 16000)?;
                let options = entry_array(q, "options", "id", 100)?;
                let choices: Vec<&str> = match answer.get("option_ids") {
                    Some(ids) => ids
                        .as_array()
                        .and_then(|ids| ids.iter().map(Value::as_str).collect())
                        .ok_or_else(|| Fault::code("INVALID_INPUT"))?,
                    None if !value.is_empty() => vec![value],
                    None => Vec::new(),
                };
                let custom_present = !custom.trim().is_empty();
                if choices.iter().collect::<BTreeSet<_>>().len() != choices.len()
                    || !choices
                        .iter()
                        .all(|id| options.iter().any(|q| q["id"] == *id))
                    || choices.len() + usize::from(custom_present)
                        > if flag(q, "multiple", false)? { 100 } else { 1 }
                    || choices.is_empty() && !custom_present
                    || !custom.is_empty() && (!flag(q, "allow_custom", false)? || !custom_present)
                {
                    return Err(incomplete());
                }
                json!({"question_id":qid,"option_ids":choices,"custom_text":custom})
            }
            _ => {
                let state = answer_text(answer, &["result", "value"], 100)?;
                let allowed = if kind == "approval" {
                    ["approved", "changes_requested", "declined", "not_checked"]
                } else {
                    ["passed", "failed", "declined", "not_checked"]
                };
                if !allowed.contains(&state)
                    || complete
                        && state == "not_checked"
                        && answer_text(args, &["explanation"], 16000)?
                            .trim()
                            .is_empty()
                {
                    return Err(incomplete());
                }
                json!({"question_id":qid,"result":state})
            }
        };
        result.push(normalized);
    }
    Ok(result)
}

async fn answer(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    request: &Request,
    args: &Value,
    owner: Option<&VerifiedOwner>,
    hooks: Option<&ApprovalContext<'_>>,
) -> Result<Value, Fault> {
    let owner = owner.ok_or_else(|| Fault::code("HUMAN_CHANNEL_REQUIRED"))?;
    let proof = owner.proof_id();
    let action = optional_text(args, "response", 32)?
        .or(optional_text(args, "action", 32)?)
        .unwrap_or("answered");
    if !matches!(
        action,
        "answered" | "send" | "clarification" | "clarify" | "cannot_do"
    ) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let current_identity = form_identity(&request.form)?;
    if optional_text(args, "form_identity", 128)?.is_some_and(|s| s != current_identity) {
        return Err(Fault::code("REQUEST_CHANGED"));
    }
    let is_answer = matches!(action, "answered" | "send");
    let partial = flag(args, "partial", false)?;
    if partial && !is_answer {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let requires_complete = is_answer && !partial;
    let explanation = answer_text(args, &["explanation"], 16000)?;
    if !is_answer && explanation.trim().is_empty() {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let answers = validated_answers(&request.form, args, requires_complete)?;
    let not_checked = answers.iter().any(|a| a["result"] == "not_checked");
    if is_answer && not_checked && explanation.trim().is_empty() {
        return Err(Fault::code("ANSWER_INCOMPLETE"));
    }
    let complete = requires_complete && !not_checked;
    let task = request
        .task
        .as_deref()
        .ok_or_else(|| Fault::code("NOT_FOUND"))?;
    let ticket = messages::ticket(db, work.project, task).await?;
    let files = validated_files(db, work, task, &request.form, args, requires_complete).await?;
    if partial && answers.is_empty() && files.is_empty() && explanation.trim().is_empty() {
        return Err(Fault::code("ANSWER_INCOMPLETE"));
    }
    let mut verified_digest = None;
    if complete && let Some(attachment) = request.form["target_attachment_id"].as_str() {
        let expected: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT target_digest::bytea FROM checklist.human_requests WHERE project_id=$1 AND id=$2",
        ).bind(work.project).bind(&request.id).fetch_one(&mut *db).await?;
        let expected = expected.ok_or_else(|| Fault::code("TARGET_CHANGED"))?;
        let digest = Digest::from_slice(&expected)?.to_string();
        if args["target_sha256"].as_str() != Some(digest.as_str())
            || attachment_digest(db, work.project, task, attachment).await?.as_deref()
                != Some(expected.as_slice())
        {
            return Err(Fault::code("TARGET_CHANGED"));
        }
        hooks
            .and_then(|hooks| hooks.inspected.as_ref())
            .filter(|proof| {
                proof.project == work.project
                    && proof.task == task
                    && proof.attachment == attachment
                    && expected == proof.digest
            })
            .ok_or_else(|| Fault::code("EVIDENCE_STALE"))?;
        verified_digest = Some(digest);
    }
    if complete {
        crate::owner_inbox::validate_review_answer(db, work.project, &request.id, args)
            .await.map_err(review_fault)?;
    }
    let response = Uuid::new_v4().to_string();
    let payload = json!({"source_session_id":"human","source_authorization_generation":"human","author_display":"You",
        "form_identity":current_identity,"answers":answers,"files":files,"explanation":explanation,
        "action":action,"complete":complete,"target_sha256":verified_digest});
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
    let body = format!(
        "Ticket metadata: {}. Human response saved for form {}: {}. {}",
        ticket["key"].as_str().unwrap_or_default(),
        request.form_revision,
        action,
        explanation
    );
    let note = messages::protected_note(db,work,task,&body,ProtectedNotice::HumanAnswer,
        json!({"human_request_id":request.id,"human_response_id":response,"form_revision":request.form_revision}),
        request.session.as_deref().zip(request.generation)).await?;
    let gate = if complete && request.details["review_request_id"].is_string() {
        let hooks = hooks.ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))?;
        let decision = crate::review::apply_human_answer_with_context(
            db,
            work.project,
            &request.id,
            &response,
            owner,
            crate::review::HumanAnswerContext {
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

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectedObject {
    object_id: Uuid,
    object_version: i64,
    sha256: Digest,
}

async fn validated_files(
    db: &mut PgConnection,
    work: &Write<'_>,
    task: &str,
    form: &Value,
    args: &Value,
    requires_complete: bool,
) -> Result<Vec<Value>, Fault> {
    let files = entry_array(args, "files", "file_request_id", 30)?;
    let specs = entry_array(form, "file_requests", "id", 30)?;
    if requires_complete
        && let Some(missing) = specs.iter().find(|spec| {
            spec["required"] != false && !files.iter().any(|file| file["file_request_id"] == spec["id"])
        })
    {
        return Err(Fault::Rule("ANSWER_INCOMPLETE", json!({"file_request_id":missing["id"]})));
    }
    let mut selected_objects = BTreeMap::new();
    for file in &files {
        let spec = specs.iter().find(|spec| spec["id"] == file["file_request_id"])
            .ok_or_else(|| Fault::code("REQUEST_CHANGED"))?;
        let kind = spec["kind"].as_str().or_else(|| spec["selection"].as_str());
        if kind == Some("directory") || file.get("object_refs").is_none() {
            return Err(Fault::code("FILE_ACCESS_REQUIRED"));
        }
        if file.as_object().is_none_or(|fields| fields.len() != 2) {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let limit = if spec["multiple"] == true { 100 } else { 1 };
        let refs = file["object_refs"].as_array().filter(|refs| (1..=limit).contains(&refs.len()))
            .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
        let mut seen = BTreeSet::new();
        for selected in refs {
            let selected: SelectedObject = serde_json::from_value(selected.clone())
                .map_err(|_| Fault::code("INVALID_INPUT"))?;
            if selected.object_version <= 0 || !seen.insert(selected.object_id) {
                return Err(Fault::code("INVALID_INPUT"));
            }
            let expected = (selected.object_version, selected.sha256);
            if selected_objects.insert(selected.object_id, expected).is_some_and(|prior| prior != expected) {
                return Err(Fault::code("FILE_ACCESS_REQUIRED"));
            }
        }
    }
    if !selected_objects.is_empty() {
        let mut ids = Vec::with_capacity(selected_objects.len());
        let mut versions = Vec::with_capacity(selected_objects.len());
        let mut digests = Vec::with_capacity(selected_objects.len());
        for (id, (version, digest)) in selected_objects {
            ids.push(id);
            versions.push(version);
            digests.push(digest.as_bytes().to_vec());
        }
        let current: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT id) FROM (
               SELECT o.id FROM unnest($1::uuid[],$2::bigint[],$3::bytea[]) selected(id,version,digest)
               JOIN checklist.objects o ON (o.id,o.object_version,o.sha256)=(selected.id,selected.version,selected.digest)
               JOIN checklist.uploads u ON u.object_id=o.id
               JOIN checklist.object_references r ON r.object_id=o.id AND r.project_id=o.project_id
                 AND r.ticket_id=o.ticket_id AND r.ref_kind='attachment' AND r.representation='original'
               WHERE o.project_id=$4 AND o.ticket_id=$5 AND u.principal=$6 AND u.state='published'
                 AND r.active AND o.kind='attachment' AND o.bucket_role='managed' AND o.state='available'
               ORDER BY o.id,u.id,r.ref_id FOR SHARE OF o,u,r
             ) matched",
        ).bind(&ids).bind(versions).bind(digests).bind(work.project).bind(task).bind(&work.actor.principal)
            .fetch_one(&mut *db).await?;
        if current != ids.len() as i64 {
            return Err(Fault::code("FILE_ACCESS_REQUIRED"));
        }
    }
    Ok(files.into_iter().cloned().collect())
}
