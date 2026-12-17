//! Scope validation and indexed entity resolution for `changes_list` (CL-642).

mod queries;

use super::ChangesQuery;
use queries::{collect_session_targets, collect_triage_targets, extend_task_children};
use crate::activity::Coverage;
use checklist_domain::identity::identifier_valid;
use checklist_store_core::Error;
use checklist_store_projects::{
    ReadError,
    keys::{KeyKind, resolve_id},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

const MAX_SCOPE_PROJECTS: usize = 64;

#[derive(Clone, Copy)]
pub(super) struct ParsedQuery<'a> {
    pub(super) mode: &'static str,
    pub(super) project: Option<&'a str>,
    pub(super) selector: Option<&'a str>,
    pub(super) cursor: Option<&'a str>,
    pub(super) limit: Option<i64>,
}

pub(super) struct ProjectTargets {
    pub(super) project_id: String,
    pub(super) entity_ids: Vec<String>,
    pub(super) subjects: BTreeMap<String, Value>,
}

pub(super) struct ResolvedScope {
    pub(super) mode: &'static str,
    pub(super) project_binding: Value,
    pub(super) subject_binding: Value,
    pub(super) per_project: Vec<ProjectTargets>,
    pub(super) subjects: BTreeMap<String, Value>,
    pub(super) scope_summary: Value,
    pub(super) refresh_args: Value,
}

pub(super) fn parse_query(query: ChangesQuery<'_>) -> Result<ParsedQuery<'_>, ReadError> {
    if query.task.is_some() && query.triage.is_some() {
        return Err(ReadError::Rule(
            "INVALID_INPUT",
            json!({"field": "task_id", "expected": "at most one of task_id or triage_id"}),
        ));
    }
    if let Some(project) = query.project
        && !identifier_valid(project)
    {
        return Err(ReadError::Rule(
            "INVALID_INPUT",
            json!({"field": "project_id", "expected": "valid project identifier"}),
        ));
    }
    let mode = resolve_mode(query)?;
    if matches!(mode, "task" | "triage") && query.project.is_none() {
        return Err(ReadError::Rule(
            "INVALID_INPUT",
            json!({"field": "project_id", "expected": "required for task_id or triage_id"}),
        ));
    }
    if query.limit.is_some_and(|n| n < 1) {
        return Err(ReadError::Rule(
            "INVALID_INPUT",
            json!({"field": "limit", "expected": "positive integer"}),
        ));
    }
    Ok(ParsedQuery {
        mode,
        project: query.project,
        selector: query.task.or(query.triage),
        cursor: query.cursor,
        limit: query.limit,
    })
}

fn resolve_mode(query: ChangesQuery<'_>) -> Result<&'static str, ReadError> {
    match (query.scope, query.task.is_some(), query.triage.is_some()) {
        (Some("task"), true, false) | (None, true, false) => Ok("task"),
        (Some("triage"), false, true) | (None, false, true) => Ok("triage"),
        (Some("my_work"), false, false) | (None, false, false) => Ok("my_work"),
        (Some("task"), false, _) => Err(ReadError::Rule(
            "INVALID_INPUT",
            json!({"field": "task_id", "expected": "required when scope is task"}),
        )),
        (Some("triage"), _, false) => Err(ReadError::Rule(
            "INVALID_INPUT",
            json!({"field": "triage_id", "expected": "required when scope is triage"}),
        )),
        _ => Err(ReadError::Rule(
            "INVALID_INPUT",
            json!({"field": "scope", "expected": ["task", "triage", "my_work"]}),
        )),
    }
}

pub(super) async fn resolve(
    db: &mut PgConnection,
    coverage: &Coverage,
    parsed: &ParsedQuery<'_>,
) -> Result<ResolvedScope, ReadError> {
    match parsed.mode {
        "task" => resolve_task_scope(db, coverage, parsed).await,
        "triage" => resolve_triage_scope(db, parsed).await,
        _ => resolve_my_work_scope(db, coverage, parsed).await,
    }
}

pub(super) async fn resolve_single_task(
    db: &mut PgConnection,
    project: &str,
    task_id: &str,
) -> Result<Value, ReadError> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('kind','task','id',id,'key',key,'title',title,'project_id',project_id)
         FROM checklist.tickets
         WHERE project_id=$1 AND id=$2 AND NOT purged",
    )
    .bind(project)
    .bind(task_id)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Error::NotFound.into())
}

pub(super) async fn collect_task_targets(
    db: &mut PgConnection,
    project: &str,
    task_id: &str,
    subject_row: &Value,
) -> Result<ProjectTargets, ReadError> {
    let mut ids = BTreeSet::from([project.to_owned(), task_id.to_owned()]);
    extend_task_children(db, project, &[task_id.to_owned()], &mut ids).await?;
    let mut subjects = BTreeMap::new();
    subjects.insert(task_id.to_owned(), subject_row.clone());
    Ok(ProjectTargets {
        project_id: project.to_owned(),
        entity_ids: ids.into_iter().collect(),
        subjects,
    })
}

async fn resolve_task_scope(
    db: &mut PgConnection,
    coverage: &Coverage,
    parsed: &ParsedQuery<'_>,
) -> Result<ResolvedScope, ReadError> {
    let project = parsed.project.ok_or(Error::InvalidInput)?;
    let raw = parsed.selector.ok_or(Error::InvalidInput)?;
    let task_id = resolve_id(db, project, KeyKind::Task, "task_id", raw)
        .await
        .map_err(ReadError::from)?;
    let subject: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object('kind','task','id',id,'key',key,'title',title,'project_id',project_id)
         FROM checklist.tickets
         WHERE project_id=$1 AND id=$2 AND NOT purged AND (NOT trashed OR $3)",
    )
    .bind(project)
    .bind(&task_id)
    .bind(coverage.owner())
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    let targets = collect_task_targets(db, project, &task_id, &subject).await?;
    let subjects = targets.subjects.clone();
    Ok(ResolvedScope {
        mode: "task",
        project_binding: json!(project),
        subject_binding: json!(task_id),
        per_project: vec![targets],
        subjects,
        scope_summary: json!({"mode": "task", "project_id": project, "subject": subject}),
        refresh_args: json!({"project_id": project, "task_id": task_id}),
    })
}

async fn resolve_triage_scope(
    db: &mut PgConnection,
    parsed: &ParsedQuery<'_>,
) -> Result<ResolvedScope, ReadError> {
    let project = parsed.project.ok_or(Error::InvalidInput)?;
    let raw = parsed.selector.ok_or(Error::InvalidInput)?;
    let triage_id = resolve_id(db, project, KeyKind::Triage, "triage_id", raw)
        .await
        .map_err(ReadError::from)?;
    let subject: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object('kind','triage','id',id,'key',key,'title',name,'project_id',project_id)
         FROM checklist.triages WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(&triage_id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    let targets = collect_triage_targets(db, project, &triage_id, &subject).await?;
    let subjects = targets.subjects.clone();
    Ok(ResolvedScope {
        mode: "triage",
        project_binding: json!(project),
        subject_binding: json!(triage_id),
        per_project: vec![targets],
        subjects,
        scope_summary: json!({"mode": "triage", "project_id": project, "subject": subject}),
        refresh_args: json!({"project_id": project, "triage_id": triage_id}),
    })
}

async fn resolve_my_work_scope(
    db: &mut PgConnection,
    coverage: &Coverage,
    parsed: &ParsedQuery<'_>,
) -> Result<ResolvedScope, ReadError> {
    let project_ids: Vec<String> = match parsed.project {
        Some(project) => vec![project.to_owned()],
        None => coverage
            .project_ids()
            .into_iter()
            .take(MAX_SCOPE_PROJECTS)
            .map(str::to_owned)
            .collect(),
    };
    let session = coverage.subject.issuer_id();
    let mut per_project = Vec::new();
    let mut all_subjects = BTreeMap::new();
    for project in &project_ids {
        let targets =
            collect_session_targets(db, project, session, coverage.subject.generation()).await?;
        if !targets.entity_ids.is_empty() {
            all_subjects.extend(targets.subjects.clone());
            per_project.push(targets);
        }
    }
    let mut refresh = json!({"scope": "my_work"});
    if let Some(project) = parsed.project {
        refresh["project_id"] = json!(project);
    }
    Ok(ResolvedScope {
        mode: "my_work",
        project_binding: json!(parsed.project),
        subject_binding: json!(session),
        per_project,
        subjects: all_subjects,
        scope_summary: json!({
            "mode": "my_work",
            "project_id": parsed.project,
            "project_count": project_ids.len()
        }),
        refresh_args: refresh,
    })
}
