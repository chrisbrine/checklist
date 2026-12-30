//! Filter resolution, cursor binding, and row fetching for actionable `session_inbox` (CL-646).

use super::{
    super::{
        actionable_sql::{acked_attention_sql, history_sql, queued_sql},
        inbox_cursor::{InboxQuery, InboxView},
        inbox_page::Scope,
        *,
    },
    ActionableInput,
};
use checklist_store_projects::keys::{KeyKind, resolve_id};

pub(super) const COUNT_BOUND: i64 = 200;

#[derive(sqlx::FromRow)]
pub(super) struct ActionRow {
    pub(super) storage_order: i64,
    pub(super) project_id: String,
    pub(super) message_id: String,
    pub(super) delivery_id: String,
    pub(super) malformed: bool,
    pub(super) delivery: Option<Value>,
    pub(super) message: Option<Value>,
    pub(super) content_source: Option<String>,
}

pub(super) struct Filters {
    pub(super) task_id: Option<String>,
    pub(super) triage_id: Option<String>,
    pub(super) view: InboxView,
    pub(super) limit: usize,
}

pub(super) async fn resolve_filters(
    db: &mut PgConnection,
    explicit: Option<&str>,
    query: &InboxQuery<'_>,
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
    let limit = match query.limit {
        None | Some(0) => 50,
        Some(n) => (n as usize).min(200),
    };
    Ok(Filters {
        task_id,
        triage_id,
        view: query.view.unwrap_or(InboxView::Actionable),
        limit,
    })
}

pub(super) async fn cursor_binding(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    input: &ActionableInput<'_>,
    filters: &Filters,
) -> Result<(Uuid, i64, String), ReadError> {
    let (incarnation, now): (Uuid, i64) = sqlx::query_as(
        "SELECT incarnation, EXTRACT(EPOCH FROM statement_timestamp())::bigint FROM checklist.installation",
    )
    .fetch_one(&mut *db)
    .await?;
    let grants: Vec<(String, i64)> = sqlx::query_as(
        "SELECT project_id::text, generation::bigint FROM checklist.project_grants
         WHERE issuer_id=$1 AND revoked_at IS NULL AND project_id::text=ANY($2) ORDER BY project_id",
    )
    .bind(scope.caller.id.as_str())
    .bind(scope.projects)
    .fetch_all(db)
    .await?;
    let binding = Digest::canonical(&(
        "session_inbox_actionable",
        incarnation,
        &scope.caller.id,
        scope.caller.epoch,
        scope.caller.generation,
        input.explicit_project,
        filters.view.wire(),
        filters.task_id.as_deref(),
        filters.triage_id.as_deref(),
        input.query.attempt,
        input.query.action_types.as_deref(),
        scope.projects,
        grants,
        scope.designation,
    ))
    .map_err(Error::from)?
    .to_string();
    Ok((incarnation, now, binding))
}

pub(super) fn open_after_order(
    query: &InboxQuery<'_>,
    binding: &str,
    now: i64,
    key: &[u8],
) -> Result<i64, ReadError> {
    let mut after = 0i64;
    for tok in [query.since_cursor, query.cursor].into_iter().flatten() {
        after = after.max(checklist_store_core::cursors::open_page(tok, binding, now, key)?);
    }
    Ok(after)
}

pub(super) async fn fetch_rows(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    query: &InboxQuery<'_>,
    filters: &Filters,
    after: i64,
) -> Result<(Vec<ActionRow>, i64, bool, i64), ReadError> {
    let cap = (COUNT_BOUND + 1).max((filters.limit as i64) * 2 + 2);
    let (mut rows, hit_bound) = match filters.view {
        InboxView::Actionable => {
            fetch_actionable_rows(db, scope, query, filters, (after, cap)).await?
        }
        InboxView::History | InboxView::All => {
            let states: &[&str] = if filters.view == InboxView::History {
                &["acknowledged", "addressed"]
            } else {
                &["queued", "acknowledged", "addressed"]
            };
            let found = run_query(
                db,
                history_sql(),
                scope,
                query,
                filters,
                (after, cap, Some(states)),
            )
            .await?;
            let hit = found.len() as i64 >= cap;
            (found, hit)
        }
    };
    let last_scanned = rows.iter().map(|r| r.storage_order).max().unwrap_or(after);
    let skipped = rows.iter().filter(|r| r.malformed).count() as i64;
    rows.retain(|r| !r.malformed);
    Ok((rows, skipped, hit_bound, last_scanned))
}

async fn fetch_actionable_rows(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    query: &InboxQuery<'_>,
    filters: &Filters,
    (after, cap): (i64, i64),
) -> Result<(Vec<ActionRow>, bool), ReadError> {
    let mut q = run_query(db, queued_sql(), scope, query, filters, (after, cap, None)).await?;
    let a = run_query(
        db,
        acked_attention_sql(),
        scope,
        query,
        filters,
        (after, cap, None),
    )
    .await?;
    let cap_max = |v: &[ActionRow]| {
        (v.len() as i64 >= cap)
            .then(|| v.iter().map(|r| r.storage_order).max())
            .flatten()
    };
    let horizon = match (cap_max(&q), cap_max(&a)) {
        (Some(qm), Some(am)) => Some(qm.min(am)),
        (qm, am) => qm.or(am),
    };
    q.extend(a);
    if let Some(h) = horizon {
        q.retain(|r| r.storage_order <= h);
    }
    q.sort_by_key(|r| r.storage_order);
    Ok((q, horizon.is_some()))
}

async fn run_query(
    db: &mut PgConnection,
    sql: &'static str,
    scope: &Scope<'_>,
    query: &InboxQuery<'_>,
    filters: &Filters,
    (after, limit, states): (i64, i64, Option<&[&str]>),
) -> Result<Vec<ActionRow>, ReadError> {
    let sid = scope.caller.id.as_str();
    let (des_id, des_gen) = scope.designation.unzip();
    let q = sqlx::query_as(sql)
        .bind(scope.projects)
        .bind(sid)
        .bind(scope.caller.generation)
        .bind(scope.eligible)
        .bind(des_id)
        .bind(des_gen)
        .bind(after)
        .bind(limit)
        .bind(query.attempt)
        .bind(filters.task_id.as_deref())
        .bind(filters.triage_id.as_deref());
    Ok(match states {
        Some(states) => q.bind(states).fetch_all(db).await?,
        None => q.fetch_all(db).await?,
    })
}
