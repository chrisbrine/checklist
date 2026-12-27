//! Link payload normalization and `ExternalItemRef` projection for `external_item_link` (`CL-755`).

use checklist_integration_core::{
    ExternalItem, ExternalItemCounts, ExternalItemRef, ExternalItemRelation, ExternalVisibility,
    IntegrationProviderManifest, NormalizedExternalState,
};
use checklist_store_integrations::{ExternalItemRecord, IntegrationLinkRecord};
use ring::digest;
use time::OffsetDateTime;

use crate::assemble::compute_item_content_sha256;
use crate::error::IntakeError;
use crate::external_items::types::ExternalItemLinkRequest;

#[derive(Clone)]
pub(super) struct ResolvedLinkPayload {
    pub link_id: Option<String>,
    pub host: String,
    pub external_scope: String,
    pub external_id: String,
    pub external_key: String,
    pub short_ref: String,
    pub url: String,
    pub normalized_state: NormalizedExternalState,
    pub state_label: String,
    pub visibility: ExternalVisibility,
    pub counts: Option<ExternalItemCounts>,
    pub last_external_updated_at: Option<OffsetDateTime>,
    pub observed_at: OffsetDateTime,
    pub content_sha256: [u8; 32],
}

pub(super) fn payload_from_fetched(
    link: &IntegrationLinkRecord,
    manifest: &IntegrationProviderManifest,
    item: ExternalItem,
) -> Result<ResolvedLinkPayload, IntakeError> {
    if !manifest.url_allowed(&item.url, Some(&link.host)) {
        return Err(IntakeError::invalid("external item url is not allowlisted"));
    }
    let state_label = if item.state_label.trim().is_empty() {
        manifest.state_label(item.normalized_state).to_owned()
    } else {
        item.state_label.clone()
    };
    let visibility = if item.visibility == ExternalVisibility::Unknown {
        link.visibility
    } else {
        item.visibility
    };
    let content_sha256 = compute_item_content_sha256(&item);
    Ok(ResolvedLinkPayload {
        link_id: Some(link.id.clone()),
        host: link.host.clone(),
        external_scope: link.external_scope.clone(),
        external_id: item.external_id,
        external_key: item.external_key,
        short_ref: item.short_ref,
        url: item.url,
        normalized_state: item.normalized_state,
        state_label,
        visibility,
        counts: item.counts,
        last_external_updated_at: Some(item.updated_at),
        observed_at: item.observed_at,
        content_sha256,
    })
}

pub(super) fn manual_link_payload(
    req: &ExternalItemLinkRequest,
    manifest: &IntegrationProviderManifest,
    link: Option<&IntegrationLinkRecord>,
) -> Result<ResolvedLinkPayload, IntakeError> {
    let (host, external_scope, external_key, url) = manual_coordinates(req, manifest, link)?;
    let normalized_state = req
        .normalized_state
        .unwrap_or(NormalizedExternalState::Open);
    let state_label = req.state_label.as_deref().and_then(trimmed).map_or_else(
        || manifest.state_label(normalized_state).to_owned(),
        str::to_owned,
    );
    let short_ref = req
        .short_ref
        .as_deref()
        .and_then(trimmed)
        .map_or_else(|| external_key.clone(), str::to_owned);
    let visibility = req
        .visibility
        .or_else(|| link.map(|l| l.visibility))
        .unwrap_or(ExternalVisibility::Unknown);
    let content_sha256 = manual_sha256(
        &req.provider_id,
        &host,
        &external_scope,
        &req.external_id,
        &url,
    );
    Ok(ResolvedLinkPayload {
        link_id: link.map(|l| l.id.clone()),
        host,
        external_scope,
        external_id: req.external_id.trim().to_owned(),
        external_key,
        short_ref,
        url,
        normalized_state,
        state_label,
        visibility,
        counts: req.counts.clone(),
        last_external_updated_at: None,
        observed_at: OffsetDateTime::now_utc(),
        content_sha256,
    })
}

fn manual_coordinates(
    req: &ExternalItemLinkRequest,
    manifest: &IntegrationProviderManifest,
    link: Option<&IntegrationLinkRecord>,
) -> Result<(String, String, String, String), IntakeError> {
    let host = req
        .host
        .as_deref()
        .or_else(|| link.map(|l| l.host.as_str()))
        .or(manifest.host.default_host.as_deref())
        .and_then(trimmed)
        .ok_or_else(|| IntakeError::invalid("host is required"))?
        .to_ascii_lowercase();
    let external_scope = req
        .external_scope
        .as_deref()
        .or_else(|| link.map(|l| l.external_scope.as_str()))
        .and_then(trimmed)
        .ok_or_else(|| IntakeError::invalid("external_scope is required"))?
        .to_owned();
    let external_key = req
        .external_key
        .as_deref()
        .and_then(trimmed)
        .ok_or_else(|| IntakeError::invalid("external_key is required"))?
        .to_owned();
    let url = req
        .url
        .as_deref()
        .and_then(trimmed)
        .ok_or_else(|| IntakeError::invalid("url is required"))?
        .to_owned();
    if !manifest.url_allowed(&url, Some(&host)) {
        return Err(IntakeError::invalid(
            "url must be https and match the provider host allowlist",
        ));
    }
    Ok((host, external_scope, external_key, url))
}

pub(super) fn project_linked_ref(
    record: &ExternalItemRecord,
    manifest: &IntegrationProviderManifest,
) -> ExternalItemRef {
    let state_label = if record.state_label.trim().is_empty() {
        manifest.state_label(record.normalized_state).to_owned()
    } else {
        record.state_label.clone()
    };
    ExternalItemRef {
        provider_id: record.identity.provider_id.clone(),
        provider_name: manifest.display_name.clone(),
        category: manifest.category,
        external_key: record.external_key.clone(),
        short_ref: record.short_ref.clone(),
        url: record.url.clone(),
        relation: ExternalItemRelation::Linked,
        normalized_state: record.normalized_state.project_ref_state(),
        state_label,
        observed_at: record.observed_at,
        visibility: record.visibility,
        counts: record.counts.clone(),
        planned: None,
        last_receipt: None,
        latest_activity_summary: record.latest_activity_summary.clone(),
    }
}

fn trimmed(value: &str) -> Option<&str> {
    let out = value.trim();
    (!out.is_empty()).then_some(out)
}

fn manual_sha256(provider: &str, host: &str, scope: &str, id: &str, url: &str) -> [u8; 32] {
    let mut ctx = digest::Context::new(&digest::SHA256);
    for part in [provider, host, scope, id, url] {
        ctx.update(&(part.len() as u64).to_be_bytes());
        ctx.update(part.as_bytes());
    }
    let hash = ctx.finish();
    let mut out = [0u8; 32];
    out.copy_from_slice(hash.as_ref());
    out
}
