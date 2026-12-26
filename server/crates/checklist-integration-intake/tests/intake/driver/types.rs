//! Test-only request and report types for `CL-748` multi-page intake & preview tests.

use checklist_integration_core::{ExternalScope, LinkFilterConfig, LinkMappingConfig, StartMode};
use checklist_integration_edge::EdgeCredentialInput;
use checklist_integration_intake::SkippedAttachment;
use time::OffsetDateTime;

pub(crate) const DEFAULT_MAX_PAGES_PER_CHECK: u32 = 25;
pub(crate) const DEFAULT_PREVIEW_MAX_PAGES: u32 = 5;

#[derive(Clone, Debug)]
pub(crate) struct IntakeLinkRequest {
    pub(crate) link_id: String,
    pub(crate) correlation_id: String,
    pub(crate) mapping_config: LinkMappingConfig,
    pub(crate) observed_at: OffsetDateTime,
    pub(crate) max_pages: u32,
}

impl IntakeLinkRequest {
    pub(crate) fn new(link_id: impl Into<String>, correlation_id: impl Into<String>) -> Self {
        Self {
            link_id: link_id.into(),
            correlation_id: correlation_id.into(),
            mapping_config: LinkMappingConfig::default(),
            observed_at: OffsetDateTime::now_utc(),
            max_pages: DEFAULT_MAX_PAGES_PER_CHECK,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ImportedTicketSummary {
    pub(crate) task_id: String,
    pub(crate) task_key: String,
    pub(crate) triage_id: String,
    pub(crate) external_item_id: String,
    pub(crate) external_id: String,
    pub(crate) snapshot_attachment_id: String,
    pub(crate) downloaded_attachments: usize,
    pub(crate) skipped_attachments: Vec<SkippedAttachment>,
    pub(crate) cross_ref_task_ids: Vec<String>,
    pub(crate) regression_generation: i32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IntakeLinkReport {
    pub(crate) new: u64,
    pub(crate) skipped: u64,
    pub(crate) carried_over: u64,
    pub(crate) created: Vec<ImportedTicketSummary>,
    pub(crate) cursor_advanced: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PreviewLinkRequest {
    pub(crate) provider_id: String,
    pub(crate) scope: ExternalScope,
    pub(crate) credential: EdgeCredentialInput,
    pub(crate) filters: LinkFilterConfig,
    pub(crate) start_mode: StartMode,
    pub(crate) initial_cutoff_at: Option<OffsetDateTime>,
    pub(crate) correlation_id: String,
    pub(crate) observed_at: OffsetDateTime,
    pub(crate) max_pages: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PreviewLinkResult {
    pub(crate) matching_count: u64,
    pub(crate) is_lower_bound: bool,
    pub(crate) already_imported: u64,
}
