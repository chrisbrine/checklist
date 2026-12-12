mod creation;
pub(super) use creation::create;
mod dispatch;
use super::*;
use checklist_domain::authority::{Lane, Scopes};
use ring::digest::{SHA256, digest};

fn check_file_proof(
    proof: Option<&VerifiedFiles>,
    empty: bool,
    stage: &str,
    matches: impl FnOnce(&VerifiedFiles) -> bool,
) -> Result<()> {
    match proof {
        None if !empty => Err(Fault::code("FILE_ACCESS_REQUIRED")),
        Some(files) if !matches(files) => Err(Fault::Rule(
            "FILE_ACCESS_REQUIRED",
            json!({"reason":"file_scope_proof_invalid",
                "next_step":format!("Request a fresh proof matching the {stage} batch file scopes.")}),
        )),
        _ => Ok(()),
    }
}

fn digest_value(batch: &Value) -> Result<String> {
    let mut value = batch.as_object().ok_or(Error::Conflict)?.clone();
    value.remove("digest");
    let bytes = serde_jcs::to_vec(&value).map_err(|_| Fault::Store(Error::Conflict))?;
    Ok(digest(&SHA256, &bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn verify_digest(batch: &Value) -> Result<()> {
    let calculated = digest_value(batch)?;
    if batch["digest"].as_str() != Some(calculated.as_str()) {
        return Err(Fault::stale_evidence(
            "digest_mismatch",
            json!({"batch_id":batch["id"],"sha256":batch["digest"]}),
            json!({"sha256":calculated}),
            "Prepare a new batch from current tickets.",
        ));
    }
    Ok(())
}

async fn persist(db: &mut PgConnection, batch: &Value) -> Result<()> {
    let mut details = batch.clone();
    let details_object = details.as_object_mut().ok_or(Error::Conflict)?;
    details_object.remove("members");
    details_object.remove("digest");
    sqlx::query(
        "INSERT INTO checklist.batches(project_id,id,revision,triage_id,phase,policy_revision,
         triage_revision,digest,created_at,details)
         VALUES ($1,$2,1,$3,$4,$5,$6,decode($7,'hex'),($8->>'created_at')::timestamptz,$8)",
    )
    .bind(id(&batch["project_id"])?)
    .bind(id(&batch["id"])?)
    .bind(id(&batch["triage_id"])?)
    .bind(string(&batch["phase"], 20, false)?)
    .bind(integer(&batch["policy_revision"])?)
    .bind(integer(&batch["triage_revision"])?)
    .bind(string(&batch["digest"], 64, false)?)
    .bind(details)
    .execute(&mut *db)
    .await?;
    for (ordinal, member) in batch["members"]
        .as_array()
        .ok_or(Error::Conflict)?
        .iter()
        .enumerate()
    {
        sqlx::query(
            "INSERT INTO checklist.batch_members(project_id,batch_id,ordinal,task_id,expected_revision,snapshot)
             VALUES ($1,$2,$3,$4,$5,$6)",
        )
        .bind(id(&batch["project_id"])?)
        .bind(id(&batch["id"])?)
        .bind(ordinal as i32)
        .bind(id(&member["task_id"])?)
        .bind(integer(&member["task_revision"])?)
        .bind(member)
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

pub(super) async fn claim(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &Value,
    args: &Value,
    subject: &Subject<'_>,
    files: &[Option<&VerifiedFiles>],
) -> Result<TransactionWork<Value>> {
    not_discarded(db, batch).await?;
    verify_digest(batch)?;
    if related(db, batch, "batch_claim").await?.is_some() {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    let historical: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.attempts WHERE project_id=$1 AND details->>'batch_id'=$2)",
    ).bind(&prepared.project).bind(id(&batch["id"])?).fetch_one(&mut *db).await?;
    if historical {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    let requested_policy = integer(&args["policy_revision"])
        .map_err(|_| Fault::Rule("INVALID_INPUT", json!({"field":"policy_revision"})))?;
    let settings = checklist_store_projects::project(db, &prepared.project).await?;
    if requested_policy != integer(&batch["policy_revision"])?
        || settings["policy_revision"] != batch["policy_revision"]
    {
        return Err(Fault::code("POLICY_CHANGED"));
    }
    for member in batch["members"].as_array().ok_or(Error::Conflict)? {
        let task = tickets::raw(db, &prepared.project, id(&member["task_id"])?).await?;
        revision(
            &json!({"expected_revision":member["task_revision"]}),
            integer(&task["revision"])?,
        )?;
        let acceptance = task.get("acceptance_revision").cloned().unwrap_or(json!(1));
        if acceptance != member["acceptance_revision"] {
            return Err(Fault::stale_evidence(
                "acceptance_revision_changed",
                json!({"task_id":member["task_id"],"acceptance_revision":acceptance}),
                json!({"acceptance_revision":member["acceptance_revision"]}),
                "Prepare a new batch with the current acceptance revision.",
            ));
        }
        if batch["phase"] == "review" {
            let target: Option<(i64, String, i64)> = sqlx::query_as(
                "SELECT q.revision::bigint,encode(m.digest,'hex'),m.revision::bigint
                 FROM checklist.review_requests q JOIN checklist.manifests m
                 ON m.project_id=q.project_id AND m.task_id=q.task_id AND m.id=q.manifest_id
                 WHERE q.project_id=$1 AND q.id=$2 AND q.task_id=$3 AND m.id=$4 AND q.gate=$5",
            )
            .bind(&prepared.project)
            .bind(id(&member["review_request_id"])?)
            .bind(id(&member["task_id"])?)
            .bind(id(&member["target_manifest_id"])?)
            .bind(string(&member["gate"], 200, false)?)
            .fetch_optional(&mut *db)
            .await?;
            if target.as_ref().is_none_or(|(request, digest, manifest)| {
                member["review_request_revision"].as_i64() != Some(*request)
                    || member["manifest_revision"].as_i64() != Some(*manifest)
                    || member["manifest_digest"].as_str() != Some(digest)
            }) {
                return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
            }
        }
    }
    dispatch(db, prepared, batch, subject, files).await
}

async fn dispatch(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &Value,
    subject: &Subject<'_>,
    files: &[Option<&VerifiedFiles>],
) -> Result<TransactionWork<Value>> {
    let selected = batch["members"].as_array().ok_or(Error::Conflict)?;
    if !files.is_empty() && files.len() != selected.len() {
        return Err(Fault::code("FILE_ACCESS_REQUIRED"));
    }
    let mut allocated = json!({});
    for member in selected {
        allocated[id(&member["task_id"])?] = json!(new_id());
    }
    let receipt = new_id();
    let mut dispatch = json!({"batch_id":batch["id"],"batch_digest":batch["digest"],
        "attempt_ids":allocated,"principal":actor(subject).principal});
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,family,revision,parent_id,actor,created_at,details)
         VALUES ($1,$2,'batch_claim',1,$3,$4,statement_timestamp(),$5)",
    ).bind(&receipt).bind(&prepared.project).bind(id(&batch["id"])?)
     .bind(actor(subject).principal).bind(&dispatch).execute(&mut *db).await?;
    let dispatcher = dispatch::Dispatch {
        prepared,
        batch,
        subject,
        allocated: &allocated,
    };
    let mut work = TransactionWork::new(context(batch));
    let mut claims = Vec::with_capacity(selected.len());
    for (n, member) in selected.iter().enumerate() {
        let proof = files.get(n).copied().flatten();
        let claimed = dispatcher.claim(db, n, member, proof).await?;
        let (claim, attempt) = dispatcher.finish(db, member, claimed, &mut work).await?;
        dispatch["attempt_ids"][id(&member["task_id"])?] = json!(attempt);
        claims.push(claim);
    }
    sqlx::query("UPDATE checklist.workflow_records SET details=$3 WHERE project_id=$1 AND id=$2")
        .bind(&prepared.project)
        .bind(&receipt)
        .bind(dispatch)
        .execute(&mut *db)
        .await?;
    work.outcome["claim_id"] = json!(receipt);
    work.outcome["digest"] = batch["digest"].clone();
    work.outcome["claims"] = json!(claims);
    work.outcome["triage_effect"] = json!("retained_by_batch_workflow");
    event(
        &mut work,
        batch,
        subject,
        "batch_claimed",
        json!({"batch_id":batch["id"],
        "claim_id":receipt,"attempt_ids":claims.iter().map(|claim| claim["id"].clone()).collect::<Vec<_>>()}),
    )?;
    Ok(work)
}

pub(super) async fn discard(
    db: &mut PgConnection,
    _prepared: &Prepared,
    batch: &Value,
    args: &Value,
    subject: &Subject<'_>,
) -> Result<TransactionWork<Value>> {
    let reason = string(&args["reason"], 16000, false)?.trim();
    let claimed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.workflow_records WHERE project_id=$1 AND family='batch_claim' AND parent_id=$2)
         OR EXISTS(SELECT 1 FROM checklist.attempts WHERE project_id=$1 AND details->>'batch_id'=$2)",
    ).bind(id(&batch["project_id"])?).bind(id(&batch["id"])?).fetch_one(&mut *db).await?;
    if claimed {
        return Err(Fault::code("BATCH_ALREADY_CLAIMED"));
    }
    let mut work = TransactionWork::new(Value::Null);
    if related(db, batch, "batch_disposition").await?.is_none() {
        let author = actor(subject);
        let disposition_id = new_id();
        let now: Value = sqlx::query_scalar("SELECT to_jsonb(statement_timestamp())")
            .fetch_one(&mut *db)
            .await?;
        let disposition = json!({"id":disposition_id,"project_id":batch["project_id"],
            "batch_id":batch["id"],"batch_digest":batch["digest"],
            "triage_id":batch["triage_id"],"disposition":"discarded","actor":author.principal,
            "session_id":if author.proof.is_some() { "human" } else { &author.issuer },
            "reason":reason,"created_at":now,"revision":1});
        sqlx::query(
            "INSERT INTO checklist.workflow_records(id,project_id,family,revision,parent_id,state,actor,created_at,details)
             VALUES ($1,$2,'batch_disposition',1,$3,'discarded',$4,statement_timestamp(),$5)",
        ).bind(disposition_id).bind(id(&batch["project_id"])?).bind(id(&batch["id"])?)
         .bind(&author.principal).bind(&disposition).execute(&mut *db).await?;
        event(&mut work, batch, subject, "batch_discarded", disposition)?;
    }
    work.outcome = projection::project(db, batch).await?;
    Ok(work)
}
