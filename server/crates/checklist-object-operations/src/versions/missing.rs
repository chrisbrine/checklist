//! Scope-bound inventory of exact live managed object locators.
mod census;
mod settlement;

use super::{Error, Objects, timestamp};
use crate::backend::Locator;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use uuid::Uuid;

pub use census::{Lists, census};
pub use settlement::{Observation, PreparedObservation, Selection, prepare_observation, settle};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Ord, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    AttachmentOriginal,
    AttachmentPreview,
    ProjectIcon,
    SourceCapture,
    SourceExecutionOutput,
    FinalizedAttachmentImport,
}

impl Family {
    const ALL: [Self; 6] = [
        Self::AttachmentOriginal,
        Self::AttachmentPreview,
        Self::ProjectIcon,
        Self::SourceCapture,
        Self::SourceExecutionOutput,
        Self::FinalizedAttachmentImport,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::AttachmentOriginal => "attachment_original",
            Self::AttachmentPreview => "attachment_preview",
            Self::ProjectIcon => "project_icon",
            Self::SourceCapture => "source_capture",
            Self::SourceExecutionOutput => "source_execution_output",
            Self::FinalizedAttachmentImport => "finalized_attachment_import",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Requirement {
    family: Family,
    record_id: String,
    task_id: Option<String>,
    revision: i64,
    authority_record_id: Option<String>,
    object_id: Option<Uuid>,
    object_revision: Option<i64>,
    state: Option<String>,
    bucket: Option<String>,
    relative_path: Option<String>,
    size: Option<i64>,
    sha256: Option<String>,
    original_loss: Option<Value>,
    settled_loss: Option<Value>,
}

impl Requirement {
    fn decode(value: Value) -> Result<Self, Error> {
        serde_json::from_value(value).map_err(|_| Error::Rule("MANAGED_FILE_INSPECTION_FAILED"))
    }

    fn view(&self, project: &str, state: &str) -> Value {
        let path = self.locator(project);
        let mut view = json!({
            "family":self.family, "record_id":self.record_id,"project_id":project,
            "task_id":self.task_id,"revision":self.revision,
            "relative_path":path.as_ref().map(Locator::key),
            "state":state,
        });
        if let Some(authority) = self.authority_record_id.as_deref() {
            view["authority_record_id"] = json!(authority);
        }
        view
    }

    fn locator(&self, project: &str) -> Option<Locator> {
        let key = self.relative_path.as_deref()?;
        let mut parts = key.split('/');
        if parts.next()? != "projects" || parts.next()? != project {
            return None;
        }
        match self.task_id.as_deref() {
            Some(ticket) if parts.next()? == "tickets" && parts.next()? == ticket => (),
            None if parts.next()? == "shared" => (),
            _ => return None,
        }
        Locator::new(self.bucket.as_deref()?, key).ok()
    }

    async fn status(&self, objects: &Objects, project: &str) -> Status {
        if self
            .original_loss
            .as_ref()
            .is_some_and(|loss| !original_loss_valid(loss, self))
        {
            return Status::Uncheckable;
        }
        let Some(locator) = self.locator(project) else {
            return match &self.original_loss {
                Some(loss) if self.object_id.is_none() && original_loss_valid(loss, self) => {
                    Status::Absent
                }
                _ => Status::Uncheckable,
            };
        };
        match objects.maintenance.present(&locator).await {
            Ok(true) => Status::Present,
            Ok(false) => Status::Absent,
            Err(_) => Status::Uncheckable,
        }
    }

    fn settled(&self) -> bool {
        self.settled_loss.is_some()
            || self
                .original_loss
                .as_ref()
                .is_some_and(|loss| original_loss_valid(loss, self))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Present,
    Absent,
    Uncheckable,
}

fn original_loss_valid(loss: &Value, target: &Requirement) -> bool {
    loss["found_at"].as_str().is_some_and(|time| {
        OffsetDateTime::parse(time, &time::format_description::well_known::Rfc3339).is_ok()
    }) && target
        .sha256
        .as_deref()
        .is_some_and(|sha| loss["last_known_sha256"] == sha)
        && target
            .size
            .is_some_and(|size| loss["last_known_size"] == size)
}

fn checked_now() -> String {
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
