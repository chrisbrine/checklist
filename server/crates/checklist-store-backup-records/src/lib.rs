//! Protected backup record effects within an admitted transaction.

/// Schema-preserving SQL shared by private restore paths.
pub(crate) const RESTORE_SQL: &str = include_str!("restore.sql");
/// Post-restore external integration pause SQL executed beside `RESTORE_SQL` (`CL-744`).
pub(crate) const INTEGRATIONS_RESTORE_SQL: &str = include_str!("restore_integrations.sql");

pub mod attention;
mod generation_plan;
pub mod generations;
mod production_prune;
mod publish;
pub mod restore;
mod retired_locators;
pub mod scratch;
pub mod validation;

use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub use generations::{
    PruneError, Retirement, Selection, admit_prune, finish_retirement, prune_preview, retiring,
    scan_prune_preview, stage_prune,
};
pub use production_prune::{complete_prune_member, next_prune_member, stage_prune_batch};
pub use publish::{
    RETENTION_JOB_KIND, VerifiedBackup, enqueue_retention, publish_verified_backup,
    retention_completed_event,
};
pub use retired_locators::prune_retired_capture_locators;

/// Mark a complete, verified, published backup generation from the current installation
/// incarnation as `upgrade_protection = 'prepared'` under the backup record lock without
/// recording a domain command or event. `NULL` and `'historical'` are promoted to
/// `'prepared'` (bumping `revision`); `'prepared'` and `'current'` are preserved idempotently.
pub async fn protect_upgrade(db: &mut PgConnection, backup_id: &str) -> Result<Value, Error> {
    let valid = Uuid::parse_str(backup_id)
        .ok()
        .is_some_and(|parsed| !parsed.is_nil() && parsed.to_string() == backup_id);
    if !valid {
        return Err(Error::InvalidInput);
    }
    lock(db).await?;
    let (id, protection, revision): (String, String, i64) =
        sqlx::query_as(include_str!("protect_upgrade.sql"))
            .bind(backup_id)
            .fetch_optional(db)
            .await?
            .ok_or(Error::NotFound)?;
    Ok(json!({
        "backup_id": id,
        "upgrade_protection": protection,
        "revision": revision,
    }))
}
/// Worker policy must also be rechecked at publication by the 4B worker
/// policy, inside the terminal transaction.
pub async fn require_worker_storage_policy(
    db: &mut PgConnection,
    project: &str,
) -> Result<(), Error> {
    let allowed: Option<bool> = sqlx::query_scalar(
        "SELECT agent_rule_changes='allowed' AND NOT archived FROM checklist.projects WHERE id=$1 FOR SHARE",
    ).bind(project).fetch_optional(db).await?;
    if allowed == Some(true) {
        Ok(())
    } else {
        Err(Error::Unauthorized)
    }
}

/// Acquired after ordinary operation and project fences, before capture,
/// retention decisions, restore holds and independent proof pins.
pub async fn lock(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("SELECT checklist.lock_backup_records()")
        .execute(db)
        .await?;
    Ok(())
}

/// Run inside isolated import before rotating authority. The move verifier
/// supplies the enclosing incarnation sealed by the captured source manifest.
pub async fn reconcile_captured_backup_operations(
    db: &mut PgConnection,
    verified_source_incarnation: Uuid,
) -> Result<i64, Error> {
    if verified_source_incarnation.is_nil() {
        return Err(Error::InvalidInput);
    }
    Ok(
        sqlx::query_scalar("SELECT checklist.reconcile_captured_backup_operations($1)")
            .bind(verified_source_incarnation)
            .fetch_one(db)
            .await?,
    )
}

pub fn event(
    project: Option<&str>,
    entity: Option<&str>,
    actor: &str,
    kind: &str,
    proof: Option<Uuid>,
    payload: Value,
) -> EventDraft {
    EventDraft {
        id: Uuid::new_v4(),
        project_id: project.map(str::to_owned),
        entity_id: entity.map(str::to_owned),
        actor: actor.into(),
        kind: kind.into(),
        entity_kind: None,
        entity_revision: None,
        visibility: if project.is_some() {
            "project"
        } else {
            "owner"
        }
        .into(),
        visibility_key: None,
        owner_proof_id: proof,
        payload,
    }
}
