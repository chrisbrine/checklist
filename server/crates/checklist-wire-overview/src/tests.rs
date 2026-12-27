use crate::{
    decode_project_info, decode_workspace_overview, decode_workspace_overview_group,
    decode_workspace_summary,
};
use checklist_wire_reads::browser_selector;
use serde_json::json;

#[test]
fn decodes_overview_groups_and_rejects_denied_slice_with_leaked_rows() {
    let scope = json!({"allowed_projects": ["p1", "p2"]}).to_string();
    let ok = json!({"data": {
        "schema_version": 1, "workspace_version": 1, "surface": "overview",
        "groups": {
            "project_counts": {
                "rows": [
                    {"id": "p1", "project_id": "p1", "ticket_count": "7"},
                    {"id": "p2", "project_id": "p2", "ticket_count": "0"}
                ],
                "total": "2", "has_more": false, "next_cursor": null, "previous_cursor": null
            },
            "needs_recovery": {"available": false}
        }
    }})
    .to_string();
    assert!(decode_workspace_overview(&ok, &scope).is_ok());

    let leaked = ok.replace(
        "\"needs_recovery\":{\"available\":false}",
        "\"needs_recovery\":{\"available\":false,\"total\":\"3\"}",
    );
    assert!(decode_workspace_overview(&leaked, &scope).is_err());
}

#[test]
fn decodes_focused_group_and_summary_slices() {
    let group_scope = json!({"allowed_projects": ["p1"], "surface": "recent_reviews"}).to_string();
    let group = json!({"data": {
        "schema_version": 1, "workspace_version": 1, "surface": "recent_reviews",
        "rows": [{"project_id": "p1", "id": "r1", "task_id": "t1", "key": "A-5",
            "title": "Check", "verdict": "pass", "created_at": "2026-12-26T10:00:00Z"}],
        "total": "1", "has_more": false, "next_cursor": null, "previous_cursor": null
    }})
    .to_string();
    assert!(decode_workspace_overview_group(&group, &group_scope).is_ok());

    let sum_scope = json!({"allowed_projects": ["p1"]}).to_string();
    let summary = json!({"data": {
        "schema_version": 1,
        "tickets_page": {
            "tickets_available": false,
            "requests_available": true,
            "matched_count": "0",
            "tasks": [],
            "overview_request_count": "4",
            "overview_snoozed_count": "1",
            "overview_requests": [{
                "project_id": "p1", "id": "req1", "kind": "request",
                "title": "Choose an option", "state": "open", "project_name": "Alpha",
                "task_key": "A-3"
            }],
            "previous_cursor": null, "next_cursor": null, "has_more": false
        }
    }})
    .to_string();
    assert!(decode_workspace_summary(&summary, &sum_scope).is_ok());

    let both_denied = summary.replace("\"requests_available\":true", "\"requests_available\":false");
    assert!(decode_workspace_summary(&both_denied, &sum_scope).is_err());
}

#[test]
fn decodes_extended_project_info_and_rejects_mismatched_selector() {
    let selector = browser_selector::encode("p1").unwrap();
    let scope = json!({"project_id": "p1"}).to_string();
    let ok = json!({"data": {
        "schema_version": 1,
        "item": {
            "id": "p1", "selector": selector, "name": "Alpha", "revision": "5",
            "archived": false, "brief": "Brief", "pinned_decisions": [], "icon": null,
            "key_prefix": "AL", "symbol": "folder", "required_gates": ["review"]
        }
    }})
    .to_string();
    assert!(decode_project_info(&ok, &scope).is_ok());

    let wrong = ok.replace(&browser_selector::encode("p1").unwrap(), &browser_selector::encode("p2").unwrap());
    assert!(decode_project_info(&wrong, &scope).is_err());

    let more = json!({"data": {
        "schema_version": 1,
        "item": {
            "id": "p1", "selector": selector, "name": "Alpha", "revision": "5",
            "archived": false, "brief": "Brief", "pinned_decisions": [], "icon": null,
            "default_view": {"group_by": "status", "order_by": "priority"}
        }
    }})
    .to_string();
    assert!(decode_project_info(&more, &scope).is_ok());
    assert!(decode_project_info(&more.replace("\"status\"", "\"invalid\""), &scope).is_err());
}
