//! Admit a separately verified PostgreSQL restore only as a fenced incarnation.

use super::{Digest, Error, Result, Signed, canonical, hex};
use checklist_store_backup_records::{INTEGRATIONS_RESTORE_SQL, RESTORE_SQL};
use checklist_store_core::{Identity, begin_exclusive};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreVerification {
    pub server: Uuid,
    pub source_incarnation: Uuid,
    pub destination_incarnation: Uuid,
    pub destination_build: Digest,
    pub backup_generation: String,
    pub backup_manifest_digest: Digest,
    pub database_dump_digest: Digest,
    pub object_graph_digest: Digest,
    pub expires_at: String,
    pub discrepancies: u64,
}

/// The private recovery worker passes a connection to the isolated, restored
/// database after it is durably fenced. A verified restore never opens writes.
pub async fn fence_restored_application(
    pool: &PgPool,
    pinned_verifier_key: &[u8],
    proof: &Signed<RestoreVerification>,
) -> Result<Identity> {
    proof.verify("isolated-application-restore", pinned_verifier_key)?;
    let receipt = &proof.statement;
    validate_restore(receipt)?;
    let mut tx = begin_exclusive(pool).await?;
    let current: Uuid = sqlx::query_scalar(
        "SELECT incarnation FROM checklist.installation
         WHERE server_id=$1 AND admission_mode='fenced' AND NOT pg_is_in_recovery() FOR UPDATE",
    )
    .bind(receipt.server)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Fenced)?;
    let restored = Identity {
        server_id: receipt.server,
        incarnation: receipt.destination_incarnation,
    };
    let id = format!("restore:{}", restored.incarnation);
    let evidence = serde_json::json!({
        "source_incarnation": receipt.source_incarnation,
        "backup_generation": receipt.backup_generation,
        "manifest": hex(&receipt.backup_manifest_digest),
        "dump": hex(&receipt.database_dump_digest),
        "graph": hex(&receipt.object_graph_digest),
        "proof": hex(&super::digest(&canonical(receipt)?)),
    });
    if current == restored.incarnation {
        let exact: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM checklist.internal_receipts
             WHERE id=$1 AND family='application_restore' AND details=$2)",
        )
        .bind(id)
        .bind(&evidence)
        .fetch_one(&mut *tx)
        .await?;
        if !exact {
            return Err(Error::Conflict(
                "restore receipt or destination incarnation",
            ));
        }
        tx.commit().await?;
        return Ok(restored);
    }
    if current != receipt.source_incarnation {
        return Err(Error::Unproved("backup source installation"));
    }
    super::proof::require_fresh(&mut tx, &receipt.expires_at).await?;
    apply_restore(&mut tx, restored.incarnation, id, evidence).await?;
    tx.commit().await?;
    Ok(restored)
}

fn validate_restore(receipt: &RestoreVerification) -> Result<()> {
    if receipt.source_incarnation.is_nil()
        || receipt.destination_incarnation.is_nil()
        || receipt.source_incarnation == receipt.destination_incarnation
        || receipt.discrepancies != 0
        || receipt.backup_generation.is_empty()
        || receipt.destination_build == [0; 32]
        || receipt.backup_manifest_digest == [0; 32]
        || receipt.database_dump_digest == [0; 32]
        || receipt.object_graph_digest == [0; 32]
    {
        return Err(Error::Unproved(
            "exact isolated backup and fresh incarnation",
        ));
    }
    Ok(())
}

async fn apply_restore(
    db: &mut PgConnection,
    incarnation: Uuid,
    id: String,
    evidence: serde_json::Value,
) -> Result<()> {
    checklist_store_admission::restore_operations(&mut *db).await?;
    sqlx::raw_sql(RESTORE_SQL).execute(&mut *db).await?;
    sqlx::raw_sql(INTEGRATIONS_RESTORE_SQL)
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "INSERT INTO checklist.internal_receipts (id,family,revision,state,created_at,details)
         VALUES ($1,'application_restore',1,'fenced',clock_timestamp(),$2)",
    )
    .bind(id)
    .bind(evidence)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE checklist.installation SET incarnation=$1,authority_epoch=authority_epoch+1,
             event_window_epoch=event_window_epoch+1",
    )
    .bind(incarnation)
    .execute(&mut *db)
    .await?;
    Ok(())
}
