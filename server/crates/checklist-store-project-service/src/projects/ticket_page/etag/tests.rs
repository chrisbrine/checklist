use super::*;

fn cache(
    data: &Value,
    generation: i64,
    cursor: Option<&str>,
    fence: &str,
    previous: &Value,
) -> Value {
    let mut result = data.clone();
    let input = Input {
        http_summary: Some(previous.as_str().unwrap_or_default().to_owned()),
        cursor: cursor.map(str::to_owned),
        ..Input::default()
    };
    let state = ReadState {
        owner: true,
        grants: &[],
        binding: json!([generation]),
        key: &[],
    };
    tag_response(&mut result, &input, &state, Some("project"), fence).unwrap();
    result["_http_ticket_etag"].clone()
}

#[test]
fn reply_tag_binds_scope_query_cursor_and_content_but_reuses_the_previous_representation() {
    let first = json!({"tasks":[],"next_cursor":"mint-one"});
    let repeat = json!({"tasks":[],"next_cursor":"mint-two"});
    let initial = cache(&first, 1, Some("cursor"), "scope-query-fence", &Value::Null);
    let fresh = cache(
        &repeat,
        1,
        Some("cursor"),
        "scope-query-fence",
        &Value::Null,
    );
    assert_ne!(fresh, initial);
    let reused = cache(&repeat, 1, Some("cursor"), "scope-query-fence", &initial);
    assert_eq!(reused, initial);

    for changed in [
        cache(&repeat, 2, Some("cursor"), "scope-query-fence", &initial),
        cache(&repeat, 1, Some("different"), "scope-query-fence", &initial),
        cache(&repeat, 1, Some("cursor"), "new-query", &initial),
        cache(&repeat, 1, Some("cursor"), "new-fence", &initial),
        cache(
            &json!({"tasks":[{"id":"new"}]}),
            1,
            Some("cursor"),
            "scope-query-fence",
            &initial,
        ),
    ] {
        assert_ne!(changed, initial);
    }

    let mut delta = json!({"tasks":[]});
    let delta_input = Input {
        http_summary: Some(String::new()),
        ids: Some(vec!["t-1".into()]),
        ..Input::default()
    };
    let state = ReadState {
        owner: true,
        grants: &[],
        binding: json!([1]),
        key: &[],
    };
    tag_response(&mut delta, &delta_input, &state, Some("project"), "fence").unwrap();
    assert!(delta.get("_http_ticket_etag").is_none());
}
