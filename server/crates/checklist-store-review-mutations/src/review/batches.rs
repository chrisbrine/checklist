//! Immutable batch selection and transaction-local continuation. The caller owns
//! command admission, durable token redaction, commit and event publication.
mod input;
pub use input::{Context, apply};
mod actor;
pub(in crate::review) use actor::{actor, borrowed};
mod continuation;
mod frozen;
mod projection;

use checklist_domain::authority::VerifiedFiles;
use checklist_store_admission::TransactionWork;
use checklist_store_authority::{self as authority, Subject};
use checklist_store_core::Error;
use checklist_store_projects::{Actor, Fault, ReadError, id, new_id, revision, string};
use checklist_store_tickets as tickets;
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection};
use std::collections::BTreeSet;

type Result<T> = std::result::Result<T, Fault>;

/// Bound to the transaction which discovered and acquired its complete fences.
pub struct Prepared {
    project: String,
    method: String,
    input: Value,
    tasks: Vec<String>,
    authority: Vec<authority::Prepared>,
    archives: super::Archives,
}
impl Prepared {
    pub fn with_archives(mut self, archives: super::Archives) -> Self {
        self.archives = archives;
        self
    }
}

pub async fn prepare(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> std::result::Result<Prepared, ReadError> {
    prepare_with_files(db, project, method, args, &[]).await
}

/// Proofs are broker-owned values, in the frozen member order. JSON cannot mint
/// canonical paths or the permission to share an implementation reservation.
pub async fn prepare_with_files(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
    files: &[Option<&VerifiedFiles>],
) -> std::result::Result<Prepared, ReadError> {
    let mut discovery = db.begin().await?;
    match prepare_inner(&mut discovery, project, method, args, files).await {
        Ok(prepared) => {
            discovery.commit().await?;
            Ok(prepared)
        }
        Err(error) => {
            discovery.rollback().await?;
            Err(publication_error(method, error))
        }
    }
}

async fn prepare_inner(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
    files: &[Option<&VerifiedFiles>],
) -> Result<Prepared> {
    let mut tasks = if method == "batch_prepare" {
        members(&args["tasks"])?
            .iter()
            .map(|member| Ok(id(&member["task_id"])?.to_owned()))
            .collect::<Result<Vec<_>>>()?
    } else {
        let batch = load(db, project, id(&args["batch_id"])?).await?;
        batch["members"]
            .as_array()
            .ok_or(Error::Conflict)?
            .iter()
            .map(|member| Ok(id(&member["task_id"])?.to_owned()))
            .collect::<Result<Vec<_>>>()?
    };
    let frozen_count = tasks.len();
    if !files.is_empty() && files.len() != frozen_count {
        return Err(Fault::code("FILE_ACCESS_REQUIRED"));
    }
    if method != "batch_prepare" {
        // Include extra legacy/corrupt batch attempts so coverage validation does
        // not assume that every candidate belongs to the frozen member list.
        let extra: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT task_id::text FROM checklist.attempts
             WHERE project_id=$1 AND details->>'batch_id'=$2 AND state='active' ORDER BY task_id",
        )
        .bind(project)
        .bind(id(&args["batch_id"])?)
        .fetch_all(&mut *db)
        .await?;
        for task in extra {
            if !tasks.contains(&task) {
                tasks.push(task);
            }
        }
    }
    let selectors: Vec<Value> = tasks.iter().map(|task| json!({"task_id":task})).collect();
    if method == "batch_review_record" {
        // A verdict can revive the implementing holder's historical writes.
        super::lock_tasks(db, project, &tasks, true).await?;
    }
    let selected: Vec<_> = selectors
        .iter()
        .enumerate()
        .map(|(n, args)| (args, files.get(n).copied().flatten()))
        .collect();
    let authority = authority::prepare_frozen_batch(db, project, &selected)
        .await
        .map_err(fault)?;
    Ok(Prepared {
        project: project.into(),
        method: method.into(),
        input: args.clone(),
        tasks,
        authority,
        archives: super::Archives::default(),
    })
}

/// Assembled callers supply their DirectionProof<'_> to validate sealed direction cursors.
pub async fn apply_with_context(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
    context: Context<'_>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    if prepared.method != method || prepared.input != *args {
        return Err(Fault::code("INVALID_INPUT").into());
    }
    let mut savepoint = db.begin().await?;
    match apply_inner(&mut savepoint, prepared, method, args, &subject, context).await {
        Ok(work) => {
            savepoint.commit().await?;
            Ok(work)
        }
        Err(error) => {
            savepoint.rollback().await?;
            Err(publication_error(method, error))
        }
    }
}

async fn apply_inner(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: &Subject<'_>,
    context: Context<'_>,
) -> Result<TransactionWork<Value>> {
    let Context {
        files,
        direction: store,
    } = context;
    super::authorize(db, &prepared.project, subject).await?;
    if method == "batch_prepare" {
        return frozen::create(db, prepared, args, subject, files).await;
    }
    let batch = load(db, &prepared.project, id(&args["batch_id"])?).await?;
    if method != "batch_release" {
        revision(args, integer(&batch["revision"])?)?;
    }
    match method {
        "batch_claim" => frozen::claim(db, prepared, &batch, args, subject, files).await,
        "batch_discard" => frozen::discard(db, prepared, &batch, args, subject).await,
        "batch_submit" | "batch_review_record" | "batch_release" => {
            continuation::work(
                db,
                prepared,
                &batch,
                method,
                args,
                continuation::WorkContext { subject, store },
            )
            .await
        }
        "batch_complete_passing" => {
            continuation::complete(db, prepared, &batch, args, subject, store).await
        }
        "batch_retriage_remaining" => {
            continuation::retriage(db, prepared, &batch, args, subject).await
        }
        _ => Err(Fault::code("UNSUPPORTED_METHOD")),
    }
}

pub async fn read(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
) -> std::result::Result<Value, ReadError> {
    read_with_archives(
        db,
        project,
        method,
        args,
        subject,
        &super::Archives::default(),
    )
    .await
}

pub async fn read_with_archives(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
    archives: &super::Archives,
) -> std::result::Result<Value, ReadError> {
    super::authorize(db, project, &subject).await?;
    if method == "review_batch_inputs" {
        return Ok(projection::inputs(db, project, args, &subject, archives).await?);
    }
    Ok(projection::read(db, project, method, args).await?)
}

pub async fn owner_projection(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> std::result::Result<Value, ReadError> {
    if !matches!(method, "batch_list" | "batch_get") {
        return Err(Error::Unauthorized.into());
    }
    Ok(projection::read(db, project, method, args).await?)
}

/// Strip ephemeral tokens before saving a command or operation result.
pub fn redact_claims(value: &Value) -> Value {
    let mut result = value.clone();
    if let Some(claims) = result["claims"].as_array_mut() {
        for claim in claims {
            if let Some(claim) = claim.as_object_mut() {
                claim.remove("claim_token");
            }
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
    let mut selected = Vec::new();
    if let Some(claims) = result["claims"].as_array() {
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
    }
    Ok(selected)
}

async fn load(db: &mut PgConnection, project: &str, batch: &str) -> Result<Value> {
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

async fn related(db: &mut PgConnection, batch: &Value, family: &str) -> Result<Option<Value>> {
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

async fn not_discarded(db: &mut PgConnection, batch: &Value) -> Result<()> {
    if let Some(disposition) = related(db, batch, "batch_disposition").await? {
        return Err(Fault::Rule("BATCH_DISCARDED", disposition));
    }
    Ok(())
}

pub(super) async fn completion_manifests(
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

fn members(value: &Value) -> Result<&Vec<Value>> {
    value
        .as_array()
        .filter(|members| !members.is_empty() && members.len() <= 200)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

fn integer(value: &Value) -> Result<i64> {
    value
        .as_i64()
        .filter(|value| *value > 0)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

fn fault(error: ReadError) -> Fault {
    match error {
        ReadError::Rule(code, details) => Fault::Rule(code, details),
        ReadError::Auth(error) => Fault::Store(error.into()),
    }
}

fn publication_error(method: &str, error: Fault) -> ReadError {
    if method == "batch_review_record"
        && let Fault::Store(store) = &error
        && matches!(
            store.sqlstate(),
            Some("55P03" | "57014" | "40001" | "40P01")
        )
    {
        return ReadError::Rule(
            "BATCH_REVIEW_RETRY",
            json!({"retryable":true,"command_outcome":"not_committed"}),
        );
    }
    error.into()
}

fn context(batch: &Value) -> Value {
    json!({"batch_id":batch["id"],"triage_id":batch["triage_id"],
        "triage_key":batch["triage_key"],"triage_name":batch["triage_name"]})
}

fn event(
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
    // A batch history event does not revise its mutable originating Triage.
    event.entity_revision = None;
    work.events.push(event);
    Ok(())
}

fn merge(work: &mut TransactionWork<Value>, mut member: TransactionWork<Value>) -> Value {
    work.events.append(&mut member.events);
    work.wake_jobs |= member.wake_jobs;
    work.protected_refcount += member.protected_refcount;
    member.outcome
}

fn unique_tasks(selected: &[Value], field: &str) -> Result<BTreeSet<String>> {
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
            Value::Null,
            json!(true),
            json!("1"),
            json!(1.25),
            json!(0),
            json!(-1),
            json!(u64::MAX),
        ] {
            assert!(integer(&value).is_err(), "{value}");
        }
        assert_eq!(integer(&json!(1)).unwrap(), 1);
        assert_eq!(integer(&json!(i64::MAX)).unwrap(), i64::MAX);
    }
}
