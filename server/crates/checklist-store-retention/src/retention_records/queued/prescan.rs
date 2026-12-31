use super::Work;
use crate::retention_records::{preview_refs, purge, ticket};
use checklist_domain::retention_records::Method;
use checklist_store_admission::{ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::Fault;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

/// Snapshot prescan for a queued purge or archive operation, prepared before
/// `finish_operation` acquires `epic_reference_fence FOR UPDATE`.
pub struct QueuedPrescan(QueuedScan);

enum QueuedScan {
    Purge(purge::PurgePrescan),
    Archive(preview_refs::PreviewScan),
}

impl QueuedPrescan {
    pub(super) fn as_purge(&self) -> Option<&purge::PurgePrescan> {
        match &self.0 {
            QueuedScan::Purge(scan) => Some(scan),
            _ => None,
        }
    }

    pub(super) fn as_archive(&self) -> Option<&preview_refs::PreviewScan> {
        match &self.0 {
            QueuedScan::Archive(scan) => Some(scan),
            _ => None,
        }
    }
}

impl Work<'_> {
    /// Run store-wide `preview_refs` (and for purge, `commands`) scans at a
    /// read-only snapshot before the queued operation takes the corpus fence.
    pub async fn prescan_queued(
        &self,
        db: &mut PgConnection,
    ) -> Result<Option<QueuedPrescan>, Error> {
        let Some(lookup) = self.ingress.args["task_id"].as_str() else {
            return Ok(None);
        };
        let task = match ticket(db, self.ingress.project, lookup).await {
            Ok(task) => task,
            Err(Fault::Rule(..)) => return Ok(None),
            Err(Fault::Store(error)) => return Err(error),
        };
        let result = match self.ingress.method {
            Method::PurgePreview | Method::Purge => {
                purge::prescan(db, self.ingress.project, &task.id, false)
                    .await
                    .map(QueuedScan::Purge)
            }
            Method::ArchivePreview | Method::ArchiveWithCleanup => {
                purge::prescan_ticket_previews(db, self.ingress.project, &task.id, true)
                    .await
                    .map(QueuedScan::Archive)
            }
            _ => return Ok(None),
        };
        match result {
            Ok(scan) => Ok(Some(QueuedPrescan(scan))),
            Err(Fault::Rule(..)) => Ok(None),
            Err(Fault::Store(error)) => Err(error),
        }
    }

    pub(super) fn event(
        &self,
        id: &str,
        family: &str,
        kind: &str,
        revision: i64,
        payload: Value,
    ) -> EventDraft {
        EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(self.ingress.project.into()),
            entity_id: Some(id.into()),
            actor: self.actor.clone(),
            kind: kind.into(),
            entity_kind: Some(family.into()),
            entity_revision: Some(revision),
            visibility: "project".into(),
            visibility_key: None,
            owner_proof_id: self.proof,
            payload,
        }
    }
}

pub fn terminal(result: Result<Value, Fault>) -> Result<TransactionWork<Terminal>, Error> {
    Ok(TransactionWork::new(match result {
        Ok(data) => Terminal::Success(ReceiptBody::Inline(data)),
        Err(Fault::Rule(code, details)) => Terminal::Failure {
            code: code.into(),
            body: Some(ReceiptBody::Inline(details)),
        },
        Err(Fault::Store(error)) => return Err(error),
    }))
}
