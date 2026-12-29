mod validation;
use super::{
    Result, Work,
    attempts::{self, Attempt},
};
use checklist_domain::authority::{
    Access, FileScope, Lane, Scopes, VerifiedFiles, contains, fleet_workspace_storage, overlaps,
};
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

pub(super) async fn lock_storage_all(
    db: &mut PgConnection,
    storage: &BTreeSet<String>,
) -> super::Result<()> {
    if storage.is_empty() {
        return Ok(());
    }
    let fleet: Vec<&str> = storage
        .iter()
        .filter(|id| fleet_workspace_storage(id))
        .map(String::as_str)
        .collect();
    if !fleet.is_empty() {
        sqlx::query(
            "INSERT INTO checklist.reservation_storage (id)
             SELECT unnest($1::text[])
             ON CONFLICT DO NOTHING",
        )
        .bind(&fleet)
        .execute(&mut *db)
        .await?;
    }
    let all: Vec<&str> = storage.iter().map(String::as_str).collect();
    let locked: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.reservation_storage
         WHERE id = ANY($1::text[])
         ORDER BY id FOR UPDATE",
    )
    .bind(&all)
    .fetch_all(&mut *db)
    .await?;
    if locked.len() != all.len() {
        return Err(Fault::code("FILE_ACCESS_REQUIRED"));
    }
    Ok(())
}
pub(super) use validation::validate;

#[derive(sqlx::FromRow)]
struct CandidatePath {
    project: String,
    attempt: String,
    canonical_path: String,
}

#[derive(sqlx::FromRow)]
struct Writer {
    project: String,
    attempt: String,
    task: String,
    key: String,
    canonical_path: String,
    batch: Option<String>,
    digest: Option<String>,
    principal: Option<String>,
    session: Option<String>,
    generation: Option<i64>,
    incarnation: Option<uuid::Uuid>,
    epoch: Option<i64>,
    domain: Option<String>,
    parent: Option<String>,
    phase: String,
}

async fn frozen_member(
    db: &mut PgConnection,
    project: &str,
    batch: &str,
    digest: &str,
    task: &str,
    attempt: &str,
) -> Result<Option<Vec<FileScope>>> {
    // The exact dispatch pins internally allocated attempt IDs for each frozen
    // member. Merely carrying batch metadata (including in history) is insufficient.
    let snapshot: Option<Value> = sqlx::query_scalar(
        "SELECT m.snapshot->'file_scopes' FROM checklist.batches b JOIN checklist.batch_members m
           ON m.project_id=b.project_id AND m.batch_id=b.id AND m.task_id=$4
         WHERE b.project_id=$1 AND b.id=$2 AND encode(b.digest,'hex')=$3 AND b.phase='implementation'
         AND EXISTS(SELECT 1 FROM checklist.workflow_records w
           WHERE w.project_id=b.project_id AND w.family='batch_claim' AND w.parent_id=b.id
           AND w.details->>'batch_digest'=$3 AND w.details->'attempt_ids'->>$4=$5)",
    ).bind(project).bind(batch).bind(digest).bind(task).bind(attempt).fetch_optional(db).await?.flatten();
    snapshot
        .map(|value| serde_json::from_value(value).map_err(|_| Error::Conflict.into()))
        .transpose()
}

pub(super) async fn pin_frozen(
    db: &mut PgConnection,
    project: &str,
    attempt: &mut Attempt,
    scopes: &Scopes,
    frozen: &super::FrozenClaim<'_>,
) -> Result<()> {
    if attempt.phase != "implementation"
        || attempt.session.is_none()
        || frozen_member(
            db,
            project,
            frozen.batch,
            frozen.digest,
            &attempt.task,
            frozen.attempt,
        )
        .await?
        .as_ref()
            != Some(&scopes.files)
    {
        return Err(Fault::code("SCOPE_CONFLICT"));
    }
    attempt.id = frozen.attempt.into();
    attempt.details["batch_id"] = json!(frozen.batch);
    attempt.details["batch_digest"] = json!(frozen.digest);
    Ok(())
}

async fn shares_frozen(
    db: &mut PgConnection,
    work: &Work<'_>,
    candidate: &Attempt,
    scope: &FileScope,
    other: &Writer,
) -> Result<bool> {
    let (Some(batch), Some(digest)) = (
        candidate.details["batch_id"].as_str(),
        candidate.details["batch_digest"].as_str(),
    ) else {
        return Ok(false);
    };
    if other.project != work.project
        || other.task == candidate.task
        || candidate.parent.is_some()
        || other.parent.is_some()
        || candidate.phase != "implementation"
        || other.phase != "implementation"
        || other.batch.as_deref() != Some(batch)
        || other.digest.as_deref() != Some(digest)
        || candidate.session.is_none()
        || candidate.session != other.session
        || candidate.generation != other.generation
        || candidate.principal != other.principal
        || !candidate.same_store(work.generation)
        || candidate.incarnation != other.incarnation
        || candidate.authority_epoch != other.epoch
        || candidate.details["execution_domain"].as_str() != other.domain.as_deref()
    {
        return Ok(false);
    }
    for (task, attempt, path) in [
        (&candidate.task, &candidate.id, &scope.canonical_path),
        (&other.task, &other.attempt, &other.canonical_path),
    ] {
        let Some(envelope) = frozen_member(db, work.project, batch, digest, task, attempt).await?
        else {
            return Ok(false);
        };
        if !envelope.iter().any(|file| {
            file.access == Access::Write
                && file.storage_id == scope.storage_id
                && contains(&file.canonical_path, path)
        }) {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn active_writer(db: &mut PgConnection, path: &CandidatePath) -> Result<Option<Writer>> {
    // Keep retained attempts and the ticket joins out of the index lookup.
    Ok(sqlx::query_as(
        "SELECT a.project_id::text AS project,a.id::text AS attempt,a.task_id::text AS task,
         t.key,$3::text AS canonical_path,a.details->>'batch_id' AS batch,a.details->>'batch_digest' AS digest,
         a.principal::text,a.session_id::text AS session,a.authorization_generation::bigint AS generation,
         a.authority_incarnation AS incarnation,a.authority_epoch::bigint AS epoch,
         a.details->>'execution_domain' AS domain,a.parent_attempt_id::text AS parent,a.phase
         FROM checklist.attempts a JOIN checklist.tickets t ON t.project_id=a.project_id AND t.id=a.task_id
         WHERE a.project_id=$1 AND a.id=$2 AND a.state='active'",
    ).bind(&path.project).bind(&path.attempt).bind(&path.canonical_path).fetch_optional(db).await?)
}

fn conflict(work: &Work<'_>, candidate: &Attempt, scope: &FileScope, other: &Writer) -> Fault {
    if other.project != work.project {
        return Fault::code("SCOPE_CONFLICT");
    }
    Fault::Rule(
        "SCOPE_CONFLICT",
        json!({
            "path":scope.canonical_path,"reserved_path":other.canonical_path,
            "candidate_task_id":candidate.task,"candidate_key":work.ticket["key"],
            "candidate_batch_id":candidate.details["batch_id"],"candidate_batch_digest":candidate.details["batch_digest"],
            "conflicting_task_id":other.task,"conflicting_key":other.key,
            "conflicting_batch_id":other.batch,"conflicting_batch_digest":other.digest
        }),
    )
}

pub(super) async fn replace(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &Attempt,
    scopes: &Scopes,
) -> Result<()> {
    if scopes.files.is_empty()
        && scopes.lanes.is_empty()
        && attempt.revision == 1
        && attempt.token_verifier.is_none()
    {
        return Ok(());
    }
    sqlx::query(
        "UPDATE checklist.reservations SET released_at=clock_timestamp()
         WHERE project_id=$1 AND attempt_id=$2 AND released_at IS NULL",
    )
    .bind(work.project)
    .bind(&attempt.id)
    .execute(&mut *db)
    .await?;
    let start: i32 = sqlx::query_scalar(
        "SELECT COALESCE(max(ordinal)+1,0) FROM checklist.reservations WHERE project_id=$1 AND attempt_id=$2",
    ).bind(work.project).bind(&attempt.id).fetch_one(&mut *db).await?;

    let workspace = work
        .binding
        .as_ref()
        .map(|binding| binding.workspace.as_str());
    let mut rows = Vec::with_capacity(scopes.files.len() + scopes.lanes.len());
    for s in &scopes.files {
        rows.push(json!({"scope_kind":"file","permission":s.access.as_str(),"storage_id":s.storage_id,
            "canonical_path":s.canonical_path,"declared_path":s.declared_path,
            "path_digest": attempts::path_hash(&s.canonical_path).iter().map(|byte| format!("{byte:02x}")).collect::<String>()}));
    }
    for lane in &scopes.lanes {
        rows.push(
            json!({"scope_kind":"lane","permission":"reserve","lane_id":lane.lane_id,
            "units":lane.units,"parent_attempt_id":attempt.parent}),
        );
    }
    if !rows.is_empty() {
        sqlx::query(
            "INSERT INTO checklist.reservations(project_id,attempt_id,ordinal,scope_kind,permission,workspace_id,
             storage_id,canonical_path,declared_path,path_digest,lane_id,units,parent_attempt_id)
             SELECT $1,$2,($3+ordinality-1)::integer,row->>'scope_kind',row->>'permission',$4,
               row->>'storage_id',row->>'canonical_path',row->>'declared_path',decode(row->>'path_digest','hex'),
               row->>'lane_id',(row->>'units')::integer,row->>'parent_attempt_id'
             FROM jsonb_array_elements($5) WITH ORDINALITY AS s(row,ordinality)",
        ).bind(work.project).bind(&attempt.id).bind(start).bind(workspace).bind(json!(rows))
         .execute(&mut *db).await?;
    }
    if scopes.files.iter().any(|file| file.access == Access::Write) {
        sqlx::query(
            "INSERT INTO checklist.reservation_path_prefixes(storage_id,prefix_digest,project_id,attempt_id,ordinal)
             SELECT r.storage_id,p.prefix_digest,r.project_id,r.attempt_id,r.ordinal
               FROM checklist.reservations r
                 CROSS JOIN LATERAL checklist.authority_path_prefixes(r.canonical_path) p(prefix_digest)
              WHERE r.project_id=$1 AND r.attempt_id=$2 AND r.ordinal >= $3
                AND r.scope_kind='file' AND r.permission='write' AND r.released_at IS NULL",
        ).bind(work.project).bind(&attempt.id).bind(start).execute(db).await?;
    }
    Ok(())
}

pub(super) fn scope_input(
    args: &Value,
    proof: Option<&VerifiedFiles>,
    previous: Scopes,
) -> Result<Scopes> {
    let files = match proof {
        Some(proof) => proof.files().to_vec(),
        None if args.get("file_scopes").is_some() => Vec::new(),
        None => previous.files,
    };
    let scopes = Scopes {
        files,
        lanes: lane_input(args)?.unwrap_or(previous.lanes),
    };
    scopes.validate().map_err(Fault::code)?;
    Ok(scopes)
}

fn lane_input(args: &Value) -> Result<Option<Vec<Lane>>> {
    args.get("lane_scopes")
        .map(|value| {
            serde_json::from_value(value.clone()).map_err(|_| Fault::code("INVALID_INPUT"))
        })
        .transpose()
}
