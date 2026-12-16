use super::{Change, PAGE_ROWS};
use checklist_store_core::Error;
use sqlx::PgConnection;

pub(super) async fn read_event_page(
    db: &mut PgConnection,
    after: i64,
    head: i64,
    project: Option<&str>,
) -> Result<Vec<Change>, Error> {
    if head <= after {
        return Ok(Vec::new());
    }
    if let Some(project) = project {
        let Some((min_at, max_at)) =
            checklist_store_events::event_time_bounds(db, after, head).await?
        else {
            return Ok(Vec::new());
        };
        return Ok(sqlx::query_as(
            "SELECT seq, id::text AS event_id, project_id::text AS project_id,
                    entity_id::text AS entity_id, kind, entity_kind,
                    entity_revision::bigint AS entity_revision, visibility,
                    visibility_key::text AS visibility_key, occurred_at
             FROM checklist.events
             WHERE occurred_at >= $4::timestamptz AND occurred_at <= $5::timestamptz
               AND seq > $1 AND seq <= $2 AND project_id = $3
             ORDER BY seq LIMIT $6",
        )
        .bind(after)
        .bind(head)
        .bind(project)
        .bind(min_at)
        .bind(max_at)
        .bind(PAGE_ROWS as i64)
        .fetch_all(db)
        .await?);
    }
    Ok(sqlx::query_as(
        "SELECT e.seq, e.id::text AS event_id, e.project_id::text AS project_id,
                e.entity_id::text AS entity_id, e.kind, e.entity_kind,
                e.entity_revision::bigint AS entity_revision, e.visibility,
                e.visibility_key::text AS visibility_key, e.occurred_at
         FROM checklist.event_ids w
         CROSS JOIN LATERAL (
             SELECT e.seq, e.id, e.project_id, e.entity_id, e.kind, e.entity_kind,
                    e.entity_revision, e.visibility, e.visibility_key, e.occurred_at
             FROM checklist.events e
             WHERE e.occurred_at = w.occurred_at AND e.seq = w.seq
             LIMIT 1
         ) e
         WHERE w.seq > $1 AND w.seq <= $2
         ORDER BY w.seq LIMIT $3",
    )
    .bind(after)
    .bind(head)
    .bind(PAGE_ROWS as i64)
    .fetch_all(db)
    .await?)
}
