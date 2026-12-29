use super::*;

fn limit(value: Value) -> Result<Option<u64>, QueryError> {
    InboxQuery::parse(&json!({"limit": value})).map(|query| query.and_then(|q| q.limit))
}

#[test]
fn every_schema_valid_limit_selects_a_page() {
    assert_eq!(limit(json!(1)).unwrap(), Some(1));
    assert_eq!(limit(json!(1.0)).unwrap(), Some(1));
    assert_eq!(limit(serde_json::from_str("-0").unwrap()).unwrap(), Some(0));
    assert_eq!(limit(json!(-0.0)).unwrap(), Some(0));
    assert_eq!(limit(json!(1e30)).unwrap(), Some(u64::MAX));
    assert!(InboxQuery::parse(&json!({})).unwrap().is_none());
    for refused in [json!(1.5), json!(-1), json!("1"), json!(true)] {
        assert!(matches!(
            limit(refused),
            Err(("INVALID_INPUT", details)) if details["field"] == "limit"
        ));
    }
}

#[test]
fn parses_actionable_filters_and_exact_pointer_selectors() {
    let actionable_args = json!({
        "view": "actionable",
        "task_id": "CL-646",
        "action_types": ["unread", "expects_reply", "blocker"],
        "since_cursor": "cursor-token"
    });
    let query = InboxQuery::parse(&actionable_args).unwrap().unwrap();
    assert_eq!(query.view, Some(InboxView::Actionable));
    assert_eq!(query.task_id, Some("CL-646"));
    assert_eq!(
        query.action_types.as_deref(),
        Some(&["unread".into(), "expects_reply".into(), "blocker".into()][..])
    );
    assert!(query.uses_actionable_view());
    assert!(!query.is_exact_pointer());

    let exact_args = json!({"notification_ref": "opaque-ref"});
    let exact = InboxQuery::parse(&exact_args).unwrap().unwrap();
    assert!(exact.is_exact_pointer());

    assert!(matches!(
        InboxQuery::parse(&json!({"view": "bogus"})),
        Err(("INVALID_INPUT", details)) if details["field"] == "view"
    ));
    assert!(matches!(
        InboxQuery::parse(&json!({"action_types": ["not_real"]})),
        Err(("INVALID_INPUT", details)) if details["field"] == "action_types"
    ));
}
