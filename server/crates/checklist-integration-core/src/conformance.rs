//! Reusable adapter conformance test suite (`docs/external-integrations.md` §1.6).

mod actions;
mod credentials;
mod items;
mod listing;

use std::{fmt, sync::Arc};

use crate::{
    error::SourceError,
    model::{
        ExternalAction, ExternalItem, ExternalScope, LinkCursorState, LinkFilterConfig,
        LinkMappingConfig,
    },
    source::{
        ChangedItemsPage, ChangedItemsRequest, EdgeRequestContext, IssueSource, ResolvedCredential,
    },
};

/// Inputs supplied by an adapter test harness to exercise every §1.6 conformance requirement.
#[derive(Clone, Debug)]
pub struct ConformanceScenario {
    pub ctx: EdgeRequestContext,
    pub valid_credential: ResolvedCredential,
    pub rejected_credential: ResolvedCredential,
    pub expired_credential: ResolvedCredential,
    pub missing_permissions_credential: ResolvedCredential,
    pub expected_missing_permissions: Vec<String>,
    pub approval_pending_credential: Option<ResolvedCredential>,
    pub installation_missing_credential: Option<ResolvedCredential>,
    pub scope_query: Option<String>,
    pub expected_min_scopes: usize,
    pub primary_scope: ExternalScope,
    pub cursor_before_overlap: LinkCursorState,
    pub expected_changed_ids: Vec<String>,
    pub excluded_pr_ids: Vec<String>,
    pub etag_cursor: Option<LinkCursorState>,
    pub full_item_id: String,
    pub missing_or_transferred_item_id: String,
    pub rate_limited_scope: ExternalScope,
    pub action_item_id: String,
    pub action: ExternalAction,
    pub oversized_item_id: String,
    pub attachment_max_bytes: u64,
    pub mapping_config: LinkMappingConfig,
}

/// Failure details returned when an adapter violates a §1.6 conformance invariant.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConformanceFailure {
    pub check: &'static str,
    pub detail: String,
}

impl ConformanceFailure {
    pub(crate) fn new(check: &'static str, detail: impl Into<String>) -> Self {
        Self {
            check,
            detail: detail.into(),
        }
    }

    pub(crate) fn wrap<E: fmt::Display>(
        check: &'static str,
        context: &'static str,
    ) -> impl FnOnce(E) -> Self {
        move |err| Self::new(check, format!("{context}: {err}"))
    }
}

pub(crate) fn ensure(
    cond: bool,
    check: &'static str,
    detail: impl Into<String>,
) -> Result<(), ConformanceFailure> {
    cond.then_some(())
        .ok_or_else(|| ConformanceFailure::new(check, detail))
}

pub(crate) async fn list_changed_page(
    source: &dyn IssueSource,
    s: &ConformanceScenario,
    scope: &ExternalScope,
    cursor: &LinkCursorState,
    limit: u32,
) -> Result<ChangedItemsPage, SourceError> {
    let filters = LinkFilterConfig::default();
    let req = ChangedItemsRequest {
        scope,
        cursor,
        filters: &filters,
        limit,
    };
    source
        .list_changed_items(&s.ctx, &s.valid_credential, req)
        .await
}

pub(crate) async fn fetch_primary_item(
    source: &dyn IssueSource,
    s: &ConformanceScenario,
    item_id: &str,
    check: &'static str,
) -> Result<ExternalItem, ConformanceFailure> {
    source
        .fetch_item_full(&s.ctx, &s.valid_credential, &s.primary_scope, item_id)
        .await
        .map_err(ConformanceFailure::wrap(check, "fetch_item_full failed"))
}

impl fmt::Display for ConformanceFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "conformance check '{}' failed: {}",
            self.check, self.detail
        )
    }
}

impl std::error::Error for ConformanceFailure {}

/// Summary of every §1.6 check passed by an adapter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConformanceReport {
    pub provider_id: String,
    pub passed_checks: Vec<&'static str>,
}

const CHECKS: &[&str] = &[
    "registry_and_manifest",
    "credential_validation",
    "scope_paging",
    "changed_items_paging_overlap_etag_and_pr_exclusion",
    "missing_deleted_or_transferred_item",
    "rate_limit_response",
    "idempotent_action_and_restore_replay",
    "oversized_fields_and_attachments",
    "mapping_and_ref_projection",
];

/// Reusable conformance runner invoked by `CL-745` (`FakeIssueSource`) and adapter crates (`CL-752`–`CL-754`).
pub struct ConformanceSuite {
    source: Arc<dyn IssueSource>,
}

impl ConformanceSuite {
    /// Create a conformance suite targeting `source`.
    pub fn new(source: Arc<dyn IssueSource>) -> Self {
        Self { source }
    }

    /// Execute the full §1.6 conformance suite against `self.source`.
    pub async fn run(
        &self,
        scenario: &ConformanceScenario,
    ) -> Result<ConformanceReport, ConformanceFailure> {
        let src = self.source.as_ref();
        actions::check_registry_and_manifest(Arc::clone(&self.source))?;
        credentials::check_credentials(src, scenario).await?;
        listing::check_scope_paging(src, scenario).await?;
        listing::check_changed_items(src, scenario).await?;
        items::check_full_and_missing(src, scenario).await?;
        items::check_rate_limit(src, scenario).await?;
        actions::check_idempotent_action(src, scenario).await?;
        items::check_oversized_fields_and_attachments(src, scenario).await?;
        actions::check_mapping_and_projection(src, scenario).await?;
        Ok(ConformanceReport {
            provider_id: self.source.manifest().id.clone(),
            passed_checks: CHECKS.to_vec(),
        })
    }
}
