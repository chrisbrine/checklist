use super::{
    Actor, Address, EventDraft, Fault, PgConnection, Result, StoreGeneration, TransactionWork,
    receipt, triages,
};
use crate::work::session_release::{Cause, Release, SessionBinding};
use checklist_store_core::Error;
use serde_json::{Value, json};

#[derive(sqlx::FromRow)]
pub(super) struct TargetState {
    state: String,
    project_state: String,
    details: Value,
    domain: String,
}

pub(super) async fn lock_target(
    db: &mut PgConnection,
    project: &str,
    target: &Address,
) -> Result<TargetState> {
    sqlx::query_as(include_str!("lock_target.sql"))
        .bind(project)
        .bind(&target.task)
        .bind(&target.session)
        .bind(&target.installation)
        .bind(target.generation)
        .bind(target.revision)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| Fault::code("SESSION_TARGET_CHANGED"))
}

pub(super) async fn allow(
    db: &mut PgConnection,
    project: &str,
    target: &Address,
    actor: &Actor,
    state: TargetState,
) -> Result<TransactionWork<Value>> {
    if state.state != "fenced"
        || state.project_state != "owner_disconnected"
        || state.details["owner_revoked"] != true
    {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    if !pending_attempts(db, project, &target.session)
        .await?
        .is_empty()
    {
        return Err(Fault::code("RECOVERY_REQUIRED"));
    }
    // The still-inactive project binding and already fenced credential families
    // forbid agent calls. Only the existing broker path can mint fresh access.
    sqlx::query(
        "UPDATE checklist.sessions
         SET state='active',revision=revision+1,
           details=details || jsonb_build_object('owner_revoked',false,'owner_reconnect_allowed',true)
         WHERE id=$1",
    ).bind(&target.session).execute(db).await?;
    let data = json!({"allowed":true,"project_id":project,"session_id":target.session,
        "authorization_generation":target.generation.to_string(),"revision":target.revision+1,
        "state":"reconnect_pending"});
    Ok(receipt(
        project,
        target,
        actor,
        "owner_conversation_reconnect_allowed",
        data,
        Vec::new(),
    ))
}

pub(super) async fn revoke(
    db: &mut PgConnection,
    project: &str,
    target: &Address,
    actor: &Actor,
    state: TargetState,
    triage_fences: &triages::SessionWorkFences,
) -> Result<TransactionWork<Value>> {
    if state.project_state != "active" && state.details["owner_reconnect_allowed"] != true {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    let next = target.generation.checked_add(1).ok_or(Error::Conflict)?;
    let reference = actor.proof.ok_or(Error::Unauthorized)?.to_string();
    fence_binding(db, project, target, &state, next, &reference).await?;
    let store = StoreGeneration::read(db).await?;
    let release = Release {
        target: SessionBinding {
            session: &target.session,
            generation: target.generation,
            installation: &target.installation,
            domain: &state.domain,
        },
        reason: Cause::OwnerDisconnect,
        reference: &reference,
        actor,
        store,
    };
    let mut outcome = release.run(db, project).await?;
    // Historical attempts can lack an exact native address. Keep those
    // claims active for explicit recovery and include them in the receipt.
    let pending = pending_attempts(db, project, &target.session).await?;
    outcome
        .events
        .extend(fence_deliveries(db, project, target, actor, &reference).await?);
    outcome.events.extend(
        triages::reconcile_session_authority(
            db,
            triage_fences,
            triages::WorkAttribution {
                principal: &actor.principal,
                session: None,
                owner_proof: actor.proof,
            },
            triages::SessionAuthorityChange::IssuerRevoked,
        )
        .await?,
    );
    let data = json!({"disconnected":true,"project_id":project,"session_id":target.session,
        "authorization_generation":next.to_string(),"revision":target.revision+1,
        "released_attempt_ids":outcome.released,"pending_attempt_ids":pending,"state":"revoked"});
    Ok(receipt(
        project,
        target,
        actor,
        "owner_conversation_disconnected",
        data,
        outcome.events,
    ))
}

async fn pending_attempts(
    db: &mut PgConnection,
    project: &str,
    session: &str,
) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT id::text FROM checklist.attempts WHERE project_id=$1 AND session_id=$2
           AND state='active' ORDER BY id",
    )
    .bind(project)
    .bind(session)
    .fetch_all(db)
    .await?)
}

async fn fence_binding(
    db: &mut PgConnection,
    project: &str,
    target: &Address,
    state: &TargetState,
    next: i64,
    reference: &str,
) -> Result<()> {
    let previous = if state.project_state == "active" {
        json!(target.generation)
    } else {
        state.details["owner_disconnect_generation"].clone()
    };
    let changed = sqlx::query(include_str!("revoke_binding.sql"))
        .bind(project)
        .bind(&target.session)
        .bind(target.generation)
        .bind(next)
        .bind(
            json!({"owner_revoked":true,"owner_disconnect_ref":reference,
            "owner_disconnect_generation":previous}),
        )
        .execute(db)
        .await?;
    if changed.rows_affected() != 1 {
        return Err(Fault::code("SESSION_TARGET_CHANGED"));
    }
    Ok(())
}

async fn fence_deliveries(
    db: &mut PgConnection,
    project: &str,
    target: &Address,
    actor: &Actor,
    reference: &str,
) -> Result<Vec<EventDraft>> {
    let rows: Vec<(String, i64)> = sqlx::query_as(include_str!("fence_deliveries.sql"))
        .bind(project)
        .bind(&target.session)
        .bind(target.generation)
        .bind(reference)
        .fetch_all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, revision)| {
            actor.event(
                project,
                (&id, "delivery"),
                "message_delivery_fenced",
                revision,
                json!({}),
            )
        })
        .collect())
}
