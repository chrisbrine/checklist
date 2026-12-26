//! Mutating `external_item_link` handler (`CL-755`).

use checklist_integration_core::{IntegrationProviderManifest, IntegrationRefusalCode};
use checklist_store_core::{Lane, lock_project_work};
use checklist_store_events::finish_transaction;
use checklist_store_integrations::{
    ExternalItemDisposition, ExternalItemIdentity, ExternalItemRecord, IntegrationLinkRecord,
    IntegrationStoreError, LinkExistingTicketInput, link_existing_ticket, list_links_for_project,
    lookup_latest_external_item,
};
use serde_json::json;

use crate::error::IntakeError;
use crate::external_items::get::fetch_item_via_link;
use crate::external_items::link_payload::{
    ResolvedLinkPayload, manual_link_payload, payload_from_fetched, project_linked_ref,
};
use crate::external_items::types::{ExternalItemLinkRequest, ExternalItemLinkResult};
use crate::external_items::unlink::{caller_actor, require_ticket};
use crate::service::IntegrationIntakeService;

pub(super) async fn run_link(
    svc: &IntegrationIntakeService,
    req: &ExternalItemLinkRequest,
) -> Result<ExternalItemLinkResult, IntakeError> {
    if [
        req.project_id.as_str(),
        req.task_id.as_str(),
        req.provider_id.as_str(),
        req.external_id.as_str(),
        req.actor.as_str(),
    ]
    .into_iter()
    .any(|v| v.trim().is_empty())
    {
        return Err(IntakeError::invalid(
            "project_id, task_id, provider_id, external_id, and actor are required",
        ));
    }
    let manifest = svc
        .registry
        .require_enabled(&req.provider_id)
        .map_err(|code| IntakeError::refusal(code, "provider is disabled or unknown"))?;
    let link = resolve_optional_link(svc, req).await?;
    let payload = if req.fetch_from_edge {
        let link = link.as_ref().ok_or_else(|| {
            IntakeError::invalid(
                "fetch_from_edge requires an active link for this project and scope",
            )
        })?;
        let corr = if req.correlation_id.is_empty() {
            "external-item-link"
        } else {
            req.correlation_id.as_str()
        };
        let item = fetch_item_via_link(svc, link, &req.external_id, corr).await?;
        payload_from_fetched(link, manifest, item)?
    } else {
        manual_link_payload(req, manifest, link.as_ref())?
    };
    commit_link(svc, req, manifest, payload).await
}

async fn resolve_optional_link(
    svc: &IntegrationIntakeService,
    req: &ExternalItemLinkRequest,
) -> Result<Option<IntegrationLinkRecord>, IntakeError> {
    if let Some(link_id) = req.link_id.as_deref().filter(|s| !s.is_empty()) {
        let link = svc.store.get_link(link_id).await?;
        if link.project_id != req.project_id || link.removed_at.is_some() {
            return Err(IntegrationStoreError::NotFound.into());
        }
        if link.provider_id != req.provider_id {
            return Err(IntakeError::invalid(
                "link provider_id does not match request",
            ));
        }
        return Ok(Some(link));
    }
    let (mut tx, _) = svc.primary.begin(Lane::Read).await?;
    let links = list_links_for_project(&mut tx, &req.project_id).await?;
    tx.commit().await?;
    Ok(links.into_iter().find(|l| {
        l.provider_id == req.provider_id
            && req
                .external_scope
                .as_deref()
                .is_some_and(|s| l.external_scope.eq_ignore_ascii_case(s))
            && req
                .host
                .as_deref()
                .is_none_or(|h| l.host.eq_ignore_ascii_case(h))
    }))
}

async fn commit_link(
    svc: &IntegrationIntakeService,
    req: &ExternalItemLinkRequest,
    manifest: &IntegrationProviderManifest,
    payload: ResolvedLinkPayload,
) -> Result<ExternalItemLinkResult, IntakeError> {
    let (mut tx, _) = svc.primary.begin(Lane::Write).await?;
    lock_project_work(&mut tx, &req.project_id).await?;
    let revision = require_ticket(&mut tx, &req.project_id, &req.task_id, true).await?;
    let existing = lookup_latest_external_item(
        &mut tx,
        &req.provider_id,
        &payload.host,
        &payload.external_scope,
        &payload.external_id,
    )
    .await?;
    let generation = check_linkable_generation(existing.as_ref())?;
    let input = build_link_input(req, payload, generation);
    let record = link_existing_ticket(&mut tx, &input).await?;
    let events = link_history_events(req, &record, revision);
    finish_transaction(tx, events, false).await?;
    let external_ref = project_linked_ref(&record, manifest);
    let host = record.identity.host.clone();
    Ok(ExternalItemLinkResult {
        external_item: record.into(),
        external_ref,
        host,
    })
}

fn build_link_input(
    req: &ExternalItemLinkRequest,
    payload: ResolvedLinkPayload,
    generation: i32,
) -> LinkExistingTicketInput {
    LinkExistingTicketInput {
        identity: ExternalItemIdentity {
            provider_id: req.provider_id.clone(),
            host: payload.host,
            external_scope: payload.external_scope,
            external_id: payload.external_id,
            regression_generation: generation,
        },
        external_key: payload.external_key,
        short_ref: payload.short_ref,
        url: payload.url,
        project_id: req.project_id.clone(),
        link_id: payload.link_id,
        task_id: req.task_id.clone(),
        normalized_state: payload.normalized_state,
        state_label: payload.state_label,
        visibility: payload.visibility,
        counts: payload.counts,
        last_external_updated_at: payload.last_external_updated_at,
        observed_at: payload.observed_at,
        content_sha256: payload.content_sha256,
    }
}

fn link_history_events(
    req: &ExternalItemLinkRequest,
    record: &ExternalItemRecord,
    revision: i64,
) -> Vec<checklist_store_events::EventDraft> {
    let actor = caller_actor(&req.actor);
    let event_payload = json!({
        "origin": actor.origin(),
        "external_item_id": record.id,
        "provider_id": record.identity.provider_id,
        "host": record.identity.host,
        "external_scope": record.identity.external_scope,
        "external_id": record.identity.external_id,
        "external_key": record.external_key,
        "url": record.url,
        "relation_kind": "linked",
    });
    vec![
        actor.event(
            &req.project_id,
            (&req.task_id, "ticket"),
            "external_item_linked",
            revision,
            event_payload.clone(),
        ),
        actor.event(
            &req.project_id,
            (&record.id, "integration"),
            "external_item_linked",
            1,
            event_payload,
        ),
    ]
}

fn check_linkable_generation(existing: Option<&ExternalItemRecord>) -> Result<i32, IntakeError> {
    let Some(row) = existing else {
        return Ok(0);
    };
    if row.disposition == ExternalItemDisposition::TombstonePurged {
        return Err(IntegrationStoreError::conflict(
            "cannot link a purged tombstone external item",
        )
        .into());
    }
    if row.task_id.is_some()
        && matches!(
            row.disposition,
            ExternalItemDisposition::Imported | ExternalItemDisposition::Linked
        )
    {
        return Err(IntakeError::refusal(
            IntegrationRefusalCode::IntegrationItemAlreadyLinked,
            "external item is already linked to a live ticket",
        ));
    }
    Ok(row.identity.regression_generation)
}
