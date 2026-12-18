//! Durable, credential-free recovery projection for staged `attachment_add` receipts (CL-573).

use super::{CredentialIdentity, ReceiptAddress};
use checklist_object_operations::versions::hash_text;
use checklist_store_admission::{Interruption, Operation, OperationState, Receipt, ReceiptOutcome, Terminal};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

type UploadMeta = (Uuid, Option<String>, Option<String>, String, Vec<u8>, i64, OffsetDateTime, bool, String, bool);

/// Load durable attachment recovery metadata for an authenticated `attachment_add` receipt.
pub(super) async fn project(
    db: &mut PgConnection, subject: &CredentialIdentity, address: &ReceiptAddress, receipt: &Receipt,
) -> Result<Option<Value>, Error> {
    if address.method != "attachment_add" { return Ok(None); }
    let op: Option<(Option<Value>, bool, bool)> = sqlx::query_as(
        "SELECT intent::jsonb, recoverable, outcome_unknown FROM checklist.operations WHERE principal=$1 AND command_id=$2",
    )
    .bind(&subject.principal).bind(&address.command_id).fetch_optional(&mut *db).await?;
    let Some((Some(intent), op_recoverable, op_unknown)) = op else { return Ok(None); };
    let Some(upload_id) = intent["upload_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) else { return Ok(None); };
    let Some((meta, transfer_finished)) = load_upload_and_transfer(db, subject, address.project.as_deref(), upload_id).await? else {
        return Ok(None);
    };
    let (_, task_id, task_key, name, sha256, size, expires_at, expired, upload_state, authority_matches) = meta;
    let (resume_stage, resumable) = classify_stage(&receipt.outcome, (op_recoverable, op_unknown), (&upload_state, expired, transfer_finished, authority_matches));
    let expires_str = expires_at.format(&Rfc3339).map_err(|_| Error::Conflict)?;
    let description = intent["description"].as_str().map(str::to_owned);
    Ok(Some(json!({
        "resume_stage": resume_stage, "resumable": resumable, "staged_upload": upload_id,
        "task_id": task_id, "task_key": task_key, "name": name, "expected_sha256": hash_text(&sha256), "size": size,
        "description": description, "expires_at": expires_str, "upload_state": upload_state,
        "transfer_finished": transfer_finished,
    })))
}

async fn load_upload_and_transfer(
    db: &mut PgConnection, subject: &CredentialIdentity, project: Option<&str>, upload_id: Uuid,
) -> Result<Option<(UploadMeta, bool)>, Error> {
    let upload: Option<UploadMeta> = sqlx::query_as(
        "SELECT u.object_id, o.ticket_id::text, t.key, o.display_name, o.sha256::bytea, o.size::bigint,
                u.expires_at, u.expires_at <= clock_timestamp(), u.state,
                COALESCE(u.issuer_id = $4 AND u.issuer_generation <= $5 AND g.generation IS NOT NULL
                  AND u.grant_generation = g.generation AND u.authority_epoch = $6
                  AND u.incarnation = i.incarnation AND u.capability = 'attachment_add'
                  AND u.staging_version IS NULL AND o.provider_version IS NULL
                  AND o.bucket_role = 'managed', false)
         FROM checklist.uploads u
         JOIN checklist.objects o ON o.id = u.object_id
         JOIN checklist.installation i ON i.singleton
         LEFT JOIN checklist.tickets t ON t.project_id = o.project_id AND t.id = o.ticket_id
         LEFT JOIN checklist.project_grants g ON g.project_id = o.project_id AND g.issuer_id = $4 AND g.revoked_at IS NULL
         WHERE u.id = $1 AND u.principal = $2 AND o.project_id IS NOT DISTINCT FROM $3",
    )
    .bind(upload_id).bind(&subject.principal).bind(project).bind(&subject.id).bind(subject.generation).bind(subject.epoch)
    .fetch_optional(&mut *db).await?;
    let Some(meta) = upload else { return Ok(None); };
    let (has_finished, has_active): (bool, bool) = sqlx::query_as(
        "SELECT COALESCE(bool_or(a.finished_at IS NOT NULL), false),
                COALESCE(bool_or(a.id IS NOT NULL AND a.finished_at IS NULL AND a.deadline > clock_timestamp()), false)
         FROM checklist.transfer_grants g LEFT JOIN checklist.transfer_admissions a ON a.grant_id=g.id
         WHERE g.object_id=$1 AND g.upload_id=$2 AND g.method='PUT'",
    )
    .bind(meta.0).bind(upload_id).fetch_one(&mut *db).await?;
    Ok(Some((meta, has_finished && !has_active)))
}

fn classify_stage(
    outcome: &ReceiptOutcome, op_flags: (bool, bool), upload: (&str, bool, bool, bool),
) -> (&'static str, bool) {
    match outcome {
        ReceiptOutcome::Terminal(Terminal::Success(_))
        | ReceiptOutcome::Operation(Operation { state: OperationState::Succeeded(_), .. }) => ("committed", false),
        ReceiptOutcome::Operation(op) => classify_operation(op, op_flags, upload),
        ReceiptOutcome::HistoricalStatus { state } if state == "succeeded" => ("committed", false),
        ReceiptOutcome::Terminal(Terminal::Failure { .. }) | ReceiptOutcome::HistoricalStatus { .. } => ("failed", false),
    }
}

fn is_ready_upload((state, expired, transfer_finished, authority_matches): (&str, bool, bool, bool)) -> bool {
    state == "reserved" && !expired && transfer_finished && authority_matches
}

fn classify_operation(
    op: &Operation, (op_recoverable, op_unknown): (bool, bool), upload: (&str, bool, bool, bool),
) -> (&'static str, bool) {
    if op.outcome_unknown || op_unknown || matches!(upload.0, "copying" | "copy_dispatched") {
        return ("uncertain", false);
    }
    if matches!(op.state, OperationState::Interrupted(Interruption::Interrupted)) && is_ready_upload(upload) {
        return ("unstarted", op.recoverable && op_recoverable);
    }
    if matches!(op.state, OperationState::Queued | OperationState::Running) { ("uncertain", false) } else { ("failed", false) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_store_admission::ReceiptBody;

    #[test]
    fn classifies_committed_unstarted_uncertain_and_failed_stages() {
        let op = |state, outcome_unknown, recoverable| ReceiptOutcome::Operation(Operation {
            id: Uuid::nil(), revision: 2, state, outcome_unknown, recoverable,
        });
        assert_eq!(classify_stage(&op(OperationState::Succeeded(ReceiptBody::Inline(json!({}))), false, false), (false, false), ("published", false, true, true)), ("committed", false));
        assert_eq!(classify_stage(&op(OperationState::Interrupted(Interruption::Interrupted), false, true), (true, false), ("reserved", false, true, true)), ("unstarted", true));
        assert_eq!(classify_stage(&op(OperationState::Interrupted(Interruption::Interrupted), false, true), (true, false), ("reserved", false, true, false)), ("failed", false));
        assert_eq!(classify_stage(&op(OperationState::Interrupted(Interruption::Interrupted), true, false), (false, true), ("copying", false, true, true)), ("uncertain", false));
        assert_eq!(classify_stage(&op(OperationState::Interrupted(Interruption::Interrupted), false, true), (true, false), ("reserved", true, true, true)), ("failed", false));
        assert_eq!(classify_stage(&op(OperationState::Interrupted(Interruption::Interrupted), false, true), (true, false), ("reserved", false, false, true)), ("failed", false));
        assert_eq!(classify_stage(&op(OperationState::Interrupted(Interruption::Restored), false, false), (false, false), ("reserved", false, true, true)), ("failed", false));
    }
}
