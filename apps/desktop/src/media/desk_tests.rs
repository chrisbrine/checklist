use super::{
    MediaNotice,
    desk::{RoundDesk, change_event_script, is_media_decision_command},
};
use crate::events;
use checklist_client_transport::sse::Frame;
use checklist_desktop_core::TransportReply;
use serde_json::{Value, json};
use uuid::Uuid;

fn decision_args(item_id: &str, item_rev: i64) -> Value {
    json!({
        "round_id": "r-1",
        "expected_revision": 3,
        "observed_context_token": "tok-1",
        "items": [{"item_id": item_id, "expected_revision": item_rev}],
        "disposition": "accepted",
    })
}

fn ok_reply(result: Value) -> TransportReply {
    TransportReply {
        status: 200,
        content_type: "application/json".into(),
        etag: None,
        body: Some(json!({"status": "succeeded", "result": result}).to_string()),
    }
}

#[test]
fn cross_window_round_desk_blocks_conflicting_decisions_and_allows_independent_items() {
    let mut desk = RoundDesk::default();
    let (win_a, win_b) = (Uuid::new_v4(), Uuid::new_v4());
    let (cmd_a, cmd_b, cmd_other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let args = decision_args("i-1", 2);
    assert!(is_media_decision_command("media_decide"));
    desk.acquire_command(win_a, Some("media-p"), "media_decide", cmd_a, &args)
        .unwrap();

    // Window B cannot double-submit a conflicting decision on (media-p, r-1, i-1).
    let conflict = desk
        .acquire_command(
            win_b,
            Some("media-p"),
            "media_adopt_suggestion",
            cmd_b,
            &args,
        )
        .unwrap_err();
    assert_eq!(conflict.status, 409);
    let body: Value = serde_json::from_str(conflict.body.as_deref().unwrap()).unwrap();
    assert_eq!(body["command_outcome"], "rejected");
    assert_eq!(body["error"]["code"], "MEDIA_DECISION_IN_FLIGHT");
    assert_eq!(body["command_id"], cmd_b.to_string());

    // An independent item in the same round proceeds concurrently and broadcasts.
    let other_args = decision_args("i-2", 1);
    desk.acquire_command(
        win_b,
        Some("media-p"),
        "media_decide",
        cmd_other,
        &other_args,
    )
    .unwrap();
    let notice = desk
        .finish_command(cmd_other, Some(&ok_reply(json!({}))))
        .unwrap();
    assert_eq!(notice.project, "media-p");
    assert_eq!(notice.source, Some(win_b));
}

#[test]
fn pending_decision_blocks_new_commands_but_allows_exact_retry() {
    let mut desk = RoundDesk::default();
    let (win_a, win_b) = (Uuid::new_v4(), Uuid::new_v4());
    let (cmd_a, cmd_b) = (Uuid::new_v4(), Uuid::new_v4());
    let args = decision_args("i-1", 2);
    desk.acquire_command(win_a, Some("media-p"), "media_decide", cmd_a, &args)
        .unwrap();

    // Network loss leaves cmd_a pending: blocks cmd_b & mutated cmd_a, allows exact retry.
    assert!(desk.finish_command(cmd_a, None).is_none());
    assert!(
        desk.acquire_command(win_b, Some("media-p"), "media_decide", cmd_b, &args)
            .is_err()
    );
    let changed =
        json!({"round_id": "r-1", "items": [{"item_id": "i-1"}], "disposition": "needs_look"});
    assert!(
        desk.acquire_command(win_a, Some("media-p"), "media_decide", cmd_a, &changed)
            .is_err()
    );
    desk.acquire_command(win_a, Some("media-p"), "media_decide", cmd_a, &args)
        .unwrap();
    assert_eq!(desk.pending_count(), 1);
}

#[test]
fn round_desk_settles_only_on_authoritative_receipt() {
    let mut desk = RoundDesk::default();
    let (win_a, win_b, cmd) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let args = decision_args("i-1", 2);
    desk.acquire_command(win_a, Some("media-p"), "media_decide", cmd, &args)
        .unwrap();
    assert!(desk.finish_command(cmd, None).is_none());

    let receipt_path = format!("/v1/commands/{cmd}?project_id=media-p");
    let absent = json!({
        "error": {"code": "NOT_FOUND"},
        "reconciliation": {"outcome": "unavailable", "stop_condition": {"reason": "not_found"}}
    })
    .to_string();
    assert!(
        desk.observe_read(win_b, &receipt_path, 404, Some(&absent))
            .is_none()
    );
    assert!(
        desk.observe_read(win_b, &receipt_path, 502, Some(&absent))
            .is_none()
    );
    assert_eq!(desk.pending_count(), 1);

    let header_path = "/v1/queries/media_round_header?project_id=media-p&round_id=r-1";
    let gone = json!({"error": {"code": "NOT_FOUND"}}).to_string();
    assert!(
        desk.observe_read(win_b, header_path, 404, Some(&gone))
            .is_none()
    );
    let notice = desk
        .observe_read(win_b, &receipt_path, 404, Some(&absent))
        .unwrap();
    assert_eq!(
        notice,
        MediaNotice {
            project: "media-p".into(),
            round_id: "r-1".into(),
            source: Some(win_b),
        }
    );
    assert_eq!(desk.pending_count(), 0);

    let cmd2 = Uuid::new_v4();
    desk.acquire_command(win_a, Some("media-p"), "media_decide", cmd2, &args)
        .unwrap();
    assert!(desk.finish_command(cmd2, None).is_none());
    let expired = json!({
        "error": {"code": "COMMAND_RESULT_EXPIRED"},
        "reconciliation": {"command_id": cmd2, "project_id": "media-p", "method": "media_decide", "outcome": "expired"}
    })
    .to_string();
    let path2 = format!("/v1/commands/{cmd2}?project_id=media-p");
    assert!(
        desk.observe_read(win_b, &path2, 410, Some(&expired))
            .is_some()
    );
    assert_eq!(desk.pending_count(), 0);
}

#[test]
fn round_desk_tracks_bulk_group_chunks_across_windows() {
    let mut desk = RoundDesk::default();
    let (win_a, win_b, prep, chunk_cmd) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let bulk_args = json!({"round_id": "r-1", "items": [{"item_id": "i-1"}, {"item_id": "i-2"}]});
    desk.acquire_command(
        win_a,
        Some("media-p"),
        "media_bulk_prepare",
        prep,
        &bulk_args,
    )
    .unwrap();
    let prep_result = json!({
        "id": "op-1", "project_id": "media-p", "round_id": "r-1",
        "chunk_results": [{"id": "c-1", "command_id": chunk_cmd, "state": "uncommitted",
            "items": [{"item_id": "i-1"}, {"item_id": "i-2"}]}]
    });
    assert!(
        desk.finish_command(prep, Some(&ok_reply(prep_result)))
            .is_some()
    );
    let apply_args = json!({"operation_id": "op-1", "chunk_id": "c-1"});
    desk.acquire_command(
        win_a,
        Some("media-p"),
        "media_bulk_apply",
        chunk_cmd,
        &apply_args,
    )
    .unwrap();
    let single_i2 = json!({"round_id": "r-1", "items": [{"item_id": "i-2"}]});
    assert!(
        desk.acquire_command(
            win_b,
            Some("media-p"),
            "media_decide",
            Uuid::new_v4(),
            &single_i2
        )
        .is_err()
    );
}

#[test]
fn change_event_script_and_sse_filter_are_scoped_and_sanitized() {
    let script = change_event_script("project-one").unwrap();
    assert!(script.contains("checklistChange"));
    assert!(script.contains("project-one"));
    assert!(change_event_script("../bad").is_err());

    let mut media_frame = Frame::default();
    media_frame.event = "change".into();
    media_frame.data =
        json!({"project_id": "media-p", "entity_kind": "media_round", "entity_id": "r-1"})
            .to_string();
    assert_eq!(
        events::media_change_project(&media_frame),
        Some(("media-p".into(), "r-1".into()))
    );

    let mut policy_frame = Frame::default();
    policy_frame.event = "change".into();
    policy_frame.data =
        json!({"project_id": "media-p", "entity_kind": "policy", "entity_id": "pol-1"}).to_string();
    assert_eq!(events::media_change_project(&policy_frame), None);
}

#[test]
fn non_definitive_and_unknown_4xx_replies_keep_round_desk_locked() {
    let mut desk = RoundDesk::default();
    let (win, cmd) = (Uuid::new_v4(), Uuid::new_v4());
    let args = decision_args("i-1", 2);
    desk.acquire_command(win, Some("media-p"), "media_decide", cmd, &args)
        .unwrap();

    for (status, body) in [
        (
            409,
            json!({"command_outcome": "unknown", "error": {"code": "OPERATION_INTERRUPTED"}}),
        ),
        (
            409,
            json!({"command_outcome": "unknown", "error": {"code": "REVISION_CONFLICT"}}),
        ),
        (
            401,
            json!({"command_outcome": "rejected", "error": {"code": "UNAUTHORIZED"}}),
        ),
        (
            403,
            json!({"command_outcome": "rejected", "error": {"code": "FORBIDDEN"}}),
        ),
        (409, json!({"error": {"code": "UNRECOGNIZED_4XX"}})),
    ] {
        let reply = TransportReply {
            status,
            content_type: "application/json".into(),
            etag: None,
            body: Some(body.to_string()),
        };
        assert!(desk.finish_command(cmd, Some(&reply)).is_none());
        assert_eq!(desk.pending_count(), 1);
    }

    // Explicit rejected outcome settles lock and broadcasts.
    let rejected = TransportReply {
        status: 409,
        content_type: "application/json".into(),
        etag: None,
        body: Some(
            json!({"command_outcome": "rejected", "error": {"code": "MEDIA_NOT_INSPECTED"}})
                .to_string(),
        ),
    };
    assert!(desk.finish_command(cmd, Some(&rejected)).is_some());
    assert_eq!(desk.pending_count(), 0);

    // 410 COMMAND_RESULT_EXPIRED also settles lock cleanly.
    let cmd2 = Uuid::new_v4();
    desk.acquire_command(win, Some("media-p"), "media_decide", cmd2, &args)
        .unwrap();
    let expired = TransportReply {
        status: 410,
        content_type: "application/json".into(),
        etag: None,
        body: Some(json!({"error": {"code": "COMMAND_RESULT_EXPIRED"}}).to_string()),
    };
    assert!(desk.finish_command(cmd2, Some(&expired)).is_some());
    assert_eq!(desk.pending_count(), 0);
}
