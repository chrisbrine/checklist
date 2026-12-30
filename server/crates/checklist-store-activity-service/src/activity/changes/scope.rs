//! Indexed entity scope resolution for `changes_list` (CL-642, CL-720).

mod queries;

use super::hydrate::RecordKey;
use crate::activity::Coverage;
use checklist_store_activity::{ChangesScopeTarget, ParsedChangesQuery};
use checklist_store_core::Error;
use checklist_store_projects::{
    ReadError,
    keys::{KeyKind, resolve_id},
};
use queries::{collect_session_targets_batch, collect_triage_targets, extend_task_children};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

const MAX_SCOPE_PROJECTS: usize = 64;

pub(super) struct ProjectTargets {
    pub(super) project_id: String,
    pub(super) entity_ids: Vec<String>,
    pub(super) subjects: BTreeMap<RecordKey, Value>,
}

pub(super) struct ResolvedScope {
    pub(super) mode: &'static str,
    pub(super) project_id: Option<String>,
    pub(super) subject_id: String,
    pub(super) created_at: Option<String>,
    pub(super) per_project: Vec<ProjectTargets>,
    pub(super) subjects: BTreeMap<RecordKey, Value>,
    pub(super) scope_summary: Value,
}

impl ResolvedScope {
    pub(super) fn target(&self) -> ChangesScopeTarget<'_> {
        match self.mode {
            "task" => ChangesScopeTarget::Task {
                project_id: self.project_id.as_deref().unwrap_or_default(),
                task_id: &self.subject_id,
            },
            "triage" => ChangesScopeTarget::Triage {
                project_id: self.project_id.as_deref().unwrap_or_default(),
                triage_id: &self.subject_id,
            },
            _ => ChangesScopeTarget::MyWork {
                project_id: self.project_id.as_deref(),
                session_id: &self.subject_id,
            },
        }
    }
}

pub(super) async fn resolve(
    db: &mut PgConnection,
    coverage: &Coverage,
    parsed: &ParsedChangesQuery<'_>,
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
    subjects.insert(
        (project.to_owned(), task_id.to_owned()),
        subject_row.clone(),
    );
    Ok(ProjectTargets {
        project_id: project.to_owned(),
        entity_ids: ids.into_iter().collect(),
        subjects,
    })
}

async fn resolve_task_scope(
    db: &mut PgConnection,
    coverage: &Coverage,
    parsed: &ParsedChangesQuery<'_>,
) -> Result<ResolvedScope, ReadError> {
    let project = parsed.project.ok_or(Error::InvalidInput)?;
    let raw = parsed.selector.ok_or(Error::InvalidInput)?;
    let task_id = resolve_id(db, project, KeyKind::Task, "task_id", raw)
        .await
        .map_err(ReadError::from)?;
    let (subject, created_at): (Value, Option<String>) = sqlx::query_as(
        "SELECT jsonb_build_object('kind','task','id',id,'key',key,'title',title,'project_id',project_id),
                to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM checklist.tickets
         WHERE project_id=$1 AND id=$2 AND NOT purged AND (NOT trashed OR $3)",
    )
    .bind(project).bind(&task_id).bind(coverage.owner()).fetch_optional(&mut *db).await?.ok_or(Error::NotFound)?;
    let targets = collect_task_targets(db, project, &task_id, &subject).await?;
    let subjects = targets.subjects.clone();
    Ok(ResolvedScope {
        mode: "task",
        project_id: Some(project.to_owned()),
        subject_id: task_id,
        created_at,
        per_project: vec![targets],
        subjects,
        scope_summary: json!({"mode": "task", "project_id": project, "subject": subject}),
    })
}

async fn resolve_triage_scope(
    db: &mut PgConnection,
    parsed: &ParsedChangesQuery<'_>,
) -> Result<ResolvedScope, ReadError> {
    let (project, raw) = (
        parsed.project.ok_or(Error::InvalidInput)?,
        parsed.selector.ok_or(Error::InvalidInput)?,
    );
    let triage_id = resolve_id(db, project, KeyKind::Triage, "triage_id", raw)
        .await
        .map_err(ReadError::from)?;
    let (subject, created_at): (Value, Option<String>) = sqlx::query_as(
        "SELECT jsonb_build_object('kind','triage','id',id,'key',key,'title',name,'project_id',project_id),
                to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM checklist.triages WHERE project_id=$1 AND id=$2",
    )
    .bind(project).bind(&triage_id).fetch_optional(&mut *db).await?.ok_or(Error::NotFound)?;
    let targets = collect_triage_targets(db, project, &triage_id, &subject).await?;
    let subjects = targets.subjects.clone();
    Ok(ResolvedScope {
        mode: "triage",
        project_id: Some(project.to_owned()),
        subject_id: triage_id,
        created_at,
        per_project: vec![targets],
        subjects,
        scope_summary: json!({"mode": "triage", "project_id": project, "subject": subject}),
    })
}

async fn resolve_my_work_scope(
    db: &mut PgConnection,
    coverage: &Coverage,
    parsed: &ParsedChangesQuery<'_>,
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
    let session = coverage.subject().issuer_id();
    let per_project =
        collect_session_targets_batch(db, &project_ids, session, coverage.subject().generation())
            .await?;
    Ok(ResolvedScope {
        mode: "my_work",
        project_id: parsed.project.map(str::to_owned),
        subject_id: session.to_owned(),
        created_at: None,
        per_project,
        subjects: BTreeMap::new(),
        scope_summary: json!({"mode": "my_work", "project_id": parsed.project, "project_count": project_ids.len()}),
    })
}
