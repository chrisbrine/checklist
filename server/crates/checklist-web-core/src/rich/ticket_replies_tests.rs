use super::*;
use serde_json::{Value, json};

pub(super) const DEMO_SCOPE: &str = r#"{"project_id":"proj-demo"}"#;
pub(super) const TASK_SCOPE: &str = r#"{"project_id":"proj-demo","parent_id":"task-1"}"#;
pub(super) const TRIAGE_SCOPE: &str = r#"{"project_id":"proj-demo","parent_id":"triage-1"}"#;
pub(super) const BATCH_SCOPE: &str = r#"{"project_id":"proj-demo","parent_id":"batch-1"}"#;
pub(super) const SUB_SCOPE: &str =
    r#"{"project_id":"proj-demo","parent_id":"task-1","object_id":"sub-1"}"#;
pub(super) const NOTE_SCOPE: &str = r#"{"project_id":"proj-demo","parent_id":"msg-1"}"#;

type Decoder = fn(&str, &str) -> Decoded;

const EXISTING_REPLIES: &[(&str, Decoder, &str, &str)] = &[
    (
        "tickets-page",
        decode_rich_tickets,
        DEMO_SCOPE,
        include_str!("../../tests/ticket-replies/tickets-page.json"),
    ),
    (
        "tickets-trash",
        decode_rich_tickets,
        DEMO_SCOPE,
        include_str!("../../tests/ticket-replies/tickets-trash.json"),
    ),
    (
        "project-more",
        crate::decode_project_detail,
        DEMO_SCOPE,
        include_str!("../../tests/ticket-replies/project-more.json"),
    ),
    (
        "triages-page",
        decode_triages,
        DEMO_SCOPE,
        include_str!("../../tests/ticket-replies/triages-page.json"),
    ),
    (
        "triage-members",
        decode_triages,
        TRIAGE_SCOPE,
        include_str!("../../tests/ticket-replies/triage-members.json"),
    ),
    (
        "epics-page",
        decode_epics,
        DEMO_SCOPE,
        include_str!("../../tests/ticket-replies/epics-page.json"),
    ),
    (
        "ticket-detail",
        decode_ticket_detail,
        TASK_SCOPE,
        include_str!("../../tests/ticket-replies/ticket-detail.json"),
    ),
    (
        "ticket-relations",
        decode_ticket_relations,
        TASK_SCOPE,
        include_str!("../../tests/ticket-replies/ticket-relations.json"),
    ),
    (
        "ticket-attempts",
        decode_ticket_attempts,
        TASK_SCOPE,
        include_str!("../../tests/ticket-replies/ticket-attempts.json"),
    ),
    (
        "ticket-review",
        decode_ticket_review,
        TASK_SCOPE,
        include_str!("../../tests/ticket-replies/ticket-review.json"),
    ),
    (
        "ticket-attachments-more",
        decode_ticket_attachments,
        TASK_SCOPE,
        include_str!("../../tests/ticket-replies/ticket-attachments-more.json"),
    ),
    (
        "ticket-history",
        decode_ticket_history,
        TASK_SCOPE,
        include_str!("../../tests/ticket-replies/ticket-history.json"),
    ),
    (
        "triage-history",
        decode_ticket_history,
        TRIAGE_SCOPE,
        include_str!("../../tests/ticket-replies/triage-history.json"),
    ),
];

const NEW_REPLIES: &[(&str, Decoder, &str, &str)] = &[
    (
        "triage-stays",
        decode_triage_stays,
        TRIAGE_SCOPE,
        include_str!("../../tests/ticket-replies/triage-stays.json"),
    ),
    (
        "triage-batches",
        decode_triage_batches,
        TRIAGE_SCOPE,
        include_str!("../../tests/ticket-replies/triage-batches.json"),
    ),
    (
        "batch-detail",
        decode_batch_detail,
        BATCH_SCOPE,
        include_str!("../../tests/ticket-replies/batch-detail.json"),
    ),
    (
        "ticket-requests",
        decode_ticket_requests,
        TASK_SCOPE,
        include_str!("../../tests/ticket-replies/ticket-requests.json"),
    ),
    (
        "ticket-health",
        decode_ticket_health,
        TASK_SCOPE,
        include_str!("../../tests/ticket-replies/ticket-health.json"),
    ),
    (
        "earlier-files",
        decode_earlier_files,
        TASK_SCOPE,
        include_str!("../../tests/ticket-replies/earlier-files.json"),
    ),
    (
        "ticket-sources",
        decode_ticket_sources,
        TASK_SCOPE,
        include_str!("../../tests/ticket-replies/ticket-sources.json"),
    ),
    (
        "submissions",
        decode_submissions,
        TASK_SCOPE,
        include_str!("../../tests/ticket-replies/submissions.json"),
    ),
    (
        "submission-detail",
        decode_submission_detail,
        SUB_SCOPE,
        include_str!("../../tests/ticket-replies/submission-detail.json"),
    ),
    (
        "note-detail",
        decode_note_detail,
        NOTE_SCOPE,
        include_str!("../../tests/ticket-replies/note-detail.json"),
    ),
    (
        "note-deliveries",
        decode_note_deliveries,
        NOTE_SCOPE,
        include_str!("../../tests/ticket-replies/note-deliveries.json"),
    ),
];

#[test]
fn all_twenty_four_example_replies_decode() {
    assert_eq!(EXISTING_REPLIES.len() + NEW_REPLIES.len(), 24);
    for &(name, decoder, scope, body) in EXISTING_REPLIES.iter().chain(NEW_REPLIES) {
        assert!(decoder(body, scope).is_ok(), "{name} failed to decode");
    }
}

#[test]
fn new_decoders_reject_foreign_project_parent_or_object_scope() {
    for &(name, decoder, scope_str, body) in NEW_REPLIES {
        let scope: Value = serde_json::from_str(scope_str).unwrap();
        for key in scope.as_object().unwrap().keys() {
            let mut wrong = scope.clone();
            wrong[key] = json!("other-id");
            assert!(
                decoder(body, &wrong.to_string()).is_err(),
                "{name} accepted wrong {key}"
            );
        }
    }
}

#[test]
fn history_requires_exact_one_parent_matching_scope() {
    let mut ticket: Value = serde_json::from_str(include_str!(
        "../../tests/ticket-replies/ticket-history.json"
    ))
    .unwrap();
    assert!(decode_ticket_history(&ticket.to_string(), TRIAGE_SCOPE).is_err());
    ticket["data"]["rows"][0]["triage_id"] = json!("triage-1");
    assert!(decode_ticket_history(&ticket.to_string(), TASK_SCOPE).is_err());
    ticket["data"]["rows"][0]["task_id"] = Value::Null;
    ticket["data"]["rows"][0]["triage_id"] = Value::Null;
    assert!(decode_ticket_history(&ticket.to_string(), TASK_SCOPE).is_err());
}

#[test]
fn older_server_omitted_optional_fields_decode_cleanly() {
    let mut detail: Value = serde_json::from_str(include_str!(
        "../../tests/ticket-replies/ticket-detail.json"
    ))
    .unwrap();
    let item = detail["data"]["item"].as_object_mut().unwrap();
    for key in [
        "step",
        "status_reason",
        "acceptance_revision",
        "earlier_keys",
        "pending_rules",
        "requirements",
    ] {
        item.remove(key);
    }
    let summary = item["summary"].as_object_mut().unwrap();
    for key in [
        "trashed",
        "status_reason",
        "waits_for",
        "waits_count",
        "waits_ids",
        "waits_more",
        "request_count",
        "file_count",
        "entered_at",
        "created_at",
        "planned_kind",
        "quiet_after",
    ] {
        summary.remove(key);
    }
    assert!(decode_ticket_detail(&detail.to_string(), TASK_SCOPE).is_ok());

    let mut batch: Value =
        serde_json::from_str(include_str!("../../tests/ticket-replies/batch-detail.json")).unwrap();
    batch["data"]["item"]["more_members"] = json!("valid_cursor_1");
    assert!(
        decode_batch_detail(
            &batch.to_string(),
            r#"{"project_id":"proj-demo","parent_id":"batch-1","part":"members"}"#,
        )
        .is_ok()
    );
}

#[test]
fn legacy_project_and_attachment_wire_bytes_do_not_grow() {
    let project = json!({
        "id": "proj-demo",
        "selector": "p1_70726f6a2d64656d6f",
        "name": "Checklist Demo",
        "revision": "7",
        "archived": false,
        "brief": "Demo",
        "pinned_decisions": [],
        "icon": null
    });
    let typed_project: Project = serde_json::from_value(project.clone()).unwrap();
    assert_eq!(
        serde_json::to_vec(&json!(typed_project)).unwrap(),
        serde_json::to_vec(&project).unwrap()
    );

    let attachment = json!({
        "id": "att-1",
        "project_id": "proj-demo",
        "task_id": "task-1",
        "version": "1",
        "sha256": "1111111111111111111111111111111111111111111111111111111111111111",
        "media_type": "image/png",
        "display_name": "shot.png",
        "preview_available": false,
        "availability": "available"
    });
    let typed_att: Attachment = serde_json::from_value(attachment.clone()).unwrap();
    assert_eq!(
        serde_json::to_vec(&json!(typed_att)).unwrap(),
        serde_json::to_vec(&attachment).unwrap()
    );
}
