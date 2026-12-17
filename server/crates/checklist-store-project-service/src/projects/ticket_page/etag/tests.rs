use super::*;

fn state_for(generation: i64) -> ReadState<'static> {
    ReadState {
        owner: true,
        grants: &[],
        binding: json!([generation]),
        key: b"test-ticket-page-key",
    }
}

#[test]
fn deterministic_unsalted_tag_matches_across_sessions_and_binds_all_inputs() {
    let state = state_for(1);
    let input = Input {
        http_summary: Some(String::new()),
        cursor: Some("cursor".into()),
        ..Input::default()
    };
    let first = precompute(&input, &state, Some("project"), "scope-query-fence", 3600)
        .unwrap()
        .unwrap();
    let repeat = precompute(&input, &state, Some("project"), "scope-query-fence", 7199)
        .unwrap()
        .unwrap();
    // Deterministic & unsalted: identical inputs produce the exact same tag without If-None-Match.
    assert_eq!(first.plain, repeat.plain);
    assert_eq!(first.bucketed, repeat.bucketed);
    assert_ne!(first.plain, first.bucketed);
    assert!(first.plain.starts_with("\"1-") && first.plain.ends_with('"'));
    assert_eq!(first.plain.len(), 68);

    // Cursorless pages drop the hourly bucket and stay identical across hour boundaries.
    let next_hour = precompute(&input, &state, Some("project"), "scope-query-fence", 7200)
        .unwrap()
        .unwrap();
    assert_eq!(first.plain, next_hour.plain);
    assert_ne!(first.bucketed, next_hour.bucketed);

    // Scope, cursor, project, or fence changes always rotate both tags.
    for changed in [
        deterministic_tag(&state_for(2), Some("project"), Some("cursor"), "scope-query-fence", None).unwrap(),
        deterministic_tag(&state, Some("project"), Some("different"), "scope-query-fence", None).unwrap(),
        deterministic_tag(&state, Some("other"), Some("cursor"), "scope-query-fence", None).unwrap(),
        deterministic_tag(&state, Some("project"), Some("cursor"), "new-fence", None).unwrap(),
    ] {
        assert_ne!(changed, first.plain);
    }

    // Wildcard '*' never matches; exact strong tag matches.
    let wildcard = Input {
        http_summary: Some("*".into()),
        ..Input::default()
    };
    assert_eq!(match_previous(&wildcard, &first), None);
    let matching = Input {
        http_summary: Some(first.plain.clone()),
        ..Input::default()
    };
    assert_eq!(match_previous(&matching, &first), Some(first.plain.as_str()));

    // Overview pages with private request forms omit the ETag.
    let mut private = json!({"tickets_page":{"overview_requests":[{"id":"req"}]}});
    attach_tag(&mut private, Some(first), true);
    assert!(private.get("_http_ticket_etag").is_none());
}

#[test]
fn delta_ids_request_omits_etag() {
    let state = state_for(1);
    let delta_input = Input {
        http_summary: Some(String::new()),
        ids: Some(vec!["t-1".into()]),
        ..Input::default()
    };
    assert!(
        precompute(&delta_input, &state, Some("project"), "scope-query-fence", 3600)
            .unwrap()
            .is_none()
    );
    let mut delta = json!({"tasks":[]});
    attach_tag(&mut delta, None, false);
    assert!(delta.get("_http_ticket_etag").is_none());
}
