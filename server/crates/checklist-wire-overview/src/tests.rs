use crate::{
    GroupPage, ProjectCountRow, decode_project_info, decode_workspace_overview,
    decode_workspace_overview_group, decode_workspace_summary,
};
use checklist_wire_reads::browser_selector;
use checklist_wire_reads::protocol::MAX_PROJECTS;
use serde_json::json;

#[test]
fn decodes_overview_groups_and_rejects_denied_slice_with_leaked_data() {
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
            "needs_active": {
                "rows": [{
                    "project_id": "p1", "id": "t9", "key": "A-9", "title": "Work",
                    "revision": "4", "status_id": "st1", "category": "active",
                    "status_name": "In progress", "readiness": "ready",
                    "attempt": {
                        "phase": "implementation", "handler": "Session 1",
                        "provider": "codex", "state": "active",
                        "last_checkpoint": "2026-12-26T17:20:00Z"
                    }
                }],
                "total": "1", "has_more": false, "next_cursor": null, "previous_cursor": null
            },
            "needs_recovery": {"available": false}
        }
    }})
    .to_string();
    assert!(decode_workspace_overview(&ok, &scope).is_ok());

    let leaked_total = ok.replace(
        "\"needs_recovery\":{\"available\":false}",
        "\"needs_recovery\":{\"available\":false,\"total\":\"3\"}",
    );
    assert!(decode_workspace_overview(&leaked_total, &scope).is_err());

    let bad_state = ok.replace("\"state\":\"active\"", "\"state\":\"bogus\"");
    assert!(decode_workspace_overview(&bad_state, &scope).is_err());

    let foreign = ok.replace("\"project_id\":\"p2\"", "\"project_id\":\"hidden\"");
    assert!(decode_workspace_overview(&foreign, &scope).is_err());
}

#[test]
fn group_page_builders_serialize_without_leaked_fields() {
    let denied = serde_json::to_value(GroupPage::<ProjectCountRow>::unavailable()).unwrap();
    assert_eq!(denied, json!({"available": false}));

    let preview = serde_json::to_value(GroupPage::preview(
        vec![ProjectCountRow {
            id: "p1".into(),
            project_id: "p1".into(),
            ticket_count: "7".into(),
        }],
        2,
        Some("cur_next".into()),
    ))
    .unwrap();
    assert_eq!(preview["has_more"], json!(true));
    assert_eq!(preview["next_cursor"], json!("cur_next"));
    assert!(preview.get("available").is_none());

    let focused = serde_json::to_value(GroupPage::focused(
        "project_counts",
        vec![ProjectCountRow {
            id: "p1".into(),
            project_id: "p1".into(),
            ticket_count: "7".into(),
        }],
        1,
        None,
        Some("cur_prev".into()),
    ))
    .unwrap();
    assert_eq!(focused["schema_version"], json!(1));
    assert_eq!(focused["workspace_version"], json!(1));
    assert_eq!(focused["surface"], json!("project_counts"));
    assert_eq!(focused["has_more"], json!(false));
    assert_eq!(focused["previous_cursor"], json!("cur_prev"));
}

#[test]
fn decodes_focused_group_and_rejects_mismatched_surface_or_paging() {
    let scope = json!({"allowed_projects": ["p1"], "surface": "recent_reviews"}).to_string();
    let group = json!({"data": {
        "schema_version": 1, "workspace_version": 1, "surface": "recent_reviews",
        "rows": [{"project_id": "p1", "id": "r1", "task_id": "t1", "key": "A-5",
            "title": "Check", "verdict": "pass", "created_at": "2026-12-26T10:00:00Z"}],
        "total": "1", "has_more": false, "next_cursor": null, "previous_cursor": null
    }})
    .to_string();
    assert!(decode_workspace_overview_group(&group, &scope).is_ok());

    let wrong_surface = json!({"allowed_projects": ["p1"], "surface": "needs_pickup"}).to_string();
    assert!(decode_workspace_overview_group(&group, &wrong_surface).is_err());

    let missing_surface = json!({"allowed_projects": ["p1"]}).to_string();
    assert!(decode_workspace_overview_group(&group, &missing_surface).is_err());

    let mismatched_paging = group.replace("\"has_more\":false", "\"has_more\":true");
    assert!(decode_workspace_overview_group(&mismatched_paging, &scope).is_err());
}

#[test]
fn decodes_summary_slices_and_validates_snoozed_bounds() {
    let scope = json!({"allowed_projects": ["p1"]}).to_string();
    let summary = json!({"data": {
        "schema_version": 1,
        "tickets_page": {
            "tickets_available": false,
            "requests_available": true,
            "matched_count": "0",
            "tasks": [],
            "overview_request_count": "4",
            "overview_snoozed_count": "1",
            "overview_actionable_count": "3",
            "overview_requests": [{
                "project_id": "p1", "id": "req1", "kind": "request",
                "title": "Choose an option", "state": "open", "project_name": "Alpha"
            }],
            "previous_cursor": null, "next_cursor": null, "has_more": false
        }
    }})
    .to_string();
    assert!(decode_workspace_summary(&summary, &scope).is_ok());

    let mut leaked_key: serde_json::Value = serde_json::from_str(&summary).unwrap();
    leaked_key["data"]["tickets_page"]["overview_requests"][0]["task_key"] = json!("A-3");
    assert!(decode_workspace_summary(&leaked_key.to_string(), &scope).is_err());

    let impossible_snoozed = summary.replace(
        "\"overview_snoozed_count\":\"1\"",
        "\"overview_snoozed_count\":\"5\"",
    );
    assert!(decode_workspace_summary(&impossible_snoozed, &scope).is_err());

    let impossible_sum = summary.replace(
        "\"overview_actionable_count\":\"3\"",
        "\"overview_actionable_count\":\"4\"",
    );
    assert!(decode_workspace_summary(&impossible_sum, &scope).is_err());

    let both_denied = summary.replace(
        "\"requests_available\":true",
        "\"requests_available\":false",
    );
    assert!(decode_workspace_summary(&both_denied, &scope).is_err());

    let leaked_snoozed = json!({"data": {
        "schema_version": 1,
        "tickets_page": {
            "tickets_available": true,
            "requests_available": false,
            "matched_count": "0",
            "tasks": [],
            "overview_request_count": "0",
            "overview_snoozed_count": "1",
            "overview_requests": [],
            "previous_cursor": null, "next_cursor": null, "has_more": false
        }
    }})
    .to_string();
    assert!(decode_workspace_summary(&leaked_snoozed, &scope).is_err());
}

#[test]
fn decodes_project_info_variants_and_enforces_mutual_exclusivity() {
    let selector = browser_selector::encode("p1").unwrap();
    let scope = json!({"project_id": "p1"}).to_string();
    let info = json!({"data": {
        "schema_version": 1,
        "item": {
            "id": "p1", "selector": selector, "name": "Alpha", "revision": "5",
            "archived": false, "brief": "Brief", "pinned_decisions": [], "icon": null,
            "key_prefix": "AL", "symbol": "moon.stars", "origin": "Created in Checklist",
            "workspace_label": "Alpha workspace",
            "required_gates": ["review"], "overrides": [],
            "cleanup": ["Closed tickets purge after 30 days"]
        }
    }})
    .to_string();
    assert!(decode_project_info(&info, &scope).is_ok());

    let more = json!({"data": {
        "schema_version": 1,
        "item": {
            "id": "p1", "selector": selector, "name": "Alpha", "revision": "5",
            "archived": false, "brief": "Brief", "pinned_decisions": [], "icon": null,
            "default_view": {"group_by": "status", "order_by": "manual"}
        }
    }})
    .to_string();
    assert!(decode_project_info(&more, &scope).is_ok());

    let mut combined: serde_json::Value = serde_json::from_str(&more).unwrap();
    combined["data"]["item"]["key_prefix"] = json!("AL");
    assert!(decode_project_info(&combined.to_string(), &scope).is_err());
    combined["data"]["item"]["default_view"]["group_by"] = json!("invalid");
    combined["data"]["item"]
        .as_object_mut()
        .unwrap()
        .remove("key_prefix");
    assert!(decode_project_info(&combined.to_string(), &scope).is_err());

    let wrong = info.replace(
        &browser_selector::encode("p1").unwrap(),
        &browser_selector::encode("p2").unwrap(),
    );
    assert!(decode_project_info(&wrong, &scope).is_err());
}

#[test]
fn enforces_2048_project_scope_bound() {
    let max_ids: Vec<String> = (0..MAX_PROJECTS).map(|i| format!("p-{i:04}")).collect();
    let scope_ok = json!({"allowed_projects": max_ids}).to_string();
    let empty_overview = json!({"data": {
        "schema_version": 1, "workspace_version": 1, "surface": "overview",
        "groups": {}
    }})
    .to_string();
    assert!(decode_workspace_overview(&empty_overview, &scope_ok).is_ok());

    let over_ids: Vec<String> = (0..=MAX_PROJECTS).map(|i| format!("p-{i:04}")).collect();
    let scope_over = json!({"allowed_projects": over_ids}).to_string();
    assert!(decode_workspace_overview(&empty_overview, &scope_over).is_err());
}
