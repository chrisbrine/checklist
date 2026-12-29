//! Read-only dry-run `integration_link_preview` query handler (§4.4, §7.2–§7.3).
use std::collections::BTreeMap;

use checklist_domain::identity::{Audience as A, Permission, identifier_valid};
use checklist_integration_core::{
    ExternalItemSummary, ExternalScope, ExternalVisibility, LinkCursorState, LinkFilterConfig,
    NormalizedExternalState,
};
use checklist_integration_edge::{EdgeOperation, EdgeOperationResult};
use checklist_store_core::{Error as StoreError, Lane};
use checklist_store_identity_service::assembly::authorization::grants;
use checklist_store_integrations::{ConnectionRecord, items::lookup_latest_external_items};
use checklist_store_routing::designation;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::IntegrationApiService as Svc;
use crate::auth::{
    credential_identity, parse_client_audience, require_project_rule_changes, worker_action,
};
use crate::commands::edge_validate::{execute_edge, load_usable_connection_credential};
use crate::commands::validate_scope_and_cap;
use crate::error::{ApiRes, bad, bad_edge_reply};
use crate::{queries::parse_args, queries_scopes::scope_identity};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkPreviewArgs {
    project_id: String,
    connection_id: String,
    external_scope: String,
    #[serde(default)]
    filters: LinkFilterConfig,
    #[serde(default = "def_cap")]
    per_run_cap: i32,
}
const fn def_cap() -> i32 {
    25
}
pub(crate) async fn integration_link_preview(svc: &Svc, access: &str, args: &Value) -> ApiRes {
    let i: LinkPreviewArgs = parse_args(args)?;
    if !identifier_valid(&i.project_id) {
        return Err(bad("project_id", "invalid"));
    }
    validate_scope_and_cap(&i.connection_id, &i.external_scope, i.per_run_cap)?;
    authorize_preview(svc, access, &i.project_id).await?;
    let (conn, cred) = load_usable_connection_credential(svc, &i.connection_id).await?;
    let sid = i.external_scope.trim().to_owned();
    let scope = ExternalScope {
        canonical_id: sid.clone(),
        display_name: sid.clone(),
        visibility: ExternalVisibility::Unknown,
        host: conn.host.clone(),
        metadata: BTreeMap::new(),
    };
    let op = EdgeOperation::ListChangedItems {
        scope,
        cursor: LinkCursorState::default(),
        filters: i.filters,
        limit: 100,
    };
    let EdgeOperationResult::ListChangedItems(page) =
        execute_edge(svc, &conn.provider_id, Some(sid.clone()), cred, op).await?
    else {
        return Err(bad_edge_reply());
    };
    let (matching, imported) = count_items(svc, &conn, &sid, &page.items).await?;
    Ok(json!({
        "matching_count": matching, "is_lower_bound": page.has_more,
        "already_imported": imported, "per_run_cap": i.per_run_cap,
    }))
}
async fn authorize_preview(svc: &Svc, access: &str, pid: &str) -> ApiRes<()> {
    let aud = parse_client_audience(access)?;
    let (mut tx, s) = svc.identity.scoped_snapshot(access, aud).await?;
    let cred = credential_identity(&s);
    let bypass = if aud == A::Owner {
        grants(&mut tx, &cred, Some(pid), None).await?;
        true
    } else {
        let act = worker_action("integration_link_preview", Permission::Read);
        grants(&mut tx, &cred, Some(pid), Some(act)).await?;
        designation::current_read(&mut tx, s.issuer_id(), s.generation(), None)
            .await?
            .is_some()
    };
    let _ = require_project_rule_changes(&mut tx, pid, bypass).await?;
    tx.commit().await.map_err(StoreError::from)?;
    Ok(())
}
async fn count_items(
    svc: &Svc,
    conn: &ConnectionRecord,
    sid: &str,
    items: &[ExternalItemSummary],
) -> ApiRes<(u64, u64)> {
    let open_ids: Vec<String> = items
        .iter()
        .filter(|i| i.normalized_state == NormalizedExternalState::Open)
        .map(|i| i.external_id.clone())
        .collect();
    if open_ids.is_empty() {
        return Ok((0, 0));
    }
    let (mut tx, _) = svc.store.primary().begin(Lane::Read).await?;
    let (host, _) = scope_identity(&mut tx, conn, sid).await?;
    let scope = sid.to_ascii_lowercase();
    let existing =
        lookup_latest_external_items(&mut tx, &conn.provider_id, &host, &scope, &open_ids).await?;
    tx.commit().await.map_err(StoreError::from)?;
    let imported = open_ids
        .iter()
        .filter(|id| existing.contains_key(*id))
        .count() as u64;
    Ok((open_ids.len() as u64, imported))
}
