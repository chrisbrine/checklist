use super::{event, lock, restore_args, terminal_success};
use checklist_store_admission::body_for_storage;
use checklist_store_admission::queues::{Lease, lock_lease};
use checklist_store_admission::{
    CommandDigest, OperationRun, ReceiptBody, Terminal, TransactionWork,
};
use checklist_store_core::Error;

use checklist_domain::{
    backup_records::{Method, RestoreSource},
    identity::Digest,
};
use checklist_store_backup_records::restore::publish_result;
pub use checklist_store_backup_records::restore::{
    PreviewProject, PreviewSummary, RestoreResult, RestoreSelection, UnavailableContent,
    VerifiedRestore, release_restore_hold, verify_isolated_restore,
};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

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
            JOIN checklist.owner_proofs p
               ON p.command_id=CASE WHEN pg_input_is_valid(o.command_id,'uuid')
                    AND o.command_id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                    THEN o.command_id::uuid END
               AND p.principal=o.principal
               AND p.action=o.method AND p.payload_digest=o.intent_digest AND p.incarnation=i.incarnation
               AND i.server_id=CASE WHEN pg_input_is_valid(p.signed_envelope->>'server_id','uuid')
                    AND (p.signed_envelope->>'server_id') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                    THEN (p.signed_envelope->>'server_id')::uuid END
            JOIN checklist.issuer_bindings owner ON owner.id=p.device_id AND owner.generation=p.device_generation
               AND ((owner.kind='owner_device' AND p.proof_kind='owner_device')
                    OR (owner.kind='browser_reader' AND p.proof_kind='browser_authelia_session'))
               AND owner.revoked_at IS NULL
            JOIN checklist.internal_receipts r ON r.id='operation-authority:' || o.id::text
               AND r.family='operation_authority' AND r.state=$2
            WHERE o.id=$1 AND o.state='running' AND o.method=$3
              AND o.project_id IS NULL AND p.project_id IS NULL AND p.challenge_id=$4
              AND o.intent_digest=$5 AND o.intent=$6",
    ).bind(operation).bind(lease.epoch().to_string()).bind(method.name()).bind(proof)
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
        checklist_store_core::Identity {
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
    let Some(data) =
        publish_result(db, verified, selected.expected_manifest, &lease.target_id).await?
    else {
        return Ok(TransactionWork::new(refusal("RESTORE_TARGET_MISMATCH")));
    };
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
