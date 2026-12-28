//! Ticket `ExternalItemRef` and `ExternalItemCardView` projections (`CL-749`, §1.5, §6.1).

mod receipt;

use std::collections::BTreeMap;

use checklist_integration_core::{
    ExternalActionKind, ExternalItemPlannedActions, ExternalItemRef, IntegrationProviderManifest,
    IntegrationProviderRegistry,
};
use checklist_store_integrations::{
    ExternalItemDisposition, ExternalItemRecord, IntegrationActionRecord, IntegrationLinkRecord,
    get_link, list_ticket_actions, list_ticket_external_items,
};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;

use crate::config::WriteBackConfig;
use crate::error::WritebackError;
use crate::planner::{cancel_action, done_action};
pub use receipt::{ExternalActionReceiptView, project_action_receipt, project_last_receipt};

/// Ticket card projection pairing `ExternalItemRef` with its allowlisted `host`
/// so Mac and web clients can validate configurable-host URLs (e.g. Gitea) directly.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExternalItemCardView {
    #[serde(flatten)]
    pub item: ExternalItemRef,
    pub host: String,
}

/// Render concise planned write-back descriptions shown while a ticket is open (§1.5).
/// Avoids duplicating "On Done:" / "On Cancel:" prefixes already rendered by clients.
pub fn build_planned_actions(
    manifest: &IntegrationProviderManifest,
    config: &WriteBackConfig,
) -> ExternalItemPlannedActions {
    let noun = &manifest.item_noun.singular;
    let on_done_text = match done_action(manifest, config) {
        Some(ExternalActionKind::Resolve) => format!("Resolve {noun} with a note"),
        Some(ExternalActionKind::CloseCompleted) => {
            format!("Close {noun} as completed with a comment")
        }
        Some(ExternalActionKind::Comment) => "Post a comment".to_owned(),
        _ => format!("Leave {noun} unchanged"),
    };
    let on_cancel_text = match cancel_action(manifest, config) {
        Some(ExternalActionKind::CloseNotPlanned) => {
            format!("Close {noun} as not planned with a comment")
        }
        Some(ExternalActionKind::CloseCompleted) => format!("Close {noun} with a comment"),
        Some(ExternalActionKind::Comment) => "Post a comment".to_owned(),
        _ => format!("Leave {noun} unchanged"),
    };
    ExternalItemPlannedActions {
        on_done_text,
        on_cancel_text,
    }
}

/// Project stored PostgreSQL rows into `ExternalItemCardView` entries carrying `host` for URL validation.
/// `actions` must be ordered newest-first (as returned by `list_ticket_actions`).
pub fn project_external_item_cards(
    registry: &IntegrationProviderRegistry,
    items: &[ExternalItemRecord],
    links: &BTreeMap<String, IntegrationLinkRecord>,
    actions: &[IntegrationActionRecord],
    ticket_open: bool,
) -> Vec<ExternalItemCardView> {
    let latest_by_item = latest_action_per_item(actions);
    items
        .iter()
        .filter_map(|item| {
            let projected =
                project_single_item(registry, item, links, &latest_by_item, ticket_open)?;
            Some(ExternalItemCardView {
                item: projected,
                host: item.identity.host.clone(),
            })
        })
        .collect()
}

/// Load and project a ticket's `ExternalItemCardView` list including allowlisted `host` values.
pub async fn load_ticket_external_cards(
    db: &mut PgConnection,
    registry: &IntegrationProviderRegistry,
    project_id: &str,
    task_id: &str,
    ticket_open: bool,
) -> Result<Vec<ExternalItemCardView>, WritebackError> {
    let items = list_ticket_external_items(db, project_id, task_id).await?;
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let mut links = BTreeMap::new();
    for item in &items {
        if let Some(link_id) = item.link_id.as_deref()
            && !links.contains_key(link_id)
            && let Ok(link) = get_link(db, link_id).await
        {
            links.insert(link.id.clone(), link);
        }
    }
    let actions = list_ticket_actions(db, project_id, task_id, 50).await?;
    Ok(project_external_item_cards(
        registry,
        &items,
        &links,
        &actions,
        ticket_open,
    ))
}

fn project_single_item(
    registry: &IntegrationProviderRegistry,
    item: &ExternalItemRecord,
    links: &BTreeMap<String, IntegrationLinkRecord>,
    latest_by_item: &BTreeMap<&str, &IntegrationActionRecord>,
    ticket_open: bool,
) -> Option<ExternalItemRef> {
    if !matches!(
        item.disposition,
        ExternalItemDisposition::Imported | ExternalItemDisposition::Linked
    ) {
        return None;
    }
    let manifest = registry.manifest(&item.identity.provider_id).ok()?;
    let planned = ticket_open.then(|| {
        let config = item
            .link_id
            .as_deref()
            .and_then(|id| links.get(id))
            .map(|link| WriteBackConfig::from_link_value(&link.write_back_config))
            .unwrap_or_default();
        build_planned_actions(manifest, &config)
    });
    let last_receipt = latest_by_item
        .get(item.id.as_str())
        .map(|action| project_last_receipt(action));
    let state_label = if item.state_label.trim().is_empty() {
        manifest.state_label(item.normalized_state).to_owned()
    } else {
        item.state_label.clone()
    };
    Some(ExternalItemRef {
        provider_id: item.identity.provider_id.clone(),
        provider_name: manifest.display_name.clone(),
        category: manifest.category,
        external_key: item.external_key.clone(),
        short_ref: item.short_ref.clone(),
        url: item.url.clone(),
        relation: item.relation_kind,
        normalized_state: item.normalized_state.project_ref_state(),
        state_label,
        observed_at: item.observed_at,
        visibility: item.visibility,
        counts: item.counts.clone(),
        planned,
        last_receipt,
        latest_activity_summary: item.latest_activity_summary.clone(),
    })
}

fn latest_action_per_item(
    actions: &[IntegrationActionRecord],
) -> BTreeMap<&str, &IntegrationActionRecord> {
    let mut map = BTreeMap::new();
    for action in actions {
        map.entry(action.external_item_id.as_str())
            .or_insert(action);
    }
    map
}
