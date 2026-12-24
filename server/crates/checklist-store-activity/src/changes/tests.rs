use super::*;
use crate::changes_cursor::{
    build_snapshot_continuation, decode_changes_cursor, mint_changes_cursor,
    unavailable_continuation,
};
use crate::changes_guidance::{
    anchor_metadata, cursor_reset_details, refresh_hint_block, unavailable_anchor_details,
};
use crate::changes_query::build_changes_reply;
use crate::{Cursor, CursorKey};
use checklist_store_core::Error;

const NOW: i64 = 1_797_800_000;
const TASK_TARGET: ChangesScopeTarget<'static> = ChangesScopeTarget::Task {
    project_id: "proj-1",
    task_id: "task-dec-1",
};
const SNAP_WINDOW: SnapshotWindow = SnapshotWindow {
    floor: 10,
    head: 250,
    epoch: 3,
    now: NOW,
};

fn test_key() -> CursorKey {
    CursorKey::new(1, [42; 32])
}

fn authority(session: &str, grant_gen: i64) -> Value {
    json!([
        "srv-1",
        "inc-1",
        1,
        "agent",
        session,
        1,
        [["proj-1", grant_gen]],
        null
    ])
}

#[test]
fn parses_all_four_explicit_anchors_and_rejects_unknown() {
    for raw in ChangesAnchor::ALL {
        let parsed = ChangesAnchor::parse(raw).expect("valid anchor");
        assert_eq!(parsed.as_str(), raw);
    }
    assert!(ChangesAnchor::parse("latest").is_none());
    assert!(ChangesAnchor::parse("").is_none());
}

#[test]
fn minted_snapshot_cursor_is_opaque_and_round_trips() {
    let key = test_key();
    let auth = authority("sess-a", 1);
    let token = mint_changes_cursor(
        &key,
        &auth,
        TASK_TARGET,
        SNAP_WINDOW,
        ChangesCursorOrigin::TaskContext,
    )
    .expect("mint");
    for secret in ["250", "proj-1", "task-dec-1", "sess-a"] {
        assert!(!token.contains(secret));
    }
    let q = TASK_TARGET.cursor_binding(SNAP_WINDOW.epoch, SNAP_WINDOW.floor);
    let ok_ctx = Cursor::new(&key, NOW + 60, "changes_list", &auth, &q).expect("ctx");
    assert_eq!(
        decode_changes_cursor(&ok_ctx, &token).expect("decode"),
        ChangesCursorState {
            after_seq: 250,
            origin: ChangesCursorOrigin::TaskContext,
            snapshot_epoch: Some(NOW),
        }
    );
}

#[test]
fn minted_snapshot_cursor_rejects_expiry_wrong_caller_grants_and_scope() {
    let key = test_key();
    let auth = authority("sess-a", 1);
    let token = mint_changes_cursor(
        &key,
        &auth,
        TASK_TARGET,
        SNAP_WINDOW,
        ChangesCursorOrigin::WorkResume,
    )
    .expect("mint");
    let q = TASK_TARGET.cursor_binding(SNAP_WINDOW.epoch, SNAP_WINDOW.floor);
    let expired = Cursor::new(&key, NOW + 86_401, "changes_list", &auth, &q).expect("ctx");
    assert!(matches!(
        decode_changes_cursor(&expired, &token),
        Err(Error::CursorReset)
    ));
    let other_caller =
        Cursor::new(&key, NOW, "changes_list", &authority("sess-b", 1), &q).expect("ctx");
    assert!(matches!(
        decode_changes_cursor(&other_caller, &token),
        Err(Error::CursorReset)
    ));
    let bumped_grant =
        Cursor::new(&key, NOW, "changes_list", &authority("sess-a", 2), &q).expect("ctx");
    assert!(matches!(
        decode_changes_cursor(&bumped_grant, &token),
        Err(Error::CursorReset)
    ));
    let other_scope = ChangesScopeTarget::MyWork {
        project_id: Some("proj-1"),
        session_id: "sess-a",
    }
    .cursor_binding(SNAP_WINDOW.epoch, SNAP_WINDOW.floor);
    let wrong_scope = Cursor::new(&key, NOW, "changes_list", &auth, &other_scope).expect("ctx");
    assert!(matches!(
        decode_changes_cursor(&wrong_scope, &token),
        Err(Error::CursorReset)
    ));
}

#[test]
fn decodes_legacy_59_char_page_cursors_for_upgrade_compatibility() {
    let key = test_key();
    let target = ChangesScopeTarget::MyWork {
        project_id: None,
        session_id: "sess-a",
    };
    let auth = authority("sess-a", 1);
    let q = target.cursor_binding(1, 0);
    let ctx = Cursor::new(&key, NOW, "changes_list", &auth, &q).expect("ctx");
    let legacy = ctx.seal(77).expect("legacy seal");
    assert_eq!(legacy.len(), 59);
    assert_eq!(
        decode_changes_cursor(&ctx, &legacy).expect("legacy decode"),
        ChangesCursorState {
            after_seq: 77,
            origin: ChangesCursorOrigin::ChangesList,
            snapshot_epoch: None,
        }
    );
}

#[test]
fn builds_continuation_blocks_without_seq() {
    let cont = build_snapshot_continuation(
        "opaque-tok".into(),
        TASK_TARGET,
        ChangesCursorOrigin::WorkResume,
        "2026-12-24T08:00:00Z",
    );
    assert_eq!(cont["available"], true);
    assert_eq!(cont["origin"], "work_resume");
    assert_eq!(cont["arguments"]["cursor"], "opaque-tok");
    assert_eq!(cont["resume_arguments"]["start_from"], "last_resume");
    assert_eq!(cont["retention"], RETENTION_MODE);
    assert!(!cont.to_string().contains("\"seq\""));

    let unavail = unavailable_continuation(
        TASK_TARGET,
        ChangesCursorOrigin::MyWork,
        "missing_capability",
    );
    assert_eq!(unavail["available"], false);
    assert!(unavail["cursor"].is_null());
    assert_eq!(unavail["retention"], RETENTION_MODE);
}

#[test]
fn builds_anchor_metadata_and_safe_refresh_guidance() {
    let missing_cp = unavailable_anchor_details(
        ChangesAnchor::LatestCheckpoint,
        "no_checkpoint_found",
        "No checkpoint exists for this ticket yet.",
        TASK_TARGET,
        &[
            ChangesAnchor::CurrentSnapshot,
            ChangesAnchor::BeginningOfHistory,
        ],
    );
    assert_eq!(missing_cp["anchor"], "latest_checkpoint");
    assert_eq!(
        missing_cp["available_anchors"],
        json!(["current_snapshot", "beginning_of_history"])
    );
    assert_eq!(
        missing_cp["safe_refresh"]["snapshot_read"]["tool"],
        "task_context"
    );
    assert_eq!(
        missing_cp["safe_refresh"]["resume_read"]["tool"],
        "work_resume"
    );

    let missing_resume = unavailable_anchor_details(
        ChangesAnchor::LastResume,
        "missing_resume_position",
        "No retained cursor supplied.",
        TASK_TARGET,
        &[ChangesAnchor::CurrentSnapshot],
    );
    assert_eq!(
        missing_resume["available_anchors"],
        json!(["current_snapshot"])
    );
    assert!(missing_resume["client_retention"].as_str().is_some());

    let reset = cursor_reset_details(
        TASK_TARGET,
        Some(ChangesAnchor::LastResume),
        "cursor_expired_or_invalid",
    );
    assert_eq!(reset["anchor"], "last_resume");
    assert_eq!(
        reset["available_anchors"],
        json!([
            "current_snapshot",
            "latest_checkpoint",
            "beginning_of_history"
        ])
    );
    assert_eq!(
        reset["safe_refresh"]["snapshot_read"]["tool"],
        "task_context"
    );
    assert!(reset["client_retention"].as_str().is_some());
}

#[test]
fn builds_compact_anchor_metadata_and_refresh_hint() {
    let meta = anchor_metadata(&ResolvedAnchorInfo {
        requested: Some(ChangesAnchor::BeginningOfHistory),
        resolved: "beginning_of_history",
        default_applied: false,
        snapshot_at: "2026-12-24T08:00:00Z".into(),
        cursor_origin: None,
        checkpoint_id: None,
        checkpoint_at: None,
        attempt_id: None,
        pre_creation_project_history_excluded: true,
    });
    assert_eq!(meta["requested"], "beginning_of_history");
    assert_eq!(meta["resolved"], "beginning_of_history");
    assert_eq!(meta["pre_creation_project_history_excluded"], true);
    assert!(meta.get("available_anchors").is_none());
    assert!(meta.get("retention").is_none());

    let hint = refresh_hint_block(TASK_TARGET);
    assert_eq!(
        hint,
        json!({
            "tool": "changes_list",
            "arguments": {
                "project_id": "proj-1",
                "task_id": "task-dec-1",
                "start_from": "current_snapshot"
            }
        })
    );
}

#[test]
fn steady_state_empty_changes_reply_fits_cl717_byte_budget() {
    let target = ChangesScopeTarget::MyWork {
        project_id: Some("project-identity"),
        session_id: "sess-a",
    };
    let cursor = mint_changes_cursor(
        &test_key(),
        &authority("sess-a", 1),
        target,
        SNAP_WINDOW,
        ChangesCursorOrigin::ChangesList,
    )
    .expect("mint");
    let info = ResolvedAnchorInfo {
        requested: None,
        resolved: "cursor",
        default_applied: false,
        snapshot_at: "2026-12-24T18:37:00Z".into(),
        cursor_origin: Some(ChangesCursorOrigin::ChangesList),
        checkpoint_id: None,
        checkpoint_at: None,
        attempt_id: None,
        pre_creation_project_history_excluded: false,
    };
    let reply = build_changes_reply(
        &json!({"mode": "my_work", "project_id": "project-identity", "project_count": 1}),
        target,
        &info,
        Vec::new(),
        (false, cursor),
    );
    let encoded_len = serde_json::to_vec(&reply).expect("serialize").len();
    assert!(
        encoded_len <= 638,
        "steady-state empty reply {encoded_len} B exceeds CL-717 638 B budget: {reply}"
    );
    assert_eq!(reply["anchor"]["resolved"], "cursor");
    assert_eq!(reply["anchor"]["cursor_origin"], "changes_list");
    assert!(reply["anchor"].get("available_anchors").is_none());
    assert!(reply["anchor"].get("retention").is_none());
    assert_eq!(
        reply["refresh_hint"],
        json!({
            "tool": "changes_list",
            "arguments": {
                "scope": "my_work",
                "project_id": "project-identity",
                "start_from": "current_snapshot"
            }
        })
    );
}
