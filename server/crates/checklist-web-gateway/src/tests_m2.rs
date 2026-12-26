use super::*;

#[test]
fn exact_scoped_routes_share_canonical_admission() {
    let config = config();
    let headers = headers();
    let project = "p1_70726f6a";
    for path in [
        "/v1/tickets?text=hello+world",
        "/v1/projects/{p}",
        "/v1/projects/{p}/policy",
        "/v1/projects/{p}/taxonomy",
        "/v1/projects/{p}/epics",
        "/v1/projects/{p}/triages?triage_id=triage",
        "/v1/projects/{p}/tickets/ticket",
        "/v1/projects/{p}/tickets/ticket/attempts",
        "/v1/projects/{p}/tickets/ticket/review",
        "/v1/projects/{p}/tickets/ticket/relations",
        "/v1/projects/{p}/tickets/ticket/attachments",
        "/v1/projects/{p}/tickets/old%20ticket",
        "/v1/projects/{p}/history?task_id=ticket",
        "/v1/workspace?surface=requests&project_id={p}",
        "/v1/projects/{p}/requests/request",
        "/v1/agents/roster?project_id={p}&include_quiet=true",
        "/v1/agents?project_id={p}&machine_id=computer&include_ended=false",
        "/v1/agents/session/received?project_id={p}",
        "/v1/agents/session/received?project_id={p}&message_id=message",
        "/v1/projects/{p}/media/types",
        "/v1/projects/{p}/media/types?limit=50",
        "/v1/projects/{p}/media/rounds?state=live&limit=50",
        "/v1/projects/{p}/media/rounds?type_id=type-1&state=earlier&limit=10",
        "/v1/projects/{p}/media/rounds/round-1",
        "/v1/projects/{p}/media/rounds/round-1?directions=cursor_a",
        "/v1/projects/{p}/media/rounds/round-1?tickets=cursor_b",
        "/v1/projects/{p}/media/rounds/round-1/items?limit=50",
        "/v1/projects/{p}/media/rounds/round-1/counts?item_id=item-1",
        "/v1/projects/{p}/media/rounds/round-1/items/item-1",
        "/v1/projects/{p}/media/rounds/round-1/items/item-1/examples?limit=4",
    ] {
        let uri = path.replace("{p}", project).parse().unwrap();
        assert!(admission::target_valid(&uri), "{path}");
        assert!(
            admission::read(&Method::GET, &uri, &headers, &config).is_ok(),
            "{path}"
        );
    }
}

#[test]
fn rejects_invalid_m2_query_and_private_section_names() {
    let config = config();
    let headers = headers();
    let paths = [
        "/v1/tickets?filter=eyJ2aWV3Ijp7fX0",
        "/v1/tickets?filter=e30=",
        "/v1/tickets?text=%ff",
        "/v1/agents?project_id=proj",
        "/v1/agents/roster?include_ended=false",
        "/v1/agents/session/received?project_id=p1_61&message_id=message&limit=1",
        "/v1/agents/session/received?limit=10",
        "/v1/projects/p1_61/history",
        "/v1/projects/p1_61/tickets/ticket/lease",
        "/v1/projects/p1_61/tickets/ticket/attachments?download=1",
        "/v1/projects/p1_61/policy?limit=1",
        "/v1/workspace?surface=approvals",
        "/v1/projects/p1_61/media/types?project_id=p1_61",
        "/v1/projects/p1_61/media/rounds?state=all",
        "/v1/projects/p1_61/media/rounds/r?directions=a&tickets=b",
        "/v1/projects/p1_61/media/rounds/r?limit=5",
        "/v1/projects/p1_61/media/rounds/r/items?limit=51",
        "/v1/projects/p1_61/media/rounds/r/items/i?limit=1",
        "/v1/projects/p1_61/media/rounds/r/items/i/examples?limit=9",
        "/v1/projects/p1_61/media/rounds/r/items/i/examples?match=a,b",
    ];
    for path in paths {
        let uri = path.parse().unwrap();
        assert!(
            admission::read(&Method::GET, &uri, &headers, &config).is_err(),
            "{path}"
        );
    }
    let too_big_json = format!(
        "{{\"has_note\":true,\"note_item_ids\":[\"{}\"]}}",
        "a".repeat(8_193)
    );
    let too_big = base64::Engine::encode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        too_big_json.as_bytes(),
    );
    let uri: Uri = format!("/v1/projects/p1_61/media/rounds/r/items?filter={too_big}")
        .parse()
        .unwrap();
    assert_eq!(
        admission::read(&Method::GET, &uri, &headers, &config).err(),
        Some(StatusCode::BAD_REQUEST)
    );
}

fn assert_bad_requests(paths: &[&str]) {
    let config = config();
    let headers = headers();
    for path in paths {
        let uri = path.parse().unwrap();
        assert_eq!(
            admission::read(&Method::GET, &uri, &headers, &config).err(),
            Some(StatusCode::BAD_REQUEST),
            "{path}"
        );
    }
}

#[test]
fn rejects_malformed_media_filter_json_with_400() {
    assert_bad_requests(&[
        "/v1/projects/p1_61/media/rounds/r/items?filter=eyJ9",
        "/v1/projects/p1_61/media/rounds/r/counts?filter=eyJ9",
        "/v1/projects/p1_61/media/rounds/r/items?filter=eyJ1bmtub3duIjoxfQ",
        "/v1/projects/p1_61/media/rounds/r/counts?filter=eyJ1bmtub3duIjoxfQ",
    ]);
}

#[test]
fn rejects_repeated_media_query_parameters_with_400() {
    assert_bad_requests(&[
        "/v1/projects/p1_61/media/types?limit=5&limit=6",
        "/v1/projects/p1_61/media/types?cursor=a&cursor=b",
        "/v1/projects/p1_61/media/rounds?state=live&state=earlier",
        "/v1/projects/p1_61/media/rounds?state=live&state=draft",
        "/v1/projects/p1_61/media/rounds?type_id=a&type_id=b",
        "/v1/projects/p1_61/media/rounds?limit=5&limit=6",
        "/v1/projects/p1_61/media/rounds?cursor=a&cursor=b",
        "/v1/projects/p1_61/media/rounds/r?directions=a&directions=b",
        "/v1/projects/p1_61/media/rounds/r?tickets=a&tickets=b",
        "/v1/projects/p1_61/media/rounds/r/items?limit=5&limit=6",
        "/v1/projects/p1_61/media/rounds/r/items?cursor=a&cursor=b",
        "/v1/projects/p1_61/media/rounds/r/items?filter=e30&filter=e30",
        "/v1/projects/p1_61/media/rounds/r/counts?item_id=a&item_id=b",
        "/v1/projects/p1_61/media/rounds/r/counts?filter=e30&filter=e30",
        "/v1/projects/p1_61/media/rounds/r/items/i/examples?match=W10&match=W10",
        "/v1/projects/p1_61/media/rounds/r/items/i/examples?limit=4&limit=5",
        "/v1/projects/p1_61/media/rounds/r/items/i/examples?cursor=a&cursor=b",
    ]);
}

#[test]
fn gateway_refuses_every_media_mutation_command_for_browser_sessions() {
    let config = config();
    let headers = headers();
    let commands = [
        "media_decide",
        "media_suggest",
        "media_adopt_suggestion",
        "media_decision_withdraw",
        "media_suggestion_dismiss",
        "media_bulk_prepare",
        "media_bulk_apply",
        "media_round_create",
        "media_round_publish",
        "media_round_finish",
        "media_round_cancel",
        "media_round_archive",
        "media_round_delete",
        "media_round_successor",
        "media_round_send_result",
        "media_round_link_task",
        "media_context_add",
        "media_context_approve",
        "media_context_reconcile",
        "media_item_create",
        "media_item_update",
        "media_rework_create",
        "media_follow_up_record",
        "media_item_link_task",
        "media_type_create",
        "media_type_revise",
        "media_type_adopt",
        "media_type_adopt_starter",
        "media_type_retire",
        "media_type_restore",
        "media_intake_preview",
        "media_intake_capture",
        "media_intake_revise",
        "media_intake_confirm",
    ];
    for command in commands {
        let path = format!("/v1/commands/{command}");
        assert!(
            checklist_domain::browser_write::BrowserAction::path(&path).is_none(),
            "{path} must never be admitted as a browser write"
        );
        let uri: Uri = path.parse().unwrap();
        assert_eq!(
            admission::read(&Method::POST, &uri, &headers, &config).err(),
            Some(StatusCode::FORBIDDEN),
            "{path}"
        );
    }
}

fn assert_validators(cases: &[(&str, &'static str, Option<&str>)]) {
    let config = config();
    let mut headers = headers();
    for &(path, tag, expected) in cases {
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static(tag));
        let uri = path.parse().unwrap();
        let input = admission::read(&Method::GET, &uri, &headers, &config).unwrap();
        assert_eq!(input.validator, expected, "{path}");
    }
}

#[test]
fn conditional_admission_is_singleton_strong_and_cacheable() {
    assert_validators(&[
        ("/v1/tickets", "\"exact\"", Some("\"exact\"")),
        ("/v1/projects", "\"proj-tag\"", Some("\"proj-tag\"")),
        (
            "/v1/workspace/bootstrap",
            "\"boot-tag\"",
            Some("\"boot-tag\""),
        ),
        ("/v1/tickets", "W/\"weak\"", None),
        ("/v1/projects", "W/\"weak\"", None),
        ("/v1/workspace/bootstrap", "*", None),
        ("/v1/tickets", "*", None),
        ("/v1/web/session", "\"exact\"", None),
        ("/v1/events", "\"exact\"", None),
        ("/v1/projects/p1_61/requests/r", "\"exact\"", None),
        (
            "/v1/agents/s/received?project_id=p1_61&message_id=m",
            "\"exact\"",
            None,
        ),
    ]);
    let config = config();
    let mut headers = headers();
    headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("\"exact\""));
    headers.append(
        header::IF_NONE_MATCH,
        HeaderValue::from_static("\"duplicate\""),
    );
    let uri = "/v1/tickets".parse().unwrap();
    assert!(
        admission::read(&Method::GET, &uri, &headers, &config)
            .unwrap()
            .validator
            .is_none()
    );
}

#[test]
fn conditional_admission_covers_media_review_routes() {
    assert_validators(&[
        (
            "/v1/projects/p1_61/media/types",
            "\"media-types\"",
            Some("\"media-types\""),
        ),
        (
            "/v1/projects/p1_61/media/rounds",
            "\"media-rounds\"",
            Some("\"media-rounds\""),
        ),
        (
            "/v1/projects/p1_61/media/rounds/r",
            "\"media-header\"",
            Some("\"media-header\""),
        ),
        (
            "/v1/projects/p1_61/media/rounds/r/items",
            "\"media-items\"",
            Some("\"media-items\""),
        ),
        (
            "/v1/projects/p1_61/media/rounds/r/counts",
            "\"media-counts\"",
            Some("\"media-counts\""),
        ),
        (
            "/v1/projects/p1_61/media/rounds/r/items/i",
            "\"media-item\"",
            Some("\"media-item\""),
        ),
        (
            "/v1/projects/p1_61/media/rounds/r/items/i/examples",
            "\"media-ex\"",
            Some("\"media-ex\""),
        ),
    ]);
}
