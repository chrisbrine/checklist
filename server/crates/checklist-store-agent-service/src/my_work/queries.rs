//! Indexed read-only queries for `my_work` (CL-643, CL-649, CL-721, CL-1006).

use super::cursor::{
    DeliveryWatermark, MyWorkCursor, QUEUE_NAMES, SectionKey, decode_queue_keys, open_key, ts_key,
};
pub(super) use super::cursor::{PagedValues, ProjectMeta, QueueScope};
use super::delivery::{DeliveryRow, ScannedDeliveries};
use checklist_store_core::Error;
use checklist_store_core::next_actions::{
    CallerCapabilities, claim_wait_rows, coordination_wait_rows,
};
use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::{PgConnection, query_as};
use std::collections::BTreeMap;
use time::OffsetDateTime;

pub(super) const DELIVERY_SCAN_LIMIT: i64 = 200;
const ATTEMPT_LIMIT: i64 = 50;
const TRIAGE_LIMIT: i64 = 50;
const PENDING_WAIT_LIMIT: i64 = 25;
macro_rules! binds { ($q:expr, $($v:expr),+ $(,)?) => { $q$(.bind($v))+ }; }

pub(super) async fn load_projects(
    db: &mut PgConnection,
    pids: &[String],
) -> Result<BTreeMap<String, ProjectMeta>, ReadError> {
    if pids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows = query_as::<_, (String, String, String, i64)>(include_str!("sql/projects.sql"))
        .bind(pids)
        .fetch_all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, key_prefix, name, _)| {
            (
                id.clone(),
                ProjectMeta {
                    id,
                    key_prefix,
                    name,
                },
            )
        })
        .collect())
}

type AttemptRow = (bool, i32, OffsetDateTime, String, Value);

pub(super) async fn load_active_attempts(
    db: &mut PgConnection,
    (sid, g, pids): (&str, i64, &[String]),
    (ca, ra): (Option<&SectionKey>, Option<&SectionKey>),
) -> Result<(PagedValues, PagedValues), ReadError> {
    if pids.is_empty() {
        return Ok((PagedValues::default(), PagedValues::default()));
    }
    let (cp, _, ct, _, _, ci) = open_key(ca, "pt")?;
    let (rp, _, rt, _, _, ri) = open_key(ra, "pt")?;
    let q = query_as::<_, AttemptRow>(include_str!("sql/active_attempts.sql"));
    let q = binds!(q, sid, pids, g, ATTEMPT_LIMIT + 1, cp, ct, ci);
    let (mut impls, mut revs) = (Vec::new(), Vec::new());
    for (rev, p, t, id, item) in binds!(q, rp, rt, ri).fetch_all(db).await? {
        let k = SectionKey(
            Some(p),
            None,
            Some(t.unix_timestamp_nanos()),
            None,
            None,
            id,
        );
        if rev {
            revs.push((k, item));
        } else {
            impls.push((k, item));
        }
    }
    let a = PagedValues::from_keyed(impls, ATTEMPT_LIMIT);
    Ok((a, PagedValues::from_keyed(revs, ATTEMPT_LIMIT)))
}

type TriageRow = (bool, String, String, Value);

pub(super) async fn load_orchestrated_triages(
    db: &mut PgConnection,
    (sid, g, pids): (&str, i64, &[String]),
    after: Option<&SectionKey>,
) -> Result<PagedValues, ReadError> {
    if pids.is_empty() {
        return Ok(PagedValues::default());
    }
    let (_, _, _, ef, en, ei) = open_key(after, "bs")?;
    let q = query_as::<_, TriageRow>(include_str!("sql/orchestrated_triages.sql"));
    let rows = binds!(q, pids, sid, TRIAGE_LIMIT + 1, g, ef, en, ei)
        .fetch_all(db)
        .await?;
    let keyed = rows
        .into_iter()
        .map(|(e, n, id, item)| (SectionKey(None, None, None, Some(e), Some(n), id), item))
        .collect();
    Ok(PagedValues::from_keyed(keyed, TRIAGE_LIMIT))
}

const QUEUE_SECTIONS_SQL: &str = concat!(
    "SELECT section, k_prio, k_int, k_ts, k_str, k_id, item FROM ((",
    include_str!("sql/answered_requests.sql"),
    ") UNION ALL (",
    include_str!("sql/blocked_coworkers.sql"),
    ") UNION ALL (",
    include_str!("sql/returned_reviews.sql"),
    ") UNION ALL (",
    include_str!("sql/failed_cleanups.sql"),
    ") UNION ALL (",
    include_str!("sql/planned_assignments.sql"),
    ") UNION ALL (",
    include_str!("sql/eligible_reviews.sql"),
    ") UNION ALL (",
    include_str!("sql/eligible_suggestions.sql"),
    ")) all_sections"
);

type QueueRow = (
    String,
    Option<i32>,
    Option<i64>,
    Option<OffsetDateTime>,
    Option<String>,
    String,
    Value,
);

pub(super) async fn load_queue_sections(
    db: &mut PgConnection,
    s: QueueScope<'_>,
    cur: &MyWorkCursor,
    inc_sugg: bool,
    out: &mut BTreeMap<&'static str, PagedValues>,
) -> Result<(), ReadError> {
    if s.project_ids.is_empty() {
        out.extend(QUEUE_NAMES.into_iter().map(|n| (n, PagedValues::default())));
        return Ok(());
    }
    let ((at, ai), (bp, bk, bi), (rk, ri), (fn_, fi), (pp, pn, pi), (ep, et, ei), (sp, sn, si)) =
        decode_queue_keys(cur)?;
    let q = query_as::<_, QueueRow>(QUEUE_SECTIONS_SQL);
    let q = binds!(
        q,
        s.project_ids,
        s.session_id,
        s.limit + 1,
        inc_sugg,
        at,
        ai
    );
    let q = binds!(q, bp, bk, bi, rk, ri, fn_, fi, pp, pn, pi);
    let mut grp: BTreeMap<&'static str, Vec<(SectionKey, Value)>> =
        QUEUE_NAMES.into_iter().map(|n| (n, Vec::new())).collect();
    for (sec, p, n, t, txt, id, item) in binds!(q, ep, et, ei, sp, sn, si)
        .fetch_all(&mut *db)
        .await?
    {
        let slot = QUEUE_NAMES
            .into_iter()
            .find(|&x| x == sec)
            .ok_or(Error::Conflict)?;
        let ns = t.map(OffsetDateTime::unix_timestamp_nanos);
        grp.get_mut(slot)
            .expect("pre-seeded")
            .push((SectionKey(p, n, ns, None, txt, id), item));
    }
    for (n, list) in grp {
        out.insert(n, PagedValues::from_keyed(list, s.limit));
    }
    let acc =
        checklist_store_projects::resolution::load_with_actions(db, s.session_id, None).await?;
    let caps = CallerCapabilities::encode_live(&acc.actions);
    if !caps.is_empty() {
        out.insert("_caller_capabilities", PagedValues::plain(caps));
    }
    Ok(())
}

async fn fetch_ts_page(
    db: &mut PgConnection,
    sql: &'static str,
    (first, second, cap): (&[String], &str, i64),
    swap_scope: bool,
    after: Option<&SectionKey>,
) -> Result<PagedValues, ReadError> {
    let (_, _, at, _, _, ai) = open_key(after, "t")?;
    let q = query_as::<_, (OffsetDateTime, String, Value)>(sql);
    let q = if swap_scope {
        binds!(q, second, first, cap + 1, at, ai)
    } else {
        binds!(q, first, second, cap + 1, at, ai)
    };
    let rows = q.fetch_all(db).await?;
    let keyed = rows
        .into_iter()
        .map(|(t, id, v)| (ts_key(t, id), v))
        .collect();
    Ok(PagedValues::from_keyed(keyed, cap))
}

pub(super) async fn load_waits(
    db: &mut PgConnection,
    (sid, pids): (&str, &[String]),
    (claims, outgoing): (&[Value], &[Value]),
    after: Option<&SectionKey>,
) -> Result<PagedValues, ReadError> {
    let mut waits = Vec::new();
    if after.is_none() {
        waits.extend(claim_wait_rows(claims));
        waits.extend(coordination_wait_rows(outgoing));
    }
    if pids.is_empty() {
        return Ok(PagedValues::plain(waits));
    }
    let sql = include_str!("sql/pending_waits.sql");
    let mut paged = fetch_ts_page(db, sql, (pids, sid, PENDING_WAIT_LIMIT), false, after).await?;
    waits.append(&mut paged.items);
    paged.items = waits;
    Ok(paged)
}

pub(super) async fn load_deliveries_scan(
    db: &mut PgConnection,
    (sid, g, pids): (&str, i64, &[String]),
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
    let q = binds!(q, sid, g, pids, state, ts, id, pid);
    let rows = q.bind(DELIVERY_SCAN_LIMIT + 1).fetch_all(&mut *db).await?;
    let scan_truncated = rows.len() as i64 > DELIVERY_SCAN_LIMIT;
    let mut rows = rows;
    rows.truncate(DELIVERY_SCAN_LIMIT as usize);
    let reqs = rows.iter().filter_map(|r| {
        r.expected_response
            .as_ref()
            .map(|e| (r.project_id.as_str(), r.message_id.as_str(), e))
    });
    let roles =
        checklist_store_communication_service::communication::ReplyRoles::load(db, sid, g, reqs)
            .await?;
    rows.iter_mut()
        .for_each(|r| r.reply_role = roles.get(&r.project_id, &r.message_id));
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
    (sid, pids): (&str, &[String]),
    limit: i64,
    after: Option<&SectionKey>,
) -> Result<PagedValues, ReadError> {
    if pids.is_empty() {
        return Ok(PagedValues::default());
    }
    let sql = include_str!("sql/outstanding_replies.sql");
    fetch_ts_page(db, sql, (pids, sid, limit.clamp(1, 50)), true, after).await
}
