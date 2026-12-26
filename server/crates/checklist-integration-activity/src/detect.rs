//! Pure external activity change detection with self-action filtering (`CL-750`, §6.3).

use std::collections::BTreeSet;

use checklist_integration_core::{
    ExternalActionKind, ExternalComment, ExternalItemCounts, NormalizedExternalState,
    has_idempotency_marker, parse_idempotency_marker,
};
use checklist_store_integrations::{
    ActionOutboxState, ExternalItemDisposition, ExternalItemRecord, IntegrationActionRecord,
};
use time::OffsetDateTime;

use crate::model::{
    ActivityDetectionInput, CountDelta, CountJump, ExternalActivityChanges, LabelChanges,
    PriorExternalSnapshot, StateChange,
};

/// Minimum multiplier for a significant Sentry event or user count jump (§6.3).
pub const SENTRY_COUNT_JUMP_MIN_MULTIPLIER: u64 = 2;
/// Minimum absolute increase for a significant Sentry event count jump (§6.3).
pub const SENTRY_EVENT_JUMP_MIN_DELTA: u64 = 10;
/// Minimum absolute increase for a significant Sentry user count jump (§6.3).
pub const SENTRY_USER_JUMP_MIN_DELTA: u64 = 5;

/// Detect reportable external changes for one linked open ticket when `updated_at` moved (§6.3).
///
/// Returns `None` when the ticket is closed/canceled, activity notes are disabled on the link,
/// `updated_at` did not advance, or every observed change came from Checklist's own outbox.
pub fn detect_external_activity_changes(
    input: &ActivityDetectionInput<'_>,
) -> Option<ExternalActivityChanges> {
    if !is_eligible_for_activity(input) {
        return None;
    }
    let prev_updated_at = previous_updated_at(input.record);
    if !timestamp_advanced(prev_updated_at, input.fetched.updated_at) {
        return None;
    }
    let known_markers = collect_known_action_markers(input.recorded_actions, &input.record.id);
    let (new_comments, new_checklist_markers) =
        partition_new_comments(input, prev_updated_at, &known_markers);
    let state_change = detect_state_change(input, prev_updated_at, &new_checklist_markers);
    let label_changes = detect_label_changes(input.prior_snapshot, &input.fetched.labels);
    let count_jump = detect_count_jump(input.record.counts.as_ref(), input.fetched.counts.as_ref());

    let changes = ExternalActivityChanges {
        provider_id: input.link.provider_id.clone(),
        external_item_id: input.record.id.clone(),
        external_key: input.fetched.external_key.clone(),
        short_ref: input.fetched.short_ref.clone(),
        url: input.fetched.url.clone(),
        updated_at: input.fetched.updated_at,
        observed_at: input.fetched.observed_at,
        new_comments,
        state_change,
        label_changes,
        count_jump,
    };
    (!changes.is_empty()).then_some(changes)
}

fn is_eligible_for_activity(input: &ActivityDetectionInput<'_>) -> bool {
    input.ticket_is_open
        && input.link.activity_notes_enabled
        && input.record.task_id.is_some()
        && matches!(
            input.record.disposition,
            ExternalItemDisposition::Imported | ExternalItemDisposition::Linked
        )
}

fn previous_updated_at(record: &ExternalItemRecord) -> OffsetDateTime {
    record
        .last_external_updated_at
        .unwrap_or(record.observed_at)
}

fn collect_known_action_markers(
    actions: &[IntegrationActionRecord],
    external_item_id: &str,
) -> BTreeSet<String> {
    actions
        .iter()
        .filter(|action| action.external_item_id == external_item_id)
        .map(|action| action.idempotency_marker.clone())
        .collect()
}

fn partition_new_comments(
    input: &ActivityDetectionInput<'_>,
    prev_updated_at: OffsetDateTime,
    known_markers: &BTreeSet<String>,
) -> (Vec<ExternalComment>, BTreeSet<String>) {
    let mut external = Vec::new();
    let mut checklist_markers = BTreeSet::new();
    for comment in &input.fetched.comments {
        if !is_comment_new(comment, input.prior_snapshot, prev_updated_at) {
            continue;
        }
        if let Some(marker) = extract_checklist_marker(comment, known_markers) {
            checklist_markers.insert(marker);
            continue;
        }
        external.push(comment.clone());
    }
    external.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.external_comment_id.cmp(&b.external_comment_id))
    });
    (external, checklist_markers)
}

fn is_comment_new(
    comment: &ExternalComment,
    prior_snapshot: Option<&PriorExternalSnapshot>,
    prev_updated_at: OffsetDateTime,
) -> bool {
    if let Some(snap) = prior_snapshot {
        if snap.comment_ids.contains(&comment.external_comment_id) {
            return false;
        }
        if snap
            .updated_at
            .is_none_or(|ts| same_pg_timestamp(ts, prev_updated_at))
        {
            return true;
        }
    }
    timestamp_advanced(prev_updated_at, comment_effective_time(comment))
}

pub(crate) fn timestamp_advanced(previous: OffsetDateTime, current: OffsetDateTime) -> bool {
    pg_micros(current) > pg_micros(previous)
}

fn same_pg_timestamp(a: OffsetDateTime, b: OffsetDateTime) -> bool {
    pg_micros(a) == pg_micros(b)
}

fn pg_micros(ts: OffsetDateTime) -> i128 {
    ts.unix_timestamp_nanos().div_euclid(1_000)
}

fn comment_effective_time(comment: &ExternalComment) -> OffsetDateTime {
    comment.updated_at.map_or(comment.created_at, |updated| {
        updated.max(comment.created_at)
    })
}

fn extract_checklist_marker(
    comment: &ExternalComment,
    known_markers: &BTreeSet<String>,
) -> Option<String> {
    if let Some(marker) = comment
        .checklist_marker
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        return Some(marker.to_owned());
    }
    if let Some(matched) = known_markers
        .iter()
        .find(|marker| has_idempotency_marker(&comment.body_markdown, marker))
    {
        return Some(matched.clone());
    }
    parse_idempotency_marker(&comment.body_markdown)
}

fn detect_state_change(
    input: &ActivityDetectionInput<'_>,
    prev_updated_at: OffsetDateTime,
    new_checklist_markers: &BTreeSet<String>,
) -> Option<StateChange> {
    let from = input.record.normalized_state;
    let to = input.fetched.normalized_state;
    if from == to {
        return None;
    }
    if is_self_caused_state_change(input, prev_updated_at, new_checklist_markers) {
        return None;
    }
    let regressed = input.fetched.regression_of_resolved
        || (from == NormalizedExternalState::Resolved && to == NormalizedExternalState::Open);
    Some(StateChange {
        from,
        to,
        from_label: input.record.state_label.clone(),
        to_label: input.fetched.state_label.clone(),
        state_reason: input.fetched.state_reason.clone(),
        regressed,
    })
}

fn is_self_caused_state_change(
    input: &ActivityDetectionInput<'_>,
    prev_updated_at: OffsetDateTime,
    new_checklist_markers: &BTreeSet<String>,
) -> bool {
    let target = input.fetched.normalized_state;
    input.recorded_actions.iter().any(|action| {
        action_caused_state(
            action,
            input.record,
            target,
            prev_updated_at,
            new_checklist_markers,
        )
    })
}

fn action_caused_state(
    action: &IntegrationActionRecord,
    record: &ExternalItemRecord,
    target: NormalizedExternalState,
    prev_updated_at: OffsetDateTime,
    new_checklist_markers: &BTreeSet<String>,
) -> bool {
    if action.external_item_id != record.id
        || expected_state_for_action(action.action_kind) != Some(target)
    {
        return false;
    }
    if new_checklist_markers.contains(&action.idempotency_marker) {
        return matches!(
            action.state,
            ActionOutboxState::Applied | ActionOutboxState::Leased
        );
    }
    let applied = action.state == ActionOutboxState::Applied
        || record.checklist_closed_by_action_id.as_deref() == Some(action.id.as_str());
    applied && action_effective_time(action) > prev_updated_at
}

fn expected_state_for_action(kind: ExternalActionKind) -> Option<NormalizedExternalState> {
    match kind {
        ExternalActionKind::Comment => None,
        ExternalActionKind::CloseCompleted | ExternalActionKind::CloseNotPlanned => {
            Some(NormalizedExternalState::Closed)
        }
        ExternalActionKind::Resolve => Some(NormalizedExternalState::Resolved),
        ExternalActionKind::Reopen | ExternalActionKind::Unresolve => {
            Some(NormalizedExternalState::Open)
        }
    }
}

fn action_effective_time(action: &IntegrationActionRecord) -> OffsetDateTime {
    action
        .receipt
        .as_ref()
        .map(|receipt| receipt.at)
        .or(action.completed_at)
        .unwrap_or(action.updated_at)
}

fn detect_label_changes(
    prior_snapshot: Option<&PriorExternalSnapshot>,
    current_labels: &[String],
) -> Option<LabelChanges> {
    let prior = prior_snapshot?;
    let prev_set = canonical_label_set(&prior.labels);
    let next_set = canonical_label_set(current_labels);
    let added: Vec<String> = next_set.difference(&prev_set).cloned().collect();
    let removed: Vec<String> = prev_set.difference(&next_set).cloned().collect();
    (!added.is_empty() || !removed.is_empty()).then_some(LabelChanges { added, removed })
}

fn canonical_label_set(labels: &[String]) -> BTreeSet<String> {
    labels
        .iter()
        .map(|label| label.trim())
        .filter(|label| !label.is_empty())
        .map(str::to_owned)
        .collect()
}

fn detect_count_jump(
    previous: Option<&ExternalItemCounts>,
    current: Option<&ExternalItemCounts>,
) -> Option<CountJump> {
    let (prev, next) = (previous?, current?);
    let events = next
        .events
        .and_then(|cur| check_jump(prev.events.unwrap_or(0), cur, SENTRY_EVENT_JUMP_MIN_DELTA));
    let users = next
        .users
        .and_then(|cur| check_jump(prev.users.unwrap_or(0), cur, SENTRY_USER_JUMP_MIN_DELTA));
    (events.is_some() || users.is_some()).then_some(CountJump { events, users })
}

fn check_jump(previous: u64, current: u64, min_delta: u64) -> Option<CountDelta> {
    let delta = current.saturating_sub(previous);
    let doubled = current >= previous.saturating_mul(SENTRY_COUNT_JUMP_MIN_MULTIPLIER);
    (delta >= min_delta && doubled).then_some(CountDelta { previous, current })
}
