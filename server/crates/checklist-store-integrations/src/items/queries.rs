//! Lookup queries and shared insert builder for `checklist.external_items`.
use std::collections::BTreeMap;

use checklist_integration_core::{ExternalItemCounts, ExternalVisibility, NormalizedExternalState};
use checklist_store_projects::new_id;
use sqlx::PgConnection;
use time::OffsetDateTime;

use crate::codec::{enum_to_wire, normalize_host};
use crate::error::IntegrationStoreError;
use crate::items::LinkExistingTicketInput;
use crate::items::row::{
    bind_observation_fields, encode_observation, encode_optional_counts, item_columns,
};
use crate::types::{ExternalItemDisposition, ExternalItemIdentity, ExternalItemRecord};
type StoreRes<T> = Result<T, IntegrationStoreError>;
pub async fn lookup_external_item(
    db: &mut PgConnection,
    id: &ExternalItemIdentity,
) -> StoreRes<Option<ExternalItemRecord>> {
    let key = (
        id.provider_id.as_str(),
        id.host.as_str(),
        id.external_scope.as_str(),
        id.external_id.as_str(),
    );
    fetch_external_item_by_identity(db, key, Some(id.regression_generation)).await
}
pub async fn lookup_latest_external_item(
    db: &mut PgConnection,
    pid: &str,
    host: &str,
    scope: &str,
    eid: &str,
) -> StoreRes<Option<ExternalItemRecord>> {
    fetch_external_item_by_identity(db, (pid, host, scope, eid), None).await
}
pub async fn lookup_latest_external_items(
    db: &mut PgConnection,
    pid: &str,
    host: &str,
    scope: &str,
    eids: &[String],
) -> StoreRes<BTreeMap<String, ExternalItemRecord>> {
    if eids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows = sqlx::query_as::<_, ExternalItemRecord>(concat!(
        "SELECT DISTINCT ON (external_id) ",
        item_columns!(),
        " FROM checklist.external_items WHERE provider_id = $1 AND host = $2 AND external_scope = $3 AND external_id = ANY($4) ORDER BY external_id, regression_generation DESC"
    ))
    .bind(pid)
    .bind(normalize_host(host))
    .bind(scope)
    .bind(eids)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.identity.external_id.clone(), r))
        .collect())
}
async fn fetch_external_item_by_identity(
    db: &mut PgConnection,
    c: (&str, &str, &str, &str),
    generation: Option<i32>,
) -> StoreRes<Option<ExternalItemRecord>> {
    Ok(sqlx::query_as::<_, ExternalItemRecord>(concat!(
        "SELECT ",
        item_columns!(),
        " FROM checklist.external_items WHERE provider_id = $1 AND host = $2 AND external_scope = $3 AND external_id = $4 AND ($5::integer IS NULL OR regression_generation = $5) ORDER BY regression_generation DESC LIMIT 1"
    ))
    .bind(c.0)
    .bind(normalize_host(c.1))
    .bind(c.2)
    .bind(c.3)
    .bind(generation)
    .fetch_optional(db)
    .await?)
}
pub async fn list_ticket_external_items(
    db: &mut PgConnection,
    project_id: &str,
    task_id: &str,
) -> StoreRes<Vec<ExternalItemRecord>> {
    Ok(sqlx::query_as::<_, ExternalItemRecord>(concat!(
        "SELECT ",
        item_columns!(),
        " FROM checklist.external_items WHERE project_id = $1 AND task_id = $2 ORDER BY id"
    ))
    .bind(project_id)
    .bind(task_id)
    .fetch_all(db)
    .await?)
}
pub(crate) struct InsertExternalItem<'a> {
    pub identity: &'a ExternalItemIdentity,
    pub external_key: &'a str,
    pub short_ref: &'a str,
    pub url: &'a str,
    pub project_id: &'a str,
    pub link_id: Option<&'a str>,
    pub task_id: Option<&'a str>,
    pub relation_kind: &'static str,
    pub disposition: ExternalItemDisposition,
    pub normalized_state: NormalizedExternalState,
    pub state_label: &'a str,
    pub visibility: ExternalVisibility,
    pub counts: Option<&'a ExternalItemCounts>,
    pub last_external_updated_at: Option<OffsetDateTime>,
    pub observed_at: OffsetDateTime,
    pub content_sha256: &'a [u8; 32],
    pub snapshot_attachment_id: Option<&'a str>,
}
macro_rules! build_insert_item {
    ($input:expr, $identity:expr, $place:expr) => {{
        let (project_id, link_id, task_id, relation_kind, disposition, snapshot_attachment_id) =
            $place;
        $crate::items::InsertExternalItem {
            identity: $identity,
            external_key: &$input.external_key,
            short_ref: &$input.short_ref,
            url: &$input.url,
            project_id,
            link_id,
            task_id,
            relation_kind,
            disposition,
            normalized_state: $input.normalized_state,
            state_label: &$input.state_label,
            visibility: $input.visibility,
            counts: $input.counts.as_ref(),
            last_external_updated_at: $input.last_external_updated_at,
            observed_at: $input.observed_at,
            content_sha256: &$input.content_sha256,
            snapshot_attachment_id,
        }
    }};
}
pub(crate) use build_insert_item;
pub(crate) async fn insert_external_item(
    db: &mut PgConnection,
    p: &InsertExternalItem<'_>,
) -> StoreRes<Result<ExternalItemRecord, sqlx::Error>> {
    let (id, counts) = (new_id(), encode_optional_counts(p.counts)?);
    let res = sqlx::query_as::<_, ExternalItemRecord>(concat!(
        "INSERT INTO checklist.external_items (
             id, provider_id, host, external_scope, external_id, regression_generation,
             external_key, short_ref, url, project_id, link_id, task_id,
             relation_kind, disposition, normalized_state, state_label, visibility, counts,
             first_retrieved_at, last_external_updated_at, observed_at, content_sha256,
             snapshot_attachment_id, created_at, updated_at
         ) VALUES (
             $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
             $13, $14, $15, $16, $17, $18, $19, $20, $19, $21, $22,
             clock_timestamp(), clock_timestamp()
         ) RETURNING ",
        item_columns!()
    ))
    .bind(&id)
    .bind(&p.identity.provider_id)
    .bind(normalize_host(&p.identity.host))
    .bind(&p.identity.external_scope)
    .bind(&p.identity.external_id)
    .bind(p.identity.regression_generation)
    .bind(p.external_key)
    .bind(p.short_ref)
    .bind(p.url)
    .bind(p.project_id)
    .bind(p.link_id)
    .bind(p.task_id)
    .bind(p.relation_kind)
    .bind(enum_to_wire(&p.disposition)?)
    .bind(enum_to_wire(&p.normalized_state)?)
    .bind(p.state_label)
    .bind(enum_to_wire(&p.visibility)?)
    .bind(counts)
    .bind(p.observed_at)
    .bind(p.last_external_updated_at)
    .bind(p.content_sha256.as_slice())
    .bind(p.snapshot_attachment_id)
    .fetch_one(db)
    .await;
    Ok(res)
}
pub(crate) async fn reattach_external_item(
    db: &mut PgConnection,
    item_id: &str,
    input: &LinkExistingTicketInput,
) -> StoreRes<Result<Option<ExternalItemRecord>, sqlx::Error>> {
    let q = sqlx::query_as::<_, ExternalItemRecord>(concat!(
        "UPDATE checklist.external_items
         SET project_id = $2, link_id = COALESCE($3, link_id), task_id = $4,
             relation_kind = 'linked', disposition = 'linked', external_key = $5,
             short_ref = $6, url = $7, normalized_state = $8, state_label = $9,
             visibility = $10, counts = $11,
             last_external_updated_at = COALESCE($12, last_external_updated_at),
             observed_at = $13, content_sha256 = $14, last_error_code = NULL,
             updated_at = clock_timestamp()
         WHERE id = $1 AND task_id IS NULL
           AND disposition IN ('unlinked', 'skipped_closed', 'skipped_only_new') RETURNING ",
        item_columns!()
    ))
    .bind(item_id)
    .bind(&input.project_id)
    .bind(input.link_id.as_deref())
    .bind(&input.task_id)
    .bind(&input.external_key)
    .bind(&input.short_ref)
    .bind(&input.url);
    Ok(bind_observation_fields(q, encode_observation!(input))
        .fetch_optional(db)
        .await)
}
