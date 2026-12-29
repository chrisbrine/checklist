//! Prioritized single-request start-of-turn work view (`my_work`, CL-643, CL-721).

mod completeness;
mod cursor;
mod delivery;
mod queries;
mod rank;
#[cfg(test)]
mod tests;

use crate::agents::page::Page;
use checklist_domain::identity::identifier_valid;
use checklist_store_core::{Error, Identity};
use checklist_store_projects::ReadError;
use cursor::{ContinuationSigner, MyWorkCursor};
use delivery::{PreparedDeliveries, ScannedDeliveries, prepare_deliveries};
use queries::{
    PagedValues, QueueScope, load_active_attempts, load_deliveries_scan, load_orchestrated_triages,
    load_outstanding_replies, load_projects, load_queue_sections, load_waits,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

pub(super) const MAX_PROJECTS: usize = 64;
const DEFAULT_LIMIT: u8 = 20;
const MAX_LIMIT: u8 = 50;

/// Verified caller identity and authorized project grants for `my_work`.
#[derive(Clone, Copy)]
pub struct MyWorkCaller<'a> {
    pub session_id: &'a str,
    pub generation: i64,
    pub authority_epoch: i64,
    pub identity: Identity,
    pub projects: &'a [(String, i64)],
}

/// Optional query parameters for `my_work`.
#[derive(Clone, Copy, Debug)]
pub struct MyWorkQuery<'a> {
    pub project_id: Option<&'a str>,
    limit: Option<i64>,
    cursor: Option<&'a str>,
    include_suggestions: bool,
}

impl<'a> MyWorkQuery<'a> {
    pub fn from_args(args: &'a Value) -> Result<Self, ReadError> {
        let inc = match args.get("include_suggestions") {
            None | Some(Value::Null) => false,
            Some(v) => v.as_bool().ok_or_else(|| {
                ReadError::Rule("INVALID_INPUT", json!({"field": "include_suggestions"}))
            })?,
        };
        Ok(Self {
            project_id: args["project_id"].as_str(),
            limit: args["limit"].as_i64(),
            cursor: args["cursor"].as_str(),
            include_suggestions: inc,
        })
    }
}

/// Build the prioritized start-of-turn `my_work` read inside a read-only snapshot transaction.
/// Never acknowledges deliveries or mutates any state.
pub async fn read_my_work(
    db: &mut PgConnection,
    caller: MyWorkCaller<'_>,
    query: MyWorkQuery<'_>,
    key: &[u8; 32],
) -> Result<Value, ReadError> {
    let limit = parse_limit(query.limit)?;
    let all = resolve_projects(caller.projects, query.project_id)?;
    let bind = scope_binding(caller, query, &all, limit);
    let page = Page::new(key, &bind, limit, query.cursor)?;
    let cur = MyWorkCursor::open(&page)?;
    let off = cur.projects_offset();
    if off > all.len() {
        return Err(Error::CursorReset.into());
    }
    let scoped: Vec<(String, i64)> = all.iter().skip(off).take(MAX_PROJECTS).cloned().collect();
    let trunc = off + scoped.len() < all.len();
    let signer = ContinuationSigner {
        page: &page,
        explicit_project: query.project_id,
        limit,
        include_suggestions: query.include_suggestions,
    };
    let input = load_input(
        db,
        caller,
        query,
        (&scoped, all.len(), trunc),
        (cur, signer, limit),
    )
    .await?;
    rank::assemble_reply(input)
}

async fn load_input<'a>(
    db: &mut PgConnection,
    c: MyWorkCaller<'a>,
    query: MyWorkQuery<'a>,
    (scoped, total_auth, proj_trunc): (&[(String, i64)], usize, bool),
    (cur, signer, limit): (MyWorkCursor, ContinuationSigner<'a>, u8),
) -> Result<rank::AssembleInput<'a>, ReadError> {
    let pids: Vec<String> = scoped.iter().map(|(id, _)| id.clone()).collect();
    let grants: BTreeMap<String, i64> = scoped.iter().cloned().collect();
    let projects = load_projects(db, &pids).await?;
    let active: Vec<String> = projects.keys().cloned().collect();
    let scope = (c.session_id, c.generation, active.as_slice());
    let q = QueueScope {
        session_id: c.session_id,
        project_ids: &active,
        limit: i64::from(limit),
    };
    let att_after = (
        cur.section_after("active_claims"),
        cur.section_after("active_reviews"),
    );
    let (claims, reviews) = load_active_attempts(db, scope, att_after).await?;
    let coord = load_orchestrated_triages(db, scope, cur.section_after("coordination")).await?;
    let ws = (&claims.items[..], &reviews.items[..], &coord.items[..]);
    let (waits, coord_waits) =
        load_wait_rows(db, (c.session_id, &active), ws, cur.section_after("waits")).await?;
    let (deliveries, out_rep) = load_msgs(db, scope, &grants, (&cur, q.limit)).await?;
    let mut paged = BTreeMap::from([
        ("active_claims", claims),
        ("active_reviews", reviews),
        ("coordination", coord),
        ("waits", waits),
        ("outstanding_replies", out_rep),
    ]);
    load_queue_sections(db, q, &cur, query.include_suggestions, &mut paged).await?;
    Ok(rank::AssembleInput {
        explicit_project: query.project_id,
        limit: usize::from(limit),
        total_authorized_projects: total_auth,
        projects_truncated: proj_trunc,
        projects,
        paged,
        deliveries,
        coordination_waits: coord_waits,
        base_cursor: cur,
        signer,
    })
}

async fn load_wait_rows(
    db: &mut PgConnection,
    (sid, ids): (&str, &[String]),
    (claims, reviews, coord): (&[Value], &[Value], &[Value]),
    after: Option<&cursor::SectionKey>,
) -> Result<(PagedValues, Value), ReadError> {
    let tasks: Vec<String> = claims
        .iter()
        .chain(reviews)
        .filter_map(|v| v["task_id"].as_str().map(str::to_owned))
        .collect();
    let triages: Vec<String> = coord
        .iter()
        .filter_map(|v| v["triage_id"].as_str().map(str::to_owned))
        .collect();
    let (co, ci) =
        checklist_store_projects::waits::load_session_waits(db, ids, sid, &tasks, &triages).await?;
    let waits = load_waits(db, (sid, ids), (claims, &co), after).await?;
    Ok((waits, json!({"outgoing": co, "incoming": ci})))
}

async fn load_msgs(
    db: &mut PgConnection,
    scope: (&str, i64, &[String]),
    grants: &BTreeMap<String, i64>,
    (cur, cap): (&MyWorkCursor, i64),
) -> Result<(PreparedDeliveries, PagedValues), ReadError> {
    let q = if cur.queued_exhausted {
        ScannedDeliveries::default()
    } else {
        load_deliveries_scan(db, scope, "queued", cur.queued_before.as_ref()).await?
    };
    let a = if cur.acked_exhausted {
        ScannedDeliveries::default()
    } else {
        load_deliveries_scan(db, scope, "acknowledged", cur.acked_before.as_ref()).await?
    };
    let out = load_outstanding_replies(
        db,
        (scope.0, scope.2),
        cap,
        cur.section_after("outstanding_replies"),
    )
    .await?;
    Ok((prepare_deliveries(q, a, scope.0, grants), out))
}

fn scope_binding(
    c: MyWorkCaller<'_>,
    q: MyWorkQuery<'_>,
    scoped: &[(String, i64)],
    lim: u8,
) -> Value {
    json!({
        "kind": "my_work", "server_id": c.identity.server_id, "incarnation": c.identity.incarnation,
        "authority_epoch": c.authority_epoch, "session_id": c.session_id, "generation": c.generation,
        "explicit_project_id": q.project_id, "projects": scoped,
        "include_suggestions": q.include_suggestions, "limit": lim
    })
}

fn parse_limit(limit: Option<i64>) -> Result<u8, ReadError> {
    match limit {
        None => Ok(DEFAULT_LIMIT),
        Some(n) if (1..=i64::from(MAX_LIMIT)).contains(&n) => Ok(n as u8),
        Some(_) => Err(ReadError::Rule(
            "INVALID_INPUT",
            json!({"field": "limit", "limit": MAX_LIMIT, "expected": "integer between 1 and 50"}),
        )),
    }
}

fn resolve_projects(
    grants: &[(String, i64)],
    explicit: Option<&str>,
) -> Result<Vec<(String, i64)>, ReadError> {
    let Some(p) = explicit else {
        return Ok(grants.to_vec());
    };
    if !identifier_valid(p) {
        return Err(ReadError::Rule(
            "INVALID_INPUT",
            json!({"field": "project_id", "expected": "valid project identifier"}),
        ));
    }
    grants
        .iter()
        .find(|(id, _)| id == p)
        .cloned()
        .map(|f| vec![f])
        .ok_or(Error::Unauthorized.into())
}
