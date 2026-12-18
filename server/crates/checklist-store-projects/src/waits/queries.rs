//! Indexed PostgreSQL loaders for coordination waits (CL-651).

use super::format::{RawWaitRow, project_wait};
use super::hydrate::{hydrate_maps, hydrate_maps_refs};
use super::{COORDINATION_WAIT_FAMILY, COORDINATION_WAIT_SESSION_FAMILY};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

/// Filter parameters for `work_wait_list`.
pub struct WaitFilter<'a> {
    pub project_id: &'a str,
    pub task_id: Option<&'a str>,
    pub triage_id: Option<&'a str>,
    pub waiter_session_id: Option<&'a str>,
    pub direction: &'a str,
    pub include_closed: bool,
}

macro_rules! wait_select {
    () => {
        "SELECT w.project_id::text, w.id::text, w.revision::bigint,
                w.task_id::text, w.parent_id::text, w.state,
                to_char(w.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
                w.details
         FROM checklist.workflow_records w"
    };
}

/// A `task_rows.sql` row: one wait and whether it is outgoing or incoming for the tickets.
#[derive(sqlx::FromRow)]
struct DirectedWaitRow {
    outgoing: bool,
    #[sqlx(flatten)]
    row: RawWaitRow,
}

/// Load one wait by ID and project (PK + family lookup).
pub async fn load_wait_by_id(
    db: &mut PgConnection,
    project: &str,
    wait_id: &str,
) -> Result<Option<Value>, Error> {
    let row: Option<RawWaitRow> = sqlx::query_as(concat!(
        wait_select!(),
        " WHERE w.project_id=$1 AND w.id=$2 AND w.family='coordination_wait'"
    ))
    .bind(project)
    .bind(wait_id)
    .fetch_optional(&mut *db)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let rows = vec![row];
    let maps = hydrate_maps(db, &rows).await?;
    Ok(Some(project_wait(&rows[0], &maps, None)))
}

/// Load active outgoing and incoming coordination waits for one ticket (`task_context`, `work_checkpoint`).
pub async fn load_task_waits(
    db: &mut PgConnection,
    project: &str,
    task_id: &str,
) -> Result<Value, Error> {
    let (mut outgoing, mut incoming) =
        load_tasks_waits_map(db, project, &[task_id.to_owned()]).await?;
    Ok(json!({
        "outgoing": outgoing.remove(task_id).unwrap_or_default(),
        "incoming": incoming.remove(task_id).unwrap_or_default()
    }))
}

/// Batch load active outgoing and incoming coordination waits for many tickets in one project.
pub async fn load_tasks_waits_map(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<(BTreeMap<String, Vec<Value>>, BTreeMap<String, Vec<Value>>), Error> {
    if task_ids.is_empty() {
        return Ok((BTreeMap::new(), BTreeMap::new()));
    }
    // Both directions in one statement (CL-739); each branch keeps its order and limit.
    let query = sqlx::query_as(include_str!("task_rows.sql")).bind(project);
    let (mut out_rows, mut in_rows) = (Vec::new(), Vec::new());
    for DirectedWaitRow { outgoing, row } in query.bind(task_ids).fetch_all(&mut *db).await? {
        if outgoing {
            out_rows.push(row);
        } else {
            in_rows.push(row);
        }
    }
    let all: Vec<&RawWaitRow> = out_rows.iter().chain(&in_rows).collect();
    let maps = hydrate_maps_refs(db, &all).await?;
    let mut outgoing: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for row in &out_rows {
        if let Some(tid) = &row.task_id {
            outgoing
                .entry(tid.clone())
                .or_default()
                .push(project_wait(row, &maps, Some("outgoing")));
        }
    }
    let mut incoming: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for row in &in_rows {
        if let Some(pid) = &row.parent_id {
            incoming
                .entry(pid.clone())
                .or_default()
                .push(project_wait(row, &maps, Some("incoming")));
        }
    }
    Ok((outgoing, incoming))
}

/// Load active outgoing and incoming coordination waits for `my_work` across authorized projects.
pub async fn load_session_waits(
    db: &mut PgConnection,
    project_ids: &[String],
    session_id: &str,
    active_task_ids: &[String],
    orchestrated_triage_ids: &[String],
) -> Result<(Vec<Value>, Vec<Value>), Error> {
    if project_ids.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut out_rows = if active_task_ids.is_empty() {
        Vec::new()
    } else {
        fetch_outgoing_rows(db, project_ids, active_task_ids, false, true).await?
    };
    let exact_out = fetch_session_indexed_rows(db, project_ids, session_id, false).await?;
    merge_unique_rows(&mut out_rows, exact_out);
    let mut target_ids: Vec<String> = active_task_ids.to_vec();
    target_ids.extend(orchestrated_triage_ids.iter().cloned());
    target_ids.push(session_id.to_owned());
    let in_rows = fetch_incoming_rows(db, project_ids, &target_ids, false).await?;
    project_wait_pair(db, &out_rows, &in_rows).await
}

/// Load active incoming coordination waits targeting one ticket, Triage, or session (`wait_notice_prepare`, CL-652).
pub async fn load_waits_for_target(
    db: &mut PgConnection,
    project: &str,
    target_id: &str,
    include_closed: bool,
) -> Result<Vec<Value>, Error> {
    let projects = [project.to_owned()];
    let targets = [target_id.to_owned()];
    let in_rows = fetch_incoming_rows(db, &projects, &targets, include_closed).await?;
    let (_, incoming) = project_wait_pair(db, &[], &in_rows).await?;
    Ok(incoming)
}

/// Filtered read for `work_wait_list`.
pub async fn load_waits_filtered(
    db: &mut PgConnection,
    filter: &WaitFilter<'_>,
) -> Result<(Vec<Value>, Vec<Value>), Error> {
    let projects = [filter.project_id.to_owned()];
    let task_scope = resolve_task_scope(db, filter).await?;
    let out_rows = load_filtered_outgoing(db, &projects, &task_scope, filter).await?;
    let in_rows = load_filtered_incoming(db, &projects, task_scope, filter).await?;
    project_wait_pair(db, &out_rows, &in_rows).await
}

async fn resolve_task_scope(db: &mut PgConnection, filter: &WaitFilter<'_>) -> Result<Vec<String>, Error> {
    if let Some(tid) = filter.task_id {
        return Ok(vec![tid.to_owned()]);
    }
    let Some(tr) = filter.triage_id else { return Ok(Vec::new()); };
    Ok(sqlx::query_scalar(
        "SELECT task_id::text FROM checklist.triage_memberships
         WHERE project_id=$1 AND triage_id=$2 AND exited_at IS NULL
         ORDER BY joined_at ASC, task_id ASC LIMIT 200",
    ).bind(filter.project_id).bind(tr).fetch_all(db).await?)
}

async fn load_filtered_outgoing(
    db: &mut PgConnection,
    projects: &[String],
    task_scope: &[String],
    filter: &WaitFilter<'_>,
) -> Result<Vec<RawWaitRow>, Error> {
    if filter.direction == "incoming" { return Ok(Vec::new()); }
    let mut out = if task_scope.is_empty() {
        Vec::new()
    } else {
        fetch_outgoing_rows(db, projects, task_scope, filter.include_closed, false).await?
    };
    if let Some(sess) = filter.waiter_session_id {
        merge_unique_rows(&mut out, fetch_session_indexed_rows(db, projects, sess, filter.include_closed).await?);
    }
    Ok(out)
}

async fn load_filtered_incoming(
    db: &mut PgConnection,
    projects: &[String],
    mut targets: Vec<String>,
    filter: &WaitFilter<'_>,
) -> Result<Vec<RawWaitRow>, Error> {
    if filter.direction == "outgoing" { return Ok(Vec::new()); }
    targets.extend(filter.triage_id.map(str::to_owned));
    targets.extend(filter.waiter_session_id.map(str::to_owned));
    if targets.is_empty() { return Ok(Vec::new()); }
    fetch_incoming_rows(db, projects, &targets, filter.include_closed).await
}

async fn project_wait_pair(
    db: &mut PgConnection,
    out_rows: &[RawWaitRow],
    in_rows: &[RawWaitRow],
) -> Result<(Vec<Value>, Vec<Value>), Error> {
    let all: Vec<&RawWaitRow> = out_rows.iter().chain(in_rows).collect();
    let maps = hydrate_maps_refs(db, &all).await?;
    let outgoing = out_rows.iter().map(|r| project_wait(r, &maps, Some("outgoing"))).collect();
    let incoming = in_rows.iter().map(|r| project_wait(r, &maps, Some("incoming"))).collect();
    Ok((outgoing, incoming))
}

async fn fetch_outgoing_rows(
    db: &mut PgConnection,
    projects: &[String],
    task_ids: &[String],
    include_closed: bool,
    exclude_exact_session: bool,
) -> Result<Vec<RawWaitRow>, Error> {
    Ok(sqlx::query_as(concat!(
        wait_select!(),
        " WHERE w.project_id=ANY($1::text[]) AND w.family=$2
            AND w.task_id=ANY($3::text[]) AND ($4 OR w.state='active')
            AND (NOT $5 OR COALESCE(w.details->'waiter'->>'kind','ticket_handler')<>'session')
          ORDER BY w.created_at ASC, w.id ASC LIMIT 200"
    ))
    .bind(projects)
    .bind(COORDINATION_WAIT_FAMILY)
    .bind(task_ids)
    .bind(include_closed)
    .bind(exclude_exact_session)
    .fetch_all(db)
    .await?)
}

async fn fetch_incoming_rows(
    db: &mut PgConnection,
    projects: &[String],
    target_ids: &[String],
    include_closed: bool,
) -> Result<Vec<RawWaitRow>, Error> {
    Ok(sqlx::query_as(concat!(
        wait_select!(),
        " WHERE w.project_id=ANY($1::text[]) AND w.family=$2
            AND w.parent_id=ANY($3::text[]) AND ($4 OR w.state='active')
          ORDER BY w.created_at ASC, w.id ASC LIMIT 200"
    ))
    .bind(projects)
    .bind(COORDINATION_WAIT_FAMILY)
    .bind(target_ids)
    .bind(include_closed)
    .fetch_all(db)
    .await?)
}

async fn fetch_session_indexed_rows(
    db: &mut PgConnection,
    projects: &[String],
    session_id: &str,
    include_closed: bool,
) -> Result<Vec<RawWaitRow>, Error> {
    Ok(sqlx::query_as(
        "SELECT w.project_id::text, w.id::text, w.revision::bigint,
                w.task_id::text, w.parent_id::text, w.state,
                to_char(w.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
                w.details
         FROM checklist.workflow_records idx
         JOIN checklist.workflow_records w
           ON w.id=idx.details->>'wait_id' AND w.project_id=idx.project_id AND w.family=$3
         WHERE idx.project_id=ANY($1::text[]) AND idx.family=$2 AND idx.parent_id=$4
           AND ($5 OR (idx.state='active' AND w.state='active'))
         ORDER BY w.created_at ASC, w.id ASC LIMIT 100",
    )
    .bind(projects)
    .bind(COORDINATION_WAIT_SESSION_FAMILY)
    .bind(COORDINATION_WAIT_FAMILY)
    .bind(session_id)
    .bind(include_closed)
    .fetch_all(db)
    .await?)
}

fn merge_unique_rows(target: &mut Vec<RawWaitRow>, extra: Vec<RawWaitRow>) {
    let mut seen: BTreeSet<String> = target.iter().map(|r| r.id.clone()).collect();
    for row in extra {
        if seen.insert(row.id.clone()) {
            target.push(row);
        }
    }
}
