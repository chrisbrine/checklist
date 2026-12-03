use super::lock;
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection};
use time::OffsetDateTime;
use uuid::Uuid;

const INVENTORY_PAGE: i64 = 128;

#[derive(Clone, Copy, Serialize)]
pub enum Selection {
    Complete,
    IncludeIncomplete,
    IncompleteOnly,
    Automatic(Uuid),
}

#[derive(sqlx::FromRow)]
struct Generation {
    id: String,
    revision: i64,
    state: String,
    created_at: OffsetDateTime,
    digest: Option<Vec<u8>>,
    pinned: bool,
    protection: Option<String>,
    in_use: bool,
    direct_capture: bool,
    verified: bool,
    locator: Option<Value>,
}

#[derive(Serialize)]
struct Decision {
    backup_id: String,
    revision: i64,
    state: String,
    manifest_sha256: Option<String>,
    keep_reasons: Vec<&'static str>,
    prune: bool,
}

struct Plan {
    selection: Selection,
    keep_count: i32,
    newest: i32,
    cursor: Option<(OffsetDateTime, String)>,
    digest: Digest,
    capture_active: bool,
    total: usize,
    complete: usize,
    prune: usize,
}

impl Plan {
    async fn new(db: &mut PgConnection, selection: Selection) -> Result<Self, Error> {
        let keep_count = keep_count(db).await?;
        let capture_active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.backup_capture_barriers WHERE state IN ('draining','capturing'))",
        ).fetch_one(db).await?;
        Ok(Self {
            selection,
            keep_count,
            newest: 0,
            cursor: None,
            digest: Digest::canonical(&(
                "backup-retention-count",
                keep_count,
                selection,
                capture_active,
            ))?,
            capture_active,
            total: 0,
            complete: 0,
            prune: 0,
        })
    }

    async fn next_page(&mut self, db: &mut PgConnection) -> Result<Vec<Generation>, Error> {
        let (created, id) = self
            .cursor
            .as_ref()
            .map_or((None, None), |(time, id)| (Some(*time), Some(id.as_str())));
        let page: Vec<Generation> = sqlx::query_as(
            r#"WITH page AS MATERIALIZED (
                SELECT id FROM checklist.backup_generations g
                WHERE g.state NOT IN ('retiring','retired')
                  AND ($1::timestamptz IS NULL OR (g.created_at=$1 AND g.id COLLATE "C">$2))
                ORDER BY g.created_at DESC,g.id COLLATE "C" LIMIT $3
             ), older AS MATERIALIZED (
                SELECT id FROM checklist.backup_generations g
                WHERE g.state NOT IN ('retiring','retired') AND g.created_at<$1
                ORDER BY g.created_at DESC,g.id COLLATE "C"
                LIMIT ($3 - (SELECT count(*) FROM page))
             )
             SELECT g.id::text,g.revision::bigint,g.state,g.created_at,g.manifest_sha256::bytea AS digest,
                    g.pinned,g.upgrade_protection AS protection,
                    g.state='complete' AND g.verified_at IS NOT NULL AND m.id IS NOT NULL AS verified,
                    CASE WHEN m.id IS NOT NULL THEN jsonb_build_object('object_id',m.id,'bucket',m.bucket,
                        'key',m.object_key,'object_revision',m.revision,'provider_version',m.provider_version,
                        'size',m.size,'sha256',encode(m.sha256,'hex')) END AS locator,
                    EXISTS(SELECT FROM checklist.backup_capture_locators c
                           WHERE c.object_id=g.manifest_object AND c.released_at IS NULL) AS direct_capture,
                    (EXISTS(SELECT FROM checklist.storage_holds h WHERE h.kind='restore_backup'
                            AND h.state='active' AND h.owner_reference_id=g.id)
                     OR EXISTS(SELECT FROM checklist.backup_object_pins p
                               WHERE p.backup_id=g.id AND p.released_at IS NULL)) AS in_use
             FROM (SELECT id FROM page UNION ALL SELECT id FROM older) scanned
             JOIN checklist.backup_generations g ON g.id=scanned.id
             LEFT JOIN checklist.objects m ON m.id=g.manifest_object AND m.bucket_role='operator_recovery'
                   AND m.state='available' AND g.manifest_sha256=m.sha256
             ORDER BY g.created_at DESC,g.id COLLATE "C""#,
        ).bind(created).bind(id).bind(INVENTORY_PAGE).fetch_all(db).await?;
        if let Some(last) = page.last() {
            self.cursor = Some((last.created_at, last.id.clone()));
        }
        Ok(page)
    }

    fn decide(&mut self, row: Generation) -> Result<(Decision, Option<Value>), Error> {
        let mut reasons = Vec::new();
        let complete = row.state == "complete";
        if row.verified && self.newest < self.keep_count {
            self.newest += 1;
            reasons.push("newest");
        }
        if complete {
            if !row.verified {
                reasons.push("verification_unavailable");
            }
            if matches!(self.selection, Selection::IncompleteOnly) {
                reasons.push("complete_receipt");
            }
        } else if matches!(
            self.selection,
            Selection::Complete | Selection::Automatic(_)
        ) {
            reasons.push("unrecorded_or_incomplete");
        }
        if row.protection.is_some() {
            reasons.push("protected_upgrade");
        }
        if row.pinned {
            reasons.push("owner_pinned");
        }
        if row.in_use {
            reasons.push("in_use");
        }
        if self.capture_active || row.direct_capture {
            reasons.push("backup_capture_active");
        }
        if row.locator.is_none() {
            reasons.push("exact_locator_unavailable");
        }
        let prune = reasons.is_empty();
        let decision = Decision {
            backup_id: row.id,
            revision: row.revision,
            state: row.state,
            manifest_sha256: row
                .digest
                .map(|bytes| Digest::from_slice(&bytes).map(|d| d.to_string()))
                .transpose()?,
            keep_reasons: reasons,
            prune,
        };
        self.digest = Digest::canonical(&(self.digest, &decision, &row.locator))?;
        self.total += 1;
        self.complete += usize::from(complete);
        self.prune += usize::from(prune);
        Ok((decision, row.locator))
    }

    fn summary(&self) -> Value {
        json!({
            "preview_sha256":self.digest,"snapshot_count":self.total,"complete_count":self.complete,
            "incomplete_count":self.total-self.complete,"prune_count":self.prune,
            "retained_count":self.total-self.prune,"backup_keep_count":self.keep_count,
            "physical_space_freed":null,
        })
    }
}

/// Stream public decisions to the preview receipt writer, then return counts
/// and the exact reviewed digest. The caller keeps a consistent transaction
/// open for the complete scan and only publishes the receipt after success.
pub async fn scan_prune_preview(
    db: &mut PgConnection,
    selection: Selection,
    mut emit: impl AsyncFnMut(&mut PgConnection, Value) -> Result<(), Error>,
) -> Result<Value, Error> {
    let mut plan = Plan::new(db, selection).await?;
    loop {
        let page = plan.next_page(db).await?;
        if page.is_empty() {
            return Ok(plan.summary());
        }
        for row in page {
            let (decision, _) = plan.decide(row)?;
            emit(
                db,
                serde_json::to_value(decision).map_err(|_| Error::Conflict)?,
            )
            .await?;
        }
    }
}

/// Collect the preview when the caller needs an in-memory response.
pub async fn prune_preview(db: &mut PgConnection, selection: Selection) -> Result<Value, Error> {
    let mut decisions = Vec::new();
    let mut summary = scan_prune_preview(db, selection, async |_, decision| {
        decisions.push(decision);
        Ok(())
    })
    .await?;
    summary["snapshots"] = Value::Array(decisions);
    Ok(summary)
}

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
        for row in page {
            let (decision, locator) = plan.decide(row)?;
            if decision.prune {
                let retirement = admit_one(db, decision, locator.ok_or(Error::Conflict)?).await?;
                emit(db, retirement).await?;
            }
        }
    }
    if plan.digest != reviewed {
        return Err(PruneError::PreviewChanged);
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
    sqlx::query(
        "DELETE FROM checklist.backup_object_pins WHERE backup_id=$1 AND released_at IS NOT NULL",
    )
    .bind(&proof.backup_id)
    .execute(&mut *db)
    .await?;
    sqlx::query("DELETE FROM checklist.backup_objects WHERE backup_id=$1")
        .bind(&proof.backup_id)
        .execute(&mut *db)
        .await?;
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
    sqlx::query_scalar(
        "SELECT jsonb_build_object('backup_id',g.id,'status',g.state,'format','checklist-store-snapshot',
                    'manifest_sha256',encode(g.manifest_sha256,'hex'),'captured_at',g.created_at,
                    'verified_at',g.verified_at,'object_count',g.object_count,'logical_bytes',g.logical_bytes)
         FROM checklist.backup_generations g
         JOIN checklist.objects m ON m.id=g.manifest_object AND m.sha256=g.manifest_sha256
         WHERE g.id=$1 AND g.state='complete' AND g.verified_at IS NOT NULL
            AND m.bucket_role='operator_recovery' AND m.state='available'",
    ).bind(backup_id).fetch_optional(db).await?.ok_or(Error::NotFound)
}

pub async fn pin(
    db: &mut PgConnection,
    backup_id: &str,
    pinned: bool,
    retire_upgrade: bool,
) -> Result<Value, Error> {
    lock(db).await?;
    let state: Option<Option<String>> = sqlx::query_scalar(
        "UPDATE checklist.backup_generations SET pinned=$2,
            upgrade_protection=CASE WHEN $3 AND upgrade_protection='historical' THEN NULL ELSE upgrade_protection END,
            revision=revision+1
         WHERE id=$1 AND state NOT IN ('retiring','retired')
         RETURNING upgrade_protection",
    ).bind(backup_id).bind(pinned).bind(retire_upgrade).fetch_optional(db).await?;
    if state.is_none() && pinned {
        return Err(Error::NotFound);
    }
    Ok(json!({"backup_id":backup_id, "pinned":pinned,"upgrade_protection":state.flatten()}))
}

pub async fn keep_count(db: &mut PgConnection) -> Result<i32, Error> {
    Ok(
        sqlx::query_scalar("SELECT backup_keep_count FROM checklist.installation WHERE singleton")
            .fetch_one(db)
            .await?,
    )
}
