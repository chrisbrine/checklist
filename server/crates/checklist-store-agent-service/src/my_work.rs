//! Prioritized single-request start-of-turn work view (`my_work`, CL-643).

mod attention_queries;
mod queries;
mod queue_queries;
mod rank;
mod replies_queries;

use crate::agents::page::Page;
use attention_queries::QueueScope;
use checklist_domain::identity::identifier_valid;
use checklist_store_core::{Error, Identity};
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;

const MAX_PROJECTS: usize = 64;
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
        let include_suggestions = match args.get("include_suggestions") {
            None => true,
            Some(v) => v.as_bool().ok_or_else(|| {
                ReadError::Rule("INVALID_INPUT", json!({"field": "include_suggestions"}))
            })?,
        };
        Ok(Self {
            project_id: args["project_id"].as_str(),
            limit: args["limit"].as_i64(),
            cursor: args["cursor"].as_str(),
            include_suggestions,
        })
    }
}

/// Build the prioritized start-of-turn `my_work` read inside a read-only snapshot transaction.
/// Never acknowledges deliveries or mutates any state.
pub async fn read_my_work(
    db: &mut PgConnection,
    caller: MyWorkCaller<'_>,
    query: MyWorkQuery<'_>,
    cursor_key: &[u8; 32],
) -> Result<Value, ReadError> {
    let limit = parse_limit(query.limit)?;
    let scoped = resolve_projects(caller.projects, query.project_id)?;
    let project_ids: Vec<String> = scoped.iter().map(|(id, _)| id.clone()).collect();
    let scope_binding = build_scope_binding(caller, query, &scoped, limit);
    let page = Page::new(cursor_key, &scope_binding, limit, query.cursor)?;
    let offset = page.offset()?;
    let input = load_my_work_input(
        db,
        caller,
        query,
        &project_ids,
        (&page, offset, i64::from(limit)),
    )
    .await?;
    Ok(rank::assemble_reply(input))
}

async fn load_my_work_input<'a>(
    db: &mut PgConnection,
    caller: MyWorkCaller<'a>,
    query: MyWorkQuery<'a>,
    project_ids: &[String],
    (page, offset, cap): (&Page, i64, i64),
) -> Result<rank::AssembleInput<'a>, ReadError> {
    let projects = queries::load_projects(db, project_ids).await?;
    let active_ids: Vec<String> = projects.keys().cloned().collect();
    let q = QueueScope {
        session_id: caller.session_id,
        project_ids: &active_ids,
        limit: cap,
    };
    let (active_claims, active_reviews) =
        queries::load_active_attempts(db, caller.session_id, caller.generation, &active_ids)
            .await?;
    let coordination =
        queries::load_orchestrated_triages(db, caller.session_id, caller.generation, &active_ids)
            .await?;
    let (messages, outstanding_replies, pending_replies_owed) =
        load_message_inputs(db, caller, &active_ids, cap).await?;
    let (answered_requests, blocked_coworkers, returned_reviews) =
        load_attention_rows(db, q).await?;
    let (waits, coordination_waits) = load_wait_inputs(
        db,
        caller.session_id,
        &active_ids,
        (&active_claims, &active_reviews, &coordination),
    )
    .await?;
    let planned_assignments = queue_queries::load_planned_assignments(db, q, &projects).await?;
    let eligible_reviews = queue_queries::load_eligible_reviews(db, q, &projects).await?;
    let (suggestions, has_more) =
        load_suggestions(db, query.include_suggestions, q, &projects, offset).await?;
    let next_cursor = has_more.then(|| page.seal_offset(offset + suggestions.len() as i64)).transpose()?;
    Ok(rank::AssembleInput {
        explicit_project: query.project_id, projects, active_claims, active_reviews,
        eligible_reviews, coordination, messages, outstanding_replies, pending_replies_owed,
        answered_requests, blocked_coworkers, returned_reviews, waits, coordination_waits,
        planned_assignments, suggestions, has_more, next_cursor,
    })
}

async fn load_wait_inputs(
    db: &mut PgConnection,
    session_id: &str,
    active_ids: &[String],
    (active_claims, active_reviews, coordination): (&[Value], &[Value], &[Value]),
) -> Result<(Vec<Value>, Value), ReadError> {
    let active_tasks: Vec<String> = active_claims
        .iter()
        .chain(active_reviews)
        .filter_map(|item| item["task_id"].as_str().map(str::to_owned))
        .collect();
    let orchestrated_triages: Vec<String> = coordination
        .iter()
        .filter_map(|item| item["triage_id"].as_str().map(str::to_owned))
        .collect();
    let (coord_out, coord_in) = checklist_store_projects::waits::load_session_waits(
        db,
        active_ids,
        session_id,
        &active_tasks,
        &orchestrated_triages,
    )
    .await?;
    let waits = queue_queries::load_waits(db, session_id, active_ids, active_claims, &coord_out).await?;
    Ok((waits, json!({"outgoing": coord_out, "incoming": coord_in})))
}

async fn load_message_inputs(
    db: &mut PgConnection,
    caller: MyWorkCaller<'_>,
    active_ids: &[String],
    cap: i64,
) -> Result<(Vec<queries::UnreadMessage>, Vec<Value>, Vec<Value>), ReadError> {
    let messages = replies_queries::load_unread_messages(
        db,
        caller.session_id,
        caller.generation,
        active_ids,
        cap,
    )
    .await?;
    let outstanding =
        replies_queries::load_outstanding_replies(db, caller.session_id, active_ids, cap).await?;
    let owed = replies_queries::load_acknowledged_replies_owed(
        db,
        caller.session_id,
        caller.generation,
        active_ids,
        cap,
    )
    .await?;
    Ok((messages, outstanding, owed))
}

async fn load_attention_rows(
    db: &mut PgConnection,
    q: QueueScope<'_>,
) -> Result<(Vec<Value>, Vec<Value>, Vec<Value>), ReadError> {
    let answered = attention_queries::load_answered_requests(db, q).await?;
    let blocked = attention_queries::load_blocked_coworkers(db, q).await?;
    let returned = attention_queries::load_returned_reviews(db, q).await?;
    Ok((answered, blocked, returned))
}

async fn load_suggestions(
    db: &mut PgConnection,
    include: bool,
    q: QueueScope<'_>,
    projects: &std::collections::BTreeMap<String, queries::ProjectMeta>,
    offset: i64,
) -> Result<(Vec<Value>, bool), ReadError> {
    if !include {
        return Ok((Vec::new(), false));
    }
    queue_queries::load_eligible_suggestions(db, q, projects, offset).await
}

fn build_scope_binding(
    caller: MyWorkCaller<'_>,
    query: MyWorkQuery<'_>,
    scoped: &[(String, i64)],
    limit: u8,
) -> Value {
    json!({
        "kind": "my_work",
        "server_id": caller.identity.server_id,
        "incarnation": caller.identity.incarnation,
        "authority_epoch": caller.authority_epoch,
        "session_id": caller.session_id,
        "generation": caller.generation,
        "explicit_project_id": query.project_id,
        "projects": scoped,
        "include_suggestions": query.include_suggestions,
        "limit": limit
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
    if let Some(project) = explicit {
        if !identifier_valid(project) {
            return Err(ReadError::Rule(
                "INVALID_INPUT",
                json!({"field": "project_id", "expected": "valid project identifier"}),
            ));
        }
        let found = grants
            .iter()
            .find(|(id, _)| id == project)
            .cloned()
            .ok_or(Error::Unauthorized)?;
        return Ok(vec![found]);
    }
    Ok(grants.iter().take(MAX_PROJECTS).cloned().collect())
}
