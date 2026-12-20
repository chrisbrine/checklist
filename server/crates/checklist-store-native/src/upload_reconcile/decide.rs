//! The settlement table of an interrupted upload (CL-784), its quarantine record and the
//! event of a publication.

use super::{Interrupted, Observed};
use checklist_object_operations::{
    uploads::{Pending, Rejection, Upload, publication::links::verify_target},
    versions::{Error, hash_text},
};
use checklist_store_events::EventDraft;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) enum Decision {
    Publish,
    Quarantine(Rejection, &'static str),
    Defer,
}

type Refusal = Option<(Rejection, &'static str)>;

/// `observed` is `None` before any storage step. A `copying` upload never published
/// bytes, so only an expired or refused target settles it before its dispatch.
pub(super) async fn decide(
    db: &mut PgConnection,
    project: &str,
    row: &Pending,
    observed: Option<&Observed>,
) -> Result<Decision, Error> {
    if row.state == "copy_dispatched" {
        return read_back(db, project, row, observed).await;
    }
    Ok(match observed {
        None => verdict(acceptance(db, project, row).await?, Decision::Defer),
        // The fence refused this dispatch (for example a lost issuer) until expiry.
        Some(_) if row.expired => Decision::Quarantine(Rejection::Expired, "expired"),
        Some(_) => Decision::Defer,
    })
}

/// A consumed destination: publish its exact bytes or quarantine, never copy again.
async fn read_back(
    db: &mut PgConnection,
    project: &str,
    row: &Pending,
    observed: Option<&Observed>,
) -> Result<Decision, Error> {
    Ok(match observed {
        Some(Observed::Verified(_)) => {
            verdict(acceptance(db, project, row).await?, Decision::Publish)
        }
        Some(Observed::Unusable) => {
            Decision::Quarantine(Rejection::SourceChanged, "source_changed")
        }
        // No drive is left and the copy never landed; its key stays consumed.
        Some(Observed::Missing) => Decision::Quarantine(Rejection::Expired, "destination_missing"),
        Some(Observed::Unknown) | None => Decision::Defer,
    })
}

fn verdict(refusal: Refusal, otherwise: Decision) -> Decision {
    refusal.map_or(otherwise, |(reason, cause)| {
        Decision::Quarantine(reason, cause)
    })
}

/// The request drive's publication checks, plus content this ticket already published.
async fn acceptance(db: &mut PgConnection, project: &str, row: &Pending) -> Result<Refusal, Error> {
    if row.expired {
        return Ok(Some((Rejection::Expired, "expired")));
    }
    match verify_target(db, row).await {
        Err(Error::Conflict) => return Ok(Some((Rejection::TargetChanged, "target_changed"))),
        result => result?,
    }
    let duplicate = duplicate(db, project, row).await?;
    Ok(duplicate.then_some((Rejection::TargetChanged, "duplicate_content")))
}

async fn duplicate(db: &mut PgConnection, project: &str, row: &Pending) -> Result<bool, Error> {
    let Some(ticket) = &row.ticket else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar(include_str!("duplicate.sql"))
        .bind(project)
        .bind(ticket)
        .bind(&row.kind)
        .bind(row.object)
        .bind(row.proof.bytes as i64)
        .bind(row.proof.sha256.as_slice())
        .fetch_one(db)
        .await?)
}

/// Quarantine both rows and record the request drive's cleanup receipt, so a later replay
/// of the original command returns this same terminal code.
pub(super) async fn quarantine(
    db: &mut PgConnection,
    project: &str,
    found: &Interrupted,
    (reason, cause): (Rejection, &'static str),
    observed: Option<&Observed>,
) -> Result<(), Error> {
    let row = &found.row;
    let moved = sqlx::query(include_str!("quarantine.sql"))
        .bind(found.upload)
        .bind(row.object)
        .execute(&mut *db)
        .await?;
    if moved.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    let details = json!({
        "object_id": row.object, "command_id": row.command,
        "staging": row.staging, "destination": row.final_key,
        "size": row.proof.bytes, "sha256": hash_text(&row.proof.sha256),
        "reason": reason.error().code(),
        "reconciled": {
            "by": "service", "cause": cause, "operation_id": found.operation,
            "read_back": read_back_label(observed),
        },
    });
    sqlx::query(include_str!("receipt.sql"))
        .bind(found.upload)
        .bind(project)
        .bind(details)
        .execute(db)
        .await?;
    Ok(())
}

/// What the destination showed before this settlement; `not_read` when no copy started.
fn read_back_label(observed: Option<&Observed>) -> &'static str {
    match observed {
        Some(Observed::Verified(_)) => "verified",
        Some(Observed::Unusable) => "mismatch",
        Some(Observed::Missing) => "missing",
        Some(Observed::Unknown) => "unknown",
        None => "not_read",
    }
}

/// The change a request drive's publication records, with the service as its actor.
pub(super) fn published_event(project: &str, row: &Pending, upload: &Upload) -> EventDraft {
    let attachment = row.kind == "attachment";
    let (entity, kind, entity_kind) = if attachment {
        (upload.object_series_id, "attachment_added", "attachment")
    } else {
        (upload.object_id, "object_published", "object")
    };
    EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project.into()),
        entity_id: Some(entity.to_string()),
        actor: "system".into(),
        kind: kind.into(),
        entity_kind: Some(entity_kind.into()),
        entity_revision: Some(upload.object_version),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({
            "upload_id": upload.upload_id, "object_id": upload.object_id,
            "object_version": upload.object_version, "task_id": row.ticket, "reconciled": true,
        }),
    }
}
