use super::generation_plan::{Decision, Plan, UpgradeProtection};
use super::lock;
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection};
use uuid::Uuid;

pub use super::generation_plan::{Selection, keep_count, prune_preview, scan_prune_preview};

#[derive(Debug)]
pub enum PruneError {
    Store(Error),
    PreviewChanged,
    CaptureActive,
}

impl PruneError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Store(error) => error.code(),
            Self::PreviewChanged => "BACKUP_PRUNE_PREVIEW_CHANGED",
            Self::CaptureActive => "BACKUP_CAPTURE_ACTIVE",
        }
    }
}

impl From<Error> for PruneError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

impl From<sqlx::Error> for PruneError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(error.into())
    }
}

/// Collect the exact admitted retirements when the caller needs a list.
pub async fn admit_prune(
    db: &mut PgConnection,
    selection: Selection,
    reviewed: Digest,
) -> Result<Vec<Retirement>, PruneError> {
    let mut admitted = Vec::new();
    stage_prune(db, selection, reviewed, async |_, retirement| {
        admitted.push(retirement);
        Ok(())
    })
    .await?;
    Ok(admitted)
}

/// Stage private retirement intents within the worker's READ COMMITTED
/// transaction. The writer uses this same savepoint for any durable output.
/// The caller may perform byte I/O only after the outer transaction commits.
pub async fn stage_prune(
    db: &mut PgConnection,
    selection: Selection,
    reviewed: Digest,
    emit: impl AsyncFnMut(&mut PgConnection, Retirement) -> Result<(), Error>,
) -> Result<(), PruneError> {
    lock(db).await?;
    let mut plan = Plan::new(db, selection).await?;
    if plan.capture_active {
        return Err(PruneError::CaptureActive);
    }
    let mut candidates = db.begin().await?;
    let result = admit_candidates(&mut candidates, &mut plan, reviewed, emit).await;
    match result {
        Ok(()) => {
            candidates.commit().await?;
            Ok(())
        }
        Err(error) => {
            candidates.rollback().await?;
            Err(error)
        }
    }
}

async fn admit_candidates(
    db: &mut PgConnection,
    plan: &mut Plan,
    reviewed: Digest,
    mut emit: impl AsyncFnMut(&mut PgConnection, Retirement) -> Result<(), Error>,
) -> Result<(), PruneError> {
    loop {
        let page = plan.next_page(db).await?;
        if page.is_empty() {
            break;
        }
        admit_page(db, plan, page, &mut emit).await?;
    }
    if plan.digest != reviewed {
        return Err(PruneError::PreviewChanged);
    }
    Ok(())
}

async fn admit_page(
    db: &mut PgConnection,
    plan: &mut Plan,
    page: Vec<super::generation_plan::Generation>,
    emit: &mut impl AsyncFnMut(&mut PgConnection, Retirement) -> Result<(), Error>,
) -> Result<(), PruneError> {
    for row in page {
        let (decision, locator) = plan.decide(row)?;
        if decision.prune {
            let retirement = admit_one(db, decision, locator.ok_or(Error::Conflict)?).await?;
            emit(db, retirement).await?;
        }
    }
    Ok(())
}

async fn admit_one(
    db: &mut PgConnection,
    row: Decision,
    locator: Value,
) -> Result<Retirement, Error> {
    // Lock the exact object row and recheck the locator after acquiring it.
    let unchanged: Option<bool> = sqlx::query_scalar(
        "SELECT jsonb_build_object('object_id',id,'bucket',bucket,'key',object_key,
                    'object_revision',revision,'provider_version',provider_version,
                    'size',size,'sha256',encode(sha256,'hex'))=$2
         FROM checklist.objects WHERE id=($1->>'object_id')::uuid
         AND bucket_role='operator_recovery' AND state='available' FOR SHARE",
    )
    .bind(&locator)
    .bind(&locator)
    .fetch_optional(&mut *db)
    .await?;
    if unchanged != Some(true) {
        return Err(Error::Conflict);
    }
    let intent = json!({"intent_id": Uuid::new_v4(), "manifest": locator});
    if sqlx::query(
        "UPDATE checklist.backup_generations SET state='retiring',revision=revision+1,retirement=$3
         WHERE id=$1 AND revision=$2",
    )
    .bind(&row.backup_id)
    .bind(row.revision)
    .bind(&intent)
    .execute(&mut *db)
    .await?
    .rows_affected()
        != 1
    {
        return Err(Error::Conflict);
    }
    Ok(Retirement {
        backup_id: row.backup_id,
        intent,
    })
}

/// Exact retirement locator for the operator worker. It stays private.
pub struct Retirement {
    pub backup_id: String,
    pub intent: Value,
}

pub async fn retiring(db: &mut PgConnection, backup_id: &str) -> Result<Option<Retirement>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT retirement FROM checklist.backup_generations
         WHERE id=$1 AND state='retiring' AND retirement IS NOT NULL",
    )
    .bind(backup_id)
    .fetch_optional(db)
    .await?
    .map(|intent| Retirement {
        backup_id: backup_id.into(),
        intent,
    }))
}

/// The object worker calls this only after reconciling the exact Trash move.
/// Absence of a reply from the byte path leaves the generation retiring.
pub async fn finish_retirement(db: &mut PgConnection, proof: &Retirement) -> Result<(), Error> {
    lock(db).await?;
    let intent_digest = Digest::canonical(&proof.intent)?.to_string();
    let tombstone = json!({"intent_sha256":intent_digest});
    let changed = sqlx::query(
        "UPDATE checklist.backup_generations SET state='retired',revision=revision+1,manifest_object=NULL,retirement=$3
         WHERE id=$1 AND state='retiring' AND retirement=$2",
    ).bind(&proof.backup_id).bind(&proof.intent).bind(&tombstone).execute(&mut *db).await?.rows_affected();
    if changed == 0 {
        let already_done: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.backup_generations
             WHERE id=$1 AND state='retired' AND retirement=$2)",
        )
        .bind(&proof.backup_id)
        .bind(&tombstone)
        .fetch_one(db)
        .await?;
        return if already_done {
            Ok(())
        } else {
            Err(Error::Conflict)
        };
    }
    for sql in [
        "DELETE FROM checklist.backup_object_pins WHERE backup_id=$1::checklist.entity_id AND released_at IS NOT NULL",
        "DELETE FROM checklist.backup_objects WHERE backup_id=$1::checklist.entity_id",
        "DELETE FROM checklist.backup_capture_locators WHERE backup_id=$1::checklist.entity_id",
        "DELETE FROM checklist.backup_sealed_objects WHERE retiring_by_backup_id=$1::checklist.entity_id",
        "DELETE FROM checklist.backup_generation_deltas WHERE backup_id=$1::checklist.entity_id",
    ] {
        sqlx::query(sql)
            .bind(&proof.backup_id)
            .execute(&mut *db)
            .await?;
    }
    sqlx::query(
        "UPDATE checklist.commands c SET protected_refcount=protected_refcount-1
         FROM checklist.backup_generations g WHERE g.id=$1 AND c.principal=g.receipt_principal
           AND c.command_id=g.receipt_command_id AND c.protected_refcount>0",
    )
    .bind(&proof.backup_id)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn receipt(db: &mut PgConnection, backup_id: &str) -> Result<Value, Error> {
    sqlx::query_scalar(include_str!("receipt.sql"))
        .bind(backup_id)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)
}

pub async fn pin(
    db: &mut PgConnection,
    backup_id: &str,
    pinned: bool,
    retire_upgrade: bool,
) -> Result<Value, Error> {
    lock(db).await?;
    let state: Option<Option<UpgradeProtection>> = sqlx::query_scalar(include_str!("pin.sql"))
        .bind(backup_id)
        .bind(pinned)
        .bind(retire_upgrade)
        .fetch_optional(db)
        .await?;
    if state.is_none() && retire_upgrade {
        return Err(Error::Conflict);
    }
    if state.is_none() && pinned {
        return Err(Error::NotFound);
    }
    Ok(json!({"backup_id":backup_id, "pinned":pinned,"upgrade_protection":state.flatten()}))
}
