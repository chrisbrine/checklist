//! Atomic single-transaction persistence for prepared Draft tickets, `external_items`
//! and managed attachments (`CL-748`).

mod attachments;

use checklist_store_core::{Lane, Primary};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_integrations::intake::taxonomy::{
    find_or_insert_active_tag, record_taxonomy_snapshot,
};
use checklist_store_integrations::{
    ExternalItemDisposition, ExternalItemRecord, IntakeOutcome, get_link, import_item_in_tx,
    lock_intake_order, lookup_latest_external_item,
};
use checklist_store_projects::{Actor, new_id};
use serde_json::json;
use sqlx::PgConnection;

use crate::error::IntakeError;
use crate::types::{IntakeTxCommit, PreparedIntakeItem};
use attachments::persist_staged_attachments;

/// Execute atomic Draft ticket creation, lazy Epic/Triage/tag resolution, `external_items`
/// persistence, and managed `checklist.attachments` writes inside ONE PostgreSQL transaction.
pub async fn commit_prepared_in_tx(
    db: &mut PgConnection,
    prepared: &PreparedIntakeItem,
) -> Result<IntakeTxCommit, IntakeError> {
    let mut atomic_input = prepared.atomic_input.clone();
    let mut extra_events = Vec::new();
    let requested_extra = filter_extra_tag_names(&prepared.provider_id, &prepared.extra_tag_names);
    if !requested_extra.is_empty() && should_materialize_ticket(db, prepared).await? {
        let extra_ids = resolve_extra_tags(
            db,
            (&prepared.project_id, &prepared.provider_id),
            &requested_extra,
            &mut extra_events,
        )
        .await?;
        append_unique_ids(&mut atomic_input.extra_tag_ids, extra_ids);
    }
    let mut tx_res = import_item_in_tx(db, &atomic_input).await?;
    extra_events.append(&mut tx_res.events);
    let attachments_persisted = match &tx_res.outcome {
        IntakeOutcome::Created { task_id, .. } => {
            persist_staged_attachments(
                db,
                &prepared.project_id,
                task_id,
                &prepared.provider_id,
                &prepared.staged_attachments,
            )
            .await?
        }
        _ => 0,
    };
    Ok(IntakeTxCommit {
        outcome: tx_res.outcome,
        attachments_persisted,
        events: extra_events,
    })
}

/// Open a verified-primary write transaction, commit the prepared Draft ticket + `external_items`
/// + managed attachments atomically, and flush events.
pub async fn commit_prepared_atomic(
    primary: &Primary,
    prepared: &PreparedIntakeItem,
) -> Result<(IntakeOutcome, usize), IntakeError> {
    let (mut tx, _) = primary.begin(Lane::Write).await?;
    let committed = commit_prepared_in_tx(&mut tx, prepared).await?;
    finish_transaction(tx, committed.events, false).await?;
    Ok((committed.outcome, committed.attachments_persisted))
}

fn append_unique_ids(target: &mut Vec<String>, extra: Vec<String>) {
    for id in extra {
        if !target.contains(&id) {
            target.push(id);
        }
    }
}

fn filter_extra_tag_names<'a>(provider_id: &str, tag_names: &'a [String]) -> Vec<&'a str> {
    let source_tag = format!("source:{provider_id}");
    tag_names
        .iter()
        .map(|s| s.trim())
        .filter(|name| !name.is_empty() && *name != source_tag)
        .collect()
}

async fn should_materialize_ticket(
    db: &mut PgConnection,
    prepared: &PreparedIntakeItem,
) -> Result<bool, IntakeError> {
    let link = get_link(db, &prepared.atomic_input.link_id).await?;
    lock_intake_order(db, &link.project_id).await?;
    let latest = lookup_latest_external_item(
        db,
        &link.provider_id,
        &link.host,
        &link.external_scope,
        &prepared.atomic_input.external_id,
    )
    .await?;
    Ok(disposition_creates_ticket(
        latest.as_ref(),
        prepared.atomic_input.regression_of_resolved,
    ))
}

fn disposition_creates_ticket(
    latest: Option<&ExternalItemRecord>,
    regression_of_resolved: bool,
) -> bool {
    let Some(existing) = latest else {
        return true;
    };
    match existing.disposition {
        ExternalItemDisposition::SkippedClosed | ExternalItemDisposition::ResolvedThenRegressed => {
            true
        }
        ExternalItemDisposition::Imported | ExternalItemDisposition::Linked => {
            regression_of_resolved && existing.checklist_resolved_at.is_some()
        }
        ExternalItemDisposition::TombstonePurged
        | ExternalItemDisposition::SkippedOnlyNew
        | ExternalItemDisposition::Unlinked => false,
    }
}

async fn resolve_extra_tags(
    db: &mut PgConnection,
    scope: (&str, &str),
    requested: &[&str],
    events: &mut Vec<EventDraft>,
) -> Result<Vec<String>, IntakeError> {
    let (project_id, provider_id) = scope;
    let mut ids = Vec::new();
    let mut created_ids = Vec::new();
    for &name in requested {
        let (tag_id, created) = find_or_insert_active_tag(db, project_id, name).await?;
        if created {
            created_ids.push(tag_id.clone());
        }
        if !ids.contains(&tag_id) {
            ids.push(tag_id);
        }
    }
    if !created_ids.is_empty() {
        record_taxonomy_snapshot(db, project_id).await?;
        let actor = service_tag_actor(provider_id);
        for tag_id in &created_ids {
            events.push(actor.event(
                project_id,
                (tag_id, "tag"),
                "tag_updated",
                1,
                json!({"origin": actor.origin()}),
            ));
        }
    }
    Ok(ids)
}

fn service_tag_actor(provider_id: &str) -> Actor {
    let principal = format!("service:integration-{provider_id}");
    Actor {
        principal: principal.clone(),
        issuer: principal,
        generation: 0,
        key_version: 0,
        proof: None,
        command_id: new_id(),
    }
}
