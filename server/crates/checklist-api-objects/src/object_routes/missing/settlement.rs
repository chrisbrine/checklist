mod record;

use checklist_object_operations::versions::missing::{
    Family, Requirement, Status, checked_now, original_loss_valid,
};
use checklist_object_operations::versions::{
    Authority, Error, Issuer, Objects, attachment_changes, removing,
};
use record::{record, result};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::time::Duration;

const SELECTION_SQL: &str = concat!(
    include_str!(
        "../../../../checklist-object-operations/src/versions/missing/capture-authority.sql"
    ),
    include_str!("selection.sql"),
);

#[derive(Clone)]
pub(super) struct Selection {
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

fn parse_original(value: Value) -> Result<Selection, Error> {
    let fields: OriginalInput = serde_json::from_value(value).map_err(|_| Error::InvalidInput)?;
    if !attachment_changes::valid_id(&fields.attachment_id)
        || fields
            .expected_revision
            .is_some_and(|revision| revision < 0)
    {
        return Err(Error::InvalidInput);
    }
    Ok(Selection {
        family: Family::AttachmentOriginal,
        record_id: fields.attachment_id,
        relative_path: None,
        authority_record_id: None,
        expected_revision: fields.expected_revision,
        original_only: true,
    })
}

impl Selection {
    pub(super) fn parse(value: Value, original_only: bool) -> Result<Self, Error> {
        if original_only {
            return parse_original(value);
        }
        let fields: StorageInput =
            serde_json::from_value(value).map_err(|_| Error::InvalidInput)?;
        if fields.family == Family::HistoricalBackupCatalog
            || !attachment_changes::valid_id(&fields.record_id)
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
pub(super) struct Observation {
    authority: Authority,
    inspected: Option<(Requirement, Status)>,
}

pub(super) struct PreparedObservation(Option<Requirement>);

pub(super) async fn prepare_observation(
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
    pub(super) async fn inspect(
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

pub(super) async fn settle(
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
    let (target, object) = settle_target(project, selector, &current, observation)?;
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

fn settle_target<'a>(
    project: &str,
    selector: &Selection,
    current: &Requirement,
    observation: &'a Observation,
) -> Result<(&'a Requirement, uuid::Uuid), Error> {
    if selector
        .expected_revision
        .is_some_and(|expected| expected != current.revision)
    {
        return Err(Error::Conflict);
    }
    let Some((target, status)) = &observation.inspected else {
        return Err(selector.failed_inspection());
    };
    if current != target {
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
    Ok((target, object))
}

async fn select(
    db: &mut PgConnection,
    project: &str,
    selector: &Selection,
) -> Result<Option<Requirement>, Error> {
    let rows: Vec<Value> = sqlx::query_scalar(SELECTION_SQL)
        .bind(project)
        .bind(selector.family.name())
        .bind(&selector.record_id)
        .bind(selector.relative_path.as_deref())
        .bind(selector.authority_record_id.as_deref())
        .fetch_all(db)
        .await?;
    let [raw]: [Value; 1] = match rows.try_into() {
        Ok(row) => row,
        Err(rows) if rows.is_empty() => return Ok(None),
        Err(_) => return Err(selector.failed_inspection()),
    };
    Requirement::decode(raw).map(Some)
}

async fn lock_available_object(db: &mut PgConnection, object: uuid::Uuid) -> Result<i64, Error> {
    sqlx::query_scalar(include_str!("lock_settlement_object.sql"))
        .bind(object)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Conflict)
}
