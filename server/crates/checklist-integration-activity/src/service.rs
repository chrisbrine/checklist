//! End-to-end service coordinating prior-snapshot loading, pure change detection,
//! `external-snapshot.json` refresh outside DB locks, transactional note posting
//! and `external_items` observation updates (`CL-750`, §6.3).

mod persist;

use std::collections::BTreeMap;
use std::sync::Arc;

use checklist_store_core::{Lane, Primary};
use checklist_store_integrations::{IntegrationActionRecord, list_ticket_actions};

use crate::compose::{ComposedActivityNote, compose_multi_item_activity_note};
use crate::delivery::{TicketActivityState, load_ticket_activity_state};
use crate::detect::detect_external_activity_changes;
use crate::error::ActivityError;
use crate::model::{
    ActivityDetectionInput, ActivityOutcome, ActivitySkipReason, ExternalActivityChanges,
    PriorExternalSnapshot, ProcessItemActivityRequest, ProcessTicketActivityRequest,
    TicketActivityItemInput,
};
use crate::snapshot::{
    NoopSnapshotStore, SNAPSHOT_FILENAME, SnapshotAttachmentStore, SnapshotWriteRequest,
    parse_prior_snapshot, serialize_snapshot_bounded,
};

use persist::{
    classify_preflight_skip, commit_note_and_observations, is_active_and_advanced,
    persist_observation_only, skipped_without_updates, validate_batch_request,
};

const ACTIONS_READ_LIMIT: i64 = 200;

/// Orchestrates external activity change detection and bounded note posting per check run.
#[derive(Clone)]
pub struct IntegrationActivityService<S = NoopSnapshotStore> {
    primary: Arc<Primary>,
    snapshots: Arc<S>,
}

impl<S: SnapshotAttachmentStore> IntegrationActivityService<S> {
    /// Construct a service backed by a verified `Primary` and snapshot attachment store.
    pub fn new(primary: Arc<Primary>, snapshots: Arc<S>) -> Self {
        Self { primary, snapshots }
    }

    /// Process external activity for one linked external item during a check run.
    pub async fn process_item(
        &self,
        request: ProcessItemActivityRequest,
    ) -> Result<ActivityOutcome, ActivityError> {
        let project_id = request.record.project_id.clone();
        let Some(task_id) = request.record.task_id.clone() else {
            return Ok(skipped_without_updates(
                ActivitySkipReason::ItemUnlinkedOrInactive,
            ));
        };
        let batch = ProcessTicketActivityRequest {
            project_id,
            task_id,
            check_run_id: request.check_run_id,
            items: vec![TicketActivityItemInput {
                provider_display_name: request.provider_display_name,
                link: request.link,
                record: request.record,
                fetched: request.fetched,
                prior_snapshot: request.prior_snapshot,
            }],
        };
        self.process_ticket_items(batch).await
    }

    /// Process one or more linked external items for a single ticket during one check run,
    /// guaranteeing at most ONE bounded activity note per open ticket per check run (§6.3).
    pub async fn process_ticket_items(
        &self,
        request: ProcessTicketActivityRequest,
    ) -> Result<ActivityOutcome, ActivityError> {
        validate_batch_request(&request)?;
        let (ticket_state, actions) = self
            .load_ticket_and_actions(&request.project_id, &request.task_id)
            .await?;
        let Some(state) = ticket_state else {
            return Ok(skipped_without_updates(ActivitySkipReason::TicketClosed));
        };
        if !state.is_open() {
            return Ok(skipped_without_updates(ActivitySkipReason::TicketClosed));
        }

        let (detected, skip_reason) = self.detect_batch_changes(&request, &actions).await?;
        if detected.is_empty() {
            let refreshed = self.refresh_advanced_skipped(&request).await?;
            let updated_items =
                persist_observation_only(&self.primary, &request.items, &refreshed).await?;
            return Ok(ActivityOutcome::Skipped {
                reason: skip_reason,
                updated_items,
            });
        }
        self.compose_refresh_and_post(&request, &detected).await
    }

    async fn load_ticket_and_actions(
        &self,
        project_id: &str,
        task_id: &str,
    ) -> Result<(Option<TicketActivityState>, Vec<IntegrationActionRecord>), ActivityError> {
        let (mut tx, _) = self.primary.begin(Lane::Read).await?;
        let state = load_ticket_activity_state(&mut tx, project_id, task_id).await?;
        let actions = if state.as_ref().is_some_and(TicketActivityState::is_open) {
            list_ticket_actions(&mut tx, project_id, task_id, ACTIONS_READ_LIMIT).await?
        } else {
            Vec::new()
        };
        tx.commit().await?;
        Ok((state, actions))
    }

    async fn detect_batch_changes(
        &self,
        request: &ProcessTicketActivityRequest,
        actions: &[IntegrationActionRecord],
    ) -> Result<(Vec<(usize, ExternalActivityChanges)>, ActivitySkipReason), ActivityError> {
        let mut detected = Vec::new();
        let mut fallback_reason = ActivitySkipReason::NoReportableChanges;
        for (idx, item) in request.items.iter().enumerate() {
            match self.detect_one_item(request, item, actions).await? {
                Ok(changes) => detected.push((idx, changes)),
                Err(skip) => fallback_reason = skip,
            }
        }
        Ok((detected, fallback_reason))
    }

    async fn detect_one_item(
        &self,
        request: &ProcessTicketActivityRequest,
        item: &TicketActivityItemInput,
        actions: &[IntegrationActionRecord],
    ) -> Result<Result<ExternalActivityChanges, ActivitySkipReason>, ActivityError> {
        if let Some(skip) = classify_preflight_skip(item) {
            return Ok(Err(skip));
        }
        let prior = self
            .resolve_prior_snapshot(&request.project_id, &request.task_id, item)
            .await?;
        let input = ActivityDetectionInput {
            record: &item.record,
            link: &item.link,
            ticket_is_open: true,
            fetched: &item.fetched,
            prior_snapshot: prior.as_ref(),
            recorded_actions: actions,
        };
        Ok(detect_external_activity_changes(&input).ok_or(ActivitySkipReason::NoReportableChanges))
    }

    async fn resolve_prior_snapshot(
        &self,
        project_id: &str,
        task_id: &str,
        item: &TicketActivityItemInput,
    ) -> Result<Option<PriorExternalSnapshot>, ActivityError> {
        if item.prior_snapshot.is_some() {
            return Ok(item.prior_snapshot.clone());
        }
        let Some(att_id) = item.record.snapshot_attachment_id.as_deref() else {
            return Ok(None);
        };
        let bytes = self
            .snapshots
            .load_snapshot(project_id, task_id, att_id)
            .await?;
        bytes.as_deref().map(parse_prior_snapshot).transpose()
    }

    async fn compose_refresh_and_post(
        &self,
        request: &ProcessTicketActivityRequest,
        detected: &[(usize, ExternalActivityChanges)],
    ) -> Result<ActivityOutcome, ActivityError> {
        let pairs: Vec<(&str, &ExternalActivityChanges)> = detected
            .iter()
            .map(|(idx, ch)| (request.items[*idx].provider_display_name.as_str(), ch))
            .collect();
        let draft = compose_multi_item_activity_note(&pairs, &[]);
        let (composed, refreshed_map, pointer_pairs) = self
            .finalize_note_and_snapshots(request, detected, &pairs, draft)
            .await?;
        commit_note_and_observations(
            &self.primary,
            request,
            detected,
            &composed,
            (&refreshed_map, &pointer_pairs),
        )
        .await
    }

    async fn finalize_note_and_snapshots(
        &self,
        request: &ProcessTicketActivityRequest,
        detected: &[(usize, ExternalActivityChanges)],
        pairs: &[(&str, &ExternalActivityChanges)],
        draft: ComposedActivityNote,
    ) -> Result<
        (
            ComposedActivityNote,
            BTreeMap<String, String>,
            Vec<(String, String)>,
        ),
        ActivityError,
    > {
        if !draft.truncated && self.snapshots.is_noop() {
            return Ok((draft, BTreeMap::new(), Vec::new()));
        }
        let indices: Vec<usize> = detected.iter().map(|(idx, _)| *idx).collect();
        let (map, pointers) = self.refresh_item_snapshots(request, &indices).await?;
        let final_note = if draft.truncated {
            compose_multi_item_activity_note(pairs, &pointers)
        } else {
            draft
        };
        Ok((final_note, map, pointers))
    }

    async fn refresh_advanced_skipped(
        &self,
        request: &ProcessTicketActivityRequest,
    ) -> Result<BTreeMap<String, String>, ActivityError> {
        if self.snapshots.is_noop() {
            return Ok(BTreeMap::new());
        }
        let indices: Vec<usize> = request
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| is_active_and_advanced(item))
            .map(|(idx, _)| idx)
            .collect();
        if indices.is_empty() {
            return Ok(BTreeMap::new());
        }
        let (map, _) = self.refresh_item_snapshots(request, &indices).await?;
        Ok(map)
    }

    async fn refresh_item_snapshots(
        &self,
        request: &ProcessTicketActivityRequest,
        indices: &[usize],
    ) -> Result<(BTreeMap<String, String>, Vec<(String, String)>), ActivityError> {
        let mut by_item_id = BTreeMap::new();
        let mut pointers = Vec::with_capacity(indices.len());
        for &idx in indices {
            let item = &request.items[idx];
            let (bytes, sha256) = serialize_snapshot_bounded(&item.fetched)?;
            let stored = self
                .snapshots
                .save_snapshot(SnapshotWriteRequest {
                    project_id: request.project_id.clone(),
                    task_id: request.task_id.clone(),
                    provider_id: item.link.provider_id.clone(),
                    external_item_id: item.record.id.clone(),
                    external_key: item.fetched.external_key.clone(),
                    filename: SNAPSHOT_FILENAME.to_owned(),
                    bytes,
                    sha256,
                    existing_attachment_id: item.record.snapshot_attachment_id.clone(),
                })
                .await?;
            by_item_id.insert(item.record.id.clone(), stored.attachment_id.clone());
            pointers.push((item.fetched.external_key.clone(), stored.attachment_id));
        }
        Ok((by_item_id, pointers))
    }
}
