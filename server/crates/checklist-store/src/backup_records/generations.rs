use super::{consent, event, lock, terminal_success};
use crate::{
    Error,
    admission::{Terminal, TransactionWork},
    queues::{Job, enqueue_job},
};
use checklist_domain::{backup_records::Rule, identity::Digest};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection};
use std::collections::BTreeSet;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const INVENTORY_PAGE: i64 = 128;
pub const RETENTION_JOB_KIND: &str = "automatic_backup_retention";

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
    trigger: Option<String>,
    confirmation: Option<Uuid>,
    rule: Rule,
    now: OffsetDateTime,
    first_day: time::Date,
    days: BTreeSet<time::Date>,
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
        let confirmation = consent::current(db).await?;
        let rule = confirmation
            .as_ref()
            .map_or(Rule::PROPOSED, consent::Confirmation::rule);
        let confirmation = confirmation.map(|entry| entry.id);
        let (now, capture_active): (OffsetDateTime, bool) = sqlx::query_as(
            "SELECT statement_timestamp(),
                    EXISTS(SELECT FROM checklist.backup_capture_barriers WHERE state IN ('draining','capturing'))",
        ).fetch_one(db).await?;
        Ok(Self {
            selection,
            trigger: match selection {
                Selection::Automatic(trigger) => Some(trigger.to_string()),
                _ => None,
            },
            confirmation,
            rule,
            now,
            first_day: now
                .date()
                .saturating_sub(Duration::days(i64::from(rule.daily_days) - 1)),
            days: BTreeSet::new(),
            newest: 0,
            cursor: None,
            digest: Digest::canonical(&(
                "backup-retention-v2",
                confirmation,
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
        if row.verified {
            if self.newest < self.rule.newest_count {
                self.newest += 1;
                reasons.push("newest");
            }
            if row.created_at > self.now {
                reasons.push("future_capture_time");
            }
            let day = row.created_at.date();
            if self.rule.daily_days > 0
                && (self.first_day..=self.now.date()).contains(&day)
                && self.days.insert(day)
            {
                reasons.push("daily");
            }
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
        if self.trigger.as_deref() == Some(&row.id) {
            reasons.push("completed_backup_trigger");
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
            "retained_count":self.total-self.prune,"owner_confirmed":self.confirmation.is_some(),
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
    Unconfirmed,
    CaptureActive,
}

impl PruneError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Store(error) => error.code(),
            Self::PreviewChanged => "BACKUP_PRUNE_PREVIEW_CHANGED",
            Self::Unconfirmed => "BACKUP_RETENTION_UNCONFIRMED",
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
            if decision.prune
                && (plan.confirmation.is_some()
                    || matches!(plan.selection, Selection::IncompleteOnly))
            {
                let retirement = admit_one(db, decision, locator.ok_or(Error::Conflict)?).await?;
                emit(db, retirement).await?;
            }
        }
    }
    if plan.digest != reviewed {
        return Err(PruneError::PreviewChanged);
    }
    if plan.confirmation.is_none() && !matches!(plan.selection, Selection::IncompleteOnly) {
        return Err(PruneError::Unconfirmed);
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

pub(super) async fn receipt(db: &mut PgConnection, backup_id: &str) -> Result<Value, Error> {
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

pub(super) async fn pin(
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

pub struct VerifiedBackup {
    pub manifest_object: Uuid,
    pub manifest_sha256: Digest,
    pub object_count: i64,
    pub logical_bytes: i64,
    pub captured_project_ids: Vec<String>,
}

/// Called in Store::finish_operation after independent verification and durable
/// publication. This binds the generation, receipt, and protection atomically.
pub async fn publish_verified_backup(
    db: &mut PgConnection,
    operation_id: Uuid,
    verified: VerifiedBackup,
) -> Result<TransactionWork<Terminal>, Error> {
    lock(db).await?;
    let projects: BTreeSet<_> = verified
        .captured_project_ids
        .iter()
        .map(String::as_str)
        .collect();
    if verified.object_count < 0
        || verified.logical_bytes < 0
        || projects
            .iter()
            .any(|id| !checklist_domain::identity::identifier_valid(id))
        || serde_json::to_vec(&projects)
            .map_err(|_| Error::InvalidInput)?
            .len()
            > 64 * 1024
    {
        return Err(Error::InvalidInput);
    }
    #[derive(sqlx::FromRow)]
    struct Published {
        created_at: OffsetDateTime,
        verified_at: OffsetDateTime,
        project: Option<String>,
        principal: String,
        command_id: String,
        intent: Value,
        issuer: Option<String>,
        issuer_kind: Option<String>,
    }
    let published: Option<Published> = sqlx::query_as(
        "UPDATE checklist.backup_generations g SET state='complete',revision=g.revision+1,
            completed_at=clock_timestamp(),verified_at=clock_timestamp(),manifest_object=$2,manifest_sha256=$3,
            applied_event_head=b.source_head,cleanup_proof_order=nextval('checklist.cleanup_backup_proof_order'),
            object_count=$4,logical_bytes=$5,receipt_principal=o.principal,receipt_command_id=o.command_id
         FROM checklist.operations o
         JOIN checklist.installation i ON i.incarnation=o.incarnation
         JOIN checklist.backup_capture_barriers b ON b.backup_id=o.id::text AND b.state='capturing'
         JOIN checklist.internal_receipts r ON r.id='operation-authority:' || o.id::text
               AND r.family='operation_authority'
         JOIN checklist.objects m ON m.id=$2 AND m.bucket_role='operator_recovery'
               AND m.state='available' AND m.sha256=$3
         WHERE o.id=$1 AND o.method='backup_create' AND o.state='running'
           AND g.id=b.backup_id AND g.state='capturing' AND b.source_snapshot_digest IS NOT NULL
         RETURNING g.created_at,g.verified_at,o.project_id::text AS project,o.principal::text,o.command_id::text,
                   o.intent,r.details#>>'{identity,issuer}' AS issuer,r.details#>>'{identity,kind}' AS issuer_kind",
    ).bind(operation_id).bind(verified.manifest_object).bind(verified.manifest_sha256.as_bytes())
        .bind(verified.object_count).bind(verified.logical_bytes).fetch_optional(&mut *db).await?;
    let published = published.ok_or(Error::Conflict)?;
    sqlx::query(
        "UPDATE checklist.backup_capture_barriers SET state='published' WHERE backup_id=$1",
    )
    .bind(operation_id.to_string())
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "UPDATE checklist.backup_capture_locators SET released_at=clock_timestamp()
         WHERE backup_id=$1 AND released_at IS NULL",
    )
    .bind(operation_id.to_string())
    .execute(&mut *db)
    .await?;
    let mut work = terminal_success(json!({
        "status":"complete","format":"checklist-store-snapshot","operation_id":operation_id,
        "backup_id":operation_id,"manifest_sha256":verified.manifest_sha256,"restore_supported":true,
        "captured_at": published.created_at.format(&Rfc3339).map_err(|_| Error::Conflict)?,
        "verified_at": published.verified_at.format(&Rfc3339).map_err(|_| Error::Conflict)?,
    }));
    let (origin, session) = match published.issuer_kind.as_deref() {
        Some("agent_session") => ("agent", published.issuer.as_deref().ok_or(Error::Conflict)?),
        Some("owner_device") => ("human_ui", ""),
        _ => return Err(Error::Conflict),
    };
    let proof = published.intent["owner_proof_id"]
        .as_str()
        .and_then(|raw| raw.parse().ok());
    work.events.push(event(published.project.as_deref(), None, &published.principal, "backup_created", proof, json!({
        "origin":origin,"session_id":session,"project_ids":if published.project.is_none() { Some(projects) } else { None },
        "operation_id":operation_id,"command_id":published.command_id,"manifest_sha256":verified.manifest_sha256,
        "captured_at":published.created_at.format(&Rfc3339).map_err(|_| Error::Conflict)?,
        "verified_at":published.verified_at.format(&Rfc3339).map_err(|_| Error::Conflict)?,
        "reason":published.intent["args"]["reason"],
    })));
    work.protected_refcount = 1;
    if consent::current(db).await?.is_some() {
        let trigger = operation_id.to_string();
        enqueue_job(
            db,
            &Job {
                kind: RETENTION_JOB_KIND,
                dedupe_key: &trigger,
                project_id: None,
                machine_id: None,
                target_id: &trigger,
                target_generation: None,
            },
        )
        .await?;
        work.wake_jobs = true;
    }
    Ok(work)
}
