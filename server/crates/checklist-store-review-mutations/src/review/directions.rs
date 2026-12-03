//! A stateless direction cursor binds an observed ticket context to the caller
//! and work round. The storage server keeps the signing key outside SQL.

use super::DirectionProof;
use super::{Result, Review, actor, attempts};
use checklist_domain::identity::Digest;
use checklist_store_authority::Subject;
use checklist_store_core::Error;
use checklist_store_projects::{Fault, ReadError};
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
struct Directions {
    count: i64,
    unresolved: bool,
    digest: Vec<u8>,
}

async fn current(db: &mut PgConnection, work: &Review<'_>) -> Result<Directions> {
    Ok(sqlx::query_as(
        "WITH directions AS (
          SELECT m.id,m.revision,EXISTS(
            SELECT 1 FROM checklist.direction_dispositions d WHERE d.project_id=m.project_id
               AND d.task_id=m.task_id AND d.direction_id=m.id
          ) AS addressed
          FROM checklist.messages m WHERE m.project_id=$1 AND m.task_id=$2
           AND m.origin='owner_verified' AND m.requires_action
           AND COALESCE((m.details->>'retracted')::boolean,false)=false
         )
         SELECT count(*) AS count,COALESCE(bool_or(NOT addressed),false) AS unresolved,
            sha256(convert_to(COALESCE(string_agg(encode(sha256(convert_to(
             jsonb_build_array(id,revision,addressed)::text,'UTF8')),'hex'),''
             ORDER BY id),''),'UTF8')) AS digest FROM directions",
    )
    .bind(work.project)
    .bind(work.task)
    .fetch_one(db)
    .await?)
}

async fn context(
    db: &mut PgConnection,
    work: &Review<'_>,
    directions: &Directions,
) -> Result<String> {
    let epoch: i64 = sqlx::query_scalar(
        "SELECT authority_epoch::bigint FROM checklist.installation WHERE singleton",
    )
    .fetch_one(&mut *db)
    .await?;
    let grant: Option<i64> = if work.actor.issuer.is_empty() {
        None
    } else {
        sqlx::query_scalar(
            "SELECT generation::bigint FROM checklist.project_grants WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL",
        ).bind(work.project).bind(&work.actor.issuer).fetch_optional(db).await?
    };
    let pins = super::targets::applicable_decisions(work)?;
    let context = json!([
        work.project,
        work.task,
        work.actor.principal,
        work.actor.issuer,
        work.actor.generation,
        epoch,
        grant,
        work.ticket["active_attempt_id"],
        work.ticket["current_manifest_id"],
        work.settings["brief"],
        work.settings["brief_revision"],
        pins,
        directions.digest
    ]);
    let digest = Digest::canonical(&context).map_err(|_| Error::InvalidInput)?;
    Ok(format!("checklist:review:direction-cursor:v1:{digest}"))
}

/// Mint on the same read snapshot as the authenticated task/review context.
/// The caller must admit project read scope before giving its subject to this
/// routine. Do not mint a replacement inside a write.
pub async fn mint_direction_cursor(
    store: &DirectionProof<'_>,
    db: &mut PgConnection,
    p: &str,
    task: &str,
    subject: &Subject<'_>,
) -> std::result::Result<String, ReadError> {
    let work = Review::load(db, p, task, actor(subject)).await?;
    attempts::validate_actor(db, &work).await?;
    mint_for(store, db, &work).await
}

pub async fn owner_direction_cursor(
    store: &DirectionProof<'_>,
    db: &mut PgConnection,
    p: &str,
    task: &str,
    principal: &str,
) -> std::result::Result<String, ReadError> {
    let work = Review::load(
        db,
        p,
        task,
        checklist_store_projects::Actor {
            principal: principal.into(),
            issuer: String::new(),
            generation: 0,
            key_version: 0,
            proof: None,
            command_id: String::new(),
        },
    )
    .await?;
    mint_for(store, db, &work).await
}

async fn mint_for(
    store: &DirectionProof<'_>,
    db: &mut PgConnection,
    work: &Review<'_>,
) -> std::result::Result<String, ReadError> {
    let snapshot = current(db, work).await?;
    let basis = context(db, work, &snapshot).await?;
    let admission = if work.actor.issuer.is_empty() {
        store.admission_key.mint_observation(store.identity, &basis)
    } else {
        store.admission_key.mint(store.identity, &basis)
    };
    Ok(format!("{}:{}", admission.command_id, admission.proof()))
}

pub(super) async fn require_addressed(db: &mut PgConnection, work: &Review<'_>) -> Result<()> {
    if current(db, work).await?.unresolved {
        return Err(Fault::code("USER_DIRECTION_PENDING"));
    }
    Ok(())
}

pub(super) async fn validate(
    db: &mut PgConnection,
    work: &Review<'_>,
    value: &Value,
) -> Result<()> {
    let snapshot = current(db, work).await?;
    if snapshot.unresolved {
        return Err(Fault::code("USER_DIRECTION_PENDING"));
    }
    let required = snapshot.count != 0
        || work.settings["brief"]
            .as_str()
            .is_some_and(|brief| !brief.is_empty())
        || !super::targets::applicable_decisions(work)?.is_empty();
    let Some(value) = value.get("direction_cursor") else {
        if required {
            return Err(Fault::code("DIRECTION_CURSOR_REQUIRED"));
        }
        return Ok(());
    };
    let store = work.store.ok_or_else(|| Fault::code("CURSOR_RESET"))?;
    let (id, proof) = value
        .as_str()
        .filter(|s| s.len() <= 160)
        .and_then(|s| s.split_once(':'))
        .ok_or_else(|| Fault::code("CURSOR_RESET"))?;
    let basis = context(db, work, &snapshot).await?;
    let id = id.parse().map_err(|_| Fault::code("CURSOR_RESET"))?;
    store
        .admission_key
        .verify(store.identity, &basis, id, Some(proof))
        .map_err(|_| Fault::code("CURSOR_RESET"))
}
