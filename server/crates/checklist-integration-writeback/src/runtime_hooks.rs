//! `checklist-store-core` writeback hook implementation registered by `checklist-store-runtime` (CL-1016).

use checklist_store_core::{
    Error,
    integration_hooks::{DoneManifest, ExternalCardSummary, StatusTransitionEvent, WritebackHooks},
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use sqlx::PgConnection;

pub struct RuntimeHooks;

pub static RUNTIME_HOOKS: RuntimeHooks = RuntimeHooks;

impl WritebackHooks for RuntimeHooks {
    fn parse_external_note_arg(&self, args: &Value) -> Result<Option<String>, String> {
        crate::hooks::parse_external_note_arg(args)
    }

    fn enqueue_done_for_manifest<'a>(
        &'a self,
        db: &'a mut PgConnection,
        manifest: DoneManifest<'a>,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            crate::hooks::enqueue_done_for_manifest(
                db,
                manifest.project_id,
                manifest.task_id,
                manifest.transition_revision,
                manifest.manifest_details,
                manifest.override_note,
            )
            .await
            .map(|_| ())
            .map_err(|_| Error::Conflict)
        })
    }

    fn enqueue_for_status_transitions<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project_id: &'a str,
        transitions: &'a [StatusTransitionEvent<'a>],
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            let mapped: Vec<crate::hooks::StatusTransitionEvent<'_>> = transitions
                .iter()
                .map(|t| crate::hooks::StatusTransitionEvent {
                    task_id: t.task_id,
                    revision: t.revision,
                    from_status_id: t.from_status_id,
                    to_status_id: t.to_status_id,
                })
                .collect();
            crate::hooks::enqueue_for_status_transitions(db, project_id, &mapped)
                .await
                .map(|_| ())
                .map_err(|_| Error::Conflict)
        })
    }

    fn review_context_external_cards<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project_id: &'a str,
        task_id: &'a str,
        clear_planned: bool,
    ) -> BoxFuture<'a, Result<Vec<ExternalCardSummary>, Error>> {
        Box::pin(load_review_external_cards(
            db,
            project_id,
            task_id,
            clear_planned,
        ))
    }
}

async fn load_review_external_cards(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
    clear_planned: bool,
) -> Result<Vec<ExternalCardSummary>, Error> {
    let mut cards = crate::hooks::review_context_external_cards(db, project_id, task_id)
        .await
        .map_err(|_| Error::Conflict)?;
    if clear_planned {
        cards.iter_mut().for_each(|c| c.item.planned = None);
    }
    cards.into_iter().map(card_summary).collect()
}

fn card_summary(c: crate::ExternalItemCardView) -> Result<ExternalCardSummary, Error> {
    let category = serde_json::to_value(c.item.category)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "issue_tracker".to_owned());
    let value = serde_json::to_value(&c).map_err(|_| Error::Conflict)?;
    Ok(ExternalCardSummary {
        provider_id: c.item.provider_id,
        provider_name: c.item.provider_name,
        category,
        host: c.host,
        value,
    })
}
