//! Full item fetch, deleted/transferred, rate-limit and oversized-field conformance checks (§1.6 #4–#7).

use crate::conformance::{ConformanceFailure, ConformanceScenario, ensure, fetch_primary_item};
use crate::error::IntegrationReasonCode;
use crate::model::{ExternalAttachmentRef, LinkCursorState, LinkFilterConfig};
use crate::source::{
    ATTACHMENT_MAX_BYTES, AttachmentDownloadRequest, BoundedMemorySink, ChangedItemsRequest,
    DEFAULT_MAX_RESPONSE_BYTES, IssueSource, SNAPSHOT_MAX_BYTES, TICKET_ATTACHMENTS_MAX_BYTES,
    TICKET_MAX_ATTACHMENTS,
};
use crate::text::{
    ACTIVITY_NOTE_MAX_BYTES, BRIEF_MAX_BYTES, BRIEF_TRUNCATION_NOTICE, UNTRUSTED_BLOCK_END,
    UNTRUSTED_BLOCK_START, render_import_header, truncate_activity_note_16k, truncate_brief_64k,
};

const MISSING_CHECK: &str = "missing_deleted_or_transferred_item";
const RATE_CHECK: &str = "rate_limit_response";
const OVERSIZED_CHECK: &str = "oversized_fields_and_attachments";

#[derive(Default)]
struct AttachmentOutcomes {
    saw_ok: bool,
    saw_too_large: bool,
    saw_denied: bool,
    saw_disallowed: bool,
    skipped: Vec<(String, IntegrationReasonCode)>,
}

pub(super) async fn check_full_and_missing(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    let item = fetch_primary_item(source, scenario, &scenario.full_item_id, MISSING_CHECK).await?;
    ensure(
        item.external_id == scenario.full_item_id && !item.title.trim().is_empty(),
        MISSING_CHECK,
        "fetched full item missing expected identity",
    )?;
    let err = source
        .fetch_item_full(
            &scenario.ctx,
            &scenario.valid_credential,
            &scenario.primary_scope,
            &scenario.missing_or_transferred_item_id,
        )
        .await
        .err()
        .ok_or_else(|| {
            ConformanceFailure::new(MISSING_CHECK, "expected deleted/transferred error, got Ok")
        })?;
    ensure(
        err.reason_code() == Some(IntegrationReasonCode::ItemDeletedOrTransferred),
        MISSING_CHECK,
        format!(
            "expected item_deleted_or_transferred, got {:?}",
            err.reason_code()
        ),
    )
}

pub(super) async fn check_rate_limit(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    let cursor = LinkCursorState::default();
    let filters = LinkFilterConfig::default();
    let request = ChangedItemsRequest {
        scope: &scenario.rate_limited_scope,
        cursor: &cursor,
        filters: &filters,
        limit: 10,
    };
    let err = source
        .list_changed_items(&scenario.ctx, &scenario.valid_credential, request)
        .await
        .err()
        .ok_or_else(|| {
            ConformanceFailure::new(RATE_CHECK, "expected rate_limited error, got Ok")
        })?;
    ensure(
        err.reason_code() == Some(IntegrationReasonCode::RateLimited),
        RATE_CHECK,
        format!("expected rate_limited, got {:?}", err.reason_code()),
    )?;
    ensure(
        err.retry_after().is_some(),
        RATE_CHECK,
        "rate_limited error did not include retry_after_at timestamp",
    )
}

pub(super) async fn check_oversized_fields_and_attachments(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    let budgets_ok = DEFAULT_MAX_RESPONSE_BYTES > 0
        && ATTACHMENT_MAX_BYTES > 0
        && TICKET_ATTACHMENTS_MAX_BYTES >= ATTACHMENT_MAX_BYTES
        && TICKET_MAX_ATTACHMENTS > 0
        && SNAPSHOT_MAX_BYTES > 0;
    ensure(
        budgets_ok,
        OVERSIZED_CHECK,
        "invalid core byte budget constants",
    )?;
    let item = fetch_primary_item(
        source,
        scenario,
        &scenario.oversized_item_id,
        OVERSIZED_CHECK,
    )
    .await?;
    let skipped = verify_attachments(source, scenario, &item.attachments).await?;
    verify_bounded_text(source, &item, &skipped)
}

async fn verify_attachments(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
    attachments: &[ExternalAttachmentRef],
) -> Result<Vec<(String, IntegrationReasonCode)>, ConformanceFailure> {
    let mut outcomes = AttachmentOutcomes::default();
    for attachment in attachments {
        verify_one_attachment(source, scenario, attachment, &mut outcomes).await?;
    }
    let all_seen =
        outcomes.saw_ok && outcomes.saw_too_large && outcomes.saw_denied && outcomes.saw_disallowed;
    ensure(
        all_seen,
        OVERSIZED_CHECK,
        format!(
            "attachment checks incomplete (ok={}, too_large={}, denied={}, disallowed={})",
            outcomes.saw_ok, outcomes.saw_too_large, outcomes.saw_denied, outcomes.saw_disallowed
        ),
    )?;
    Ok(outcomes.skipped)
}

async fn verify_one_attachment(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
    attachment: &ExternalAttachmentRef,
    outcomes: &mut AttachmentOutcomes,
) -> Result<(), ConformanceFailure> {
    let mut sink = BoundedMemorySink::new(&attachment.filename, scenario.attachment_max_bytes);
    let request = AttachmentDownloadRequest {
        scope: &scenario.primary_scope,
        attachment,
        max_bytes: scenario.attachment_max_bytes,
    };
    match source
        .download_attachment(
            &scenario.ctx,
            &scenario.valid_credential,
            request,
            &mut sink,
        )
        .await
    {
        Ok(downloaded) => check_download_ok(&downloaded, &sink, outcomes),
        Err(err) => record_attachment_skip(attachment, &err, outcomes),
    }
}

fn check_download_ok(
    downloaded: &crate::model::DownloadedAttachment,
    sink: &BoundedMemorySink,
    outcomes: &mut AttachmentOutcomes,
) -> Result<(), ConformanceFailure> {
    ensure(
        sink.is_finished() && downloaded.bytes_written == sink.bytes().len() as u64,
        OVERSIZED_CHECK,
        "successful download did not finish sink or match bytes_written",
    )?;
    outcomes.saw_ok = true;
    Ok(())
}

fn record_attachment_skip(
    attachment: &ExternalAttachmentRef,
    err: &crate::error::SourceError,
    outcomes: &mut AttachmentOutcomes,
) -> Result<(), ConformanceFailure> {
    let code = err.reason_code().ok_or_else(|| {
        ConformanceFailure::new(OVERSIZED_CHECK, format!("skip missing reason_code: {err}"))
    })?;
    match code {
        IntegrationReasonCode::AttachmentTooLarge => outcomes.saw_too_large = true,
        IntegrationReasonCode::AttachmentAccessDenied => outcomes.saw_denied = true,
        IntegrationReasonCode::AttachmentHostDisallowed => outcomes.saw_disallowed = true,
        other => {
            return Err(ConformanceFailure::new(
                OVERSIZED_CHECK,
                format!("unexpected attachment skip reason: {other}"),
            ));
        }
    }
    outcomes.skipped.push((attachment.filename.clone(), code));
    Ok(())
}

fn verify_bounded_text(
    source: &dyn IssueSource,
    item: &crate::model::ExternalItem,
    skipped: &[(String, IntegrationReasonCode)],
) -> Result<(), ConformanceFailure> {
    let header = render_import_header(item, &source.manifest().display_name, &[], skipped);
    let brief = truncate_brief_64k(&header, &item.body_markdown);
    ensure(
        brief.len() <= BRIEF_MAX_BYTES,
        OVERSIZED_CHECK,
        "assembled brief exceeded 64 KiB",
    )?;
    ensure(
        brief.contains(UNTRUSTED_BLOCK_START) && brief.ends_with(UNTRUSTED_BLOCK_END),
        OVERSIZED_CHECK,
        "assembled brief missing untrusted block fences",
    )?;
    if item.body_markdown.len() > BRIEF_MAX_BYTES {
        ensure(
            brief.contains(BRIEF_TRUNCATION_NOTICE),
            OVERSIZED_CHECK,
            "oversized brief missing 64 KiB notice",
        )?;
    }
    let note = truncate_activity_note_16k("External update", &item.body_markdown);
    ensure(
        note.len() <= ACTIVITY_NOTE_MAX_BYTES && note.ends_with(UNTRUSTED_BLOCK_END),
        OVERSIZED_CHECK,
        "activity note exceeded 16 KiB or lost fence",
    )
}
