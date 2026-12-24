//! Triage orchestration checkpoint lookup across active, ended, and fenced rows (CL-720).

use super::checkpoints::{CheckpointHit, pick_latest_hit};
use crate::changes::{ChangesAnchorError, SnapshotWindow};
use sqlx::PgConnection;

pub(super) struct TriageOrchCandidate {
    pub(super) project: String,
    pub(super) triage_id: String,
    pub(super) orch_id: String,
    pub(super) revision: i64,
    pub(super) ended: bool,
    pub(super) started_at: String,
    pub(super) window_end: String,
}

pub(super) async fn find_triage_checkpoint(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
    window: SnapshotWindow,
) -> Result<Option<CheckpointHit>, ChangesAnchorError> {
    let rows: Vec<(String, i64, bool, String, String)> = sqlx::query_as(TRIAGE_CHECKPOINTS_SQL)
        .bind(project)
        .bind(triage)
        .fetch_all(&mut *db)
        .await?;
    let candidates = rows
        .into_iter()
        .map(
            |(orch_id, revision, ended, started_at, window_end)| TriageOrchCandidate {
                project: project.to_owned(),
                triage_id: triage.to_owned(),
                orch_id,
                revision,
                ended,
                started_at,
                window_end,
            },
        )
        .collect();
    select_triage_cp(db, candidates, window, true).await
}

pub(super) async fn find_session_triage_cp(
    db: &mut PgConnection,
    projects: &[String],
    session: &str,
    window: SnapshotWindow,
) -> Result<Option<CheckpointHit>, ChangesAnchorError> {
    type Row = (String, String, String, i64, bool, String, String);
    let rows: Vec<Row> = sqlx::query_as(SESSION_TRIAGE_CPS_SQL)
        .bind(projects)
        .bind(session)
        .fetch_all(&mut *db)
        .await?;
    let candidates = rows
        .into_iter()
        .map(
            |(project, triage_id, orch_id, revision, ended, started_at, window_end)| {
                TriageOrchCandidate {
                    project,
                    triage_id,
                    orch_id,
                    revision,
                    ended,
                    started_at,
                    window_end,
                }
            },
        )
        .collect();
    select_triage_cp(db, candidates, window, false).await
}

pub(super) fn triage_may_have_retired_checkpoint(
    candidate: &TriageOrchCandidate,
    window: SnapshotWindow,
) -> bool {
    let min_rev = if candidate.ended { 3 } else { 2 };
    window.floor > 0 && candidate.revision >= min_rev
}

async fn select_triage_cp(
    db: &mut PgConnection,
    candidates: Vec<TriageOrchCandidate>,
    window: SnapshotWindow,
    stop_at_first: bool,
) -> Result<Option<CheckpointHit>, ChangesAnchorError> {
    let mut best: Option<CheckpointHit> = None;
    let mut retired: Option<CheckpointHit> = None;
    for c in candidates {
        let Some(hit) = query_triage_cp_event(db, &c).await? else {
            retired = retired.or_else(|| retired_fallback(c, window));
            continue;
        };
        best = pick_latest_hit(best, Some(hit));
        if stop_at_first {
            return Ok(best);
        }
    }
    Ok(best.or(retired))
}

fn retired_fallback(c: TriageOrchCandidate, window: SnapshotWindow) -> Option<CheckpointHit> {
    triage_may_have_retired_checkpoint(&c, window).then_some(CheckpointHit {
        seq: None,
        checkpoint_id: c.orch_id,
        checkpoint_at: c.window_end,
        attempt_id: None,
    })
}

async fn query_triage_cp_event(
    db: &mut PgConnection,
    c: &TriageOrchCandidate,
) -> Result<Option<CheckpointHit>, ChangesAnchorError> {
    let row: Option<(i64, String, String)> = sqlx::query_as(TRIAGE_CHECKPOINT_SEQ_SQL)
        .bind(&c.project)
        .bind(&c.triage_id)
        .bind(&c.orch_id)
        .bind(&c.started_at)
        .bind(&c.window_end)
        .fetch_optional(&mut *db)
        .await?;
    Ok(row.map(|(seq, ev_at, orch_id)| CheckpointHit {
        seq: Some(seq),
        checkpoint_id: orch_id,
        checkpoint_at: ev_at,
        attempt_id: None,
    }))
}

const TRIAGE_CHECKPOINTS_SQL: &str = include_str!("../changes_sql/anchor_triage_checkpoints.sql");
const TRIAGE_CHECKPOINT_SEQ_SQL: &str =
    include_str!("../changes_sql/anchor_triage_checkpoint_seq.sql");
const SESSION_TRIAGE_CPS_SQL: &str = include_str!("../changes_sql/anchor_session_triage_cps.sql");
