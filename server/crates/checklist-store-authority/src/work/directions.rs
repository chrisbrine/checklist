//! A stateless direction cursor binds an observed ticket context to the caller
//! and work round. The storage server keeps the signing key outside SQL.

use checklist_domain::identity::Digest;
use checklist_store_core::{Error, Identity};
use checklist_store_projects::{Actor, Fault, context};
use serde_json::{Value, json};
use sqlx::PgConnection;

type Result<T> = std::result::Result<T, Fault>;

#[derive(Clone, Copy)]
pub struct DirectionProof<'a> {
    pub identity: Identity,
    pub admission_key: &'a checklist_store_admission::proof::AdmissionKey,
}

pub struct DirectionScope<'a> {
    pub project: &'a str,
    pub task: &'a str,
    pub actor: &'a Actor,
    pub ticket: &'a Value,
    pub settings: &'a Value,
}

impl DirectionScope<'_> {
    pub fn applicable_decisions(&self) -> Result<Vec<Value>> {
        let kind = self.ticket["kind"].as_str().unwrap_or("work");
        let tags = self.ticket["tag_ids"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        context::applicable_decisions(context::pins(self.settings)?, kind, tags)
    }
}

impl super::Work<'_> {
    /// The direction snapshot scope that claim, checkpoint and cursor checks share.
    pub(super) fn direction_scope(&self) -> DirectionScope<'_> {
        DirectionScope {
            project: self.project,
            task: self.task,
            actor: &self.actor,
            ticket: &self.ticket,
            settings: &self.settings,
        }
    }
}

#[derive(sqlx::FromRow)]
struct Directions {
    count: i64,
    unresolved: bool,
    digest: Vec<u8>,
    selected: i64,
}

async fn current(db: &mut PgConnection, work: &DirectionScope<'_>) -> Result<Directions> {
    current_with_ids(db, work, &[]).await
}

async fn current_with_ids(
    db: &mut PgConnection,
    work: &DirectionScope<'_>,
    ids: &[String],
) -> Result<Directions> {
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
            count(*) FILTER (WHERE id::text = ANY($3)) AS selected,
            sha256(convert_to(COALESCE(string_agg(encode(sha256(convert_to(
             jsonb_build_array(id,revision,addressed)::text,'UTF8')),'hex'),''
             ORDER BY id),''),'UTF8')) AS digest FROM directions",
    )
    .bind(work.project)
    .bind(work.task)
    .bind(ids)
    .fetch_one(db)
    .await?)
}

async fn context(
    db: &mut PgConnection,
    work: &DirectionScope<'_>,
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
    let pins = work.applicable_decisions()?;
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

pub async fn mint(
    store: &DirectionProof<'_>,
    db: &mut PgConnection,
    work: &DirectionScope<'_>,
) -> Result<String> {
    let snapshot = current(db, work).await?;
    let basis = context(db, work, &snapshot).await?;
    let admission = if work.actor.issuer.is_empty() {
        store.admission_key.mint_observation(store.identity, &basis)
    } else {
        store.admission_key.mint(store.identity, &basis)
    };
    Ok(format!("{}:{}", admission.command_id, admission.proof()))
}

pub async fn require_addressed(db: &mut PgConnection, work: &DirectionScope<'_>) -> Result<()> {
    if current(db, work).await?.unresolved {
        return Err(Fault::code("USER_DIRECTION_PENDING"));
    }
    Ok(())
}

pub async fn validate(
    store: Option<&DirectionProof<'_>>,
    db: &mut PgConnection,
    work: &DirectionScope<'_>,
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
        || !work.applicable_decisions()?.is_empty();
    let Some(value) = value.get("direction_cursor") else {
        if required {
            return Err(Fault::code("DIRECTION_CURSOR_REQUIRED"));
        }
        return Ok(());
    };
    verify(store, db, work, &snapshot, value).await
}

pub(in crate::work) async fn verify_supplied(
    store: Option<&DirectionProof<'_>>,
    db: &mut PgConnection,
    work: &DirectionScope<'_>,
    args: &Value,
) -> Result<()> {
    let Some(cursor) = args.get("direction_cursor") else {
        return Ok(());
    };
    let snapshot = current(db, work).await?;
    verify(store, db, work, &snapshot, cursor).await
}

pub(in crate::work) async fn validate_checkpoint(
    store: Option<&DirectionProof<'_>>,
    db: &mut PgConnection,
    work: &DirectionScope<'_>,
    args: &Value,
) -> Result<()> {
    let Some(value) = args.get("direction_ids") else {
        return Ok(());
    };
    let values = value
        .as_array()
        .filter(|ids| ids.len() <= 200)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if values.is_empty() {
        return Ok(());
    }
    let ids = values
        .iter()
        .map(|value| checklist_store_projects::id(value).map(str::to_owned))
        .collect::<Result<Vec<_>>>()?;
    let snapshot = current_with_ids(db, work, &ids).await?;
    // Current clients send direction IDs without a cursor; a supplied cursor
    // must still be current for this caller and ticket.
    if let Some(cursor) = args.get("direction_cursor") {
        verify(store, db, work, &snapshot, cursor).await?;
    }
    if snapshot.selected != ids.len() as i64 {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(())
}

async fn verify(
    store: Option<&DirectionProof<'_>>,
    db: &mut PgConnection,
    work: &DirectionScope<'_>,
    snapshot: &Directions,
    value: &Value,
) -> Result<()> {
    let store = store.ok_or_else(|| Fault::code("CURSOR_RESET"))?;
    let (id, proof) = value
        .as_str()
        .filter(|s| s.len() <= 160)
        .and_then(|s| s.split_once(':'))
        .ok_or_else(|| Fault::code("CURSOR_RESET"))?;
    let basis = context(db, work, snapshot).await?;
    let id = id.parse().map_err(|_| Fault::code("CURSOR_RESET"))?;
    store
        .admission_key
        .verify(store.identity, &basis, id, Some(proof))
        .map_err(|_| Fault::code("CURSOR_RESET"))
}
