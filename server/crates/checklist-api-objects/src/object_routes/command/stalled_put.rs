//! Stalled managed upload completion recovery and classification (CL-571).

use super::{Failure, Intent, submission::Submission};
use crate::base::mcp::reconciliation::{ReconciliationContext, attach_http_error};
use axum::http::StatusCode;
use checklist_object_operations::{backend::{self, Locator, Maintenance, ObjectProof}, versions::{Authority, Error as ObjectsError, Issuer}};
use checklist_store_core::Error as StoreError;
use serde_json::json;
use sqlx::{PgConnection, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

const VERIFY_TIMEOUT: Duration = Duration::from_secs(15);
const MSG_ACCESS: &str = "Current credentials do not authorize this upload or project. Re-check access with project_list or service_info before starting a new upload.";
const MSG_EXPIRED: &str = "Staged upload expired; reserve and upload a new staged object as a new intent (omit command_id).";
const MSG_PENDING: &str = "Upload publication is already in progress or published under another command; inspect the target attachment or commit receipt before retrying.";
const MSG_IN_FLIGHT: &str = "Staged upload transfer is still in flight; wait briefly and retry this commit with the same command_id.";
const MSG_FAILED: &str = "Reserve and upload a new staged object as a new intent (omit command_id).";
const MSG_CHANGED: &str = "Staged bytes do not match expected digest; reserve and upload a fresh staged object as a new intent (omit command_id).";
struct StagedRow { object: Uuid, commit_command: Option<Uuid>, staging: Locator, proof: ObjectProof, expired: bool, state: String }
struct TransferProbe {
    grant_id: Uuid,
    grant_active: bool,
    admission_id: Option<Uuid>,
    finished: bool,
    deadline_active: bool,
    has_active_unused_grant: bool,
}

/// Inspect and, when staging bytes are already verified in S3, complete a stalled
/// PUT admission before running normal commit/attachment_add admission.
pub(super) async fn prepare_commit(input: &Submission<'_>, issuer: &Issuer<'_>) -> Result<(), Failure> {
    let (Some(maintenance), Some((upload, command))) = (input.maintenance, commit_target(input.intent)) else { return Ok(()); };
    let ctx = make_ctx(input.intent, input.project, input.mutation.command_id, issuer.owner);
    let Some((row, probe)) = inspect_db(input, maintenance, issuer, (upload, command), &ctx).await? else { return Ok(()); };
    resolve_probe(input, maintenance, issuer, (upload, &row, probe), &ctx).await
}

pub(super) fn enrich_commit_failure(mut failure: Failure, project: &str, intent: &Intent) -> Failure {
    if commit_target(intent).is_none() || failure.details.get("upload_reconciliation").is_some() { return failure; }
    let meta = match failure.code.as_str() {
        "SOURCE_CHANGED" => ("changed_bytes", false, MSG_CHANGED),
        "FORBIDDEN" => ("access_revoked", false, MSG_ACCESS),
        _ => return failure,
    };
    let cmd = failure.command.as_ref().map(|(id, _)| id.clone());
    let ctx = ReconciliationContext { method: Some(intent.method()), project_id: Some(project), command_id: cmd.as_deref(), operation_id: None, audience: None };
    attach_upload_fields(&mut failure, meta, &ctx);
    failure
}

fn commit_target(intent: &Intent) -> Option<(Uuid, Uuid)> {
    match intent {
        Intent::Commit(upload, command, _) => Some((*upload, *command)),
        Intent::Add(command, add) if !add.staged_upload.is_nil() => Some((add.staged_upload, *command)),
        _ => None,
    }
}
fn make_ctx<'a>(intent: &'a Intent, project: &'a str, command_id: &'a str, owner: bool) -> ReconciliationContext<'a> {
    ReconciliationContext { method: Some(intent.method()), project_id: Some(project), command_id: Some(command_id), operation_id: None, audience: Some(if owner { "owner" } else { "agent" }) }
}
async fn begin_short(maintenance: &Maintenance) -> Result<Transaction<'static, Postgres>, Failure> {
    let mut db = maintenance.primary().begin().await.map_err(StoreError::from)?;
    sqlx::query("SET LOCAL lock_timeout='1500ms'").execute(&mut *db).await.map_err(StoreError::from)?;
    sqlx::query("SET LOCAL statement_timeout='5s'").execute(&mut *db).await.map_err(StoreError::from)?;
    Ok(db)
}

async fn inspect_db(
    input: &Submission<'_>, maintenance: &Maintenance, issuer: &Issuer<'_>,
    (upload, command): (Uuid, Uuid), ctx: &ReconciliationContext<'_>,
) -> Result<Option<(StagedRow, Option<TransferProbe>)>, Failure> {
    let mut db = begin_short(maintenance).await?;
    let auth = lock_authority(&mut db, input, issuer, ctx).await?;
    let can_reconcile = input
        .identity
        .can_reconcile_stalled_upload(
            &mut db, (input.caller.access, input.project),
            (input.intent.method(), input.args, input.mutation), (issuer.owner, auth.grant_generation),
        )
        .await?;
    let row = if can_reconcile { load_staged(&mut db, input.project, issuer, &auth, upload).await? } else { None };
    let out = match row.filter(|r| r.commit_command != Some(command)) {
        Some(row) => {
            let probe = if row.state == "reserved" && !row.expired { load_transfer_probe(&mut db, row.object, upload).await? } else { None };
            Some((row, probe))
        }
        None => None,
    };
    db.commit().await.map_err(StoreError::from)?;
    Ok(out)
}

async fn resolve_probe(
    input: &Submission<'_>, maintenance: &Maintenance, issuer: &Issuer<'_>,
    (upload, row, probe): (Uuid, &StagedRow, Option<TransferProbe>), ctx: &ReconciliationContext<'_>,
) -> Result<(), Failure> {
    if matches!(row.state.as_str(), "copying" | "copy_dispatched" | "published") {
        return Err(upload_failure(StatusCode::PRECONDITION_FAILED, "REVISION_CONFLICT", ("pending_publication", row.state != "published", MSG_PENDING), ctx, None));
    }
    if row.state == "expired" || row.expired {
        return Err(upload_failure(StatusCode::GONE, "OBJECT_UNAVAILABLE", ("expired", false, MSG_EXPIRED), ctx, None));
    }
    if row.state != "reserved" { return Ok(()); }
    resolve_reserved_probe(input, maintenance, issuer, (upload, row, probe), ctx).await
}
async fn resolve_reserved_probe(
    input: &Submission<'_>, maintenance: &Maintenance, issuer: &Issuer<'_>,
    (upload, row, probe): (Uuid, &StagedRow, Option<TransferProbe>), ctx: &ReconciliationContext<'_>,
) -> Result<(), Failure> {
    let Some(p) = probe else { return Err(failed_err(ctx)); };
    if p.admission_id.is_some() && !p.finished { return reconcile_unfinished(input, maintenance, issuer, (upload, row, p), ctx).await; }
    if p.admission_id.is_some() {
        let present = tokio::time::timeout(VERIFY_TIMEOUT, maintenance.present(&row.staging, false)).await;
        return if matches!(present, Ok(Ok(false))) { Err(missing_err(p.has_active_unused_grant, input.mutation.command_id, ctx)) } else { Ok(()) };
    }
    Err(missing_err(p.grant_active || p.has_active_unused_grant, input.mutation.command_id, ctx))
}
async fn reconcile_unfinished(
    input: &Submission<'_>, maintenance: &Maintenance, issuer: &Issuer<'_>,
    (upload, row, probe): (Uuid, &StagedRow, TransferProbe), ctx: &ReconciliationContext<'_>,
) -> Result<(), Failure> {
    let adm_id = probe.admission_id.expect("checked unfinished admission");
    match tokio::time::timeout(VERIFY_TIMEOUT, maintenance.verify(&row.staging, &row.proof)).await {
        Ok(Ok(())) => stamp_finished(input, maintenance, issuer, (upload, probe.grant_id, adm_id), ctx).await,
        Ok(Err(backend::Error::Unverified)) => Err(upload_failure(StatusCode::CONFLICT, "SOURCE_CHANGED", ("changed_bytes", false, MSG_CHANGED), ctx, None)),
        Ok(Err(backend::Error::Missing)) if !probe.deadline_active => Err(missing_err(probe.has_active_unused_grant, input.mutation.command_id, ctx)),
        Ok(Err(_)) | Err(_) if probe.deadline_active => Err(in_flight_err(input.mutation.command_id, ctx)),
        Ok(Err(_)) | Err(_) => Ok(()),
    }
}

async fn stamp_finished(
    input: &Submission<'_>, maintenance: &Maintenance, issuer: &Issuer<'_>,
    (upload, grant_id, admission_id): (Uuid, Uuid, Uuid), ctx: &ReconciliationContext<'_>,
) -> Result<(), Failure> {
    let mut db = begin_short(maintenance).await?;
    let auth = lock_authority(&mut db, input, issuer, ctx).await?;
    let reserved: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
         WHERE u.id=$1 AND o.project_id=$2 AND u.state='reserved' AND u.expires_at > clock_timestamp()
           AND u.commit_command_id IS NULL AND u.issuer_id=$3 AND u.principal=$4 AND u.issuer_generation <= $5
           AND u.grant_generation=$6 AND u.authority_epoch=$7 AND u.incarnation=$8 AND u.capability=$9
           AND u.staging_version IS NULL AND o.provider_version IS NULL AND o.bucket_role='managed'
         FOR UPDATE OF u",
    )
    .bind(upload).bind(input.project).bind(issuer.id).bind(&auth.principal).bind(auth.issuer_generation)
    .bind(auth.grant_generation).bind(auth.epoch).bind(auth.incarnation).bind(issuer.capability)
    .fetch_optional(&mut *db).await.map_err(StoreError::from)?;
    if reserved.is_some() {
        sqlx::query(
            "WITH ended AS (SELECT clock_timestamp() AS at)
             UPDATE checklist.transfer_admissions
             SET edge_ended_at=COALESCE(edge_ended_at, GREATEST(ended.at, started_at)),
                 proxy_ended_at=COALESCE(proxy_ended_at, GREATEST(ended.at, started_at)),
                 finished_at=GREATEST(ended.at, started_at, COALESCE(edge_ended_at, ended.at), COALESCE(proxy_ended_at, ended.at))
             FROM ended WHERE id=$1 AND grant_id=$2 AND finished_at IS NULL
               AND grant_id IN (SELECT id FROM checklist.transfer_grants WHERE id=$2 AND upload_id=$3)",
        )
        .bind(admission_id).bind(grant_id).bind(upload).execute(&mut *db).await.map_err(StoreError::from)?;
    }
    db.commit().await.map_err(StoreError::from)?;
    Ok(())
}

async fn lock_authority(db: &mut PgConnection, input: &Submission<'_>, issuer: &Issuer<'_>, ctx: &ReconciliationContext<'_>) -> Result<Authority, Failure> {
    let auth = match issuer.lock(db, input.project).await {
        Ok(auth) => auth,
        Err(ObjectsError::Forbidden) => return Err(upload_failure(StatusCode::FORBIDDEN, "FORBIDDEN", ("access_revoked", false, MSG_ACCESS), ctx, None)),
        Err(err) => return Err(Failure::from(err)),
    };
    let subject = match input
        .identity
        .authenticate_on(db, input.caller.access, input.caller.subject.audience())
        .await
    {
        Ok(subject) => subject,
        Err(err) => return Err(revoked_auth_failure(err, ctx)),
    };
    if subject.issuer_id() != input.caller.subject.issuer_id()
        || subject.principal() != auth.principal
        || subject.generation() != auth.issuer_generation
        || subject.authority_epoch() != auth.epoch
    {
        return Err(revoked_auth_failure(checklist_store_core::AuthError::Unauthenticated, ctx));
    }
    Ok(auth)
}

fn revoked_auth_failure(err: checklist_store_core::AuthError, ctx: &ReconciliationContext<'_>) -> Failure {
    let mut failure = Failure::from(err);
    if matches!(failure.status, StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED) {
        attach_upload_fields(&mut failure, ("access_revoked", false, MSG_ACCESS), ctx);
    }
    failure
}

async fn load_staged(db: &mut PgConnection, project: &str, issuer: &Issuer<'_>, auth: &Authority, upload: Uuid) -> Result<Option<StagedRow>, Failure> {
    type Row = (Uuid, Option<Uuid>, String, String, i64, Vec<u8>, bool, String);
    let row: Option<Row> = sqlx::query_as(
        "SELECT u.object_id, u.commit_command_id, u.staging_key, o.bucket,
                o.size::bigint, o.sha256::bytea, u.expires_at <= clock_timestamp(), u.state
         FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
         WHERE u.id=$1 AND o.project_id=$2 AND u.issuer_id=$3 AND u.principal=$4 AND u.issuer_generation <= $5
           AND u.grant_generation=$6 AND u.authority_epoch=$7 AND u.incarnation=$8 AND u.capability=$9
           AND u.staging_version IS NULL AND o.provider_version IS NULL AND o.bucket_role='managed'",
    )
    .bind(upload).bind(project).bind(issuer.id).bind(&auth.principal).bind(auth.issuer_generation)
    .bind(auth.grant_generation).bind(auth.epoch).bind(auth.incarnation).bind(issuer.capability)
    .fetch_optional(db).await.map_err(StoreError::from)?;
    let Some((object, commit_command, staging_key, bucket, size, sha, expired, state)) = row else { return Ok(None); };
    let staging = Locator::new(&bucket, &staging_key).map_err(ObjectsError::from)?;
    let sha256: [u8; 32] = sha.try_into().map_err(|_| ObjectsError::SourceChanged)?;
    Ok(Some(StagedRow { object, commit_command, staging, proof: ObjectProof { bytes: size as u64, sha256 }, expired, state }))
}

async fn load_transfer_probe(db: &mut PgConnection, object: Uuid, upload: Uuid) -> Result<Option<TransferProbe>, Failure> {
    let row: Option<(Uuid, bool, Option<Uuid>, bool, bool, bool)> = sqlx::query_as(
        "SELECT g.id, g.expires_at > clock_timestamp(), a.id, a.finished_at IS NOT NULL,
                COALESCE(a.deadline > clock_timestamp(), false),
                COALESCE(bool_or(g.expires_at > clock_timestamp() AND a.id IS NULL) OVER (), false)
         FROM checklist.transfer_grants g LEFT JOIN checklist.transfer_admissions a ON a.grant_id=g.id
         WHERE g.object_id=$1 AND g.upload_id=$2 AND g.method='PUT'
         ORDER BY (a.id IS NOT NULL AND a.finished_at IS NULL) DESC, (a.id IS NOT NULL) DESC,
                  a.started_at DESC NULLS LAST, g.created_at DESC LIMIT 1",
    )
    .bind(object).bind(upload).fetch_optional(db).await.map_err(StoreError::from)?;
    Ok(row.map(|(grant_id, grant_active, admission_id, finished, deadline_active, has_active_unused_grant)| {
        TransferProbe { grant_id, grant_active, admission_id, finished, deadline_active, has_active_unused_grant }
    }))
}

fn missing_err(in_flight: bool, cmd: &str, ctx: &ReconciliationContext<'_>) -> Failure {
    if in_flight { in_flight_err(cmd, ctx) } else { failed_err(ctx) }
}
fn failed_err(ctx: &ReconciliationContext<'_>) -> Failure { upload_failure(StatusCode::GONE, "OBJECT_UNAVAILABLE", ("failed_transfer", false, MSG_FAILED), ctx, None) }
fn in_flight_err(cmd: &str, ctx: &ReconciliationContext<'_>) -> Failure { upload_failure(StatusCode::CONFLICT, "OBJECT_TRANSFER_IN_FLIGHT", ("in_flight", true, MSG_IN_FLIGHT), ctx, Some((cmd, "unknown"))) }
fn upload_failure(status: StatusCode, code: &'static str, meta: (&'static str, bool, &'static str), ctx: &ReconciliationContext<'_>, command: Option<(&str, &'static str)>) -> Failure {
    let mut failure = Failure::new(status, code);
    if let Some((id, outcome)) = command { failure = failure.with_command(id.to_owned(), outcome); }
    attach_upload_fields(&mut failure, meta, ctx);
    failure
}
fn attach_upload_fields(failure: &mut Failure, (transfer_state, retryable, next_step): (&'static str, bool, &'static str), ctx: &ReconciliationContext<'_>) {
    if !failure.details.is_object() { failure.details = json!({}); }
    failure.details["upload_reconciliation"] = json!({"transfer_state": transfer_state, "retryable": retryable, "next_step": next_step});
    let mut body = json!({"error": {"code": failure.code, "details": {}}});
    if let Some((id, outcome)) = &failure.command { body["command_id"] = json!(id); body["command_outcome"] = json!(outcome); }
    attach_http_error(&mut body, &failure.code, ctx);
    failure.details["reconciliation"] = body["reconciliation"].clone();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn enriches_managed_commit_failures_and_skips_external_refs() {
        let (cmd, managed) = (Uuid::new_v4(), Intent::Commit(Uuid::new_v4(), Uuid::new_v4(), "attachment_add"));
        let changed = enrich_commit_failure(Failure::new(StatusCode::CONFLICT, "SOURCE_CHANGED"), "proj", &managed);
        assert_eq!(changed.details["upload_reconciliation"]["transfer_state"], "changed_bytes");
        assert_eq!(changed.details["reconciliation"]["outcome"], "failed");
        let revoked = enrich_commit_failure(Failure::new(StatusCode::FORBIDDEN, "FORBIDDEN"), "proj", &managed);
        assert_eq!(revoked.details["upload_reconciliation"]["transfer_state"], "access_revoked");
        assert!(revoked.details["reconciliation"].get("project_id").is_none());
        let ext = Intent::Add(cmd, super::super::staged::Add::placeholder("t1".into()));
        assert!(enrich_commit_failure(Failure::new(StatusCode::CONFLICT, "SOURCE_CHANGED"), "proj", &ext).details.get("upload_reconciliation").is_none());
    }
}
