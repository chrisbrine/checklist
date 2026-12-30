use crate::activity_cursor::{
    ActivityAnchor, ActivityEventRow, ActivitySlice, ActivitySliceRequest,
};
use checklist_store_core::Error;
use sqlx::PgConnection;

const MIN_BATCH: i64 = 64;
const MAX_BATCH: i64 = 500;

#[derive(sqlx::FromRow)]
struct RawEventRow {
    id: String,
    project_id: String,
    created_at: String,
    cursor_at: String,
    seq: i64,
    visibility: String,
    task_id: Option<String>,
    browser_visible: bool,
    kind: String,
    reason: Option<String>,
}

#[derive(sqlx::FromRow)]
struct MonthWindow {
    start_at: String,
    end_at: String,
    contains_after: bool,
    strictly_older: bool,
}

/// Compact digest of trashed/purged tickets in `projects` used to invalidate
/// Activity cursors when trash/restore changes event membership or ticket links.
pub async fn activity_visibility_basis(
    db: &mut PgConnection,
    projects: &[String],
) -> Result<String, Error> {
    let basis: String = sqlx::query_scalar(
        "SELECT COALESCE(
             encode(
                 checklist.owner_inbox_digest(
                     convert_to(
                         project_id || ':' || id || ':' || trashed::text || ':' || purged::text,
                         'UTF8'
                     ) ORDER BY project_id COLLATE \"C\", id COLLATE \"C\"
                 ),
                 'hex'
             ),
             'clean'
         )
         FROM checklist.tickets
         WHERE project_id = ANY($1::text[]) AND (trashed OR purged)",
    )
    .bind(projects)
    .fetch_one(db)
    .await?;
    Ok(basis)
}

/// Walk `checklist.events` monthly partitions newest-first using keyset pagination over
/// `(occurred_at, seq)`, stopping as soon as `limit + 1` matching rows are collected.
pub async fn read_activity_slice(
    db: &mut PgConnection,
    req: &ActivitySliceRequest<'_>,
) -> Result<ActivitySlice, Error> {
    if req.projects.is_empty() || req.head <= req.floor {
        return Ok(ActivitySlice {
            rows: Vec::new(),
            total: 0,
        });
    }
    let windows = list_month_windows(db, req.floor, req.head, req.after).await?;
    let collected = collect_window_rows(db, req, &windows).await?;
    let total = resolve_activity_total(db, req, &windows, collected.len()).await?;
    Ok(ActivitySlice {
        rows: collected,
        total,
    })
}

async fn collect_window_rows(
    db: &mut PgConnection,
    req: &ActivitySliceRequest<'_>,
    windows: &[MonthWindow],
) -> Result<Vec<ActivityEventRow>, Error> {
    let target = req.limit + 1;
    let needle = req.text.to_lowercase();
    let mut collected = Vec::with_capacity(target);
    for win in windows {
        if req.after.is_some() && !win.contains_after {
            continue;
        }
        walk_month_window(db, req, win, &needle, &mut collected).await?;
        if collected.len() >= target {
            break;
        }
    }
    Ok(collected)
}

async fn resolve_activity_total(
    db: &mut PgConnection,
    req: &ActivitySliceRequest<'_>,
    windows: &[MonthWindow],
    collected_len: usize,
) -> Result<i64, Error> {
    if let Some(total) = req.frozen_total {
        return Ok(total);
    }
    if collected_len <= req.limit {
        return Ok(collected_len as i64);
    }
    count_all_windows(db, req, windows).await
}

async fn list_month_windows(
    db: &mut PgConnection,
    floor: i64,
    head: i64,
    after: Option<&ActivityAnchor>,
) -> Result<Vec<MonthWindow>, Error> {
    let after_at = after.map(|a| a.occurred_at.as_str());
    Ok(sqlx::query_as(
        "SELECT win.month_start::text AS start_at,
                ((win.month_start AT TIME ZONE 'UTC' + interval '1 month') AT TIME ZONE 'UTC')::text AS end_at,
                ($3::timestamptz IS NULL OR win.month_start <= $3::timestamptz) AS contains_after,
                ($3::timestamptz IS NOT NULL
                 AND ((win.month_start AT TIME ZONE 'UTC' + interval '1 month') AT TIME ZONE 'UTC') <= $3::timestamptz) AS strictly_older
         FROM (
             SELECT make_timestamptz(
                        split_part(c.relname, '_', 2)::int,
                        split_part(c.relname, '_', 3)::int,
                        1, 0, 0, 0, 'UTC'
                    ) AS month_start
             FROM pg_inherits i
             JOIN pg_class c ON c.oid = i.inhrelid
             WHERE i.inhparent = 'checklist.events'::regclass
               AND c.relkind = 'r'
               AND c.relname ~ '^events_[0-9]{4}_[0-9]{2}$'
             UNION
             SELECT date_trunc('month', d.occurred_at, 'UTC')
             FROM checklist.events_default d
             WHERE d.seq > $1 AND d.seq <= $2
         ) win
         ORDER BY win.month_start DESC",
    )
    .bind(floor)
    .bind(head)
    .bind(after_at)
    .fetch_all(db)
    .await?)
}

async fn walk_month_window(
    db: &mut PgConnection,
    req: &ActivitySliceRequest<'_>,
    win: &MonthWindow,
    needle: &str,
    out: &mut Vec<ActivityEventRow>,
) -> Result<(), Error> {
    let target = req.limit + 1;
    let mut cursor = if win.strictly_older {
        None
    } else {
        req.after.cloned()
    };
    loop {
        let need = target.saturating_sub(out.len());
        if need == 0 {
            return Ok(());
        }
        let batch_limit = ((need as i64) * 4).clamp(MIN_BATCH, MAX_BATCH);
        let batch = fetch_batch(db, req.projects, win, batch_limit, cursor.as_ref()).await?;
        let raw_len = batch.len() as i64;
        let next_anchor = batch.last().map(|r| ActivityAnchor {
            occurred_at: r.cursor_at.clone(),
            seq: r.seq,
        });
        append_matching(batch, req, needle, target, out);
        if out.len() >= target || raw_len < batch_limit {
            return Ok(());
        }
        cursor = next_anchor;
    }
}

async fn fetch_batch(
    db: &mut PgConnection,
    projects: &[String],
    win: &MonthWindow,
    batch_limit: i64,
    after: Option<&ActivityAnchor>,
) -> Result<Vec<RawEventRow>, Error> {
    let base = include_str!("activity.sql");
    match after {
        None => {
            let sql = base.replace("/*AFTER*/", "");
            Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(projects)
                .bind(&win.start_at)
                .bind(&win.end_at)
                .bind(batch_limit)
                .fetch_all(db)
                .await?)
        }
        Some(anchor) => {
            let sql = base.replace(
                "/*AFTER*/",
                "AND (ev.occurred_at, ev.seq) < ($5::timestamptz, $6::bigint)",
            );
            Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(projects)
                .bind(&win.start_at)
                .bind(&win.end_at)
                .bind(batch_limit)
                .bind(&anchor.occurred_at)
                .bind(anchor.seq)
                .fetch_all(db)
                .await?)
        }
    }
}

fn append_matching(
    batch: Vec<RawEventRow>,
    req: &ActivitySliceRequest<'_>,
    needle: &str,
    target: usize,
    out: &mut Vec<ActivityEventRow>,
) {
    for row in batch {
        if out.len() >= target {
            break;
        }
        if row.seq <= req.floor || row.seq > req.head {
            continue;
        }
        let visible = req.owner
            || (matches!(row.visibility.as_str(), "project" | "owner") && row.browser_visible);
        if !visible || !matches_text(&row.kind, row.reason.as_deref(), needle) {
            continue;
        }
        out.push(ActivityEventRow {
            id: row.id,
            project_id: row.project_id,
            created_at: row.created_at,
            cursor_at: row.cursor_at,
            seq: row.seq,
            task_id: row.task_id,
            kind: row.kind,
            reason: row.reason,
        });
    }
}

fn matches_text(kind: &str, reason: Option<&str>, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let kind_lower = kind.to_lowercase();
    if kind_lower.contains(needle) || kind_lower.replace('_', " ").contains(needle) {
        return true;
    }
    reason.is_some_and(|r| r.to_lowercase().contains(needle))
}

async fn count_all_windows(
    db: &mut PgConnection,
    req: &ActivitySliceRequest<'_>,
    windows: &[MonthWindow],
) -> Result<i64, Error> {
    let mut total = 0_i64;
    for win in windows {
        let count: i64 = if req.owner && req.text.is_empty() {
            sqlx::query_scalar(include_str!("activity_count_owner.sql"))
                .bind(req.projects)
                .bind(req.floor)
                .bind(req.head)
                .bind(&win.start_at)
                .bind(&win.end_at)
                .fetch_one(&mut *db)
                .await?
        } else {
            sqlx::query_scalar(include_str!("activity_count_filtered.sql"))
                .bind(req.projects)
                .bind(req.floor)
                .bind(req.head)
                .bind(&win.start_at)
                .bind(&win.end_at)
                .bind(req.text)
                .bind(req.owner)
                .fetch_one(&mut *db)
                .await?
        };
        total += count;
    }
    Ok(total)
}
