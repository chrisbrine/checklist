use super::*;

fn raw(seq: i64, kind: &str, entity: &str, payload: Value) -> RawEvent {
    RawEvent {
        seq,
        id: format!("ev-{seq}"),
        project_id: "p1".into(),
        entity_id: entity.into(),
        entity_kind: "task".into(),
        actor: "sess-1".into(),
        kind: kind.into(),
        occurred_at: format!("2026-12-17T00:00:{seq:02}Z"),
        occurred_epoch: 1_797_465_600 + seq,
        payload,
    }
}

#[test]
fn groups_consecutive_low_value_edits_without_hiding_actionable_events() {
    let subjects = BTreeMap::from([(
        ("p1".into(), "t1".into()),
        json!({"kind": "task", "id": "t1", "key": "CL-1", "title": "One"}),
    )]);
    let rows = vec![
        raw(1, "task_edited", "t1", json!({})),
        raw(2, "task_edited", "t1", json!({})),
        raw(3, "work_claimed", "t1", json!({"attempt_id": "att-1"})),
        raw(4, "task_edited", "t1", json!({})),
        raw(5, "work_checkpoint", "t1", json!({"attempt_id": "att-1"})),
        raw(
            6,
            "work_checkpoint",
            "t1",
            json!({"attempt_id": "att-1", "waiting_for_resource": "gpu"}),
        ),
    ];
    let (items, last, truncated) = build_page(
        rows,
        &subjects,
        &HydratedContext::default(),
        "sess-1",
        false,
        20,
    );
    assert!(!truncated);
    assert_eq!(last, Some((6, 1_797_465_606)));
    assert_eq!(items.len(), 4);
    assert_eq!(
        (&items[0]["category"], &items[0]["grouped_count"]),
        (&json!("edit_group"), &json!(2))
    );
    assert_eq!(
        (
            &items[1]["category"],
            &items[1]["actionable"],
            &items[1]["source_ref"]["attempt_id"]
        ),
        (&json!("ownership"), &json!(true), &json!("att-1"))
    );
    assert_eq!(
        (&items[2]["category"], &items[2]["grouped_count"]),
        (&json!("edit_group"), &json!(2))
    );
    assert_eq!(
        (&items[3]["category"], &items[3]["actionable"]),
        (&json!("blocker"), &json!(true))
    );
    assert!(!json!(items).to_string().contains("\"seq\""));
}

#[test]
fn truncates_cleanly_at_limit_and_stops_cursor_at_last_emitted_event() {
    let rows = vec![
        raw(10, "work_claimed", "t1", json!({})),
        raw(11, "work_submitted", "t1", json!({})),
        raw(12, "review_recorded", "t1", json!({})),
    ];
    let (items, last, truncated) = build_page(
        rows,
        &BTreeMap::new(),
        &HydratedContext::default(),
        "sess-1",
        false,
        2,
    );
    assert!(truncated);
    assert_eq!((items.len(), last), (2, Some((11, 1_797_465_611))));
}

#[test]
fn separates_repeated_task_and_message_ids_across_projects() {
    let mut hydrated = HydratedContext::default();
    hydrated.messages.insert(
        ("p1".into(), "m1".into()),
        MessageMeta {
            id: "m1".into(),
            origin: "human_ui".into(),
            kind: "direction".into(),
            requires_action: true,
            task_id: Some("t1".into()),
            triage_id: None,
            body_excerpt: "Alpha direction".into(),
        },
    );
    hydrated.messages.insert(
        ("p2".into(), "m1".into()),
        MessageMeta {
            id: "m1".into(),
            origin: "agent".into(),
            kind: "note".into(),
            requires_action: false,
            task_id: Some("t1".into()),
            triage_id: None,
            body_excerpt: "Beta note".into(),
        },
    );
    hydrated.tasks.insert(
        ("p1".into(), "t1".into()),
        json!({"kind": "task", "id": "t1", "key": "P1-1", "title": "Alpha", "project_id": "p1"}),
    );
    hydrated.tasks.insert(
        ("p2".into(), "t1".into()),
        json!({"kind": "task", "id": "t1", "key": "P2-1", "title": "Beta", "project_id": "p2"}),
    );
    let mut r1 = raw(20, "message_saved", "m1", json!({"task_id": "t1"}));
    r1.entity_kind = "message".into();
    let mut r2 = raw(21, "message_saved", "m1", json!({"task_id": "t1"}));
    r2.project_id = "p2".into();
    r2.entity_kind = "message".into();
    let (items, _, _) = build_page(vec![r1, r2], &BTreeMap::new(), &hydrated, "sess-1", false, 10);
    assert_eq!(items.len(), 2);
    assert_eq!((&items[0]["category"], &items[0]["subject"]["key"], &items[0]["message"]["excerpt"]), (&json!("direction"), &json!("P1-1"), &json!("Alpha direction")));
    assert_eq!((&items[1]["category"], &items[1]["subject"]["key"], &items[1]["message"]["excerpt"]), (&json!("note"), &json!("P2-1"), &json!("Beta note")));
}
