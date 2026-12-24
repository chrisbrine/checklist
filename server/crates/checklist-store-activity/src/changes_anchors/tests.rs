use super::checkpoints::{CheckpointHit, pick_latest_hit, validate_checkpoint_hit};
use super::triage_checkpoints::{TriageOrchCandidate, triage_may_have_retired_checkpoint};
use super::{resolve_cursor_anchor, snapshot_resolution};
use crate::changes::{
    ChangesAnchor, ChangesAnchorError, ChangesCursorOrigin, ChangesCursorState, ChangesReadQuery,
    ChangesScopeTarget, SnapshotWindow,
};
use crate::changes_cursor::{encode_changes_cursor, format_snapshot_at};
use crate::changes_query::parse_changes_query;
use crate::{Cursor, CursorKey};
use serde_json::{Value, json};

const NOW: i64 = 1_797_800_000;
const TASK: ChangesScopeTarget<'static> = ChangesScopeTarget::Task {
    project_id: "proj-1",
    task_id: "task-dec-1",
};

fn window(floor: i64, head: i64) -> SnapshotWindow {
    SnapshotWindow {
        floor,
        head,
        epoch: 1,
        now: NOW,
    }
}

fn rule_err<T>(res: Result<T, ChangesAnchorError>, expected: &str) -> Value {
    match res {
        Ok(_) => panic!("expected refusal {expected}"),
        Err(ChangesAnchorError::Rule(code, details)) => {
            assert_eq!(code, expected, "details={details}");
            details
        }
        Err(ChangesAnchorError::Store(err)) => panic!("expected rule {expected}, got {err:?}"),
    }
}

#[test]
fn formats_utc_rfc3339_timestamps_accurately() {
    assert_eq!(format_snapshot_at(0), "1970-01-01T00:00:00Z");
    assert_eq!(format_snapshot_at(1_709_251_199), "2024-02-29T23:59:59Z");
    assert_eq!(format_snapshot_at(1_798_099_200), "2026-12-24T08:00:00Z");
}

#[test]
fn parse_query_validates_start_from_and_cursor_combinations() {
    let ok_default = parse_changes_query(ChangesReadQuery {
        project: Some("proj-1"),
        task: Some("task-1"),
        ..ChangesReadQuery::default()
    })
    .expect("cursorless ok");
    assert_eq!(ok_default.start_from, None);

    let ok_resume = parse_changes_query(ChangesReadQuery {
        project: Some("proj-1"),
        task: Some("task-1"),
        cursor: Some("opaque"),
        start_from: Some("last_resume"),
        ..ChangesReadQuery::default()
    })
    .expect("cursor with last_resume ok");
    assert_eq!(ok_resume.start_from, Some(ChangesAnchor::LastResume));

    let bad_val = rule_err(
        parse_changes_query(ChangesReadQuery {
            scope: Some("my_work"),
            start_from: Some("since_yesterday"),
            ..ChangesReadQuery::default()
        }),
        "INVALID_INPUT",
    );
    assert_eq!(bad_val["field"], "start_from");

    for incompatible in [
        "current_snapshot",
        "latest_checkpoint",
        "beginning_of_history",
    ] {
        let err = rule_err(
            parse_changes_query(ChangesReadQuery {
                project: Some("proj-1"),
                task: Some("task-1"),
                cursor: Some("opaque"),
                start_from: Some(incompatible),
                ..ChangesReadQuery::default()
            }),
            "INVALID_INPUT",
        );
        assert_eq!(err["field"], "start_from");
    }
}

#[test]
fn cursor_anchor_validates_origin_expiry_and_event_window() {
    let key = CursorKey::new(1, [19; 32]);
    let auth = json!(["srv", "inc", 1, "agent", "sess-a", 1, [["proj-1", 1]], null]);
    let w = window(10, 50);
    let q = TASK.cursor_binding(w.epoch, w.floor);
    let ctx = Cursor::new(&key, NOW, "changes_list", &auth, &q).expect("ctx");
    let tok = encode_changes_cursor(
        &ctx,
        ChangesCursorState {
            after_seq: 25,
            origin: ChangesCursorOrigin::WorkResume,
            snapshot_epoch: Some(NOW),
        },
    )
    .expect("encode");

    let ok = resolve_cursor_anchor(TASK, Some(ChangesAnchor::LastResume), &ctx, &tok, w)
        .expect("valid resume");
    assert_eq!(ok.after_seq, 25);
    assert_eq!(ok.info.resolved, "last_resume");
    assert_eq!(ok.info.cursor_origin, Some(ChangesCursorOrigin::WorkResume));

    let retired = rule_err(
        resolve_cursor_anchor(
            TASK,
            Some(ChangesAnchor::LastResume),
            &ctx,
            &tok,
            window(30, 50),
        ),
        "CURSOR_RESET",
    );
    assert_eq!(retired["reason"], "cursor_outside_event_window");

    let expired_ctx = Cursor::new(&key, NOW + 86_401, "changes_list", &auth, &q).expect("ctx");
    let expired = rule_err(
        resolve_cursor_anchor(TASK, None, &expired_ctx, &tok, w),
        "CURSOR_RESET",
    );
    assert_eq!(expired["reason"], "cursor_expired_or_invalid");
}

#[test]
fn checkpoint_validation_handles_absent_retired_and_latest_selection() {
    let w = window(10, 100);
    let absent = rule_err(validate_checkpoint_hit(None, TASK, w), "ANCHOR_UNAVAILABLE");
    assert_eq!(absent["reason"], "no_checkpoint_found");

    let old_hit = CheckpointHit {
        seq: Some(5),
        checkpoint_id: "cp-old".into(),
        checkpoint_at: "2026-10-01T00:00:00Z".into(),
        attempt_id: Some("att-0".into()),
    };
    let retired = rule_err(
        validate_checkpoint_hit(Some(old_hit), TASK, w),
        "ANCHOR_UNAVAILABLE",
    );
    assert_eq!(retired["reason"], "checkpoint_outside_retained_window");

    let cp_a = CheckpointHit {
        seq: Some(40),
        checkpoint_id: "cp-a".into(),
        checkpoint_at: "2026-12-19T10:00:00Z".into(),
        attempt_id: Some("att-1".into()),
    };
    let cp_b = CheckpointHit {
        seq: Some(72),
        checkpoint_id: "cp-b".into(),
        checkpoint_at: "2026-12-19T11:00:00Z".into(),
        attempt_id: None,
    };
    let picked = pick_latest_hit(Some(cp_a), Some(cp_b));
    let resolved = validate_checkpoint_hit(picked, TASK, w).expect("valid cp");
    assert_eq!(resolved.after_seq, 72);
    assert_eq!(resolved.info.checkpoint_id.as_deref(), Some("cp-b"));
    assert!(snapshot_resolution(None, w).info.default_applied);
}

#[test]
fn triage_retired_checkpoint_heuristic_distinguishes_fresh_and_ended_orchestrations() {
    let mk = |revision, ended| TriageOrchCandidate {
        project: "proj-1".into(),
        triage_id: "tr-1".into(),
        orch_id: "orch-1".into(),
        revision,
        ended,
        started_at: "2026-12-19T10:00:00Z".into(),
        window_end: "2026-12-19T10:10:00Z".into(),
    };
    let unpruned = window(0, 100);
    let pruned = window(20, 100);
    assert!(!triage_may_have_retired_checkpoint(&mk(1, false), pruned));
    assert!(!triage_may_have_retired_checkpoint(&mk(2, true), pruned));
    assert!(!triage_may_have_retired_checkpoint(&mk(3, true), unpruned));
    assert!(triage_may_have_retired_checkpoint(&mk(2, false), pruned));
    assert!(triage_may_have_retired_checkpoint(&mk(3, true), pruned));
}
