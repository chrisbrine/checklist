//! Validation and transactional persistence helpers for `IntegrationActivityService`.

use std::collections::{BTreeMap, BTreeSet};

use checklist_store_core::{Lane, Primary, lock_project_work};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_integrations::{
    ExternalItemDisposition, ExternalItemRecord, UpdateItemObservationInput,
    update_item_observation,
};
use sqlx::PgConnection;

use crate::compose::ComposedActivityNote;
use crate::delivery::{
    PostActivityNoteInput, PostNoteTxOutput, load_ticket_activity_state, post_activity_note_in_tx,
    update_snapshot_attachment_id,
};
use crate::error::ActivityError;
use crate::model::{
    ActivityOutcome, ActivitySkipReason, ExternalActivityChanges, PostedActivityNote,
    ProcessTicketActivityRequest, TicketActivityItemInput,
};
use crate::snapshot::compute_content_sha256;

pub(super) fn validate_batch_request(
    request: &ProcessTicketActivityRequest,
) -> Result<(), ActivityError> {
    if request.items.is_empty() {
        return Err(ActivityError::InvalidInput(
            "activity batch requires at least one external item".to_owned(),
        ));
    }
    for item in &request.items {
        if item.record.project_id != request.project_id
            || item.record.task_id.as_deref() != Some(request.task_id.as_str())
        {
            return Err(ActivityError::InvalidInput(
                "all items in a ticket activity batch must belong to the same project and ticket"
                    .to_owned(),
            ));
        }
    }
    Ok(())
}

pub(super) fn classify_preflight_skip(
    item: &TicketActivityItemInput,
) -> Option<ActivitySkipReason> {
    if !matches!(
        item.record.disposition,
        ExternalItemDisposition::Imported | ExternalItemDisposition::Linked
    ) {
        return Some(ActivitySkipReason::ItemUnlinkedOrInactive);
    }
    if !item.link.activity_notes_enabled {
        return Some(ActivitySkipReason::ActivityNotesDisabled);
    }
    let prev = item
        .record
        .last_external_updated_at
        .unwrap_or(item.record.observed_at);
    (!crate::detect::timestamp_advanced(prev, item.fetched.updated_at))
        .then_some(ActivitySkipReason::Unchanged)
}

pub(super) fn is_active_and_advanced(item: &TicketActivityItemInput) -> bool {
    let active = matches!(
        item.record.disposition,
        ExternalItemDisposition::Imported | ExternalItemDisposition::Linked
    );
    let prev = item
        .record
        .last_external_updated_at
        .unwrap_or(item.record.observed_at);
    active && crate::detect::timestamp_advanced(prev, item.fetched.updated_at)
}

pub(super) fn skipped_without_updates(reason: ActivitySkipReason) -> ActivityOutcome {
    ActivityOutcome::Skipped {
        reason,
        updated_items: Vec::new(),
    }
}

pub(super) async fn persist_observation_only(
    primary: &Primary,
    items: &[TicketActivityItemInput],
    refreshed_snapshots: &BTreeMap<String, String>,
) -> Result<Vec<ExternalItemRecord>, ActivityError> {
    let (mut tx, _) = primary.begin(Lane::Write).await?;
    let empty_ids = BTreeSet::new();
    let updated =
        update_batch_items(&mut tx, items, (&empty_ids, None), refreshed_snapshots).await?;
    tx.commit().await?;
    Ok(updated)
}

pub(super) async fn commit_note_and_observations(
    primary: &Primary,
    request: &ProcessTicketActivityRequest,
    detected: &[(usize, ExternalActivityChanges)],
    composed: &ComposedActivityNote,
    snapshots: (&BTreeMap<String, String>, &[(String, String)]),
) -> Result<ActivityOutcome, ActivityError> {
    let (refreshed_map, pointer_pairs) = snapshots;
    let (mut tx, _) = primary.begin(Lane::Write).await?;
    lock_project_work(&mut tx, &request.project_id).await?;
    let open = load_ticket_activity_state(&mut tx, &request.project_id, &request.task_id)
        .await?
        .is_some_and(|st| st.is_open());
    if !open {
        tx.rollback().await?;
        return Ok(skipped_without_updates(ActivitySkipReason::TicketClosed));
    }
    let snap_ids: Vec<String> = pointer_pairs.iter().map(|(_, id)| id.clone()).collect();
    let mut events = Vec::new();
    let (posted_tx, updated_items) = write_note_and_items_in_tx(
        &mut tx,
        request,
        detected,
        composed,
        (refreshed_map, &snap_ids),
        &mut events,
    )
    .await?;
    finish_transaction(tx, events, false).await?;
    Ok(assemble_posted_outcome(
        request,
        composed,
        posted_tx,
        snap_ids,
        updated_items,
    ))
}

async fn write_note_and_items_in_tx(
    db: &mut PgConnection,
    request: &ProcessTicketActivityRequest,
    detected: &[(usize, ExternalActivityChanges)],
    composed: &ComposedActivityNote,
    snapshots: (&BTreeMap<String, String>, &[String]),
    events: &mut Vec<EventDraft>,
) -> Result<(PostNoteTxOutput, Vec<ExternalItemRecord>), ActivityError> {
    let (refreshed_map, snap_ids) = snapshots;
    let item_ids: Vec<String> = detected
        .iter()
        .map(|(_, c)| c.external_item_id.clone())
        .collect();
    let keys: Vec<String> = detected
        .iter()
        .map(|(_, c)| c.external_key.clone())
        .collect();
    let provider_id = &request.items[detected[0].0].link.provider_id;
    let posted_tx = post_activity_note_in_tx(
        db,
        &PostActivityNoteInput {
            project_id: &request.project_id,
            task_id: &request.task_id,
            provider_id,
            body: &composed.body,
            external_item_ids: &item_ids,
            external_keys: &keys,
            snapshot_attachment_ids: snap_ids,
            check_run_id: request.check_run_id.as_deref(),
        },
        events,
    )
    .await?;
    let changed_set: BTreeSet<String> = item_ids.into_iter().collect();
    let updated_items = update_batch_items(
        db,
        &request.items,
        (&changed_set, Some(composed.summary.as_str())),
        refreshed_map,
    )
    .await?;
    Ok((posted_tx, updated_items))
}

fn assemble_posted_outcome(
    request: &ProcessTicketActivityRequest,
    composed: &ComposedActivityNote,
    posted_tx: PostNoteTxOutput,
    snap_ids: Vec<String>,
    updated_items: Vec<ExternalItemRecord>,
) -> ActivityOutcome {
    ActivityOutcome::Posted(Box::new(PostedActivityNote {
        message_id: posted_tx.message_id,
        project_id: request.project_id.clone(),
        task_id: request.task_id.clone(),
        author: posted_tx.author,
        origin: posted_tx.origin,
        body: composed.body.clone(),
        summary: composed.summary.clone(),
        delivery_status: posted_tx.delivery_status,
        deliveries: posted_tx.deliveries,
        truncated: composed.truncated,
        snapshot_attachment_ids: snap_ids,
        updated_items,
    }))
}

async fn update_batch_items(
    db: &mut PgConnection,
    items: &[TicketActivityItemInput],
    summary_scope: (&BTreeSet<String>, Option<&str>),
    refreshed_snapshots: &BTreeMap<String, String>,
) -> Result<Vec<ExternalItemRecord>, ActivityError> {
    let mut updated = Vec::with_capacity(items.len());
    for item in items {
        updated.extend(update_single_item(db, item, summary_scope, refreshed_snapshots).await?);
    }
    Ok(updated)
}

async fn update_single_item(
    db: &mut PgConnection,
    item: &TicketActivityItemInput,
    summary_scope: (&BTreeSet<String>, Option<&str>),
    refreshed_snapshots: &BTreeMap<String, String>,
) -> Result<Option<ExternalItemRecord>, ActivityError> {
    let (changed_ids, summary) = summary_scope;
    if !matches!(
        item.record.disposition,
        ExternalItemDisposition::Imported | ExternalItemDisposition::Linked
    ) {
        return Ok(None);
    }
    let sha = compute_content_sha256(&item.fetched)?;
    let item_summary = summary.filter(|_| changed_ids.contains(&item.record.id));
    let mut rec = update_item_observation(
        db,
        &UpdateItemObservationInput {
            id: item.record.id.clone(),
            normalized_state: item.fetched.normalized_state,
            state_label: item.fetched.state_label.clone(),
            visibility: item.fetched.visibility,
            counts: item.fetched.counts.clone(),
            last_external_updated_at: Some(item.fetched.updated_at),
            observed_at: item.fetched.observed_at,
            content_sha256: sha,
            latest_activity_summary: item_summary.map(str::to_owned),
            last_error_code: None,
        },
    )
    .await?;
    if let Some(att_id) = refreshed_snapshots.get(&item.record.id) {
        update_snapshot_attachment_id(db, &item.record.id, att_id).await?;
        rec.snapshot_attachment_id = Some(att_id.clone());
    }
    Ok(Some(rec))
}
