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
    ];
    for path in paths {
        let uri = path.parse().unwrap();
        assert!(
            admission::read(&Method::GET, &uri, &headers, &config).is_err(),
            "{path}"
        );
    }
}

#[test]
fn conditional_admission_is_singleton_strong_and_cacheable() {
    let config = config();
    let mut headers = headers();
    for (path, tag, expected) in [
        ("/v1/tickets", "\"exact\"", Some("\"exact\"")),
        ("/v1/projects", "\"proj-tag\"", Some("\"proj-tag\"")),
        ("/v1/workspace/bootstrap", "\"boot-tag\"", Some("\"boot-tag\"")),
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
    ] {
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static(tag));
        let uri = path.parse().unwrap();
        let input = admission::read(&Method::GET, &uri, &headers, &config).unwrap();
        assert_eq!(input.validator, expected, "{path}");
    }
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
