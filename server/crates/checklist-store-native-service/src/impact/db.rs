//! Indexed PostgreSQL loaders for `work_impact_preview` (CL-726).

mod discovery;
mod hydrate;

pub(crate) use hydrate::{
    AttachmentRow, FindingRow, HydratedImpactEvidence, ManifestRow, RelationRow, ReviewRow,
    SourceCaptureRow, hydrate_evidence,
};

use super::input::ImpactQuery;
use super::paths::PathSignals;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use discovery::{
    collect_forced_ids, extend_relation_ids, extend_workflow_path_ids, load_cross_project_overlaps,
    load_expected_revisions, load_scope_tables, load_seed_task, load_triage_members,
};
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::BTreeSet;

#[derive(sqlx::FromRow)]
pub(crate) struct ProjectHeader {
    pub(crate) key_prefix: String,
    pub(crate) revision: i64,
    pub(crate) policy_revision: i64,
}

#[derive(sqlx::FromRow)]
pub(crate) struct SeedTaskRow {
    pub(crate) id: String,
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) revision: i64,
    pub(crate) acceptance_revision: i64,
}

#[derive(sqlx::FromRow)]
pub(crate) struct ExpectedRevisionRow {
    pub(crate) id: String,
    pub(crate) key: String,
    pub(crate) revision: i64,
    pub(crate) archived: bool,
}

#[derive(sqlx::FromRow)]
pub(crate) struct ActiveAttemptRow {
    pub(crate) attempt_id: String,
    pub(crate) attempt_revision: i64,
    pub(crate) task_id: String,
    pub(crate) task_key: String,
    pub(crate) phase: String,
    pub(crate) session_id: Option<String>,
    pub(crate) review_request_id: Option<String>,
    pub(crate) canonical_path: String,
    pub(crate) declared_path: String,
    pub(crate) permission: String,
    pub(crate) has_reservation: bool,
}

#[derive(sqlx::FromRow)]
pub(crate) struct CrossProjectOverlapRow {
    pub(crate) canonical_path: String,
}

#[derive(sqlx::FromRow)]
pub(crate) struct ProjectFileScopeRow {
    pub(crate) task_id: String,
    pub(crate) canonical_path: String,
    pub(crate) declared_path: String,
    pub(crate) active: bool,
}

#[derive(sqlx::FromRow)]
pub(crate) struct HistoricalScopeRow {
    pub(crate) task_id: String,
    pub(crate) canonical_path: String,
    pub(crate) declared_path: String,
}

#[derive(sqlx::FromRow)]
pub(crate) struct BatchMemberRow {
    pub(crate) batch_id: String,
    pub(crate) batch_revision: i64,
    pub(crate) triage_id: Option<String>,
    pub(crate) task_id: String,
    pub(crate) task_key: String,
    pub(crate) file_scopes: Value,
}

#[derive(sqlx::FromRow)]
pub(crate) struct OpenReviewRequestRow {
    pub(crate) review_request_id: String,
    pub(crate) review_request_revision: i64,
    pub(crate) task_id: String,
    pub(crate) task_key: String,
    pub(crate) task_revision: i64,
    pub(crate) acceptance_revision: i64,
    pub(crate) manifest_id: String,
    pub(crate) manifest_revision: i64,
    pub(crate) gate: String,
    pub(crate) state: String,
}

#[derive(sqlx::FromRow)]
pub(crate) struct CandidateTicketRow {
    pub(crate) id: String,
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) brief: String,
    pub(crate) epic_id: Option<String>,
    pub(crate) epic_key: Option<String>,
    pub(crate) kind: String,
    pub(crate) readiness: String,
    pub(crate) revision: i64,
    pub(crate) acceptance_revision: i64,
    pub(crate) current_manifest_id: Option<String>,
    pub(crate) status_name: String,
    pub(crate) status_category: String,
    pub(crate) acceptance: Value,
}

pub(crate) struct LoadedImpact {
    pub(crate) header: ProjectHeader,
    pub(crate) seed_task: Option<SeedTaskRow>,
    pub(crate) expected_revisions: Vec<ExpectedRevisionRow>,
    pub(crate) triage_members: BTreeSet<String>,
    pub(crate) active_attempts: Vec<ActiveAttemptRow>,
    pub(crate) cross_project_overlaps: Vec<CrossProjectOverlapRow>,
    pub(crate) project_file_scopes: Vec<ProjectFileScopeRow>,
    pub(crate) historical_scopes: Vec<HistoricalScopeRow>,
    pub(crate) active_batches: Vec<BatchMemberRow>,
    pub(crate) open_reviews: Vec<OpenReviewRequestRow>,
    pub(crate) tickets: Vec<CandidateTicketRow>,
    pub(crate) pool_truncated: bool,
    pub(crate) scope_truncated: bool,
    pub(crate) evidence: HydratedImpactEvidence,
}

pub(crate) async fn load_impact(
    db: &mut PgConnection,
    project: &str,
    query: &ImpactQuery,
    signals: &PathSignals,
) -> Result<LoadedImpact, ReadError> {
    let header: ProjectHeader = sqlx::query_as(include_str!("sql/project_header.sql"))
        .bind(project)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    let seed_task = load_seed_task(db, project, query.task_id.as_deref()).await?;
    let expected_revisions = load_expected_revisions(db, project, query).await?;
    let triage_members = load_triage_members(db, project, query.triage_id.as_deref()).await?;
    let cross_project_overlaps = load_cross_project_overlaps(db, project, &query.paths).await?;
    let sc = load_scope_tables(db, project).await?;
    let seed_ids = collect_forced_ids(query, &triage_members, &sc);
    let (tickets, wf_trunc, evidence) =
        load_candidates(db, project, query, signals, seed_ids).await?;
    Ok(LoadedImpact {
        header,
        seed_task,
        expected_revisions,
        triage_members,
        active_attempts: sc.active_attempts,
        cross_project_overlaps,
        project_file_scopes: sc.project_file_scopes,
        historical_scopes: sc.historical_scopes,
        active_batches: sc.active_batches,
        open_reviews: sc.open_reviews,
        pool_truncated: tickets.len() >= 200,
        scope_truncated: sc.scope_truncated || wf_trunc,
        tickets,
        evidence,
    })
}

async fn load_candidates(
    db: &mut PgConnection,
    project: &str,
    query: &ImpactQuery,
    signals: &PathSignals,
    (mut forced, mut seeds): (BTreeSet<String>, BTreeSet<String>),
) -> Result<(Vec<CandidateTicketRow>, bool, HydratedImpactEvidence), ReadError> {
    let wf_trunc =
        extend_workflow_path_ids(db, project, &query.paths, &mut forced, &mut seeds).await?;
    extend_relation_ids(db, project, &seeds, &mut forced).await?;
    let forced_vec: Vec<String> = forced.into_iter().collect();
    let tickets: Vec<CandidateTicketRow> =
        sqlx::query_as(include_str!("sql/candidate_tickets.sql"))
            .bind(project)
            .bind(query.include_completed)
            .bind(&forced_vec)
            .bind(&signals.fts_simple)
            .fetch_all(&mut *db)
            .await?;
    let task_ids: Vec<String> = tickets.iter().map(|t| t.id.clone()).collect();
    let evidence = hydrate_evidence(db, project, &task_ids).await?;
    Ok((tickets, wf_trunc, evidence))
}
