use super::{
    BTreeSet, Fault, PgConnection, ReadError, Result, Subject, TransactionWork, Value, actor,
    authority, continuation, id, json, projection, review,
};

/// Strip ephemeral tokens before saving a command or operation result.
pub fn redact_claims(value: &Value) -> Value {
    let mut result = value.clone();
    if let Some(claims) = result["claims"].as_array_mut() {
        for claim in claims.iter_mut().filter_map(Value::as_object_mut) {
            claim.remove("claim_token");
        }
    }
    result
}

/// Replay rotates only the original still-live, still-authorized claims. It
/// never dispatches again and never restores authority for ended members.
pub async fn replay_claims(
    db: &mut PgConnection,
    project: &str,
    value: &Value,
    subject: &Subject<'_>,
) -> std::result::Result<Value, ReadError> {
    let mut result = redact_claims(value);
    let batch = load(db, project, id(&value["batch_id"])?)
        .await
        .map_err(ReadError::from)?;
    let dispatch = related(db, &batch, "batch_claim").await?;
    let selected = replayable_members(&result, &batch, dispatch.as_ref())?;
    for (index, attempt) in selected {
        if let Some(token) =
            authority::rotate_replayed_claim(db, project, &attempt, subject).await?
        {
            result["claims"][index]["claim_token"] = json!(token);
        }
    }
    Ok(result)
}

fn replayable_members(
    result: &Value,
    batch: &Value,
    dispatch: Option<&Value>,
) -> std::result::Result<Vec<(usize, String)>, ReadError> {
    let Some(claims) = result["claims"].as_array() else {
        return Ok(Vec::new());
    };
    let mut selected = Vec::new();
    for (index, claim) in claims.iter().enumerate() {
        let attempt = id(&claim["id"])?;
        let task = id(&claim["task_id"])?;
        if dispatch.is_some_and(|dispatch| {
            dispatch["batch_digest"] == batch["digest"]
                && dispatch["attempt_ids"][task].as_str() == Some(attempt)
        }) {
            selected.push((index, attempt.to_owned()));
        }
    }
    Ok(selected)
}

pub(super) fn push_unique_task(tasks: &mut Vec<String>, task: String) {
    if !tasks.contains(&task) {
        tasks.push(task);
    }
}

pub(super) async fn load(db: &mut PgConnection, project: &str, batch: &str) -> Result<Value> {
    sqlx::query_scalar(
        "SELECT b.details || jsonb_build_object('id',b.id,'project_id',b.project_id,
         'revision',b.revision,'phase',b.phase,'policy_revision',b.policy_revision,
         'triage_id',b.triage_id,'triage_revision',b.triage_revision,'digest',encode(b.digest,'hex'),
         'members',COALESCE((SELECT jsonb_agg(m.snapshot ORDER BY m.ordinal)
           FROM checklist.batch_members m WHERE m.project_id=b.project_id AND m.batch_id=b.id),'[]'::jsonb))
         FROM checklist.batches b WHERE b.project_id=$1 AND b.id=$2",
    )
    .bind(project)
    .bind(batch)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Fault::code("NOT_FOUND"))
}

pub(super) async fn related(
    db: &mut PgConnection,
    batch: &Value,
    family: &str,
) -> Result<Option<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT details || jsonb_build_object('id',id,'project_id',project_id,'revision',revision,
         'created_at',created_at) FROM checklist.workflow_records
         WHERE project_id=$1 AND family=$2 AND parent_id=$3 ORDER BY id LIMIT 1",
    )
    .bind(id(&batch["project_id"])?)
    .bind(family)
    .bind(id(&batch["id"])?)
    .fetch_optional(db)
    .await?)
}

pub(super) async fn not_discarded(db: &mut PgConnection, batch: &Value) -> Result<()> {
    if let Some(disposition) = related(db, batch, "batch_disposition").await? {
        return Err(Fault::Rule("BATCH_DISCARDED", disposition));
    }
    Ok(())
}

pub async fn source_selections(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> Result<Vec<(String, String, String)>> {
    if method == "batch_complete_passing" {
        let manifests = completion_manifests(db, project, &args["batch_id"]).await?;
        return Ok(sqlx::query_as(
            "SELECT DISTINCT task_id::text,attempt_id::text,
                details->'evidence'->'source_capture'->>'capture_id'
             FROM checklist.manifests
             WHERE project_id=$1 AND id=ANY($2::text[]) AND attempt_id IS NOT NULL
               AND details->'evidence'->'source_capture'->>'format'=$3
             ORDER BY 1,2,3",
        )
        .bind(project)
        .bind(manifests)
        .bind(checklist_store_native::source_capture::FORMAT)
        .fetch_all(db)
        .await?);
    }
    review::source_selections(db, project, method, args).await
}

async fn completion_manifests(
    db: &mut PgConnection,
    project: &str,
    batch_id: &Value,
) -> Result<Vec<String>> {
    let batch = load(db, project, id(batch_id)?).await?;
    not_discarded(db, &batch).await?;
    let outcomes = projection::outcomes(db, &batch).await?;
    if continuation::holds_passing(&batch, &outcomes) {
        return Ok(Vec::new());
    }
    continuation::completion_candidates(&outcomes)
        .map(|outcome| Ok(id(&outcome["target_manifest_id"])?.to_owned()))
        .collect()
}

pub(super) fn members(value: &Value) -> Result<&Vec<Value>> {
    value
        .as_array()
        .filter(|members| !members.is_empty() && members.len() <= 200)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

pub(super) fn integer(value: &Value) -> Result<i64> {
    value
        .as_i64()
        .filter(|value| *value > 0)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

pub(super) fn fault(error: ReadError) -> Fault {
    match error {
        ReadError::Rule(code, details) => Fault::Rule(code, details),
        ReadError::Auth(error) => Fault::Store(error.into()),
    }
}

pub(super) fn publication_error(method: &str, error: Fault) -> ReadError {
    if method == "batch_review_record"
        && let Fault::Store(s) = &error
        && s.is_lock_contention()
    {
        let body = json!({"retryable":true,"command_outcome":"not_committed"});
        return ReadError::Rule("BATCH_REVIEW_RETRY", body);
    }
    error.into()
}

pub(super) fn context(batch: &Value) -> Value {
    json!({"batch_id":batch["id"],"triage_id":batch["triage_id"],
        "triage_key":batch["triage_key"],"triage_name":batch["triage_name"]})
}

pub(super) fn event(
    work: &mut TransactionWork<Value>,
    batch: &Value,
    subject: &Subject<'_>,
    kind: &str,
    data: Value,
) -> Result<()> {
    let mut event = actor(subject).event(
        id(&batch["project_id"])?,
        (id(&batch["triage_id"])?, "group"),
        kind,
        integer(&batch["triage_revision"])?,
        data,
    );
    event.entity_revision = None;
    work.events.push(event);
    Ok(())
}

pub(super) fn merge(work: &mut TransactionWork<Value>, mut member: TransactionWork<Value>) -> Value {
    work.events.append(&mut member.events);
    work.wake_jobs |= member.wake_jobs;
    work.protected_refcount += member.protected_refcount;
    member.outcome
}

pub(super) fn unique_tasks(selected: &[Value], field: &str) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    for member in selected {
        if !ids.insert(id(&member[field])?.to_owned()) {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_redaction_keeps_original_attempt_identity() {
        let value = json!({"batch_id":"batch","digest":"digest","claims":[
            {"id":"original","task_id":"task","claim_token":"ephemeral"},
            {"id":"ended","task_id":"other"}]});
        let redacted = redact_claims(&value);
        assert!(redacted["claims"][0].get("claim_token").is_none());
        assert_eq!(redacted["claims"][0]["id"], "original");
        assert_eq!(redacted["claims"][1], value["claims"][1]);
        assert_eq!(value["claims"][0]["claim_token"], "ephemeral");
    }

    #[test]
    fn policy_revision_accepts_only_positive_exact_integers() {
        for value in [
            Value::Null, json!(true), json!("1"), json!(1.25), json!(0), json!(-1), json!(u64::MAX),
        ] {
            assert!(integer(&value).is_err(), "{value}");
        }
        assert_eq!(integer(&json!(1)).unwrap(), 1);
        assert_eq!(integer(&json!(i64::MAX)).unwrap(), i64::MAX);
    }
}
