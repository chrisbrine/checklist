use crate::activity_cursor::{
    ActivityAnchor, ActivityEventRow, ActivitySlice, ActivitySliceRequest, MonthWindow,
    RawEventRow, matches_text,
};
use checklist_store_core::Error;
use sqlx::PgConnection;

const MIN_BATCH: i64 = 64;
const MAX_BATCH: i64 = 500;
const ACTIVITY_SQL: &str = include_str!("activity.sql");

/// Walk `checklist.events` monthly partitions using bidirectional keyset pagination over
/// `(occurred_at, seq)`: newest-first (`DESC`) for initial/`after` reads, oldest-to-newest
/// (`ASC` via backward index scan) for `before` reads (then reversed back to newest-first).
pub async fn read_activity_slice(
    db: &mut PgConnection,
    req: &ActivitySliceRequest<'_>,
) -> Result<ActivitySlice, Error> {
    if req.after.is_some() && req.before.is_some() {
        return Err(Error::CursorReset);
    }
    if req.projects.is_empty() || req.head <= req.floor {
        return Ok(ActivitySlice {
            rows: Vec::new(),
            total: 0,
            has_more: false,
            has_prev: false,
        });
    }
    let anchor = req.after.or(req.before);
    let windows = list_month_windows(db, req.floor, req.head, anchor).await?;
    let (rows, has_more, has_prev) = collect_page_rows(db, req, &windows).await?;
    let total = resolve_activity_total(db, req, &windows, rows.len(), has_more).await?;
    Ok(ActivitySlice {
        rows,
        total,
        has_more,
        has_prev,
    })
}

async fn collect_page_rows(
    db: &mut PgConnection,
    req: &ActivitySliceRequest<'_>,
    windows: &[MonthWindow],
) -> Result<(Vec<ActivityEventRow>, bool, bool), Error> {
    let backward = req.before.is_some();
    let mut collected = collect_window_rows(db, req, windows, backward).await?;
    let exceeded = collected.len() > req.limit;
    collected.truncate(req.limit);
    if backward {
        collected.reverse();
        let has_more = !collected.is_empty();
        Ok((collected, has_more, exceeded))
    } else {
        Ok((collected, exceeded, req.after.is_some()))
    }
}

async fn collect_window_rows(
    db: &mut PgConnection,
    req: &ActivitySliceRequest<'_>,
    windows: &[MonthWindow],
    backward: bool,
) -> Result<Vec<ActivityEventRow>, Error> {
    let target = req.limit + 1;
    let needle = req.text.to_lowercase();
    let mut collected = Vec::with_capacity(target);
    let ordered: Vec<&MonthWindow> = if backward {
        windows.iter().rev().collect()
    } else {
        windows.iter().collect()
    };
    for win in ordered {
        if !window_in_direction(win, req, backward) {
            continue;
        }
        walk_month_window(db, req, win, backward, &needle, &mut collected).await?;
        if collected.len() >= target {
            break;
        }
    }
    Ok(collected)
}

fn window_in_direction(win: &MonthWindow, req: &ActivitySliceRequest<'_>, backward: bool) -> bool {
    if backward {
        win.contains_before
    } else {
        req.after.is_none() || win.contains_after
    }
}

async fn resolve_activity_total(
    db: &mut PgConnection,
    req: &ActivitySliceRequest<'_>,
    windows: &[MonthWindow],
    rows_len: usize,
    has_more: bool,
) -> Result<i64, Error> {
    if let Some(total) = req.frozen_total {
        return Ok(total);
    }
    if req.after.is_none() && req.before.is_none() && !has_more {
        return Ok(rows_len as i64);
    }
    count_all_windows(db, req, windows).await
}

async fn list_month_windows(
    db: &mut PgConnection,
    floor: i64,
    head: i64,
    anchor: Option<&ActivityAnchor>,
) -> Result<Vec<MonthWindow>, Error> {
    let anchor_at = anchor.map(|a| a.occurred_at.as_str());
    Ok(sqlx::query_as(
        "SELECT win.month_start::text AS start_at,
                ((win.month_start AT TIME ZONE 'UTC' + interval '1 month') AT TIME ZONE 'UTC')::text AS end_at,
                ($3::timestamptz IS NULL OR win.month_start <= $3::timestamptz) AS contains_after,
                ($3::timestamptz IS NOT NULL
                 AND ((win.month_start AT TIME ZONE 'UTC' + interval '1 month') AT TIME ZONE 'UTC') <= $3::timestamptz) AS strictly_older,
                ($3::timestamptz IS NULL
                 OR ((win.month_start AT TIME ZONE 'UTC' + interval '1 month') AT TIME ZONE 'UTC') > $3::timestamptz) AS contains_before,
                ($3::timestamptz IS NOT NULL AND win.month_start > $3::timestamptz) AS strictly_newer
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
    .bind(anchor_at)
    .fetch_all(db)
    .await?)
}

async fn walk_month_window(
    db: &mut PgConnection,
    req: &ActivitySliceRequest<'_>,
    win: &MonthWindow,
    backward: bool,
    needle: &str,
    out: &mut Vec<ActivityEventRow>,
) -> Result<(), Error> {
    let target = req.limit + 1;
    let mut cursor = initial_window_cursor(req, win, backward);
    loop {
        let need = target.saturating_sub(out.len());
        if need == 0 {
            return Ok(());
        }
        let batch_limit = ((need as i64) * 4).clamp(MIN_BATCH, MAX_BATCH);
        let batch = fetch_batch(db, req.projects, win, batch_limit, backward, cursor.as_ref()).await?;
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

fn initial_window_cursor(
    req: &ActivitySliceRequest<'_>,
    win: &MonthWindow,
    backward: bool,
) -> Option<ActivityAnchor> {
    if backward {
        if win.strictly_newer { None } else { req.before.cloned() }
    } else if win.strictly_older {
        None
    } else {
        req.after.cloned()
    }
}

async fn fetch_batch(
    db: &mut PgConnection,
    projects: &[String],
    win: &MonthWindow,
    batch_limit: i64,
    backward: bool,
    anchor: Option<&ActivityAnchor>,
) -> Result<Vec<RawEventRow>, Error> {
    let dir = if backward { "ASC" } else { "DESC" };
    let bound = match (anchor.is_some(), backward) {
        (false, _) => "",
        (true, true) => "AND (ev.occurred_at, ev.seq) > ($5::timestamptz, $6::bigint)",
        (true, false) => "AND (ev.occurred_at, ev.seq) < ($5::timestamptz, $6::bigint)",
    };
    let sql = ACTIVITY_SQL.replace("/*BOUND*/", bound).replace("/*DIR*/", dir);
    let mut query = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(projects)
        .bind(&win.start_at)
        .bind(&win.end_at)
        .bind(batch_limit);
    if let Some(pos) = anchor {
        query = query.bind(&pos.occurred_at).bind(pos.seq);
    }
    Ok(query.fetch_all(db).await?)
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
