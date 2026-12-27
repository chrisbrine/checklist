//! Database item lookup and ticket attachment queries for `external_item_get` (`CL-755`).

use checklist_integration_core::ExternalItemRelation;
use checklist_store_core::Lane;
use checklist_store_integrations::{
    ExternalItemDisposition, ExternalItemIdentity, ExternalItemRecord, IntegrationStoreError,
    list_ticket_external_items, lookup_external_item, lookup_latest_external_item,
};
use sqlx::{FromRow, PgConnection};

use crate::error::IntakeError;
use crate::external_items::types::{ExternalItemAttachmentRefView, ExternalItemGetRequest};
use crate::external_items::unlink::resolve_task_id;
use crate::service::IntegrationIntakeService;

const MAX_ATTACHMENTS: i64 = 50;

#[derive(FromRow)]
struct AttachmentRow {
    id: String,
    name: String,
    media_type: String,
    size: i64,
    sha256_hex: String,
    availability: String,
    is_snapshot: bool,
}

pub(super) async fn load_record_and_attachments(
    svc: &IntegrationIntakeService,
    req: &ExternalItemGetRequest,
) -> Result<(ExternalItemRecord, Vec<ExternalItemAttachmentRefView>), IntakeError> {
    let (mut tx, _) = svc.primary.begin(Lane::Read).await?;
    let record = resolve_item(&mut tx, req).await?;
    let attachments = match record.task_id.as_deref() {
        Some(task_id) => load_ticket_attachments(&mut tx, &req.project_id, task_id).await?,
        None => Vec::new(),
    };
    tx.commit().await?;
    Ok((record, attachments))
}

async fn resolve_item(
    db: &mut PgConnection,
    req: &ExternalItemGetRequest,
) -> Result<ExternalItemRecord, IntakeError> {
    if let Some(id) = non_empty(req.external_item_id.as_deref()) {
        return load_item_by_id(db, &req.project_id, id).await;
    }
    if let Some(raw_task) = non_empty(req.task_id.as_deref()) {
        let task_id = resolve_task_id(db, &req.project_id, raw_task).await?;
        let items = list_ticket_external_items(db, &req.project_id, &task_id).await?;
        return select_ticket_item(items, req);
    }
    if let (Some(provider), Some(host), Some(scope), Some(ext_id)) = (
        non_empty(req.provider_id.as_deref()),
        non_empty(req.host.as_deref()),
        non_empty(req.external_scope.as_deref()),
        non_empty(req.external_id.as_deref()),
    ) {
        return lookup_latest_external_item(db, provider, host, scope, ext_id)
            .await?
            .filter(|rec| rec.project_id == req.project_id)
            .ok_or_else(|| IntegrationStoreError::NotFound.into());
    }
    Err(IntakeError::invalid(
        "external_item_get requires external_item_id, task_id, or full external coordinates",
    ))
}

async fn load_item_by_id(
    db: &mut PgConnection,
    project_id: &str,
    external_item_id: &str,
) -> Result<ExternalItemRecord, IntakeError> {
    let coords: Option<(String, String, String, String, i32)> = sqlx::query_as(
        "SELECT provider_id, host, external_scope, external_id, regression_generation
         FROM checklist.external_items
         WHERE id = $1 AND project_id = $2",
    )
    .bind(external_item_id)
    .bind(project_id)
    .fetch_optional(&mut *db)
    .await?;
    let (provider_id, host, external_scope, external_id, regression_generation) =
        coords.ok_or(IntegrationStoreError::NotFound)?;
    let identity = ExternalItemIdentity {
        provider_id,
        host,
        external_scope,
        external_id,
        regression_generation,
    };
    lookup_external_item(db, &identity)
        .await?
        .ok_or_else(|| IntegrationStoreError::NotFound.into())
}

fn select_ticket_item(
    items: Vec<ExternalItemRecord>,
    req: &ExternalItemGetRequest,
) -> Result<ExternalItemRecord, IntakeError> {
    let mut matching: Vec<ExternalItemRecord> = items
        .into_iter()
        .filter(|item| {
            matches!(
                item.disposition,
                ExternalItemDisposition::Imported | ExternalItemDisposition::Linked
            ) && req
                .provider_id
                .as_deref()
                .is_none_or(|p| item.identity.provider_id == p)
                && req
                    .external_key
                    .as_deref()
                    .is_none_or(|k| item.external_key.eq_ignore_ascii_case(k))
                && req
                    .external_id
                    .as_deref()
                    .is_none_or(|id| item.identity.external_id == id)
        })
        .collect();
    matching.sort_by(|a, b| {
        let rank =
            |r: &ExternalItemRecord| usize::from(r.relation_kind != ExternalItemRelation::Imported);
        rank(a).cmp(&rank(b)).then_with(|| a.id.cmp(&b.id))
    });
    matching
        .into_iter()
        .next()
        .ok_or_else(|| IntegrationStoreError::NotFound.into())
}

async fn load_ticket_attachments(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
) -> Result<Vec<ExternalItemAttachmentRefView>, IntakeError> {
    let rows: Vec<AttachmentRow> = sqlx::query_as(
        "SELECT id::text AS id, name,
                COALESCE(details->>'content_type', 'application/octet-stream') AS media_type,
                COALESCE(size, 0)::bigint AS size,
                COALESCE(encode(sha256, 'hex'), '') AS sha256_hex,
                availability,
                COALESCE((details->>'is_external_snapshot')::boolean, false) AS is_snapshot
         FROM checklist.attachments
         WHERE project_id = $1 AND task_id = $2 AND unlinked = false
         ORDER BY created_at, id
         LIMIT $3",
    )
    .bind(project_id)
    .bind(task_id)
    .bind(MAX_ATTACHMENTS)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| ExternalItemAttachmentRefView {
            attachment_id: row.id,
            filename: row.name,
            media_type: row.media_type,
            size_bytes: row.size,
            sha256_hex: row.sha256_hex,
            availability: row.availability,
            is_snapshot: row.is_snapshot,
        })
        .collect())
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}
