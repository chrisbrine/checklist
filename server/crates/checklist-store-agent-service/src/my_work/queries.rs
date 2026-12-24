//! Indexed read-only queries for `my_work` (CL-643, CL-649, CL-721).

use super::cursor::{DeliveryWatermark, MyWorkCursor};
use super::delivery::{DeliveryRow, ScannedDeliveries};
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::{PgConnection, query_as, query_scalar as qs};
use std::collections::BTreeMap;

pub(super) const DELIVERY_SCAN_LIMIT: i64 = 200;
const ATTEMPT_LIMIT: i64 = 50;
const TRIAGE_LIMIT: i64 = 50;
const PENDING_WAIT_LIMIT: i64 = 25;

#[derive(Clone, Copy)]
pub(super) struct QueueScope<'a> {
    pub(super) session_id: &'a str,
    pub(super) project_ids: &'a [String],
    pub(super) limit: i64,
}

#[derive(Clone, Debug)]
pub(super) struct ProjectMeta {
    pub(super) id: String,
    pub(super) key_prefix: String,
    pub(super) name: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct PagedValues {
    pub(super) items: Vec<Value>,
    pub(super) has_more: bool,
    pub(super) next_offset: i64,
}

impl PagedValues {
    pub(super) fn from_values(mut items: Vec<Value>, limit: i64, offset: i64) -> Self {
        let has_more = items.len() as i64 > limit;
        items.truncate(limit as usize);
        let next_offset = offset + items.len() as i64;
        Self {
            items,
            has_more,
            next_offset,
        }
    }
}

type ScalarQ<'a> = sqlx::query::QueryScalar<'a, sqlx::Postgres, Value, sqlx::postgres::PgArguments>;

async fn run_scoped(
    db: &mut PgConnection,
    s: QueueScope<'_>,
    off: i64,
    q: ScalarQ<'_>,
) -> Result<PagedValues, ReadError> {
    if s.project_ids.is_empty() {
        return Ok(PagedValues::default());
    }
    let items = q
        .bind(s.project_ids)
        .bind(s.session_id)
        .bind(s.limit + 1)
        .bind(off)
        .fetch_all(db)
        .await?;
    Ok(PagedValues::from_values(items, s.limit, off))
}

pub(super) async fn load_projects(
    db: &mut PgConnection,
    pids: &[String],
) -> Result<BTreeMap<String, ProjectMeta>, ReadError> {
    if pids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<(String, String, String, i64)> = query_as(include_str!("sql/projects.sql"))
        .bind(pids)
        .fetch_all(db)
        .await?;
    let mk = |(id, key_prefix, name, _): (String, String, String, i64)| {
        (
            id.clone(),
            ProjectMeta {
                id,
                key_prefix,
                name,
            },
        )
    };
    Ok(rows.into_iter().map(mk).collect())
}

pub(super) async fn load_active_attempts(
    db: &mut PgConnection,
    sid: &str,
    generation: i64,
    pids: &[String],
    off: i64,
) -> Result<(PagedValues, PagedValues), ReadError> {
    if pids.is_empty() {
        return Ok((PagedValues::default(), PagedValues::default()));
    }
    let mut rows: Vec<(bool, Value)> = query_as(include_str!("sql/active_attempts.sql"))
        .bind(sid)
        .bind(pids)
        .bind(off)
        .bind(ATTEMPT_LIMIT + 1)
        .bind(generation)
        .fetch_all(db)
        .await?;
    let has_more = rows.len() as i64 > ATTEMPT_LIMIT;
    rows.truncate(ATTEMPT_LIMIT as usize);
    let next_offset = off + rows.len() as i64;
    let (revs, impls): (Vec<_>, Vec<_>) = rows.into_iter().partition(|(r, _)| *r);
    let pv = |v: Vec<(bool, Value)>| PagedValues {
        items: v.into_iter().map(|(_, x)| x).collect(),
        has_more,
        next_offset,
    };
    Ok((pv(impls), pv(revs)))
}

pub(super) async fn load_orchestrated_triages(
    db: &mut PgConnection,
    sid: &str,
    generation: i64,
    pids: &[String],
    off: i64,
) -> Result<PagedValues, ReadError> {
    if pids.is_empty() {
        return Ok(PagedValues::default());
    }
    let items: Vec<Value> = qs(include_str!("sql/orchestrated_triages.sql"))
        .bind(pids)
        .bind(sid)
        .bind(off)
        .bind(TRIAGE_LIMIT + 1)
        .bind(generation)
        .fetch_all(db)
        .await?;
    Ok(PagedValues::from_values(items, TRIAGE_LIMIT, off))
}

pub(super) async fn load_queue_sections(
    db: &mut PgConnection,
    s: QueueScope<'_>,
    cur: &MyWorkCursor,
    inc_sugg: bool,
    out: &mut BTreeMap<&'static str, PagedValues>,
) -> Result<(), ReadError> {
    let o = |k| cur.section_offset(k);
    let q = qs(include_str!("sql/answered_requests.sql"));
    out.insert(
        "answered_requests",
        run_scoped(db, s, o("answered_requests"), q).await?,
    );
    let q = qs(include_str!("sql/blocked_coworkers.sql"));
    out.insert(
        "blocked_coworkers",
        run_scoped(db, s, o("blocked_coworkers"), q).await?,
    );
    let q = qs(include_str!("sql/returned_reviews.sql"));
    out.insert(
        "returned_reviews",
        run_scoped(db, s, o("returned_reviews"), q).await?,
    );
    let q = qs(include_str!("sql/planned_assignments.sql"));
    out.insert(
        "planned_assignments",
        run_scoped(db, s, o("planned_assignments"), q).await?,
    );
    let q = qs(include_str!("sql/eligible_reviews.sql"));
    out.insert(
        "eligible_reviews",
        run_scoped(db, s, o("eligible_reviews"), q).await?,
    );
    let q = qs(include_str!("sql/eligible_suggestions.sql"));
    let sug = if inc_sugg {
        run_scoped(db, s, cur.suggestions_offset(), q).await?
    } else {
        PagedValues::default()
    };
    out.insert("eligible_suggestions", sug);
    Ok(())
}

pub(super) async fn load_waits(
    db: &mut PgConnection,
    sid: &str,
    pids: &[String],
    (claims, outgoing): (&[Value], &[Value]),
    off: i64,
) -> Result<PagedValues, ReadError> {
    let mut waits = Vec::new();
    if off == 0 {
        push_claim_waits(&mut waits, claims);
        push_coordination_waits(&mut waits, outgoing);
    }
    let s = QueueScope {
        session_id: sid,
        project_ids: pids,
        limit: PENDING_WAIT_LIMIT,
    };
    let mut paged = run_scoped(db, s, off, qs(include_str!("sql/pending_waits.sql"))).await?;
    waits.append(&mut paged.items);
    paged.items = waits;
    Ok(paged)
}

fn push_claim_waits(waits: &mut Vec<Value>, claims: &[Value]) {
    for c in claims {
        let Some(res) = c["waiting_for_resource"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        waits.push(json!({
            "kind": "resource_wait", "project_id": c["project_id"], "task_id": c["task_id"],
            "key": c["key"], "title": c["title"], "label": res, "responsible_role": "implementer",
            "reason": format!("Active claim is waiting on resource: {res}"),
            "next_action": {"tool": "work_checkpoint", "kind": "command", "arguments": {"project_id": c["project_id"], "attempt_id": c["attempt_id"]}}
        }));
    }
}

fn push_coordination_waits(waits: &mut Vec<Value>, outgoing: &[Value]) {
    for cw in outgoing {
        waits.push(json!({
            "kind": "coordination_wait", "wait_id": cw["id"], "project_id": cw["project_id"],
            "task_id": cw["waiter"]["task_id"], "key": cw["waiter"]["key"], "title": cw["waiter"]["title"],
            "target": cw["target"], "release_event": cw["release_event"], "release_condition_met": cw["release_condition_met"],
            "responsible_role": cw["responsible_party"]["role"].as_str().unwrap_or("coordinator"),
            "responsible_party": cw["responsible_party"], "reason": cw["reason"],
            "next_action": {"tool": "work_wait_list", "kind": "read", "arguments": {"project_id": cw["project_id"]}}
        }));
    }
}

pub(super) async fn load_deliveries_scan(
    db: &mut PgConnection,
    sid: &str,
    generation: i64,
    pids: &[String],
    state: &str,
    before: Option<&DeliveryWatermark>,
) -> Result<ScannedDeliveries, ReadError> {
    if pids.is_empty() {
        return Ok(ScannedDeliveries::default());
    }
    let ts = before.map(DeliveryWatermark::timestamp).transpose()?;
    let (id, pid) = (
        before.map(|w| w.id.as_str()),
        before.map(|w| w.project_id.as_str()),
    );
    let mut rows: Vec<DeliveryRow> = query_as(include_str!("sql/deliveries_scan.sql"))
        .bind(sid)
        .bind(generation)
        .bind(pids)
        .bind(state)
        .bind(ts)
        .bind(id)
        .bind(pid)
        .bind(DELIVERY_SCAN_LIMIT + 1)
        .fetch_all(db)
        .await?;
    let scan_truncated = rows.len() as i64 > DELIVERY_SCAN_LIMIT;
    rows.truncate(DELIVERY_SCAN_LIMIT as usize);
    let scanned_count = rows.len();
    let last_watermark = rows.last().map(DeliveryRow::watermark);
    Ok(ScannedDeliveries {
        rows,
        scanned_count,
        scan_truncated,
        last_watermark,
    })
}

pub(super) async fn load_outstanding_replies(
    db: &mut PgConnection,
    sid: &str,
    pids: &[String],
    limit: i64,
    off: i64,
) -> Result<PagedValues, ReadError> {
    if pids.is_empty() {
        return Ok(PagedValues::default());
    }
    let cap = limit.clamp(1, 50);
    let items: Vec<Value> = qs(include_str!("sql/outstanding_replies.sql"))
        .bind(sid)
        .bind(pids)
        .bind(cap + 1)
        .bind(off)
        .fetch_all(db)
        .await?;
    Ok(PagedValues::from_values(items, cap, off))
}
