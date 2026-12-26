//! PostgreSQL `checklist.events` sink publishing `"integration"` check-run
//! lifecycle events (`docs/external-integrations.md` §3.3 #3, §7.4).

use std::sync::Arc;

use checklist_store_core::{Lane, Primary};
use checklist_store_events::{EventDraft, finish_transaction};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::processor::{CheckRunEvent, CheckRunEventSink};
use crate::schedule::SERVICE_INTEGRATION_CHECK_PRINCIPAL;

const INTEGRATION_ENTITY_KIND: &str = "integration";

/// Non-blocking `CheckRunEventSink` that serializes `"integration"` event writes
/// onto a single ordered background task over `Primary`.
pub(crate) struct PgIntegrationEventSink {
    tx: Option<mpsc::UnboundedSender<EventDraft>>,
}

impl PgIntegrationEventSink {
    /// Start an ordered event publisher bound to `primary` on the active Tokio runtime.
    pub(crate) fn new(primary: Arc<Primary>) -> Self {
        let Ok(handle) = Handle::try_current() else {
            return Self { tx: None };
        };
        let (tx, rx) = mpsc::unbounded_channel();
        handle.spawn(drain_events(primary, rx));
        Self { tx: Some(tx) }
    }
}

impl CheckRunEventSink for PgIntegrationEventSink {
    fn on_event(&self, event: CheckRunEvent) {
        let Some(tx) = &self.tx else {
            return;
        };
        let draft = build_event_draft(event);
        let _ = tx.send(draft);
    }
}

async fn drain_events(primary: Arc<Primary>, mut rx: mpsc::UnboundedReceiver<EventDraft>) {
    while let Some(draft) = rx.recv().await {
        publish_one(&primary, draft).await;
    }
}

async fn publish_one(primary: &Primary, draft: EventDraft) {
    let kind = draft.kind.clone();
    if let Err(err) = try_publish_one(primary, draft).await {
        tracing::warn!(
            code = err.code(),
            kind = %kind,
            "integration check event publish failed"
        );
    }
}

async fn try_publish_one(
    primary: &Primary,
    draft: EventDraft,
) -> Result<(), checklist_store_core::Error> {
    let (tx, _) = primary.begin(Lane::Write).await?;
    finish_transaction(tx, vec![draft], false).await
}

fn build_event_draft(event: CheckRunEvent) -> EventDraft {
    let (run_id, project_id, kind, payload) = match event {
        CheckRunEvent::Running {
            run_id,
            project_id,
            links_total,
        } => {
            let payload = json!({ "run_id": run_id, "links_total": links_total });
            (run_id, project_id, "integration_check_started", payload)
        }
        CheckRunEvent::Waiting {
            run_id,
            project_id,
            reason,
        } => {
            let payload = json!({ "run_id": run_id, "wait_reason": reason });
            (run_id, project_id, "integration_check_waiting", payload)
        }
        CheckRunEvent::Progress {
            run_id,
            project_id,
            links_done,
            current_scope,
            counts,
        } => {
            let payload = json!({
                "run_id": run_id,
                "links_done": links_done,
                "current_scope": current_scope,
                "counts": counts,
            });
            (run_id, project_id, "integration_check_progress", payload)
        }
        CheckRunEvent::Finished {
            run_id,
            project_id,
            state,
            counts,
        } => {
            let payload = json!({
                "run_id": run_id,
                "state": state,
                "counts": counts,
            });
            (run_id, project_id, "integration_check_finished", payload)
        }
    };
    make_draft(run_id, project_id, kind, payload)
}

fn make_draft(
    run_id: String,
    project_id: Option<String>,
    kind: &'static str,
    payload: Value,
) -> EventDraft {
    let visibility = if project_id.is_some() {
        "project"
    } else {
        "owner"
    };
    EventDraft {
        id: Uuid::new_v4(),
        project_id,
        entity_id: Some(run_id),
        actor: SERVICE_INTEGRATION_CHECK_PRINCIPAL.to_owned(),
        kind: kind.to_owned(),
        entity_kind: Some(INTEGRATION_ENTITY_KIND.to_owned()),
        entity_revision: None,
        visibility: visibility.to_owned(),
        visibility_key: None,
        owner_proof_id: None,
        payload,
    }
}
