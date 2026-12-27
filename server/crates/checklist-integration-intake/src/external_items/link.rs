//! Mutating `external_item_link` handler with off-transaction edge preparation and
//! single-transaction admission commit (`CL-755`).

use checklist_integration_core::{IntegrationProviderManifest, IntegrationRefusalCode};
use checklist_store_core::{Lane, lock_project_work};
use checklist_store_events::EventDraft;
use checklist_store_integrations::{
    ExternalItemDisposition, ExternalItemIdentity, ExternalItemRecord, IntegrationLinkRecord,
    IntegrationStoreError, LinkExistingTicketInput, link_existing_ticket, list_links_for_project,
    lookup_latest_external_item,
};
use serde_json::json;
use sqlx::PgConnection;

use crate::error::IntakeError;
use crate::external_items::get::fetch_item_via_link;
use crate::external_items::link_payload::{
    ResolvedLinkPayload, manual_link_payload, payload_from_fetched, project_linked_ref,
};
use crate::external_items::types::{ExternalItemLinkRequest, ExternalItemLinkResult};
use crate::external_items::unlink::{caller_actor, require_ticket, resolve_task_id};
use crate::service::IntegrationIntakeService;

/// Pre-validated and edge-fetched `external_item_link` state prepared strictly outside any DB
/// write transaction so `external_item_link_in_tx` holds zero locks during outbound HTTP I/O.
#[derive(Clone)]
pub struct PreparedExternalItemLink {
    manifest: IntegrationProviderManifest,
    payload: ResolvedLinkPayload,
}

pub(super) async fn prepare_link(
    svc: &IntegrationIntakeService,
    req: &ExternalItemLinkRequest,
) -> Result<PreparedExternalItemLink, IntakeError> {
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
    Ok(PreparedExternalItemLink {
        manifest: manifest.clone(),
        payload,
    })
}

pub(super) async fn commit_link_in_tx(
    db: &mut PgConnection,
    prepared: &PreparedExternalItemLink,
    req: &ExternalItemLinkRequest,
) -> Result<(ExternalItemLinkResult, Vec<EventDraft>), IntakeError> {
    lock_project_work(db, &req.project_id).await?;
    let task_id = resolve_task_id(db, &req.project_id, &req.task_id).await?;
    let revision = require_ticket(db, &req.project_id, &task_id, true).await?;
    let existing = lookup_latest_external_item(
        db,
        &req.provider_id,
        &prepared.payload.host,
        &prepared.payload.external_scope,
        &prepared.payload.external_id,
    )
    .await?;
    let generation = check_linkable_generation(existing.as_ref())?;
    let input = build_link_input(req, &task_id, prepared.payload.clone(), generation);
    let record = link_existing_ticket(db, &input).await?;
    let events = link_history_events(req, &task_id, &record, revision);
    let external_ref = project_linked_ref(&record, &prepared.manifest);
    let host = record.identity.host.clone();
    Ok((
        ExternalItemLinkResult {
            external_item: record.into(),
            external_ref,
            host,
        },
        events,
    ))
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

fn build_link_input(
    req: &ExternalItemLinkRequest,
    task_id: &str,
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
        task_id: task_id.to_owned(),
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
    task_id: &str,
    record: &ExternalItemRecord,
    revision: i64,
) -> Vec<EventDraft> {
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
            (task_id, "ticket"),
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
