//! Database-backed anchor resolution for `changes_list` (CL-720).

mod checkpoints;
#[cfg(test)]
mod tests;
mod triage_checkpoints;

use crate::Cursor;
use crate::changes::{
    ChangesAnchor, ChangesAnchorError, ChangesScopeTarget, ParsedChangesQuery, ResolvedAnchorInfo,
    SnapshotWindow,
};
use crate::changes_cursor::{decode_changes_cursor, format_snapshot_at};
use crate::changes_guidance::{cursor_reset_details, unavailable_anchor_details};
use checklist_store_core::Error;
use sqlx::PgConnection;

/// Scope facts required to resolve an anchor without tying this crate to service types.
pub struct AnchorScopeInput<'a> {
    pub target: ChangesScopeTarget<'a>,
    pub project_id: Option<&'a str>,
    pub subject_id: &'a str,
    pub created_at: Option<&'a str>,
    pub my_work_projects: &'a [String],
}

/// Resolved start boundary and metadata for a `changes_list` page read.
pub struct AnchorResolution {
    pub after_seq: i64,
    pub min_occurred_at: Option<String>,
    pub info: ResolvedAnchorInfo,
}

/// Resolve the caller's requested anchor or continuation cursor against the current snapshot window.
pub async fn resolve_anchor(
    db: &mut PgConnection,
    scope: &AnchorScopeInput<'_>,
    parsed: &ParsedChangesQuery<'_>,
    cursor_ctx: &Cursor<'_>,
    window: SnapshotWindow,
) -> Result<AnchorResolution, ChangesAnchorError> {
    if let Some(token) = parsed.cursor {
        return resolve_cursor_anchor(scope.target, parsed.start_from, cursor_ctx, token, window);
    }
    match parsed.start_from {
        Some(ChangesAnchor::LastResume) => Err(ChangesAnchorError::Rule(
            "ANCHOR_UNAVAILABLE",
            unavailable_anchor_details(
                ChangesAnchor::LastResume,
                "missing_resume_position",
                "No retained resume cursor was supplied for start_from=\"last_resume\".",
                scope.target,
                &[
                    ChangesAnchor::CurrentSnapshot,
                    ChangesAnchor::LatestCheckpoint,
                    ChangesAnchor::BeginningOfHistory,
                ],
            ),
        )),
        Some(ChangesAnchor::LatestCheckpoint) => {
            checkpoints::resolve_checkpoint_anchor(db, scope, window).await
        }
        Some(ChangesAnchor::BeginningOfHistory) => resolve_history_anchor(db, scope, window).await,
        None | Some(ChangesAnchor::CurrentSnapshot) => {
            Ok(snapshot_resolution(parsed.start_from, window))
        }
    }
}

fn snapshot_resolution(
    requested: Option<ChangesAnchor>,
    window: SnapshotWindow,
) -> AnchorResolution {
    AnchorResolution {
        after_seq: window.head,
        min_occurred_at: None,
        info: ResolvedAnchorInfo {
            requested,
            resolved: ChangesAnchor::CurrentSnapshot.as_str(),
            default_applied: requested.is_none(),
            snapshot_at: format_snapshot_at(window.now),
            cursor_origin: None,
            checkpoint_id: None,
            checkpoint_at: None,
            attempt_id: None,
            pre_creation_project_history_excluded: false,
        },
    }
}

fn resolve_cursor_anchor(
    target: ChangesScopeTarget<'_>,
    requested: Option<ChangesAnchor>,
    cursor_ctx: &Cursor<'_>,
    token: &str,
    window: SnapshotWindow,
) -> Result<AnchorResolution, ChangesAnchorError> {
    let state = decode_changes_cursor(cursor_ctx, token).map_err(|err| match err {
        Error::CursorReset => ChangesAnchorError::Rule(
            "CURSOR_RESET",
            cursor_reset_details(target, requested, "cursor_expired_or_invalid"),
        ),
        other => other.into(),
    })?;
    if state.after_seq < window.floor || state.after_seq > window.head {
        return Err(ChangesAnchorError::Rule(
            "CURSOR_RESET",
            cursor_reset_details(target, requested, "cursor_outside_event_window"),
        ));
    }
    let resolved = if requested == Some(ChangesAnchor::LastResume) {
        ChangesAnchor::LastResume.as_str()
    } else {
        "cursor"
    };
    Ok(AnchorResolution {
        after_seq: state.after_seq,
        min_occurred_at: None,
        info: ResolvedAnchorInfo {
            requested,
            resolved,
            default_applied: false,
            snapshot_at: format_snapshot_at(window.now),
            cursor_origin: Some(state.origin),
            checkpoint_id: None,
            checkpoint_at: None,
            attempt_id: None,
            pre_creation_project_history_excluded: false,
        },
    })
}

async fn resolve_history_anchor(
    db: &mut PgConnection,
    scope: &AnchorScopeInput<'_>,
    window: SnapshotWindow,
) -> Result<AnchorResolution, ChangesAnchorError> {
    let mut after_seq = window.floor;
    let mut min_occurred_at = None;
    let mut excluded_pre_creation = false;
    if let (Some(project), Some(created_at)) = (scope.project_id, scope.created_at)
        && matches!(scope.target.mode(), "task" | "triage")
    {
        let birth: Option<i64> = sqlx::query_scalar(SUBJECT_BIRTH_SEQ_SQL)
            .bind(project)
            .bind(scope.subject_id)
            .bind(created_at)
            .fetch_optional(&mut *db)
            .await?;
        excluded_pre_creation = true;
        if let Some(seq) = birth {
            after_seq = seq.saturating_sub(1).max(window.floor);
        } else {
            min_occurred_at = Some(created_at.to_owned());
        }
    }
    Ok(AnchorResolution {
        after_seq,
        min_occurred_at,
        info: ResolvedAnchorInfo {
            requested: Some(ChangesAnchor::BeginningOfHistory),
            resolved: ChangesAnchor::BeginningOfHistory.as_str(),
            default_applied: false,
            snapshot_at: format_snapshot_at(window.now),
            cursor_origin: None,
            checkpoint_id: None,
            checkpoint_at: None,
            attempt_id: None,
            pre_creation_project_history_excluded: excluded_pre_creation,
        },
    })
}

const SUBJECT_BIRTH_SEQ_SQL: &str = include_str!("changes_sql/anchor_subject_birth_seq.sql");
