//! End-to-end HTTP checks for all 11 CL-921 reads: gateway + owner web parity,
//! ETag/304 vs no-store, capability gates, scope refusals, target 404s, and pagination.

use crate::{
    fixtures::{Fixture, OTHER_PROJECT},
    helpers::{
        all_eleven_paths, assert_cacheable_roundtrip, assert_no_store_never_304, enroll_caps,
        get_browser, get_browser_inm, get_json_browser, get_json_owner, start_seeded_env,
    },
    net::Http,
    reader::Reader,
    shared_pages,
};
use axum::http::{StatusCode, header};
use checklist_domain::browser_selector;
use serde_json::json;

pub(crate) async fn run() {
    let env = start_seeded_env().await;
    let other = browser_selector::encode(OTHER_PROJECT).unwrap();

    assert_all_eleven_browser_and_owner_web(&env.http, &env.f, &env.full, &env.sel).await;
    let owner = &env.f.owner.access_token;
    shared_pages::read_examples("browser_ticket_records", &env.http, owner, &env.sel).await;
    assert_caching_rules(&env.http, &env.full, &env.sel).await;
    assert_missing_and_trashed_targets_404(&env.http, &env.full, &env.sel).await;
    let project_only = enroll_caps(
        &env.f,
        json!([
            "projects_read",
            "tickets_read",
            "ticket_detail_read",
            "needs_you_read",
            "agents_read"
        ]),
    )
    .await;
    assert_foreign_project_403(&env.http, &project_only, &other).await;
    assert_capability_gates(&env.f, &env.http, &env.sel).await;
    assert_pagination_and_request_owner_visibility(&env.http, &env.f, &env.full, &env.sel).await;
}

async fn assert_all_eleven_browser_and_owner_web(
    http: &Http,
    f: &Fixture,
    reader: &Reader,
    sel: &str,
) {
    let detail_indices = [2, 4, 8, 9];
    for (idx, path) in all_eleven_paths(sel, "ticket-one").iter().enumerate() {
        let (browser, _) = get_json_browser(http, reader, path).await;
        let owner = get_json_owner(http, f, path).await;
        let field = if detail_indices.contains(&idx) {
            "item"
        } else {
            "rows"
        };
        assert!(
            !browser["data"][field].is_null(),
            "browser {path} missing {field}"
        );
        assert!(
            !owner["data"][field].is_null(),
            "owner {path} missing {field}"
        );
    }
    // Ticket keys (`ID-1`) resolve identically to ticket IDs (`ticket-one`).
    let (by_key, _) = get_json_browser(
        http,
        reader,
        &format!("/v1/projects/{sel}/tickets/ID-1/submissions"),
    )
    .await;
    assert_eq!(by_key["data"]["parent_id"], "ticket-one");
}

async fn assert_caching_rules(http: &Http, reader: &Reader, sel: &str) {
    let paths = all_eleven_paths(sel, "ticket-one");
    for idx in [0, 1, 2, 3, 4, 5, 7, 8] {
        assert_cacheable_roundtrip(http, reader, &paths[idx]).await;
    }
    for idx in [6, 9, 10] {
        assert_no_store_never_304(http, reader, &paths[idx]).await;
    }
}

async fn assert_missing_and_trashed_targets_404(http: &Http, reader: &Reader, sel: &str) {
    for ticket in ["hidden", "no-such-ticket"] {
        for suffix in [
            "requests",
            "health",
            "earlier-files",
            "sources",
            "submissions",
            "submissions/manifest",
        ] {
            let path = format!("/v1/projects/{sel}/tickets/{ticket}/{suffix}");
            let reply = get_browser_inm(http, reader, &path, "\"aaaaaaaa\"").await;
            assert_eq!(reply.status(), StatusCode::NOT_FOUND, "ticket 404 {path}");
            assert!(reply.headers().get(header::ETAG).is_none());
        }
    }
    for missing in [
        format!("/v1/projects/{sel}/triages/no-such-triage/stays"),
        format!("/v1/projects/{sel}/triages/no-such-triage/batches"),
        format!("/v1/projects/{sel}/batches/no-such-batch"),
        format!("/v1/projects/{sel}/tickets/ticket-one/submissions/no-such-manifest"),
    ] {
        let reply = get_browser_inm(http, reader, &missing, "\"aaaaaaaa\"").await;
        assert_eq!(
            reply.status(),
            StatusCode::NOT_FOUND,
            "target 404 before 304 {missing}"
        );
        assert!(reply.headers().get(header::ETAG).is_none());
    }
}

async fn assert_foreign_project_403(http: &Http, reader: &Reader, other: &str) {
    for path in all_eleven_paths(other, "outside") {
        let reply = get_browser(http, reader, &path).await;
        assert_eq!(reply.status(), StatusCode::FORBIDDEN, "foreign {path}");
    }
}

async fn assert_capability_gates(f: &Fixture, http: &Http, sel: &str) {
    let tickets_only = enroll_caps(f, json!(["projects_read", "tickets_read"])).await;
    for (idx, path) in all_eleven_paths(sel, "ticket-one").iter().enumerate() {
        let status = get_browser(http, &tickets_only, path).await.status();
        let expected = if idx == 0 {
            StatusCode::OK
        } else {
            StatusCode::FORBIDDEN
        };
        assert_eq!(status, expected, "tickets_only {path}");
    }

    let no_needs_you = enroll_caps(
        f,
        json!(["projects_read", "tickets_read", "ticket_detail_read"]),
    )
    .await;
    for (idx, path) in all_eleven_paths(sel, "ticket-one").iter().enumerate() {
        let status = get_browser(http, &no_needs_you, path).await.status();
        let expected = if idx == 3 {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::OK
        };
        assert_eq!(status, expected, "no_needs_you {path}");
    }
}

async fn assert_pagination_and_request_owner_visibility(
    http: &Http,
    f: &Fixture,
    reader: &Reader,
    sel: &str,
) {
    let paged = [
        format!("/v1/projects/{sel}/triages/triage/stays"),
        format!("/v1/projects/{sel}/triages/triage/batches"),
        format!("/v1/projects/{sel}/tickets/ticket-one/requests"),
        format!("/v1/projects/{sel}/tickets/ticket-one/earlier-files"),
        format!("/v1/projects/{sel}/tickets/ticket-one/sources"),
        format!("/v1/projects/{sel}/tickets/ticket-one/submissions"),
        format!("/v1/projects/{sel}/messages/owner-note/deliveries"),
    ];
    for base in paged {
        let (p1, _) = get_json_browser(http, reader, &format!("{base}?limit=1")).await;
        assert_eq!(p1["data"]["rows"].as_array().unwrap().len(), 1, "{base} p1");
        assert_eq!(p1["data"]["has_more"], true, "{base} has_more");
        let cur = p1["data"]["next_cursor"].as_str().unwrap();
        let (p2, _) = get_json_browser(http, reader, &format!("{base}?limit=1&cursor={cur}")).await;
        assert_eq!(p2["data"]["rows"].as_array().unwrap().len(), 1, "{base} p2");
        assert_ne!(
            p1["data"]["rows"][0]["id"], p2["data"]["rows"][0]["id"],
            "{base} distinct"
        );
    }

    // Owner-only backup request is hidden from browser reader but visible on owner web.
    let req_path = format!("/v1/projects/{sel}/tickets/ticket-one/requests");
    let (browser_req, _) = get_json_browser(http, reader, &req_path).await;
    let owner_req = get_json_owner(http, f, &req_path).await;
    let browser_ids: Vec<&str> = browser_req["data"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    let owner_ids: Vec<&str> = owner_req["data"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert!(!browser_ids.contains(&"ask-backup"));
    assert!(owner_ids.contains(&"ask-backup"));
}
