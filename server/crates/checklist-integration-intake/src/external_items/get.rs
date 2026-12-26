//! Read-only `external_item_get` lookup and edge refresh orchestration (`CL-755`).

use checklist_integration_core::{
    ExternalItem, ExternalScope, IntegrationRefusalCode, ProviderCategory,
};
use checklist_integration_edge::EdgeCredentialInput;
use checklist_store_core::Lane;
use checklist_store_integrations::{
    ConnectionState, ExternalItemRecord, IntegrationLinkRecord, LinkState, list_links_for_project,
};
use time::OffsetDateTime;

use crate::error::IntakeError;
use crate::external_items::get_lookup::load_record_and_attachments;
use crate::external_items::get_view::{
    bound_live_view, bound_str, build_refreshed_result, build_stored_result,
};
use crate::external_items::types::{
    EXTERNAL_ITEM_GET_MAX_BYTES, ExternalItemGetRequest, ExternalItemGetResult, SnapshotReader,
};
use crate::fetcher::{FetchLinkContext, build_edge_credential};
use crate::service::IntegrationIntakeService;

pub(super) async fn run_get(
    svc: &IntegrationIntakeService,
    req: &ExternalItemGetRequest,
    snapshot_reader: Option<&dyn SnapshotReader>,
) -> Result<ExternalItemGetResult, IntakeError> {
    if req.project_id.trim().is_empty() {
        return Err(IntakeError::invalid("project_id is required"));
    }
    let (record, attachments) = load_record_and_attachments(svc, req).await?;
    let display = provider_display(svc, &record.identity.provider_id);
    if !req.refresh {
        let snapshot = read_stored_snapshot(&record, snapshot_reader).await?;
        return Ok(build_stored_result(record, display, attachments, snapshot));
    }
    let link = resolve_refresh_link(svc, &record).await?;
    let correlation = if req.correlation_id.is_empty() {
        "external-item-get"
    } else {
        req.correlation_id.as_str()
    };
    let item = fetch_item_via_link(svc, &link, &record.identity.external_id, correlation).await?;
    let (live_view, truncated) = bound_live_view(&item);
    Ok(build_refreshed_result(
        record,
        display,
        attachments,
        (item, live_view, truncated),
    ))
}

/// Shared edge fetch helper for `external_item_get(refresh = true)` and `external_item_link`.
pub(super) async fn fetch_item_via_link(
    svc: &IntegrationIntakeService,
    link: &IntegrationLinkRecord,
    external_id: &str,
    correlation_id: &str,
) -> Result<ExternalItem, IntakeError> {
    if link.removed_at.is_some() {
        return Err(IntakeError::invalid("integration link has been removed"));
    }
    if link.state == LinkState::PausedRestore {
        return Err(IntakeError::refusal(
            IntegrationRefusalCode::IntegrationLinkPausedRestore,
            "link is paused after restore until owner confirmation",
        ));
    }
    if link.state != LinkState::Active {
        return Err(IntakeError::invalid("integration link is not active"));
    }
    let _manifest = svc
        .registry
        .require_enabled(&link.provider_id)
        .map_err(|code| IntakeError::refusal(code, "provider is disabled or unknown"))?;
    let credential = load_active_credential(svc, &link.connection_id).await?;
    let scope = ExternalScope {
        canonical_id: link.external_scope.clone(),
        display_name: link.scope_display.clone(),
        visibility: link.visibility,
        host: link.host.clone(),
        metadata: Default::default(),
    };
    let ctx = FetchLinkContext {
        provider_id: &link.provider_id,
        scope: &scope,
        credential: &credential,
        correlation_id,
        observed_at: OffsetDateTime::now_utc(),
    };
    svc.fetcher.fetch_item_full(ctx, external_id).await
}

async fn load_active_credential(
    svc: &IntegrationIntakeService,
    connection_id: &str,
) -> Result<EdgeCredentialInput, IntakeError> {
    let conn = svc.store.get_connection(connection_id).await?;
    if conn.state != ConnectionState::Active {
        return Err(IntakeError::invalid("connection is not active"));
    }
    let storage = svc
        .store
        .load_connection_credential(&conn.id)
        .await?
        .ok_or_else(|| IntakeError::invalid("connection has no stored credential"))?;
    Ok(build_edge_credential(&conn, &storage))
}

async fn read_stored_snapshot(
    record: &ExternalItemRecord,
    snapshot_reader: Option<&dyn SnapshotReader>,
) -> Result<(Option<String>, bool), IntakeError> {
    let (Some(reader), Some(att_id)) = (snapshot_reader, record.snapshot_attachment_id.as_deref())
    else {
        return Ok((None, false));
    };
    let Some(bytes) = reader.read_snapshot(&record.project_id, att_id).await? else {
        return Ok((None, false));
    };
    let text = String::from_utf8_lossy(&bytes);
    let (excerpt, truncated) = bound_str(&text, EXTERNAL_ITEM_GET_MAX_BYTES);
    Ok((Some(excerpt), truncated))
}

async fn resolve_refresh_link(
    svc: &IntegrationIntakeService,
    record: &ExternalItemRecord,
) -> Result<IntegrationLinkRecord, IntakeError> {
    if let Some(link_id) = record.link_id.as_deref() {
        return Ok(svc.store.get_link(link_id).await?);
    }
    let (mut tx, _) = svc.primary.begin(Lane::Read).await?;
    let links = list_links_for_project(&mut tx, &record.project_id).await?;
    tx.commit().await?;
    links
        .into_iter()
        .find(|l| {
            l.provider_id == record.identity.provider_id
                && l.host.eq_ignore_ascii_case(&record.identity.host)
                && l.external_scope
                    .eq_ignore_ascii_case(&record.identity.external_scope)
        })
        .ok_or_else(|| IntakeError::invalid("no active integration link for external item"))
}

fn provider_display(
    svc: &IntegrationIntakeService,
    provider_id: &str,
) -> (String, ProviderCategory) {
    match svc.registry.manifest(provider_id) {
        Ok(m) => (m.display_name.clone(), m.category),
        Err(_) => (provider_id.to_owned(), ProviderCategory::Other),
    }
}
