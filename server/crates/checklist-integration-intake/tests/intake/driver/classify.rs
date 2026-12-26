//! Item summary classification, skipped-item persistence and cursor advancement for intake tests.

use std::collections::BTreeMap;

use checklist_integration_core::{
    ExternalItemSummary, ExternalScope, ExternalVisibility, IntegrationReasonCode, LinkCursorState,
    NormalizedExternalState, StartMode,
};
use checklist_integration_intake::IntakeError;
use checklist_store_integrations::{
    ExternalItemDisposition, ExternalItemIdentity, ExternalItemRecord, IntegrationLinkRecord,
    RecordSkippedItemInput, UpdateItemObservationInput,
};
use ring::digest;
use serde_json::json;
use time::OffsetDateTime;

use super::IntakeTestService;

pub(super) enum SummaryAction {
    SkipAlreadyRecorded,
    RecordSkipped(ExternalItemDisposition),
    ImportNew {
        regression: bool,
        existing_id: Option<String>,
    },
}

pub(super) const fn is_open(state: NormalizedExternalState) -> bool {
    matches!(state, NormalizedExternalState::Open)
}

pub(super) fn classify_summary(
    link: &IntegrationLinkRecord,
    summary: &ExternalItemSummary,
    existing: Option<&ExternalItemRecord>,
) -> SummaryAction {
    let open = is_open(summary.normalized_state);
    if let Some(rec) = existing {
        return classify_recorded(rec, summary.regression_of_resolved, open);
    }
    if !open {
        return SummaryAction::RecordSkipped(ExternalItemDisposition::SkippedClosed);
    }
    let only_new_pre_cutoff = !link.start_mode_locked
        && link.start_mode == StartMode::OnlyNew
        && summary.created_at <= link.initial_cutoff_at.unwrap_or(link.created_at);
    if only_new_pre_cutoff {
        SummaryAction::RecordSkipped(ExternalItemDisposition::SkippedOnlyNew)
    } else {
        SummaryAction::ImportNew {
            regression: false,
            existing_id: None,
        }
    }
}

fn classify_recorded(rec: &ExternalItemRecord, regressed: bool, open: bool) -> SummaryAction {
    use ExternalItemDisposition as D;
    let should_import = match rec.disposition {
        D::SkippedClosed | D::ResolvedThenRegressed if open => Some(false),
        D::Imported | D::Linked if open && regressed && rec.checklist_resolved_at.is_some() => {
            Some(true)
        }
        _ => None,
    };
    match should_import {
        Some(regression) => SummaryAction::ImportNew {
            regression,
            existing_id: Some(rec.id.clone()),
        },
        None => SummaryAction::SkipAlreadyRecorded,
    }
}

pub(super) async fn record_skipped_summary(
    service: &IntakeTestService,
    link: &IntegrationLinkRecord,
    summary: &ExternalItemSummary,
    disposition: ExternalItemDisposition,
    observed_at: OffsetDateTime,
) -> Result<(), IntakeError> {
    let sha = summary_digest(summary);
    let identity = ExternalItemIdentity {
        regression_generation: 0,
        external_id: summary.external_id.clone(),
        external_scope: link.external_scope.clone(),
        host: link.host.clone(),
        provider_id: link.provider_id.clone(),
    };
    let req = RecordSkippedItemInput {
        content_sha256: sha,
        observed_at,
        last_external_updated_at: Some(summary.updated_at),
        counts: None,
        visibility: link.visibility,
        state_label: summary.state_label.clone(),
        normalized_state: summary.normalized_state,
        disposition,
        link_id: Some(link.id.clone()),
        project_id: link.project_id.clone(),
        url: summary.url.clone(),
        short_ref: summary.short_ref.clone(),
        external_key: summary.external_key.clone(),
        identity,
    };
    service.store().record_skipped_item(&req).await?;
    Ok(())
}

pub(super) async fn mark_item_deleted(
    service: &IntakeTestService,
    item_id: &str,
    summary: &ExternalItemSummary,
    visibility: ExternalVisibility,
    observed_at: OffsetDateTime,
) -> Result<(), IntakeError> {
    let obs = UpdateItemObservationInput {
        last_error_code: Some(IntegrationReasonCode::ItemDeletedOrTransferred),
        latest_activity_summary: None,
        content_sha256: summary_digest(summary),
        observed_at,
        last_external_updated_at: Some(summary.updated_at),
        counts: None,
        visibility,
        state_label: NormalizedExternalState::Unknown.default_label().to_owned(),
        normalized_state: NormalizedExternalState::Unknown,
        id: item_id.to_owned(),
    };
    service.store().update_item_observation(&obs).await?;
    Ok(())
}

pub(super) struct CursorUpdateInput<'a> {
    pub(super) new: u64,
    pub(super) skipped: u64,
    pub(super) carried_over: u64,
    pub(super) high_water: Option<OffsetDateTime>,
    pub(super) last_etag: Option<&'a str>,
    pub(super) not_modified: bool,
    pub(super) has_more_unscanned: bool,
}

pub(super) async fn persist_cursor_after_run(
    service: &IntakeTestService,
    link: &IntegrationLinkRecord,
    info: &CursorUpdateInput<'_>,
) -> Result<bool, IntakeError> {
    let advance = info.carried_over == 0 && !info.has_more_unscanned && !info.not_modified;
    let next = match (info.not_modified, advance) {
        (true, _) => link.cursor_state.clone(),
        (false, true) => LinkCursorState {
            etag: info
                .last_etag
                .map(str::to_owned)
                .or_else(|| link.cursor_state.etag.clone()),
            opaque_cursor: None,
            since_timestamp: info.high_water.or(link.cursor_state.since_timestamp),
        },
        (false, false) => LinkCursorState {
            etag: None,
            opaque_cursor: None,
            since_timestamp: link.cursor_state.since_timestamp,
        },
    };
    let summary = json!({
        "cursor_advanced": advance,
        "carried_over": info.carried_over,
        "skipped": info.skipped,
        "new": info.new,
    });
    service
        .store()
        .update_link_cursor(&link.id, &next, Some(&summary), !info.has_more_unscanned)
        .await?;
    Ok(advance)
}

pub(super) fn link_scope(link: &IntegrationLinkRecord) -> ExternalScope {
    ExternalScope {
        metadata: BTreeMap::new(),
        host: link.host.clone(),
        visibility: link.visibility,
        display_name: link.scope_display.clone(),
        canonical_id: link.external_scope.clone(),
    }
}

fn summary_digest(summary: &ExternalItemSummary) -> [u8; 32] {
    let payload = format!(
        "{}\0{}\0{}\0{}\0{}",
        summary.external_id, summary.external_key, summary.url, summary.title, summary.state_label
    );
    digest::digest(&digest::SHA256, payload.as_bytes())
        .as_ref()
        .try_into()
        .expect("sha256 length")
}
