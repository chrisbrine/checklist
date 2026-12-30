//! Scope-bound inventory of exact live managed object locators.

mod census;

use checklist_object_operations::backend::Locator;
use checklist_object_operations::versions::{Error, Objects, hash_text, timestamp};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

pub use census::{Census, INVENTORY_SQL, InventoryPage, Seek, census_within, run_census};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Ord, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    AttachmentOriginal,
    AttachmentPreview,
    ProjectIcon,
    SourceCapture,
    SourceExecutionOutput,
    FinalizedAttachmentImport,
    HistoricalBackupCatalog,
}

impl Family {
    pub const PROJECT: [Self; 6] = [
        Self::AttachmentOriginal,
        Self::AttachmentPreview,
        Self::ProjectIcon,
        Self::SourceCapture,
        Self::SourceExecutionOutput,
        Self::FinalizedAttachmentImport,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::AttachmentOriginal => "attachment_original",
            Self::AttachmentPreview => "attachment_preview",
            Self::ProjectIcon => "project_icon",
            Self::SourceCapture => "source_capture",
            Self::SourceExecutionOutput => "source_execution_output",
            Self::FinalizedAttachmentImport => "finalized_attachment_import",
            Self::HistoricalBackupCatalog => "historical_backup_catalog",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Requirement {
    pub family: Family,
    pub record_id: String,
    pub task_id: Option<String>,
    pub revision: i64,
    pub authority_record_id: Option<String>,
    pub object_id: Option<Uuid>,
    pub object_revision: Option<i64>,
    state: Option<String>,
    bucket: Option<String>,
    relative_path: Option<String>,
    pub size: Option<i64>,
    pub sha256: Option<String>,
    pub original_loss: Option<Value>,
    pub settled_loss: Option<Value>,
    catalog_key: Option<String>,
    catalog_loss_id: Option<String>,
}

impl Requirement {
    pub fn decode(value: Value) -> Result<Self, Error> {
        serde_json::from_value(value).map_err(|_| Error::Rule("MANAGED_FILE_INSPECTION_FAILED"))
    }

    pub fn view(&self, project: &str, state: &str) -> Value {
        let global = self.family == Family::HistoricalBackupCatalog;
        let path = self.locator(project).and(self.relative_path.as_deref());
        let catalog_eligible = self.catalog_loss_id.is_some() && path.is_some();
        let mut view = json!({
            "family":self.family, "record_id":self.record_id,"project_id":(!global).then_some(project),
            "task_id":self.task_id,"revision":(!global || catalog_eligible).then_some(self.revision),
            "relative_path":path, "state":state,
        });
        if let Some(authority) = self.authority_record_id.as_deref() {
            view["authority_record_id"] = json!(authority);
        }
        if global {
            view["settlement_available"] = json!(catalog_eligible && state == "unsettled");
        }
        view
    }

    pub fn locator(&self, project: &str) -> Option<Locator> {
        let (key, bucket) = (self.relative_path.as_deref()?, self.bucket.as_deref()?);
        if self.family == Family::HistoricalBackupCatalog {
            key.strip_prefix("objects/backup-catalogs/")?;
            Locator::new(bucket, key).ok()?;
            return Locator::new(bucket, self.catalog_key.as_deref()?).ok();
        }
        project_key_matches(key, project, self.task_id.as_deref())
            .then(|| Locator::new(bucket, key).ok())
            .flatten()
    }

    pub async fn status(&self, objects: &Objects, project: &str) -> Status {
        self.status_with_bucket(objects, project, None).await
    }

    pub(crate) async fn status_with_bucket(
        &self,
        objects: &Objects,
        project: &str,
        bucket_checked: Option<&tokio::sync::OnceCell<bool>>,
    ) -> Status {
        let retained_loss = self
            .original_loss
            .as_ref()
            .map(|l| original_loss_valid(l, self));
        if retained_loss == Some(false) {
            return Status::Uncheckable;
        }
        let Some(locator) = self.locator(project) else {
            return match (self.object_id, retained_loss) {
                (None, Some(true)) => Status::Absent,
                _ => Status::Uncheckable,
            };
        };
        let catalog = self.family == Family::HistoricalBackupCatalog;
        match objects
            .maintenance()
            .present_in_verified_bucket(&locator, catalog)
            .await
        {
            Ok(true) => Status::Present,
            Ok(false) => absence_status(objects, bucket_checked).await,
            Err(_) => Status::Uncheckable,
        }
    }

    pub fn loss_id(&self, project: &str) -> String {
        let basis = serde_json::to_vec(&(
            project,
            self.family,
            &self.record_id,
            self.object_id,
            &self.authority_record_id,
        ))
        .expect("serializable loss identity");
        use ring::digest::{SHA256, digest};
        format!(
            "managed-loss:{}",
            hash_text(digest(&SHA256, &basis).as_ref())
        )
    }

    fn settled(&self) -> bool {
        if self.family == Family::HistoricalBackupCatalog {
            return self
                .settled_loss
                .as_ref()
                .is_some_and(|l| original_loss_valid(l, self));
        }
        self.settled_loss.is_some() || self.original_loss.is_some()
    }
}

fn project_key_matches(key: &str, project: &str, task_id: Option<&str>) -> bool {
    let mut parts = key.split('/');
    if parts.next() != Some("projects") || parts.next() != Some(project) {
        return false;
    }
    match task_id {
        Some(ticket) => parts.next() == Some("tickets") && parts.next() == Some(ticket),
        None => parts.next() == Some("shared"),
    }
}

/// Confirm the bytes for an already selected historical catalog are absent.
pub async fn inspect_catalog(objects: &Objects, raw: Value) -> Result<(), &'static str> {
    let catalog = Requirement::decode(raw).map_err(|_| "MANAGED_FILE_INSPECTION_FAILED")?;
    let check = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        catalog.status(objects, ""),
    );
    match check.await {
        Ok(Status::Absent) if catalog.settled_loss.is_none() || catalog.settled() => Ok(()),
        Ok(Status::Present) => Err("MANAGED_FILE_PRESENT"),
        _ => Err("MANAGED_FILE_INSPECTION_FAILED"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Present,
    Absent,
    Uncheckable,
}

pub fn original_loss_valid(loss: &Value, target: &Requirement) -> bool {
    loss["found_at"].as_str().is_some_and(|t| {
        OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339).is_ok()
    }) && target
        .sha256
        .as_deref()
        .is_some_and(|sha| loss["last_known_sha256"] == sha)
        && target
            .size
            .is_some_and(|size| loss["last_known_size"] == size)
}

async fn absence_status(
    objects: &Objects,
    checked: Option<&tokio::sync::OnceCell<bool>>,
) -> Status {
    let probe = || async {
        tokio::time::timeout(
            std::time::Duration::from_millis(1500),
            objects.maintenance().bucket_ready(),
        )
        .await
        .is_ok_and(|res| res.is_ok())
    };
    let ready = match checked {
        Some(cell) => *cell.get_or_init(probe).await,
        None => objects.maintenance().bucket_ready().await.is_ok(),
    };
    if ready {
        Status::Absent
    } else {
        Status::Uncheckable
    }
}

pub fn checked_now() -> String {
    timestamp(OffsetDateTime::now_utc())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_locator_refuses_keys_in_another_project_or_ticket() {
        let raw = json!({
            "family":"attachment_original", "record_id":"ref", "task_id":"ticket",
            "revision":3,"object_id":Uuid::new_v4(),"object_revision":2,
            "state":"available","bucket":"managed","relative_path":"projects/project/tickets/ticket/attachment/object/v1/file",
            "size":1,"sha256":"aaa",
        });
        let mut row = Requirement::decode(raw).unwrap();
        assert!(row.locator("project").is_some());
        assert!(row.locator("another-project").is_none());
        assert_eq!(
            row.view("another-project", "uncheckable")["relative_path"],
            Value::Null
        );
        row.task_id = None;
        assert!(row.locator("project").is_none());
    }
}
