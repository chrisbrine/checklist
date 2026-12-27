//! Pure per-item classification and identity/digest helpers for link execution.

use checklist_integration_core::{ExternalItemSummary, NormalizedExternalState, StartMode};
use checklist_store_integrations::{
    ExternalItemDisposition, ExternalItemIdentity, ExternalItemRecord, IntegrationLinkRecord,
};
use ring::digest;

pub(super) enum SummaryDecision {
    SkipDeduplicated,
    RecordSkipped(ExternalItemDisposition),
    CarryOver,
    FetchForProcessor {
        is_new_candidate: bool,
        existing: Option<Box<ExternalItemRecord>>,
    },
}

pub(super) fn classify_summary(
    link: &IntegrationLinkRecord,
    summary: &ExternalItemSummary,
    existing: Option<ExternalItemRecord>,
    current_new: u64,
) -> SummaryDecision {
    let cap = u64::try_from(link.per_run_cap.max(1)).unwrap_or(1);
    let Some(record) = existing else {
        return classify_unrecorded_summary(link, summary, current_new, cap);
    };
    match record.disposition {
        ExternalItemDisposition::TombstonePurged
        | ExternalItemDisposition::SkippedOnlyNew
        | ExternalItemDisposition::Unlinked => SummaryDecision::SkipDeduplicated,
        ExternalItemDisposition::SkippedClosed => {
            if summary.normalized_state == NormalizedExternalState::Open {
                cap_or_fetch(current_new, cap, true, Some(record))
            } else {
                SummaryDecision::SkipDeduplicated
            }
        }
        ExternalItemDisposition::ResolvedThenRegressed => {
            cap_or_fetch(current_new, cap, true, Some(record))
        }
        ExternalItemDisposition::Imported | ExternalItemDisposition::Linked => {
            classify_live_record(record, summary, current_new, cap)
        }
    }
}

fn classify_live_record(
    record: ExternalItemRecord,
    summary: &ExternalItemSummary,
    current_new: u64,
    cap: u64,
) -> SummaryDecision {
    if summary.regression_of_resolved && record.checklist_resolved_at.is_some() {
        return cap_or_fetch(current_new, cap, true, Some(record));
    }
    let updated = record
        .last_external_updated_at
        .is_none_or(|prev| summary.updated_at > prev)
        || record.normalized_state != summary.normalized_state;
    if updated {
        SummaryDecision::FetchForProcessor {
            is_new_candidate: false,
            existing: Some(Box::new(record)),
        }
    } else {
        SummaryDecision::SkipDeduplicated
    }
}

fn classify_unrecorded_summary(
    link: &IntegrationLinkRecord,
    summary: &ExternalItemSummary,
    current_new: u64,
    cap: u64,
) -> SummaryDecision {
    if link.start_mode == StartMode::OnlyNew
        && link
            .initial_cutoff_at
            .is_some_and(|cutoff| summary.created_at <= cutoff)
    {
        return SummaryDecision::RecordSkipped(ExternalItemDisposition::SkippedOnlyNew);
    }
    if summary.normalized_state != NormalizedExternalState::Open {
        return SummaryDecision::RecordSkipped(ExternalItemDisposition::SkippedClosed);
    }
    cap_or_fetch(current_new, cap, true, None)
}

fn cap_or_fetch(
    current_new: u64,
    cap: u64,
    is_new_candidate: bool,
    existing: Option<ExternalItemRecord>,
) -> SummaryDecision {
    if current_new >= cap {
        SummaryDecision::CarryOver
    } else {
        SummaryDecision::FetchForProcessor {
            is_new_candidate,
            existing: existing.map(Box::new),
        }
    }
}

pub(super) fn summary_identity(
    link: &IntegrationLinkRecord,
    summary: &ExternalItemSummary,
) -> ExternalItemIdentity {
    ExternalItemIdentity {
        provider_id: link.provider_id.clone(),
        host: link.host.clone(),
        external_scope: link.external_scope.clone(),
        external_id: summary.external_id.clone(),
        regression_generation: 0,
    }
}

pub(super) fn summary_digest(
    link: &IntegrationLinkRecord,
    summary: &ExternalItemSummary,
) -> [u8; 32] {
    let mut ctx = digest::Context::new(&digest::SHA256);
    ctx.update(link.provider_id.as_bytes());
    ctx.update(b"\0");
    ctx.update(summary.external_id.as_bytes());
    ctx.update(b"\0");
    ctx.update(summary.updated_at.unix_timestamp().to_string().as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(ctx.finish().as_ref());
    out
}
