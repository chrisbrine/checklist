use crate::{
    decode::{MAX_KIND_CHARS, MAX_PREVIEW_CHARS, MAX_REASON_CHARS},
    decode_agent_received, decode_agents, decode_agents_roster, decode_workspace_activity,
};
use serde_json::{Value, json};

fn work_roster_sample() -> Value {
    json!({"data": {
        "schema_version": 1, "project_id": null, "parent_id": null,
        "rows": [{
            "project_id": "proj-a", "id": "m1", "label": "Nalgrove", "session_count": "1",
            "name_source": "verified", "platform": "linux",
            "sessions": [{
                "id": "s1", "project_id": "proj-a", "machine_id": "m1", "label": "Session 1",
                "provider": "codex", "lifecycle": "current", "role": "worker",
                "observation": "observed", "activity": "active",
                "last_contact": "2026-12-26T10:00:00Z",
                "platform": "linux", "environment": "container",
                "stated_role": {"role": "reviewer", "note": "Pass", "stated_at": "2026-12-26T09:50:00Z"},
                "work": [
                    {"kind": "ticket", "project_id": "proj-a", "id": "t1", "key": "A-7",
                     "title": "Fix bug", "state": "review", "role": "reviewer", "since": "2026-12-26T09:55:00Z"},
                    {"kind": "triage", "project_id": "proj-a", "id": "tr1", "key": "A-T1",
                     "title": "Round 1", "state": "orchestrating", "role": "orchestrator", "since": "2026-12-26T09:40:00Z"}
                ]
            }]
        }],
        "has_more": false, "next_cursor": null
    }})
}

fn activity_sample() -> Value {
    json!({"data": {
        "schema_version": 1, "workspace_version": 1, "surface": "activity",
        "project_id": null,
        "rows": [{
            "id": "e1", "project_id": "proj-a", "kind": "ticket_updated",
            "created_at": "2026-12-26T10:00:00Z",
            "data": {"reason": "Ready"},
            "task_id": "t1"
        }],
        "total": "1", "has_more": false, "next_cursor": null, "previous_cursor": null
    }})
}

#[test]
fn decodes_activity_page_and_enforces_scope_bounds_and_cursors() {
    let scope = json!({"allowed_projects": ["proj-a"]}).to_string();
    let ok = activity_sample().to_string();
    assert!(decode_workspace_activity(&ok, &scope).is_ok());

    let mut large_total = activity_sample();
    large_total["data"]["total"] = json!("9007199254740993");
    large_total["data"]["has_more"] = json!(true);
    large_total["data"]["next_cursor"] = json!("next_cursor_token_1");
    large_total["data"]["previous_cursor"] = json!("prev_cursor_token_1");
    assert!(decode_workspace_activity(&large_total.to_string(), &scope).is_ok());

    // Foreign project rejected
    assert!(decode_workspace_activity(&ok.replace("proj-a", "proj-b"), &scope).is_err());

    // Oversized kind & reason rejected
    let long_kind = "k".repeat(MAX_KIND_CHARS + 1);
    assert!(decode_workspace_activity(&ok.replace("ticket_updated", &long_kind), &scope).is_err());
    let long_reason = "x".repeat(MAX_REASON_CHARS + 1);
    assert!(decode_workspace_activity(&ok.replace("Ready", &long_reason), &scope).is_err());

    // Total < rows.len(), has_more mismatch, bad previous_cursor, unknown private field rejected
    let mut bad_total = activity_sample();
    bad_total["data"]["total"] = json!("0");
    assert!(decode_workspace_activity(&bad_total.to_string(), &scope).is_err());

    let mut bad_more = activity_sample();
    bad_more["data"]["has_more"] = json!(true);
    assert!(decode_workspace_activity(&bad_more.to_string(), &scope).is_err());

    let mut bad_prev = activity_sample();
    bad_prev["data"]["previous_cursor"] = json!("bad cursor!");
    assert!(decode_workspace_activity(&bad_prev.to_string(), &scope).is_err());

    let mut leaked_seq = activity_sample();
    leaked_seq["data"]["rows"][0]["seq"] = json!(42);
    assert!(decode_workspace_activity(&leaked_seq.to_string(), &scope).is_err());

    let mut extra_parent = activity_sample();
    extra_parent["data"]["parent_id"] = Value::Null;
    assert!(decode_workspace_activity(&extra_parent.to_string(), &scope).is_err());
}

#[test]
fn decodes_work_roster_and_rejects_unknown_fields_cross_project_work_and_bad_counts() {
    let scope = json!({"allowed_projects": ["proj-a", "proj-b"]}).to_string();
    let ok = work_roster_sample().to_string();
    assert!(decode_agents_roster(&ok, &scope).is_ok());

    let mut unknown_page = work_roster_sample();
    unknown_page["data"]["issuer"] = json!("private");
    assert!(decode_agents_roster(&unknown_page.to_string(), &scope).is_err());

    let mut unknown = work_roster_sample();
    unknown["data"]["rows"][0]["secret"] = json!(1);
    assert!(decode_agents_roster(&unknown.to_string(), &scope).is_err());

    let mut nested_unknown = work_roster_sample();
    nested_unknown["data"]["rows"][0]["sessions"][0]["stated_role"]["session_revision"] = json!(1);
    assert!(decode_agents_roster(&nested_unknown.to_string(), &scope).is_err());

    // Cross-project work inside agent rejected even if proj-b is in allowed_projects
    let mut crossed = work_roster_sample();
    crossed["data"]["rows"][0]["sessions"][0]["work"][0]["project_id"] = json!("proj-b");
    assert!(decode_agents_roster(&crossed.to_string(), &scope).is_err());

    // Embedded sessions cannot exceed session_count
    let mut bad_count = work_roster_sample();
    bad_count["data"]["rows"][0]["session_count"] = json!("0");
    assert!(decode_agents_roster(&bad_count.to_string(), &scope).is_err());

    // Unobserved session must never carry last_contact
    let mut bad_contact = work_roster_sample();
    bad_contact["data"]["rows"][0]["sessions"][0]["observation"] = json!("unknown");
    assert!(decode_agents_roster(&bad_contact.to_string(), &scope).is_err());
}

#[test]
fn decodes_unlinked_unknown_computer_in_both_roster_and_direct_agents_reads() {
    let roster_scope = json!({"allowed_projects": ["proj-a"]}).to_string();
    let unknown_roster = json!({"data": {
        "schema_version": 1, "project_id": null, "parent_id": null,
        "rows": [{
            "project_id": "proj-a", "id": "unknown", "label": "Unknown computer",
            "session_count": "1", "name_source": "unknown",
            "sessions": [{
                "id": "s-unlinked", "project_id": "proj-a", "machine_id": null,
                "label": "Unlinked", "provider": "codex", "lifecycle": "current",
                "role": "worker", "observation": "unknown", "activity": "quiet"
            }]
        }],
        "has_more": false, "next_cursor": null
    }})
    .to_string();
    assert!(decode_agents_roster(&unknown_roster, &roster_scope).is_ok());

    // CL-906 calls /v1/agents?project_id=...&machine_id=unknown&view=work with machine_id="unknown"
    let agents_scope = json!({"project_id": "proj-a", "machine_id": "unknown"}).to_string();
    let unknown_agents = json!({"data": {
        "schema_version": 1, "project_id": "proj-a", "parent_id": null,
        "rows": [{
            "id": "s-unlinked", "project_id": "proj-a", "machine_id": null,
            "label": "Unlinked", "provider": "codex", "lifecycle": "current",
            "role": "worker", "observation": "unknown", "activity": "quiet"
        }],
        "has_more": false, "next_cursor": null
    }})
    .to_string();
    assert!(decode_agents(&unknown_agents, &agents_scope).is_ok());

    // A linked session must NOT pass machine_id="unknown" scope
    let mismatch = unknown_agents.replace("\"machine_id\":null", "\"machine_id\":\"m1\"");
    assert!(decode_agents(&mismatch, &agents_scope).is_err());
}

#[test]
fn decodes_received_distinct_deliveries_and_rejects_orphan_task_meta_or_bad_truncation() {
    let scope = json!({"project_id": "proj-a", "parent_id": "s1"}).to_string();
    let ok = json!({"data": {
        "schema_version": 1, "project_id": "proj-a", "parent_id": "s1",
        "rows": [
            {
                "id": "d:1", "project_id": "proj-a", "session_id": "s1", "task_id": "t1",
                "message_id": "m1", "sender": "You", "origin": "human_ui", "kind": "note",
                "created_at": "2026-12-26T10:00:00Z", "text_preview": "Hello", "truncated": false,
                "delivery_state": "relayed", "acknowledged_at": null,
                "task_key": "A-7", "task_title": "Fix bug", "status_category": "active",
                "purpose": "handoff", "action_requested": "Verify"
            },
            {
                "id": "d:2", "project_id": "proj-a", "session_id": "s1", "task_id": "t1",
                "message_id": "m1", "sender": "You", "origin": "human_ui", "kind": "note",
                "created_at": "2026-12-26T10:00:00Z", "text_preview": "a".repeat(MAX_PREVIEW_CHARS),
                "truncated": true, "delivery_state": "acknowledged",
                "acknowledged_at": "2026-12-26T10:01:00Z",
                "task_key": "A-7", "task_title": "Fix bug", "status_category": "done"
            },
            {
                "id": "d:3", "project_id": "proj-a", "session_id": "s1", "task_id": null,
                "message_id": "m2", "sender": "Checklist", "origin": "system", "kind": "note",
                "created_at": "2026-12-26T10:02:00Z", "text_preview": "No ticket", "truncated": false,
                "delivery_state": "saved_for_pickup", "acknowledged_at": null
            }
        ],
        "has_more": false, "next_cursor": null
    }})
    .to_string();
    assert!(decode_agent_received(&ok, &scope).is_ok());

    // Orphan task metadata with task_id=null rejected
    let mut orphan: Value = serde_json::from_str(&ok).unwrap();
    orphan["data"]["rows"][0]["task_id"] = Value::Null;
    assert!(decode_agent_received(&orphan.to_string(), &scope).is_err());

    // Duplicate delivery ID rejected
    let dup = ok.replace("\"id\":\"d:2\"", "\"id\":\"d:1\"");
    assert!(decode_agent_received(&dup, &scope).is_err());

    // Truncated=true with short preview rejected
    let short_trunc = ok.replace("\"truncated\":false", "\"truncated\":true");
    assert!(decode_agent_received(&short_trunc, &scope).is_err());

    // Unknown field on ReceivedWork strictly rejected (deny_unknown_fields)
    let unknown = ok.replace(
        "\"purpose\":\"handoff\"",
        "\"purpose\":\"handoff\",\"secret\":1",
    );
    assert!(decode_agent_received(&unknown, &scope).is_err());
}

#[test]
fn received_wire_order_and_unknown_field_rules_are_view_specific() {
    use checklist_wire_reads::protocol::dto::Received;
    let common = concat!(
        r#"{"id":"d","project_id":"p","session_id":"s","task_id":null,"message_id":"m","#,
        r#""sender":"You","origin":"human_ui","kind":"note","created_at":"now","#,
        r#""text_preview":"hello","truncated":false,"delivery_state":"queued","acknowledged_at":null"#,
    );
    let meta =
        r#","purpose":"handoff","action_requested":"check","expected_response_state":"open"}"#;
    let work =
        format!(r#"{common},"task_key":"A-7","task_title":"Fix","status_category":"active"{meta}"#);
    let row: crate::ReceivedWork = serde_json::from_str(&work).unwrap();
    assert_eq!(serde_json::to_string(&row).unwrap(), work);
    let base: Received = serde_json::from_str(&work).unwrap();
    assert_eq!(
        serde_json::to_string(&base).unwrap(),
        format!("{common}{meta}")
    );
    let minimal = format!("{common}}}");
    let row: crate::ReceivedWork = serde_json::from_str(&minimal).unwrap();
    assert_eq!(serde_json::to_string(&row).unwrap(), minimal);
    let extra = format!(r#"{common},"private":true}}"#);
    assert!(serde_json::from_str::<crate::ReceivedWork>(&extra).is_err());
    assert!(serde_json::from_str::<Received>(&extra).is_ok());
}
