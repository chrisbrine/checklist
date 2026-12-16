use checklist_store_core::Error;
use sqlx::PgConnection;
use std::collections::BTreeMap;

/// Return `[min(occurred_at), max(occurred_at)]` covering `seq IN (after, head]`
/// via `event_ids_seq_key` so callers can prune monthly `events` partitions.
pub async fn event_time_bounds(
    db: &mut PgConnection,
    after: i64,
    head: i64,
) -> Result<Option<(String, String)>, Error> {
    if head <= after {
        return Ok(None);
    }
    if head.saturating_sub(after) > 10_000 {
        return Ok(Some((
            "0001-01-01T00:00:00Z".into(),
            "9999-12-31T23:59:59.999999Z".into(),
        )));
    }
    let (min_at, max_at): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT min(occurred_at)::text, max(occurred_at)::text
         FROM checklist.event_ids WHERE seq > $1 AND seq <= $2",
    )
    .bind(after)
    .bind(head)
    .fetch_one(db)
    .await?;
    Ok(min_at.zip(max_at))
}

/// Decrement retained event counts after deleting events for one project (e.g. Epic deletion),
/// while keeping sequence watermarks monotonic so deleted history never revives stale cursors.
pub async fn decrement_event_counts(
    db: &mut PgConnection,
    project: &str,
    deleted_kinds: &[Option<String>],
) -> Result<(), Error> {
    let total = i64::try_from(deleted_kinds.len()).map_err(|_| Error::InvalidInput)?;
    if total == 0 {
        return Ok(());
    }
    let mut counts: BTreeMap<&str, i64> = BTreeMap::new();
    counts.insert("", total);
    for kind in deleted_kinds.iter().flatten() {
        if !kind.is_empty() {
            *counts.entry(kind.as_str()).or_insert(0) += 1;
        }
    }
    let families: Vec<&str> = counts.keys().copied().collect();
    let deltas: Vec<i64> = counts.values().copied().collect();
    sqlx::query(
        "UPDATE checklist.event_fence_counters c
         SET event_count = GREATEST(c.event_count - d.delta, 0)
         FROM unnest($2::text[], $3::bigint[]) AS d(family, delta)
         WHERE c.project_id = $1 AND c.family = d.family COLLATE \"C\"",
    )
    .bind(project)
    .bind(&families)
    .bind(&deltas)
    .execute(db)
    .await?;
    Ok(())
}

/// Recompute retained `event_count` values after retiring a historical event partition.
/// Caller holds the partition retirement locks; watermarks remain monotonic.
pub async fn recount_event_fences(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query(
        "WITH actual AS (
             SELECT COALESCE(project_id, '') AS project_id, ''::text COLLATE \"C\" AS family,
                    count(*) AS cnt
             FROM checklist.events
             GROUP BY 1
             UNION ALL
             SELECT COALESCE(project_id, ''), entity_kind COLLATE \"C\", count(*)
             FROM checklist.events
             WHERE entity_kind IS NOT NULL AND entity_kind <> ''
             GROUP BY 1, 2
         )
         UPDATE checklist.event_fence_counters c
         SET event_count = COALESCE(a.cnt, 0)
         FROM (SELECT project_id, family FROM checklist.event_fence_counters) target
         LEFT JOIN actual a
           ON a.project_id = target.project_id AND a.family = target.family
         WHERE c.project_id = target.project_id AND c.family = target.family
           AND c.event_count IS DISTINCT FROM COALESCE(a.cnt, 0)",
    )
    .execute(db)
    .await?;
    Ok(())
}
