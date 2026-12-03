use super::{event, lock, restore_args, terminal_success};
use crate::{
    Error,
    admission::{CommandDigest, OperationRun, ReceiptBody, Terminal, TransactionWork},
    media_authoring::records::body_for_storage,
    queues::{Lease, lock_lease},
};
use checklist_domain::{
    backup_records::{Method, RestoreSource},
    identity::{Digest, identifier_valid},
};
use checklist_objects::backups::StagedRecovery;
use serde::Serialize;
use serde_json::json;
use sqlx::{Connection, PgConnection};
use std::{collections::BTreeMap, path::Path};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const PREVIEW_LIST_LIMIT: u64 = 200;

/// The exact signed input available to the restore worker. The worker resolves
/// a staged upload in the private storage boundary and verifies its provenance.
pub struct RestoreSelection {
    pub source: RestoreSource,
    pub expected_manifest: Option<Digest>,
}

async fn selection(
    db: &mut PgConnection,
    run: &OperationRun,
    lease: &Lease,
) -> Result<(RestoreSelection, Uuid, String), Error> {
    let operation = lease
        .target_id
        .parse::<Uuid>()
        .map_err(|_| Error::LeaseLost)?;
    let ReceiptBody::Inline(intent) = &run.intent else {
        return Err(Error::Conflict);
    };
    let method = match intent["method"].as_str() {
        Some("restore_preview") => Method::RestorePreview,
        Some("restore_create") => Method::RestoreCreate,
        _ => return Err(Error::Conflict),
    };
    let args = &intent["args"];
    let selection = restore_args(method, args)?;
    let digest = CommandDigest::from_normalized(method.name(), None, args)?;
    let proof = intent["owner_proof_id"]
        .as_str()
        .and_then(|id| id.parse::<Uuid>().ok())
        .ok_or(Error::Unauthorized)?;
    let principal: Option<String> = sqlx::query_scalar(
        "SELECT o.principal::text FROM checklist.operations o JOIN checklist.installation i ON i.incarnation=o.incarnation
            JOIN checklist.owner_proofs p ON p.command_id::text=o.command_id AND p.principal=o.principal
               AND p.action=o.method AND p.payload_digest=o.intent_digest AND p.incarnation=i.incarnation
               AND p.signed_envelope->>'server_id'=i.server_id::text
            JOIN checklist.issuer_bindings owner ON owner.id=p.device_id AND owner.generation=p.device_generation
               AND owner.kind='owner_device' AND owner.revoked_at IS NULL
            JOIN checklist.internal_receipts r ON r.id='operation-authority:' || o.id::text
               AND r.family='operation_authority' AND r.state=$2
            WHERE o.id=$1 AND o.state='running' AND o.method=$3
              AND o.project_id IS NULL AND p.project_id IS NULL AND p.challenge_id=$4
              AND o.intent_digest=$5 AND o.intent=$6",
    ).bind(operation).bind(lease.epoch.to_string()).bind(method.name()).bind(proof)
        .bind(digest.bytes()).bind(intent).fetch_optional(db).await?;
    Ok((selection, proof, principal.ok_or(Error::Unauthorized)?))
}

async fn managed_manifest(
    db: &mut PgConnection,
    id: &str,
) -> Result<Option<(Uuid, Vec<u8>, bool)>, Error> {
    Ok(sqlx::query_as(
        "SELECT g.manifest_object,g.manifest_sha256::bytea,
                m.provider_version IS NULL AND m.bucket='checklist-recovery'
                AND m.object_key='system/backups/'||g.id||'/manifest/'||m.id::text
         FROM checklist.backup_generations g
         JOIN checklist.objects m ON m.id=g.manifest_object
         WHERE g.id=$1 AND g.state='complete' AND g.verified_at IS NOT NULL
           AND m.bucket_role='operator_recovery' AND m.state='available' AND g.manifest_sha256=m.sha256
         FOR SHARE OF g,m",
    ).bind(id).fetch_optional(db).await?)
}

fn refusal(code: &str) -> Terminal {
    let (message, details) = match code {
        "BACKUP_INCOMPLETE" => (
            "This backup has no complete verified publication.",
            json!({"state":"incomplete","reason":"no_verified_publication"}),
        ),
        "RESTORE_PREVIEW_CHANGED" => (
            "The backup changed after preview. Preview it again before restoring.",
            json!({}),
        ),
        "RESTORE_SOURCE_UNSUPPORTED" => (
            "This worker restores managed PostgreSQL backups only.",
            json!({}),
        ),
        _ => (
            "The verified restore belongs to another original intent.",
            json!({}),
        ),
    };
    Terminal::Failure {
        code: code.into(),
        body: Some(ReceiptBody::Inline(
            json!({"message":message,"details":details}),
        )),
    }
}

pub(super) async fn preflight_source(
    db: &mut PgConnection,
    selected: &RestoreSelection,
) -> Result<Result<(), Terminal>, Error> {
    if let RestoreSource::BackupId(id) = &selected.source {
        lock(db).await?;
        let Some((_, bytes, supported_locator)) = managed_manifest(db, id).await? else {
            return Ok(Err(refusal("BACKUP_INCOMPLETE")));
        };
        if !supported_locator || !Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == *id) {
            return Ok(Err(refusal("RESTORE_SOURCE_UNSUPPORTED")));
        }
        let digest = Digest::from_slice(&bytes)?;
        if selected
            .expected_manifest
            .is_some_and(|expected| expected != digest)
        {
            return Ok(Err(refusal("RESTORE_PREVIEW_CHANGED")));
        }
        Ok(Ok(()))
    } else {
        Ok(Err(refusal("RESTORE_SOURCE_UNSUPPORTED")))
    }
}

async fn protected_manifest(
    db: &mut PgConnection,
    backup_id: &str,
    operation: &str,
) -> Result<Option<Digest>, Error> {
    let Some((object, digest, true)) = managed_manifest(db, backup_id).await? else {
        return Ok(None);
    };
    let protected: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.storage_holds
         WHERE id='restore:' || $1 AND object_id=$2 AND owner_reference_id=$3
           AND kind='restore_backup' AND state='active')",
    )
    .bind(operation)
    .bind(object)
    .bind(backup_id)
    .fetch_one(db)
    .await?;
    protected
        .then(|| Digest::from_slice(&digest).map_err(Error::from))
        .transpose()
}

/// Verify the committed source protection and the live worker lease before
/// opening the operator locator. A terminal refusal performs no byte I/O.
pub async fn begin_restore(
    db: &mut PgConnection,
    run: &OperationRun,
    lease: &Lease,
) -> Result<Result<RestoreSelection, Terminal>, Error> {
    let (selected, _, _) = selection(db, run, lease).await?;
    let identity = sqlx::query_as::<_, (Uuid, Uuid)>(
        "SELECT server_id,incarnation FROM checklist.installation",
    )
    .fetch_one(&mut *db)
    .await?;
    let job = lock_lease(
        db,
        crate::base::Identity {
            server_id: identity.0,
            incarnation: identity.1,
        },
        lease,
    )
    .await?;
    if job.kind != "operation"
        || job.target_id != lease.target_id
        || job.dedupe_key != lease.target_id
    {
        return Err(Error::LeaseLost);
    }
    if let RestoreSource::BackupId(id) = &selected.source {
        lock(db).await?;
        let Some(digest) = protected_manifest(db, id, &lease.target_id).await? else {
            return Ok(Err(refusal("BACKUP_INCOMPLETE")));
        };
        if selected
            .expected_manifest
            .is_some_and(|expected| expected != digest)
        {
            return Ok(Err(refusal("RESTORE_PREVIEW_CHANGED")));
        }
        Ok(Ok(selected))
    } else {
        Ok(Err(refusal("RESTORE_SOURCE_UNSUPPORTED")))
    }
}

/// After terminal failure or interruption, release in a separate transaction
/// once the original worker is stopped and any unknown byte effect is reconciled.
/// The durable operation identifies the original hold even after lease reclaim.
pub async fn release_restore_hold(db: &mut PgConnection, operation: Uuid) -> Result<(), Error> {
    lock(db).await?;
    sqlx::query(
        "UPDATE checklist.storage_holds h SET state='released',revision=h.revision+1
         FROM checklist.operations o
         WHERE o.id=$1 AND o.method IN ('restore_preview','restore_create') AND o.state IN ('succeeded','failed')
           AND h.id='restore:' || o.id::text
           AND h.owner_reference_id=o.intent#>>'{args,backup_id}'
           AND h.kind='restore_backup' AND h.state='active'",
    )
    .bind(operation)
    .execute(db)
    .await?;
    Ok(())
}

/// Only the private restore worker supplies a verified observation. No
/// operator locator, staging URL, recovery manifest, or device proof is returned.
pub struct VerifiedRestore {
    pub source: RestoreSource,
    pub manifest_sha256: Digest,
    pub result: RestoreResult,
}

/// Bounded, owner-facing facts read from the verified source. Physical
/// locators and unfiltered manifest content stay inside the operator lane.
pub struct PreviewSummary {
    pub schema: u32,
    pub store_id: Uuid,
    pub captured_at: Option<OffsetDateTime>,
    pub verified_at: OffsetDateTime,
    pub record_families: BTreeMap<String, u64>,
    pub project_count: u64,
    pub projects: Vec<PreviewProject>,
    pub managed_files: u64,
    pub managed_bytes: u64,
    pub unavailable_count: u64,
    pub unavailable: Vec<UnavailableContent>,
    pub external_reference_count: u64,
}

#[derive(Serialize)]
pub struct PreviewProject {
    pub id: String,
    pub name: String,
    pub archived: bool,
}

#[derive(Serialize)]
pub struct UnavailableContent {
    /// Opaque identifier for the unavailable content, with no path suffix.
    pub authority: String,
    pub reason: String,
}

impl PreviewSummary {
    fn valid_contents(&self) -> bool {
        self.projects.len() as u64 == self.project_count.min(PREVIEW_LIST_LIMIT)
            && self.projects.iter().all(|project| {
                identifier_valid(&project.id)
                    && !project.id.contains(['/', '\\'])
                    && project.name.chars().count() <= 200
            })
            && self.projects.windows(2).all(|pair| pair[0].id < pair[1].id)
            && self.unavailable.len() as u64 == self.unavailable_count.min(PREVIEW_LIST_LIMIT)
            && self.unavailable.iter().all(|item| {
                identifier_valid(&item.authority)
                    && item.authority.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':')
                    })
                    && item.reason.len() <= 64
                    && item
                        .reason
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_lowercase)
                    && item.reason.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            })
    }
}

pub enum RestoreResult {
    Preview(PreviewSummary),
    /// The isolated target was verified, fenced and durably published.
    Created {
        restore_id: Uuid,
        store_incarnation: Uuid,
    },
}

/// Check the catalog read from the restored dump against the authenticated bytes
/// before returning a preview or fencing a durable isolated copy.
pub async fn verify_isolated_restore(
    db: &mut PgConnection,
    staged: &StagedRecovery,
    directory: &Path,
    server: Uuid,
    create: Option<Uuid>,
) -> Result<RestoreResult, Error> {
    let mut tx = db.begin().await?;
    let exact: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.installation WHERE singleton AND server_id=$1
           AND incarnation=$2 AND event_head=$3 AND NOT pg_is_in_recovery())",
    )
    .bind(server)
    .bind(staged.incarnation())
    .bind(staged.event_head())
    .fetch_one(&mut *tx)
    .await?;
    if !exact {
        return Err(Error::RetentionUnproved);
    }
    staged
        .verify_inventory(&mut tx, directory)
        .await
        .map_err(|_| Error::RetentionUnproved)?;
    let outcome = if let Some(restore_id) = create {
        let store_incarnation = Uuid::new_v4();
        crate::admission::restore_operations(&mut tx).await?;
        sqlx::raw_sql(include_str!("../importer/restore.sql"))
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE checklist.installation SET incarnation=$1,admission_mode='fenced',
               authority_epoch=authority_epoch+1,event_window_epoch=event_window_epoch+1 WHERE singleton",
        ).bind(store_incarnation).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO checklist.internal_receipts(id,family,revision,state,created_at,details)
             VALUES ($1,'application_restore',1,'fenced',clock_timestamp(),$2)",
        )
        .bind(format!("restore:{store_incarnation}"))
        .bind(json!({
            "source_incarnation":staged.incarnation(), "backup_generation":staged.generation(),
            "operation_id":restore_id, "manifest":Digest::from_slice(&staged.manifest_sha256())?,
            "dump":Digest::from_slice(&staged.database_proof().sha256)?,
        }))
        .execute(&mut *tx)
        .await?;
        RestoreResult::Created {
            restore_id,
            store_incarnation,
        }
    } else {
        RestoreResult::Preview(isolated_preview(&mut tx, staged, server).await?)
    };
    tx.commit().await?;
    Ok(outcome)
}

async fn isolated_preview(
    db: &mut PgConnection,
    staged: &StagedRecovery,
    server: Uuid,
) -> Result<PreviewSummary, Error> {
    let (schema, verified_at, project_count, unavailable_count): (i64, OffsetDateTime, i64, i64) = sqlx::query_as(
        "SELECT (SELECT max(version) FROM public._sqlx_migrations WHERE success), clock_timestamp(),
                (SELECT count(*) FROM checklist.projects),
                (SELECT count(*) FROM checklist.objects WHERE bucket_role='managed' AND state IN ('missing','quarantined'))",
    ).fetch_one(&mut *db).await?;
    let record_families: sqlx::types::Json<BTreeMap<String, u64>> = sqlx::query_scalar(
        "SELECT jsonb_build_object('projects',(SELECT count(*) FROM checklist.projects),
            'tickets',(SELECT count(*) FROM checklist.tickets),'epics',(SELECT count(*) FROM checklist.epics),
            'triages',(SELECT count(*) FROM checklist.triages),'relations',(SELECT count(*) FROM checklist.relations),
            'reviews',(SELECT count(*) FROM checklist.reviews),'human_requests',(SELECT count(*) FROM checklist.human_requests),
            'messages',(SELECT count(*) FROM checklist.messages),'attachments',(SELECT count(*) FROM checklist.attachments))",
    ).fetch_one(&mut *db).await?;
    let projects = sqlx::query_as::<_, (String, String, bool)>(
        "SELECT id::text,left(name,200),archived FROM checklist.projects ORDER BY id COLLATE \"C\" LIMIT 200",
    ).fetch_all(&mut *db).await?.into_iter().map(|(id, name, archived)| PreviewProject { id, name, archived }).collect();
    let unavailable = sqlx::query_as::<_, (String, String)>(
        "SELECT id::text,state FROM checklist.objects WHERE bucket_role='managed' AND state IN ('missing','quarantined')
         ORDER BY id LIMIT 200",
    ).fetch_all(db).await?.into_iter().map(|(authority, reason)| UnavailableContent { authority, reason }).collect();
    Ok(PreviewSummary {
        schema: schema.try_into().map_err(|_| Error::RetentionUnproved)?,
        store_id: server,
        captured_at: Some(staged.captured_at()),
        verified_at,
        record_families: record_families.0,
        project_count: project_count as u64,
        projects,
        managed_files: staged.object_count() as u64,
        managed_bytes: staged.logical_bytes() as u64,
        unavailable_count: unavailable_count as u64,
        unavailable,
        external_reference_count: 0,
    })
}

pub async fn finish_restore(
    db: &mut PgConnection,
    run: &OperationRun,
    lease: &Lease,
    verified: &VerifiedRestore,
) -> Result<TransactionWork<Terminal>, Error> {
    let (selected, proof_id, principal) = selection(db, run, lease).await?;
    if selected.source != verified.source {
        return Ok(TransactionWork::new(refusal("RESTORE_TARGET_MISMATCH")));
    }
    if let Some(expected) = selected.expected_manifest
        && verified.manifest_sha256 != expected
    {
        return Ok(TransactionWork::new(refusal("RESTORE_PREVIEW_CHANGED")));
    }
    if let RestoreSource::BackupId(id) = &selected.source {
        lock(db).await?;
        if protected_manifest(db, id, &lease.target_id).await? != Some(verified.manifest_sha256) {
            return Ok(TransactionWork::new(refusal("RESTORE_PREVIEW_CHANGED")));
        }
    }
    let mut data = match (&verified.result, selected.expected_manifest) {
        (RestoreResult::Preview(summary), None)
            if summary.schema > 0
                && !summary.store_id.is_nil()
                && summary.valid_contents()
                && summary.record_families.len() <= 128
                && summary
                    .record_families
                    .keys()
                    .all(|family| identifier_valid(family)) =>
        {
            let captured_at = summary
                .captured_at
                .map(|time| time.format(&Rfc3339))
                .transpose()
                .map_err(|_| Error::Conflict)?;
            let verified_at = summary
                .verified_at
                .format(&Rfc3339)
                .map_err(|_| Error::Conflict)?;
            json!({"state":"complete","schema":summary.schema,"store_id":summary.store_id,
                "captured_at":captured_at,"verified_at":verified_at,"record_families":summary.record_families,
                "project_count":summary.project_count,"projects":summary.projects,
                "managed_files":summary.managed_files,"managed_bytes":summary.managed_bytes,
                "unavailable_count":summary.unavailable_count,"unavailable":summary.unavailable,
                "external_reference_count":summary.external_reference_count,
                "existing_store_preserved":true,"authority":"new_incarnation_recovery_required"})
        }
        (
            RestoreResult::Created {
                restore_id,
                store_incarnation,
            },
            Some(_),
        ) if !restore_id.is_nil() && !store_incarnation.is_nil() => {
            let current: Uuid =
                sqlx::query_scalar("SELECT incarnation FROM checklist.installation")
                    .fetch_one(&mut *db)
                    .await?;
            if current == *store_incarnation {
                return Ok(TransactionWork::new(refusal("RESTORE_TARGET_MISMATCH")));
            }
            json!({"status":"complete","restore_id":restore_id,"store_incarnation":store_incarnation,
                   "existing_store_preserved":true,"dispatch":"quarantined"})
        }
        _ => return Ok(TransactionWork::new(refusal("RESTORE_TARGET_MISMATCH"))),
    };
    data["manifest_sha256"] = json!(verified.manifest_sha256);
    match &verified.source {
        RestoreSource::BackupId(id) => {
            data["backup_id"] = json!(id);
            sqlx::query(
                "UPDATE checklist.storage_holds SET state='released',revision=revision+1
                 WHERE id='restore:' || $1 AND kind='restore_backup' AND state='active'",
            )
            .bind(&lease.target_id)
            .execute(&mut *db)
            .await?;
        }
        RestoreSource::StagedUploadId(id) => data["staged_upload_id"] = json!(id),
    }
    if matches!(verified.result, RestoreResult::Preview(_)) {
        return Ok(TransactionWork::new(Terminal::Success(
            body_for_storage(db, &data).await?,
        )));
    }
    let mut work = terminal_success(data.clone());
    work.events.push(event(
        None,
        None,
        &principal,
        "restore_copy_created",
        Some(proof_id),
        data,
    ));
    Ok(work)
}
