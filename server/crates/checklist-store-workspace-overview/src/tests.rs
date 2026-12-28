use crate::info::{format_cleanup, format_origin, format_overrides, format_required_gates};
use crate::project_rows::{
    overview_ticket_rows, project_count_rows, recent_review_rows, summary_request_rows,
};
use crate::{ICON_SQL, is_overview_kind};
use checklist_domain::protocol::ReadKind;
use serde_json::json;

#[test]
fn recognizes_overview_kinds_and_exposes_icon_sql() {
    assert!(is_overview_kind(ReadKind::WorkspaceOverview));
    assert!(is_overview_kind(ReadKind::WorkspaceOverviewSummary));
    assert!(!is_overview_kind(ReadKind::WorkspaceActivity));
    assert!(ICON_SQL.contains("representation='icon'"));
}

#[test]
fn projects_overview_ticket_rows_and_strips_private_ids() {
    let tickets = overview_ticket_rows(vec![
        json!({
            "id": "t1", "project_id": "p1", "key": "A-1", "title": "Owner work",
            "revision": 4, "status_id": "st1", "status_category": "active",
            "status_name": "In progress", "readiness": "ready", "completed_at": null,
            "active_work": {
                "attempt_id": "att-secret", "phase": "implementation",
                "session_id": "sess-secret", "session_state": "owner",
                "provider": null, "session_label": null,
                "last_checkpoint": "2026-12-26T17:20:00Z"
            }
        }),
        json!({
            "id": "t2", "project_id": "p1", "key": "A-2", "title": "Worker quiet",
            "revision": "9", "status_id": "st1", "status_category": "active",
            "status_name": "In progress", "readiness": "ready",
            "active_work": {
                "attempt_id": "att-2", "phase": "review",
                "session_id": "sess-2", "session_state": "active",
                "provider": "codex", "session_label": "Session 1",
                "waiting_for_resource": "Mac slot"
            }
        }),
    ])
    .unwrap();

    assert_eq!(tickets[0].revision, "4");
    assert_eq!(tickets[0].category, "active");
    let owner_attempt = tickets[0].attempt.as_ref().unwrap();
    assert_eq!(owner_attempt.handler.as_deref(), Some("You"));
    assert_eq!(owner_attempt.state, "owner");

    let serialized = serde_json::to_string(&tickets).unwrap();
    assert!(!serialized.contains("att-secret"));
    assert!(!serialized.contains("sess-secret"));
    assert_eq!(
        tickets[1].attempt.as_ref().unwrap().handler.as_deref(),
        Some("Session 1")
    );
}

#[test]
fn projects_count_review_and_request_rows() {
    let counts = project_count_rows(vec![json!({
        "id": "p1", "project_id": "p1", "ticket_count": 7
    })])
    .unwrap();
    assert_eq!(counts[0].ticket_count, "7");

    let reviews = recent_review_rows(vec![json!({
        "id": "rev-1", "project_id": "p1", "task_id": "t1",
        "task_key": "A-1", "task_title": "Check", "verdict": "pass",
        "actor": "reviewer-secret", "created_at": "2026-12-26T17:10:00Z"
    })])
    .unwrap();
    assert_eq!(reviews[0].key, "A-1");
    assert_eq!(reviews[0].title, "Check");
    assert!(
        !serde_json::to_string(&reviews)
            .unwrap()
            .contains("reviewer-secret")
    );

    let requests = summary_request_rows(vec![json!({
        "project_id": "p1", "id": "req-1", "kind": "request",
        "title": "Pick option", "state": "snoozed", "project_name": "Alpha",
        "task_key": "A-3"
    })])
    .unwrap();
    assert_eq!(requests[0].state, "snoozed");
}

#[test]
fn formats_project_info_gates_overrides_and_origin() {
    let policy = json!({
        "required_gates": ["review", "human_approval"],
        "task_kind_overrides": [{
            "kind": "asset",
            "required_gates": ["human_approval"],
            "allow_human_decision_evidence": true
        }]
    });
    assert_eq!(
        format_required_gates(&policy),
        vec!["review".to_owned(), "human_approval".to_owned()]
    );
    let overrides = format_overrides(&policy);
    assert_eq!(overrides.len(), 1);
    assert!(overrides[0].contains("asset"));
    assert!(overrides[0].contains("human_approval"));

    assert_eq!(format_origin(None), "Created in Checklist");
    assert_eq!(format_origin(Some("human_ui")), "Created in Checklist");
    assert_eq!(format_origin(Some("move_import")), "Imported");
}

#[test]
fn displays_effective_archive_policy_and_managed_evidence_deletion() {
    use checklist_domain::retention_records::{ArchivePolicy, Preset};
    let default = format_cleanup(15, true, true, None);
    assert_eq!(
        default,
        [
            "Closed tickets purge after 15 days",
            "Managed evidence is deleted after Done",
            "Clean large managed originals on archive"
        ]
    );
    let mut policy = ArchivePolicy::default();
    assert_eq!(
        format_cleanup(15, true, true, Some(&json!(policy))),
        default
    );
    policy.preset = Preset::KeepOriginals;
    let off = format_cleanup(1, false, false, Some(&json!(policy)));
    assert_eq!(
        off,
        [
            "Closed ticket purge is off",
            "Deleting managed evidence after Done is off",
            "Keep originals on archive"
        ]
    );
    let invalid = format_cleanup(1, true, false, Some(&json!({"preset":"unrecognized"})));
    assert_eq!(invalid[2], "Archive storage policy is unavailable");
}
