//! Indexed read-only queries for `my_work` (CL-643, CL-649, CL-721).

use super::cursor::{DeliveryWatermark, MyWorkCursor};
use super::delivery::{DeliveryRow, ScannedDeliveries};
use checklist_store_core::next_actions::{
    CallerCapabilities, claim_wait_rows, coordination_wait_rows,
};
use checklist_store_projects::ReadError;
use serde_json::Value;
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
    let q = q.bind(s.project_ids).bind(s.session_id).bind(s.limit + 1);
    let items = q.bind(off).fetch_all(db).await?;
    Ok(PagedValues::from_values(items, s.limit, off))
}

pub(super) async fn load_projects(
    db: &mut PgConnection,
    pids: &[String],
) -> Result<BTreeMap<String, ProjectMeta>, ReadError> {
    if pids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let q = query_as::<_, (String, String, String, i64)>(include_str!("sql/projects.sql"));
    let rows = q.bind(pids).fetch_all(db).await?;
    let mut out = BTreeMap::new();
    for (id, key_prefix, name, _) in rows {
        out.insert(
            id.clone(),
            ProjectMeta {
                id,
                key_prefix,
                name,
            },
        );
    }
    Ok(out)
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
    let q = query_as::<_, (bool, Value)>(include_str!("sql/active_attempts.sql"));
    let q = q.bind(sid).bind(pids).bind(off).bind(ATTEMPT_LIMIT + 1);
    let mut rows = q.bind(generation).fetch_all(db).await?;
    let has_more = rows.len() as i64 > ATTEMPT_LIMIT;
    rows.truncate(ATTEMPT_LIMIT as usize);
    let next_offset = off + rows.len() as i64;
    let (revs, impls): (Vec<_>, Vec<_>) = rows.into_iter().partition(|(r, _)| *r);
    let mk = |v: Vec<(bool, Value)>| {
        let items = v.into_iter().map(|(_, x)| x).collect();
        PagedValues {
            items,
            has_more,
            next_offset,
        }
    };
    Ok((mk(impls), mk(revs)))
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
    let q = qs(include_str!("sql/orchestrated_triages.sql")).bind(pids);
    let q = q
        .bind(sid)
        .bind(off)
        .bind(TRIAGE_LIMIT + 1)
        .bind(generation);
    Ok(PagedValues::from_values(
        q.fetch_all(db).await?,
        TRIAGE_LIMIT,
        off,
    ))
}

const ANS: &str = include_str!("sql/answered_requests.sql");
const BLK: &str = include_str!("sql/blocked_coworkers.sql");
const RET: &str = include_str!("sql/returned_reviews.sql");
const FLD: &str = include_str!("sql/failed_cleanups.sql");
const PLN: &str = include_str!("sql/planned_assignments.sql");
const ELG: &str = include_str!("sql/eligible_reviews.sql");
const QUEUE_SQL: [(&str, &str); 6] = [
    ("answered_requests", ANS),
    ("blocked_coworkers", BLK),
    ("returned_reviews", RET),
    ("failed_cleanups", FLD),
    ("planned_assignments", PLN),
    ("eligible_reviews", ELG),
];

pub(super) async fn load_queue_sections(
    db: &mut PgConnection,
    s: QueueScope<'_>,
    cur: &MyWorkCursor,
    inc_sugg: bool,
    out: &mut BTreeMap<&'static str, PagedValues>,
) -> Result<(), ReadError> {
    for (name, sql) in QUEUE_SQL {
        let rows = run_scoped(db, s, cur.section_offset(name), qs(sql)).await?;
        out.insert(name, rows);
    }
    let q = qs(include_str!("sql/eligible_suggestions.sql"));
    let sug = if inc_sugg {
        run_scoped(db, s, cur.suggestions_offset(), q).await?
    } else {
        PagedValues::default()
    };
    out.insert("eligible_suggestions", sug);
    if !s.project_ids.is_empty() {
        let access =
            checklist_store_projects::resolution::load_with_actions(db, s.session_id, None).await?;
        let items = CallerCapabilities::encode_live(&access.actions);
        if !items.is_empty() {
            let cap = items.len() as i64;
            out.insert(
                "_caller_capabilities",
                PagedValues::from_values(items, cap, 0),
            );
        }
    }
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
        waits.extend(claim_wait_rows(claims));
        waits.extend(coordination_wait_rows(outgoing));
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
    let q = query_as::<_, DeliveryRow>(include_str!("sql/deliveries_scan.sql"));
    let q = q.bind(sid).bind(generation).bind(pids).bind(state).bind(ts);
    let mut rows = q
        .bind(id)
        .bind(pid)
        .bind(DELIVERY_SCAN_LIMIT + 1)
        .fetch_all(&mut *db)
        .await?;
    let scan_truncated = rows.len() as i64 > DELIVERY_SCAN_LIMIT;
    rows.truncate(DELIVERY_SCAN_LIMIT as usize);
    let roles = checklist_store_communication_service::communication::ReplyRoles::load(
        db,
        sid,
        generation,
        rows.iter().filter_map(|r| {
            Some((
                r.project_id.as_str(),
                r.message_id.as_str(),
                r.expected_response.as_ref()?,
            ))
        }),
    )
    .await?;
    for row in &mut rows {
        row.reply_role = roles.get(&row.project_id, &row.message_id);
    }
    let (scanned_count, last_watermark) = (rows.len(), rows.last().map(DeliveryRow::watermark));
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
    let q = qs(include_str!("sql/outstanding_replies.sql"))
        .bind(sid)
        .bind(pids);
    let items: Vec<Value> = q.bind(cap + 1).bind(off).fetch_all(db).await?;
    Ok(PagedValues::from_values(items, cap, off))
}
