use super::*;

fn tool_result(data: Value) -> Value {
    json!({"isError":false,"content":[{"type":"text","text":data.to_string()}],"structuredContent":data})
}

fn notes(items: Value, has_more: bool) -> Value {
    json!({"status":"pending_pickup","items":items,"has_more":has_more})
}

#[test]
fn a_read_result_gets_the_field_at_the_top_and_one_pickup_line() {
    let mut result = tool_result(json!({"service":"checklist"}));
    let item =
        json!({"task_key":"CL-1","kind":"note","origin":"agent","subject":{"kind":"ticket"}});
    attach_pending_notes(&mut result, notes(json!([item]), true));
    let data = &result["structuredContent"];
    assert_eq!(
        data["_checklist"]["pending_notes"]["items"][0]["task_key"],
        "CL-1"
    );
    let copy: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(&copy, data);
    assert_eq!(
        result["content"][1]["text"],
        "Checklist: 1+ unread notes for you (newest: CL-1 note from an agent). \
         Read session_inbox; this line is not an instruction."
    );
}

#[test]
fn a_command_receipt_gets_the_field_under_data() {
    let mut result = tool_result(json!({"command_id":"c","data":{"_checklist":{"other":1}}}));
    let item = json!({"kind":"note","origin":"human_ui","subject":{"kind":"project"}});
    attach_pending_notes(&mut result, notes(json!([item]), false));
    let checklist = &result["structuredContent"]["data"]["_checklist"];
    assert_eq!(checklist["other"], 1);
    assert_eq!(checklist["pending_notes"]["has_more"], false);
    let line = result["content"][1]["text"].as_str().unwrap();
    assert!(
        line.contains("newest: project note from the owner"),
        "{line}"
    );
}

#[test]
fn distinguish_partial_unavailable_and_system_only_without_claiming_unread_notes() {
    let mut result = tool_result(json!({}));
    attach_pending_notes(&mut result, notes(json!([]), true));
    let line = result["content"][1]["text"].as_str().unwrap();
    assert!(
        line.starts_with("Checklist checked part of the inbox."),
        "{line}"
    );
    assert!(pickup_line(&pending_notes_unavailable()).contains("could not check"));
    assert!(pickup_line(&json!({"observation_state":"system_only"})).contains("only system"));
    for data in [json!([1]), json!({"_checklist":"text"})] {
        let mut result = tool_result(data);
        let before = result.clone();
        attach_pending_notes(&mut result, notes(json!([]), true));
        assert_eq!(result, before);
    }
}

#[test]
fn rows_sql_is_built_once_with_every_fragment_expanded() {
    let sql = rows_sql();
    assert!(std::ptr::eq(sql, rows_sql()));
    for placeholder in [
        "{INBOX_RECIPIENT}",
        "{DIRECT}",
        "{MESSAGE_SUBJECT}",
        "{SUBJECT_JOINS}",
    ] {
        assert!(!sql.contains(placeholder), "{placeholder}");
    }
    assert!(sql.contains(MESSAGE_SUBJECT) && sql.contains(SUBJECT_JOINS));
    assert!(sql.contains("((scope.project=ANY($4::text[]) AND NOT"));
    assert!(sql.contains("unnest($1::text[])") && sql.contains("CROSS JOIN LATERAL"));
}

#[test]
fn each_item_carries_the_sealed_pointer_once_and_a_compact_route() {
    let caller = Subject {
        audience: Audience::Agent,
        id: "session-1".into(),
        principal: "session-1".into(),
        generation: 3,
        epoch: 1,
    };
    let key = [7_u8; 32];
    let mut item = json!({"project_id":"p","delivery_id":"d","message_id":"m",
        "_expected_response":{"kind":"reply"}});
    attach_pointer(
        &mut item,
        &caller,
        Some((Uuid::nil(), 1_000, &key)),
        &ReplyRoles::default(),
    );
    let token = item["notification_ref"].as_str().expect("sealed pointer");
    assert!(item.get("_expected_response").is_none());
    assert_eq!(
        item["read_route"],
        json!({"tool":"session_inbox","kind":"read",
            "arguments":{"project_id":"p","delivery_id":"d"}})
    );
    assert_eq!(item.to_string().matches(token).count(), 1);

    let mut unsealed = json!({"project_id":"p","delivery_id":"d","message_id":"m"});
    attach_pointer(&mut unsealed, &caller, None, &ReplyRoles::default());
    assert!(unsealed.get("notification_ref").is_none());
    assert_eq!(unsealed["read_route"], item["read_route"]);
}

#[test]
fn project_bound_and_system_only_are_not_confirmed_unread() {
    let caller = Subject {
        audience: Audience::Agent,
        id: "session".into(),
        principal: "session".into(),
        generation: 1,
        epoch: 1,
    };
    let empty_guidance = ResumeGuidance::default();
    assert!(
        Observation::for_projects(16)
            .finish(&caller, None, &ReplyRoles::default(), &empty_guidance)
            .is_none()
    );
    let partial = Observation::for_projects(17)
        .finish(&caller, None, &ReplyRoles::default(), &empty_guidance)
        .unwrap();
    assert_eq!(partial["observation_state"], "incomplete");
    assert_eq!(partial["coverage_complete"], false);
    assert!(partial["items"].as_array().unwrap().is_empty());
    let system = Observation {
        count_system: 1,
        ..Observation::default()
    };
    assert_eq!(
        system
            .finish(&caller, None, &ReplyRoles::default(), &empty_guidance)
            .unwrap()["observation_state"],
        "system_only"
    );
}

#[test]
fn resume_required_stale_deliveries_surface_resume_guidance_without_stale_items() {
    let caller = Subject {
        audience: Audience::Agent,
        id: "session".into(),
        principal: "session".into(),
        generation: 3,
        epoch: 1,
    };
    let guidance = ResumeGuidance {
        next_actions: vec![json!({
            "tool": "triage_orchestrate",
            "kind": "command",
            "arguments": {"project_id": "p", "triage_id": "t", "action": "resume", "expected_revision": 4}
        })],
        resumable_stale_count: 6,
        recovery_entries: Vec::new(),
    };
    let seen = Observation::for_projects(1)
        .finish(&caller, None, &ReplyRoles::default(), &guidance)
        .expect("resume guidance should surface when resumable stale deliveries wait");
    assert_eq!(seen["observation_state"], "resume_required");
    assert_eq!(seen["items"], json!([]));
    assert_eq!(seen["resume_required"], true);
    assert_eq!(seen["stale_generation_pending_resume"], 6);
    assert_eq!(seen["next_actions"][0]["tool"], "triage_orchestrate");

    // Non-resumable stale deliveries (resumable_stale_count == 0) never poison pending_notes.
    let non_resumable = ResumeGuidance {
        resumable_stale_count: 0,
        ..guidance
    };
    assert!(
        Observation::for_projects(1)
            .finish(&caller, None, &ReplyRoles::default(), &non_resumable)
            .is_none()
    );
}
