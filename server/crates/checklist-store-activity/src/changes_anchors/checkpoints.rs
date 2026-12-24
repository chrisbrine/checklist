//! Latest-checkpoint anchor lookups across task, triage, and `my_work` scopes (CL-720).

use super::{AnchorResolution, AnchorScopeInput};
use crate::changes::{
    ChangesAnchor, ChangesAnchorError, ChangesScopeTarget, ResolvedAnchorInfo, SnapshotWindow,
};
use crate::changes_cursor::format_snapshot_at;
use crate::changes_guidance::unavailable_anchor_details;
use sqlx::PgConnection;

pub(super) struct CheckpointHit {
    pub(super) seq: Option<i64>,
    pub(super) checkpoint_id: String,
    pub(super) checkpoint_at: String,
    pub(super) attempt_id: Option<String>,
}

pub(super) async fn resolve_checkpoint_anchor(
    db: &mut PgConnection,
    scope: &AnchorScopeInput<'_>,
    window: SnapshotWindow,
) -> Result<AnchorResolution, ChangesAnchorError> {
    let hit = match scope.target {
        ChangesScopeTarget::Task {
            project_id,
            task_id,
        } => find_task_checkpoint(db, project_id, task_id).await?,
        ChangesScopeTarget::Triage {
            project_id,
            triage_id,
        } => find_triage_checkpoint(db, project_id, triage_id).await?,
        ChangesScopeTarget::MyWork { session_id, .. } => {
            find_my_work_checkpoint(db, scope.my_work_projects, session_id).await?
        }
    };
    validate_checkpoint_hit(hit, scope.target, window)
}

async fn find_task_checkpoint(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<CheckpointHit>, ChangesAnchorError> {
    let row: Option<(String, String, Option<String>)> = sqlx::query_as(TASK_LATEST_CP_SQL)
        .bind(project)
        .bind(task)
        .fetch_optional(&mut *db)
        .await?;
    let Some((cp_id, cp_at, attempt_id)) = row else {
        return Ok(None);
    };
    let seq = lookup_task_cp_seq(db, project, task, &cp_id, &cp_at).await?;
    Ok(Some(CheckpointHit {
        seq,
        checkpoint_id: cp_id,
        checkpoint_at: cp_at,
        attempt_id,
    }))
}

async fn find_triage_checkpoint(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
) -> Result<Option<CheckpointHit>, ChangesAnchorError> {
    let rows: Vec<(String, String)> = sqlx::query_as(TRIAGE_CHECKPOINTS_SQL)
        .bind(project)
        .bind(triage)
        .fetch_all(&mut *db)
        .await?;
    let candidates = rows
        .into_iter()
        .map(|(orch_id, cp_at)| (project.to_owned(), triage.to_owned(), orch_id, cp_at))
        .collect();
    first_matching_triage_cp(db, candidates).await
}

async fn find_my_work_checkpoint(
    db: &mut PgConnection,
    projects: &[String],
    session: &str,
) -> Result<Option<CheckpointHit>, ChangesAnchorError> {
    if projects.is_empty() {
        return Ok(None);
    }
    let ticket_hit = find_session_ticket_cp(db, projects, session).await?;
    let triage_hit = find_session_triage_cp(db, projects, session).await?;
    Ok(pick_latest_hit(ticket_hit, triage_hit))
}

async fn find_session_ticket_cp(
    db: &mut PgConnection,
    projects: &[String],
    session: &str,
) -> Result<Option<CheckpointHit>, ChangesAnchorError> {
    let attempts: Vec<(String, String)> = sqlx::query_as(SESSION_ATTEMPTS_SQL)
        .bind(session)
        .bind(projects)
        .fetch_all(&mut *db)
        .await?;
    if attempts.is_empty() {
        return Ok(None);
    }
    let (ps, aids): (Vec<_>, Vec<_>) = attempts.into_iter().unzip();
    let row: Option<(String, String, String, Option<String>, String)> =
        sqlx::query_as(SESSION_LATEST_CP_SQL)
            .bind(&ps)
            .bind(&aids)
            .fetch_optional(&mut *db)
            .await?;
    let Some((proj, cp_id, task_id, attempt_id, cp_at)) = row else {
        return Ok(None);
    };
    let seq = lookup_task_cp_seq(db, &proj, &task_id, &cp_id, &cp_at).await?;
    Ok(Some(CheckpointHit {
        seq,
        checkpoint_id: cp_id,
        checkpoint_at: cp_at,
        attempt_id,
    }))
}

async fn find_session_triage_cp(
    db: &mut PgConnection,
    projects: &[String],
    session: &str,
) -> Result<Option<CheckpointHit>, ChangesAnchorError> {
    let candidates: Vec<(String, String, String, String)> = sqlx::query_as(SESSION_TRIAGE_CPS_SQL)
        .bind(projects)
        .bind(session)
        .fetch_all(&mut *db)
        .await?;
    first_matching_triage_cp(db, candidates).await
}

async fn lookup_task_cp_seq(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    cp_id: &str,
    cp_at: &str,
) -> Result<Option<i64>, ChangesAnchorError> {
    Ok(sqlx::query_scalar(TASK_CHECKPOINT_SEQ_SQL)
        .bind(project)
        .bind(task)
        .bind(cp_id)
        .bind(cp_at)
        .fetch_optional(&mut *db)
        .await?)
}

async fn first_matching_triage_cp(
    db: &mut PgConnection,
    candidates: Vec<(String, String, String, String)>,
) -> Result<Option<CheckpointHit>, ChangesAnchorError> {
    let mut fallback: Option<CheckpointHit> = None;
    for (proj, triage_id, orch_id, cp_at) in candidates {
        let seq: Option<i64> = sqlx::query_scalar(TRIAGE_CHECKPOINT_SEQ_SQL)
            .bind(&proj)
            .bind(&triage_id)
            .bind(&cp_at)
            .fetch_optional(&mut *db)
            .await?;
        let hit = CheckpointHit {
            seq,
            checkpoint_id: orch_id,
            checkpoint_at: cp_at,
            attempt_id: None,
        };
        if seq.is_some() {
            return Ok(Some(hit));
        }
        if fallback.is_none() {
            fallback = Some(hit);
        }
    }
    Ok(fallback)
}

pub(super) fn pick_latest_hit(
    a: Option<CheckpointHit>,
    b: Option<CheckpointHit>,
) -> Option<CheckpointHit> {
    match (a, b) {
        (Some(x), Some(y)) => {
            if y.seq.unwrap_or(-1) > x.seq.unwrap_or(-1) {
                Some(y)
            } else {
                Some(x)
            }
        }
        (x, y) => x.or(y),
    }
}

pub(super) fn validate_checkpoint_hit(
    hit: Option<CheckpointHit>,
    target: ChangesScopeTarget<'_>,
    window: SnapshotWindow,
) -> Result<AnchorResolution, ChangesAnchorError> {
    let Some(hit) = hit else {
        return Err(cp_unavailable(
            "no_checkpoint_found",
            "No durable checkpoint exists for this scope yet.",
            target,
        ));
    };
    let Some(seq) = hit
        .seq
        .filter(|&seq| seq >= window.floor && seq <= window.head)
    else {
        return Err(cp_unavailable(
            "checkpoint_outside_retained_window",
            "The latest checkpoint predates the retained event window.",
            target,
        ));
    };
    Ok(AnchorResolution {
        after_seq: seq,
        min_occurred_at: None,
        info: ResolvedAnchorInfo {
            requested: Some(ChangesAnchor::LatestCheckpoint),
            resolved: ChangesAnchor::LatestCheckpoint.as_str(),
            default_applied: false,
            snapshot_at: format_snapshot_at(window.now),
            cursor_origin: None,
            checkpoint_id: Some(hit.checkpoint_id),
            checkpoint_at: Some(hit.checkpoint_at),
            attempt_id: hit.attempt_id,
            pre_creation_project_history_excluded: false,
        },
    })
}

fn cp_unavailable(
    reason: &str,
    message: &str,
    target: ChangesScopeTarget<'_>,
) -> ChangesAnchorError {
    ChangesAnchorError::Rule(
        "ANCHOR_UNAVAILABLE",
        unavailable_anchor_details(
            ChangesAnchor::LatestCheckpoint,
            reason,
            message,
            target,
            &[
                ChangesAnchor::CurrentSnapshot,
                ChangesAnchor::BeginningOfHistory,
            ],
        ),
    )
}

const TASK_LATEST_CP_SQL: &str = include_str!("../changes_sql/anchor_task_latest_cp.sql");
const TASK_CHECKPOINT_SEQ_SQL: &str = include_str!("../changes_sql/anchor_task_checkpoint_seq.sql");
const TRIAGE_CHECKPOINTS_SQL: &str = include_str!("../changes_sql/anchor_triage_checkpoints.sql");
const TRIAGE_CHECKPOINT_SEQ_SQL: &str =
    include_str!("../changes_sql/anchor_triage_checkpoint_seq.sql");
const SESSION_ATTEMPTS_SQL: &str = include_str!("../changes_sql/anchor_session_attempts.sql");
const SESSION_LATEST_CP_SQL: &str = include_str!("../changes_sql/anchor_session_latest_cp.sql");
const SESSION_TRIAGE_CPS_SQL: &str = include_str!("../changes_sql/anchor_session_triage_cps.sql");
