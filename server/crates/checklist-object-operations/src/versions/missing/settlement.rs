use super::{
    Error, Family, Objects, Requirement, Status, census::inventory, checked_now,
    original_loss_valid,
};
use crate::versions::{Authority, Issuer, attachment_changes, removing};
use ring::digest::{SHA256, digest};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::time::Duration;

#[derive(Clone)]
pub struct Selection {
    family: Family,
    record_id: String,
    relative_path: Option<String>,
    authority_record_id: Option<String>,
    expected_revision: Option<i64>,
    original_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalInput {
    attachment_id: String,
    expected_revision: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageInput {
    family: Family,
    record_id: String,
    relative_path: String,
    authority_record_id: Option<String>,
    expected_revision: Option<i64>,
}

impl Selection {
    pub fn parse(value: Value, original_only: bool) -> Result<Self, Error> {
        if original_only {
            let fields: OriginalInput =
                serde_json::from_value(value).map_err(|_| Error::InvalidInput)?;
            if !attachment_changes::valid_id(&fields.attachment_id)
                || fields
                    .expected_revision
                    .is_some_and(|revision| revision < 0)
            {
                return Err(Error::InvalidInput);
            }
            return Ok(Self {
                family: Family::AttachmentOriginal,
                record_id: fields.attachment_id,
                relative_path: None,
                authority_record_id: None,
                expected_revision: fields.expected_revision,
                original_only: true,
            });
        }
        let fields: StorageInput =
            serde_json::from_value(value).map_err(|_| Error::InvalidInput)?;
        if !attachment_changes::valid_id(&fields.record_id)
            || !valid_path(&fields.relative_path)
            || fields.authority_record_id.as_deref().is_some_and(|id| {
                fields.family != Family::SourceCapture || !attachment_changes::valid_id(id)
            })
            || fields
                .expected_revision
                .is_some_and(|revision| revision < 1)
        {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            family: fields.family,
            record_id: fields.record_id,
            relative_path: Some(fields.relative_path),
            authority_record_id: fields.authority_record_id,
            expected_revision: fields.expected_revision,
            original_only: false,
        })
    }

    fn refused(&self) -> Error {
        Error::Rule(if self.original_only {
            "MANAGED_ORIGINAL_NOT_SETTLEABLE"
        } else {
            "MANAGED_FILE_NOT_SETTLEABLE"
        })
    }

    fn failed_inspection(&self) -> Error {
        Error::Rule(if self.original_only {
            "MANAGED_ORIGINAL_INSPECTION_FAILED"
        } else {
            "MANAGED_FILE_INSPECTION_FAILED"
        })
    }

    fn present(&self) -> Error {
        Error::Rule(if self.original_only {
            "MANAGED_ORIGINAL_PRESENT"
        } else {
            "MANAGED_FILE_PRESENT"
        })
    }
}

fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

#[derive(Clone)]
pub struct Observation {
    authority: Authority,
    inspected: Option<(Requirement, Status)>,
}

pub struct PreparedObservation(Option<Requirement>);

pub async fn prepare_observation(
    db: &mut PgConnection,
    project: &str,
    selector: &Selection,
) -> Result<PreparedObservation, Error> {
    match select(db, project, selector).await {
        Ok(target) => Ok(PreparedObservation(target)),
        Err(error @ Error::Store(_)) => Err(error),
        // Revalidate the selected row on the writer. A changed or ambiguous
        // selection must not prevent the journal from recovering a receipt.
        Err(_) => Ok(PreparedObservation(None)),
    }
}

impl PreparedObservation {
    pub async fn inspect(
        self,
        objects: &Objects,
        project: &str,
        authority: Authority,
    ) -> Observation {
        let inspected = if let Some(target) = self.0 {
            let status =
                tokio::time::timeout(Duration::from_secs(3), target.status(objects, project))
                    .await
                    .unwrap_or(Status::Uncheckable);
            Some((target, status))
        } else {
            None
        };
        Observation {
            authority,
            inspected,
        }
    }
}

pub async fn settle(
    db: &mut PgConnection,
    project: &str,
    issuer: &Issuer<'_>,
    selector: &Selection,
    observation: &Observation,
) -> Result<(Value, bool), Error> {
    let authority = attachment_changes::edit_authority(db, project, issuer).await?;
    if authority != observation.authority {
        return Err(Error::Forbidden);
    }
    sqlx::query("SELECT checklist.lock_object_retention()")
        .execute(&mut *db)
        .await?;
    let current = select(db, project, selector)
        .await?
        .ok_or_else(|| selector.refused())?;
    if selector
        .expected_revision
        .is_some_and(|expected| expected != current.revision)
    {
        return Err(Error::Conflict);
    }
    let (target, status) = observation
        .inspected
        .as_ref()
        .ok_or_else(|| selector.failed_inspection())?;
    if current != *target {
        return Err(Error::Conflict);
    }
    match status {
        Status::Absent => (),
        Status::Present => return Err(selector.present()),
        Status::Uncheckable => return Err(selector.failed_inspection()),
    }
    if target.locator(project).is_none() {
        return Err(selector.refused());
    }
    let object = target
        .object_id
        .ok_or_else(|| selector.failed_inspection())?;
    let revision = lock_available_object(db, object).await?;
    if Some(revision) != target.object_revision || removing(db, object).await? {
        return Err(Error::Conflict);
    }
    let (loss, changed) = record(db, project, target, &authority.principal).await?;
    Ok((
        result(project, target, selector.original_only, loss, changed),
        changed,
    ))
}

async fn select(
    db: &mut PgConnection,
    project: &str,
    selector: &Selection,
) -> Result<Option<Requirement>, Error> {
    let rows = inventory(
        project,
        (
            Some(selector.family.name()),
            Some(&selector.record_id),
            selector.relative_path.as_deref(),
            selector.authority_record_id.as_deref(),
        ),
    )
    .fetch_all(db)
    .await?;
    let [raw] = rows.as_slice() else {
        return if rows.is_empty() {
            Ok(None)
        } else {
            Err(selector.failed_inspection())
        };
    };
    let target = Requirement::decode(raw.clone())?;
    if selector.authority_record_id != target.authority_record_id {
        return Err(selector.refused());
    }
    Ok(Some(target))
}

async fn lock_available_object(db: &mut PgConnection, object: uuid::Uuid) -> Result<i64, Error> {
    sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.objects WHERE id=$1
         AND state IN ('available','missing') FOR UPDATE",
    )
    .bind(object)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Conflict)
}

async fn record(
    db: &mut PgConnection,
    project: &str,
    target: &Requirement,
    principal: &str,
) -> Result<(Value, bool), Error> {
    if let Some(loss) = target.settled_loss.clone() {
        return Ok((loss, false));
    }
    let prior = target
        .original_loss
        .as_ref()
        .filter(|loss| original_loss_valid(loss, target));
    let original = prior.cloned().unwrap_or_else(|| json!({
        "found_at":checked_now(),"last_known_sha256":target.sha256,"last_known_size":target.size,
    }));
    let loss = storage_loss(project, target, &original);
    if target.family == Family::AttachmentOriginal && prior.is_none() {
        record_original(db, project, target, &original).await?;
    } else if target.family == Family::SourceCapture && target.authority_record_id.is_none() {
        mark_capture_incomplete(db, project, target).await?;
    }
    sqlx::query("UPDATE checklist.objects SET state='missing',revision=revision+1,updated_at=clock_timestamp()
        WHERE id=$1 AND state='available'")
        .bind(target.object_id).execute(&mut *db).await?;
    save_loss(db, project, target, principal, &loss).await?;
    Ok((loss, prior.is_none()))
}

fn storage_loss(project: &str, target: &Requirement, original: &Value) -> Value {
    let mut loss = target.view(project, "settled");
    let fields = loss.as_object_mut().expect("managed loss object");
    fields.remove("revision");
    fields.extend(json!({
        "kind":"file","format":1,"found_at":original["found_at"],
        "last_known_sha256":original["last_known_sha256"],"last_known_size":original["last_known_size"],
    }).as_object_mut().expect("managed loss metadata").clone());
    if target.family == Family::SourceCapture {
        loss["capture_state"] = json!("incomplete");
    }
    loss
}

fn result(
    project: &str,
    target: &Requirement,
    original_only: bool,
    loss: Value,
    changed: bool,
) -> Value {
    if original_only {
        return json!({"project_id":project,"attachment_id":target.record_id,"task_id":target.task_id,
            "revision":target.revision + i64::from(changed),"availability":"original_missing",
            "original_loss":{
                "found_at":loss["found_at"],"last_known_sha256":loss["last_known_sha256"],
                "last_known_size":loss["last_known_size"]},
        });
    }
    let mut view = target.view(project, "settled");
    if changed
        && (target.family == Family::AttachmentOriginal
            || target.family == Family::SourceCapture && target.authority_record_id.is_none())
    {
        view["revision"] = json!(target.revision + 1);
    }
    if target.family == Family::SourceCapture {
        view["capture_state"] = json!("incomplete");
    }
    view["loss"] = loss;
    view
}

async fn record_original(
    db: &mut PgConnection,
    project: &str,
    target: &Requirement,
    loss: &Value,
) -> Result<(), Error> {
    let changed = sqlx::query(
        "UPDATE checklist.attachments SET availability='original_missing',revision=revision+1,
           details=(details-'availability_error')||jsonb_build_object('original_loss',$4::jsonb)
         WHERE project_id=$1 AND id=$2 AND revision=$3 AND mode='managed'",
    )
    .bind(project)
    .bind(&target.record_id)
    .bind(target.revision)
    .bind(loss)
    .execute(db)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

async fn mark_capture_incomplete(
    db: &mut PgConnection,
    project: &str,
    target: &Requirement,
) -> Result<(), Error> {
    let changed = sqlx::query(
        "UPDATE checklist.workflow_records SET revision=revision+1,
           details=details||'{\"capture_state\":\"incomplete\"}'::jsonb
         WHERE project_id=$1 AND family='source_capture' AND id=$2 AND revision=$3",
    )
    .bind(project)
    .bind(&target.record_id)
    .bind(target.revision)
    .execute(db)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

async fn save_loss(
    db: &mut PgConnection,
    project: &str,
    target: &Requirement,
    principal: &str,
    loss: &Value,
) -> Result<(), Error> {
    let basis = serde_json::to_vec(&(
        project,
        target.family,
        &target.record_id,
        target.object_id,
        &target.authority_record_id,
    ))
    .expect("serializable loss identity");
    let id = format!(
        "managed-loss:{}",
        super::super::hash_text(digest(&SHA256, &basis).as_ref())
    );
    sqlx::query(
        "INSERT INTO checklist.internal_receipts
           (id,project_id,family,revision,subject_id,state,created_at,details)
         VALUES($1,$2,'managed_file_loss',1,$3,'settled',clock_timestamp(),$4)",
    ).bind(id).bind(project).bind(&target.record_id).bind(json!({
        "object_id":target.object_id,"family":target.family,"authority_record_id":target.authority_record_id,
        "actor":principal,"loss":loss,
    })).execute(db).await?;
    Ok(())
}
