use super::{
    Descriptor, MAX_ROW_BYTES, MAX_ROWS, MAX_TOTAL_BYTES, Owned, Plan, capture, rule, runnable,
};
use crate::engine::Fault;
use serde_json::json;
use sqlx::PgConnection;

pub(super) async fn records(
    db: &mut PgConnection,
    project: &str,
    round: &str,
    selected: Option<&[&str]>,
) -> Result<Vec<Owned>, Fault> {
    let rows = sqlx::query_as::<_, Owned>(
        "WITH owned_items AS MATERIALIZED (
            SELECT id FROM checklist.media_records
            WHERE project_id=$1 AND round_id=$2 AND family='media_item'
         )
         SELECT r.id::text,r.family,sha256(convert_to(jsonb_build_array(CASE WHEN r.family='media_round' THEN to_jsonb(r)-'state' ELSE to_jsonb(r) END,p.sha256,
                    (SELECT sha256(string_agg(sha256(part.data),''::bytea ORDER BY part.ordinal))
                     FROM checklist.payload_parts part WHERE part.payload_id=p.id))::text,'UTF8')) AS witness,
                octet_length(r.details::text)::bigint+COALESCE(p.bytes,0) AS bytes,r.payload_id
         FROM checklist.media_records r LEFT JOIN checklist.payloads p ON p.id=r.payload_id
         CROSS JOIN LATERAL (
             SELECT CASE WHEN $4::text[] IS NULL AND r.family='media_review_context'
                    AND r.round_id IS NULL AND r.details->>'kind'='instruction'
                 THEN COALESCE(checklist.retention_receipt_payload(r.payload_id),r.details::jsonb)->'item_ids'
                 END AS scoped_items
         ) scope
         WHERE r.project_id=$1 AND r.state IS DISTINCT FROM 'tombstone'
           AND (($4::text[] IS NOT NULL AND r.id=ANY($4) AND (r.id<>$2 OR r.state='deleting'))
             OR ($4::text[] IS NULL AND ((r.id=$2 AND r.family='media_round')
             OR (r.round_id=$2 AND r.family<>'media_round') OR r.item_id IN (SELECT id FROM owned_items)
             OR (r.family='media_review_context' AND r.details->>'kind'='instruction'
                 AND r.round_id IS NULL AND jsonb_typeof(scope.scoped_items)='array'
                 AND jsonb_array_length(scope.scoped_items)>0
                 AND NOT EXISTS (SELECT FROM jsonb_array_elements_text(scope.scoped_items) item(id)
                    WHERE item.id NOT IN (SELECT id FROM owned_items))))))
         ORDER BY (r.id=$2),r.id LIMIT $3",
    ).bind(project).bind(round).bind(MAX_ROWS + 1).bind(selected).fetch_all(db).await?;
    if rows.len() as i64 > MAX_ROWS
        || rows.iter().any(|row| row.bytes > MAX_ROW_BYTES)
        || rows.iter().map(|row| row.bytes).sum::<i64>() > MAX_TOTAL_BYTES
    {
        return Err(rule("CLEANUP_INVENTORY_LIMIT"));
    }
    Ok(rows)
}

#[derive(Default)]
pub(super) struct ReferenceScope<'a> {
    targets: Vec<&'a str>,
    pub(super) media: Vec<&'a str>,
    attachments: Vec<&'a str>,
    holds: Vec<&'a str>,
}

impl<'a> ReferenceScope<'a> {
    pub(super) fn new(media: Vec<&'a str>, inventory: &'a capture::Inventory) -> Self {
        let attachments: Vec<_> = inventory
            .attachments
            .iter()
            .filter(|row| !row.borrowed)
            .map(|row| row.id.as_str())
            .collect();
        Self {
            targets: media.iter().copied().chain(inventory.ids()).collect(),
            media,
            attachments,
            holds: inventory.hold_ids(),
        }
    }
}

pub(super) async fn references(
    db: &mut PgConnection,
    project: &str,
    round: &str,
    selection: &ReferenceScope<'_>,
    subset: Option<&[&str]>,
    job: Option<&str>,
) -> Result<(), Fault> {
    let successor: Option<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.media_records WHERE project_id=$1 AND family='media_round'
         AND state IS DISTINCT FROM 'tombstone'
         AND COALESCE(checklist.retention_receipt_payload(payload_id),details::jsonb)->>'predecessor_round_id'=$2
         ORDER BY id LIMIT 1",
    ).bind(project).bind(round).fetch_optional(&mut *db).await?;
    if let Some(id) = successor {
        return Err(referenced("media_round", &id));
    }
    let blocked: Option<(String, String)> = sqlx::query_as(include_str!("../deletion_edges.sql"))
        .bind(project)
        .bind(&selection.targets)
        .bind(&selection.attachments)
        .bind(&selection.holds)
        .bind(&selection.media)
        .bind(subset)
        .bind(job)
        .fetch_optional(&mut *db)
        .await?;
    if let Some((family, id)) = blocked {
        if family == "owner_request" {
            return Err(rule("MEDIA_OWNER_REQUEST_PENDING"));
        }
        let (family, id) = record_behind(db, project, (family, id)).await?;
        return Err(referenced(&family, &id));
    }
    Ok(())
}

/// The reference index knows a record only by a hashed source. Give its type and ID instead.
async fn record_behind(
    db: &mut PgConnection,
    project: &str,
    blocked: (String, String),
) -> Result<(String, String), Fault> {
    let named = sqlx::query_as(include_str!("../deletion_source.sql"))
        .bind(project)
        .bind(&blocked.1)
        .fetch_optional(db)
        .await?;
    Ok(named.unwrap_or(blocked))
}

pub(super) fn referenced(family: &str, id: &str) -> Fault {
    Fault::Rule(
        "MEDIA_ROUND_REFERENCED",
        json!({"record_type":family,"record_id":id}),
    )
}

pub(super) async fn files(
    db: &mut PgConnection,
    project: &str,
    ids: &[&str],
    capture: &capture::Inventory,
) -> Result<Vec<Descriptor>, Fault> {
    let rows = sqlx::query_as::<_, Descriptor>(include_str!("../deletion_files.sql"))
        .bind(project)
        .bind(ids)
        .bind(MAX_ROWS + 1)
        .bind(capture.removed_attachment_ids())
        .bind(capture.import_ids())
        .bind(capture.kept_attachment_ids())
        .fetch_all(db)
        .await?;
    if rows.len() as i64 > MAX_ROWS {
        return Err(rule("CLEANUP_INVENTORY_LIMIT"));
    }
    Ok(rows)
}

/// Whether a file of the plan is not the same any more. A lease that opens or ends meanwhile
/// changes only the reason why the cleanup of its file waits.
pub(super) async fn files_changed(
    db: &mut PgConnection,
    project: &str,
    media: &[&str],
    plan: &Plan,
) -> Result<bool, Fault> {
    let now = files(db, project, media, &plan.capture).await?;
    let basis = |file: &Descriptor| {
        let mut basis = json!(file);
        basis["reason"] = json!(file.reason.as_deref().filter(|why| !runnable(Some(why))));
        basis
    };
    Ok(!now.iter().map(basis).eq(plan.files.iter().map(basis)))
}
