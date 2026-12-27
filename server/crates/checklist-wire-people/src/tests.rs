use crate::{decode_agent_received, decode_agents_roster, decode_workspace_activity};
use serde_json::json;

#[test]
fn decodes_activity_page_and_rejects_foreign_project_or_oversized_reason() {
    let scope = json!({"allowed_projects": ["proj-a"]}).to_string();
    let ok = json!({"data": {
        "schema_version": 1, "workspace_version": 1, "surface": "activity",
        "rows": [{"id": "e1", "project_id": "proj-a", "kind": "ticket_updated",
            "created_at": "2026-12-26T10:00:00Z", "data": {"reason": "Ready"}, "task_id": "t1"}],
        "total": "1", "has_more": false, "next_cursor": null, "previous_cursor": null
    }})
    .to_string();
    assert!(decode_workspace_activity(&ok, &scope).is_ok());

    let foreign = ok.replace("proj-a", "proj-b");
    assert!(decode_workspace_activity(&foreign, &scope).is_err());

    let long_reason = "x".repeat(257);
    let oversized = ok.replace("Ready", &long_reason);
    assert!(decode_workspace_activity(&oversized, &scope).is_err());

    let bad_total = ok.replace("\"total\":\"1\"", "\"total\":\"0\"");
    assert!(decode_workspace_activity(&bad_total, &scope).is_err());
}

#[test]
fn decodes_work_roster_and_rejects_unknown_fields_and_crossed_work() {
    let scope = json!({"allowed_projects": ["proj-a"]}).to_string();
    let ok = json!({"data": {
        "schema_version": 1, "project_id": null, "parent_id": null,
        "rows": [{
            "project_id": "proj-a", "id": "m1", "label": "Nalgrove", "session_count": "1",
            "name_source": "verified", "sessions": [{
                "id": "s1", "project_id": "proj-a", "machine_id": "m1", "label": "Session 1",
                "provider": "codex", "lifecycle": "active", "role": "worker",
                "observation": "observed", "activity": "active",
                "last_contact": "2026-12-26T10:00:00Z",
                "stated_role": {"role": "reviewer", "note": "Pass", "stated_at": "2026-12-26T09:50:00Z"},
                "work": [{"kind": "ticket", "project_id": "proj-a", "id": "t1", "key": "A-7",
                    "title": "Fix bug", "state": "review", "role": "reviewer", "since": "2026-12-26T09:55:00Z"}]
            }]
        }],
        "has_more": false, "next_cursor": null
    }})
    .to_string();
    assert!(decode_agents_roster(&ok, &scope).is_ok());

    let unknown = ok.replace("\"label\":\"Nalgrove\"", "\"label\":\"Nalgrove\",\"secret\":1");
    let stripped = decode_agents_roster(&unknown, &scope).expect("drops unknown fields");
    assert!(!stripped.contains("secret"));
    let bad_scope = json!({"allowed_projects": ["proj-a"], "secret": 1}).to_string();
    assert!(decode_agents_roster(&ok, &bad_scope).is_err());

    let foreign_work = ok.replace(
        "\"kind\":\"ticket\",\"project_id\":\"proj-a\"",
        "\"kind\":\"ticket\",\"project_id\":\"proj-b\"",
    );
    assert!(decode_agents_roster(&foreign_work, &scope).is_err());
}

#[test]
fn decodes_received_with_optional_ticket_status_and_rejects_orphan_task_meta() {
    let scope = json!({"project_id": "proj-a", "parent_id": "s1"}).to_string();
    let ok = json!({"data": {
        "schema_version": 1, "project_id": "proj-a", "parent_id": "s1",
        "rows": [{
            "id": "d:1", "project_id": "proj-a", "session_id": "s1", "task_id": "t1",
            "message_id": "m1", "sender": "You", "origin": "human_ui", "kind": "note",
            "created_at": "2026-12-26T10:00:00Z", "text_preview": "Hello", "truncated": false,
            "delivery_state": "relayed", "acknowledged_at": null,
            "task_key": "A-7", "task_title": "Fix bug", "status_category": "active"
        }],
        "has_more": false, "next_cursor": null
    }})
    .to_string();
    assert!(decode_agent_received(&ok, &scope).is_ok());

    let orphan_meta = ok.replace("\"task_id\":\"t1\"", "\"task_id\":null");
    assert!(decode_agent_received(&orphan_meta, &scope).is_err());
}
