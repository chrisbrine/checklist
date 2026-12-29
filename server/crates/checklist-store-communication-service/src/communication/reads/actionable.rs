//! Actionable, deduplicated, filterable `session_inbox` projection (CL-646).

use super::{
    actionable_sql::{acked_attention_sql, history_sql, queued_sql},
    inbox_cursor::{InboxQuery, InboxView},
    inbox_page::Scope,
    pointer::attach_delivery_pointer,
    *,
};
use checklist_domain::communication::inbox_projection::{
    actionable_envelope, build_inbox_item, matches_filters, pending_counts,
};
use checklist_store_projects::keys::{KeyKind, resolve_id};
use std::collections::BTreeMap;

const COUNT_BOUND: i64 = 200;

#[derive(sqlx::FromRow)]
struct ActionRow {
    storage_order: i64,
    project_id: String,
    message_id: String,
    delivery_id: String,
    malformed: bool,
    delivery: Option<Value>,
    message: Option<Value>,
    content_source: Option<String>,
}

pub(super) struct ActionableInput<'a> {
    pub(super) query: &'a InboxQuery<'a>,
    pub(super) explicit_project: Option<&'a str>,
    pub(super) key: &'a [u8],
    pub(super) native_recovery: Vec<Value>,
    pub(super) carry_deferred: bool,
    pub(super) budget: InboxBudget,
}

struct Filters {
    task_id: Option<String>,
    triage_id: Option<String>,
    view: InboxView,
    limit: usize,
}

pub(super) async fn read_actionable(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    mut input: ActionableInput<'_>,
) -> Result<Box<RawValue>, ReadError> {
    let filters = resolve_filters(db, input.explicit_project, input.query).await?;
    let (incarnation, now, binding) = cursor_binding(db, scope, &input, &filters).await?;
    let after = open_after_order(input.query, &binding, now, input.key)?;
    let (rows, skipped, hit_bound, last_scanned) = fetch_rows(db, scope, input.query, &filters, after).await?;
    let grouped = group_messages(db, rows, scope, (incarnation, now, input.key)).await?;
    let actionable_only = filters.view == InboxView::Actionable;
    let filtered: Vec<_> = grouped.into_iter().filter(|(_, r, _)| matches_filters(r, input.query.action_types.as_deref(), actionable_only)).collect();
    let count_refs: Vec<(&[Value], &[String])> = filtered.iter().map(|(it, r, _)| (it["deliveries"].as_array().map_or(&[][..], Vec::as_slice), r.as_slice())).collect();
    let counts = pending_counts(&count_refs, hit_bound, COUNT_BOUND);
    let (page_full, has_more) = (filtered.len() > filters.limit, filtered.len() > filters.limit || hit_bound);
    let page: Vec<_> = filtered.into_iter().take(filters.limit).collect();
    let (next_cursor, since_cursor) = seal_page_cursors(&page, (page_full, has_more, after, last_scanned), (&binding, now, input.key))?;
    let items: Vec<Value> = page.into_iter().map(|(item, _, _)| item).collect();
    let payload = actionable_envelope(items, filters.view, counts, (skipped, has_more, next_cursor, since_cursor), (input.native_recovery, input.carry_deferred));
    let text = serde_json::to_string(&payload).map_err(|_| Error::Conflict)?;
    input.budget.charge(&text)?;
    RawValue::from_string(text).map_err(|_| Error::Conflict.into())
}

fn seal_page_cursors(
    page: &[(Value, Vec<String>, i64)],
    (page_full, has_more, after, last_scanned): (bool, bool, i64, i64),
    (binding, now, key): (&str, i64, &[u8]),
) -> Result<(Option<String>, String), ReadError> {
    let watermark = if page_full { page.last().map_or(after, |(_, _, ord)| *ord) } else { last_scanned };
    let next_cursor = has_more.then(|| checklist_store_cursors::seal_page(watermark, binding, now, key)).transpose()?;
    Ok((next_cursor, checklist_store_cursors::seal_page(watermark, binding, now, key)?))
}

async fn resolve_filters(
    db: &mut PgConnection, explicit: Option<&str>, query: &InboxQuery<'_>,
) -> Result<Filters, ReadError> {
    let mut task_id = query.task_id.map(str::to_owned);
    let mut triage_id = query.triage_id.map(str::to_owned);
    if let Some(project) = explicit {
        if let Some(raw) = task_id.as_deref() {
            task_id = Some(resolve_id(db, project, KeyKind::Task, "task_id", raw).await?);
        }
        if let Some(raw) = triage_id.as_deref() {
            triage_id = Some(resolve_id(db, project, KeyKind::Triage, "triage_id", raw).await?);
        }
    }
    let limit = match query.limit { None | Some(0) => 50, Some(n) => (n as usize).min(200) };
    Ok(Filters { task_id, triage_id, view: query.view.unwrap_or(InboxView::Actionable), limit })
}

async fn cursor_binding(
    db: &mut PgConnection, scope: &Scope<'_>, input: &ActionableInput<'_>, filters: &Filters,
) -> Result<(Uuid, i64, String), ReadError> {
    let (incarnation, now): (Uuid, i64) = sqlx::query_as(
        "SELECT incarnation, EXTRACT(EPOCH FROM statement_timestamp())::bigint FROM checklist.installation",
    ).fetch_one(&mut *db).await?;
    let grants: Vec<(String, i64)> = sqlx::query_as(
        "SELECT project_id::text, generation::bigint FROM checklist.project_grants
         WHERE issuer_id=$1 AND revoked_at IS NULL AND project_id::text=ANY($2) ORDER BY project_id",
    ).bind(scope.caller.id.as_str()).bind(scope.projects).fetch_all(db).await?;
    let binding = Digest::canonical(&(
        "session_inbox_actionable", incarnation, &scope.caller.id, scope.caller.epoch,
        scope.caller.generation, input.explicit_project, filters.view.wire(),
        filters.task_id.as_deref(), filters.triage_id.as_deref(), input.query.attempt,
        input.query.action_types.as_deref(), scope.projects, grants, scope.designation,
    )).map_err(Error::from)?.to_string();
    Ok((incarnation, now, binding))
}

fn open_after_order(query: &InboxQuery<'_>, binding: &str, now: i64, key: &[u8]) -> Result<i64, ReadError> {
    let mut after = 0i64;
    for tok in [query.since_cursor, query.cursor].into_iter().flatten() {
        after = after.max(checklist_store_cursors::open_page(tok, binding, now, key)?);
    }
    Ok(after)
}

async fn fetch_rows(
    db: &mut PgConnection, scope: &Scope<'_>, query: &InboxQuery<'_>, filters: &Filters, after: i64,
) -> Result<(Vec<ActionRow>, i64, bool, i64), ReadError> {
    let cap = (COUNT_BOUND + 1).max((filters.limit as i64) * 2 + 2);
    let (mut rows, hit_bound) = match filters.view {
        InboxView::Actionable => {
            let mut q = run_query(db, queued_sql(), scope, query, filters, (after, cap, None)).await?;
            let a = run_query(db, acked_attention_sql(), scope, query, filters, (after, cap, None)).await?;
            let cap_max = |v: &[ActionRow]| (v.len() as i64 >= cap).then(|| v.iter().map(|r| r.storage_order).max()).flatten();
            let horizon = match (cap_max(&q), cap_max(&a)) {
                (Some(qm), Some(am)) => Some(qm.min(am)),
                (qm, am) => qm.or(am),
            };
            q.extend(a);
            if let Some(h) = horizon { q.retain(|r| r.storage_order <= h); }
            q.sort_by_key(|r| r.storage_order);
            (q, horizon.is_some())
        }
        InboxView::History | InboxView::All => {
            let states: &[&str] = if filters.view == InboxView::History {
                &["acknowledged", "addressed"]
            } else {
                &["queued", "acknowledged", "addressed"]
            };
            let found = run_query(db, history_sql(), scope, query, filters, (after, cap, Some(states))).await?;
            let hit = found.len() as i64 >= cap;
            (found, hit)
        }
    };
    let last_scanned = rows.iter().map(|r| r.storage_order).max().unwrap_or(after);
    let skipped = rows.iter().filter(|r| r.malformed).count() as i64;
    rows.retain(|r| !r.malformed);
    Ok((rows, skipped, hit_bound, last_scanned))
}

async fn run_query(
    db: &mut PgConnection, sql: &'static str, scope: &Scope<'_>, query: &InboxQuery<'_>,
    filters: &Filters, (after, limit, states): (i64, i64, Option<&[&str]>),
) -> Result<Vec<ActionRow>, ReadError> {
    let q = sqlx::query_as(sql)
        .bind(scope.projects).bind(scope.caller.id.as_str()).bind(scope.caller.generation)
        .bind(scope.eligible).bind(scope.designation.map(|d| d.0)).bind(scope.designation.map(|d| d.1))
        .bind(after).bind(limit).bind(query.attempt)
        .bind(filters.task_id.as_deref()).bind(filters.triage_id.as_deref());
    Ok(match states {
        Some(states) => q.bind(states).fetch_all(db).await?,
        None => q.fetch_all(db).await?,
    })
}

async fn group_messages(
    db: &mut PgConnection, rows: Vec<ActionRow>, scope: &Scope<'_>, (incarnation, now, key): (Uuid, i64, &[u8]),
) -> Result<Vec<(Value, Vec<String>, i64)>, ReadError> {
    let mut order_keys = Vec::new();
    let mut by_msg: BTreeMap<(String, String), (Value, Vec<Value>, i64)> = BTreeMap::new();
    for row in rows {
        let (Some(mut del), Some(msg)) = (row.delivery, row.message) else { continue };
        let pair = (row.project_id.clone(), row.message_id.clone());
        attach_delivery_pointer(
            &mut del, &msg["subject"], (&row.project_id, &row.delivery_id, &row.message_id),
            (incarnation, now, scope, key),
        );
        if let Some(entry) = by_msg.get_mut(&pair) {
            push_unique_delivery(&mut entry.1, del);
            entry.2 = entry.2.min(row.storage_order);
        } else {
            let raw = raw_message(msg, row.content_source.as_deref())?;
            let parsed: Value = serde_json::from_str(raw.get()).map_err(|_| Error::Conflict)?;
            order_keys.push(pair.clone());
            by_msg.insert(pair, (parsed, vec![del], row.storage_order));
        }
    }
    let roles = ReplyRoles::load(db, scope.caller.id.as_str(), scope.caller.generation,
        by_msg.iter().map(|((p,m),(msg,_,_))| (p.as_str(),m.as_str(),&msg["expected_response"])),
    ).await?;
    Ok(order_keys
        .into_iter()
        .filter_map(|pair| {
            let (msg, dels, ord) = by_msg.remove(&pair)?;
            let (item, reasons) = build_inbox_item(&pair.0, &pair.1, msg, dels, scope.caller.id.as_str(), roles.get(&pair.0, &pair.1));
            Some((item, reasons, ord))
        })
        .collect())
}

fn push_unique_delivery(deliveries: &mut Vec<Value>, del: Value) {
    if !deliveries.iter().any(|e| e["id"] == del["id"]) {
        deliveries.push(del);
    }
}
