//! Integration checks for CL-865 F workspace read route registration, query
//! bounds, decoder boundaries, capability refusals and live projections.

#[path = "identity_support/agent.rs"]
pub mod fixtures;
#[path = "browser_reader/net.rs"]
pub mod net;
#[path = "browser_reader/reader.rs"]
pub mod reader;

use axum::http::{Method, StatusCode, header};
use checklist_api_identity::browser::BrowserRoute;
use checklist_api_registry::registry::Registry;
use checklist_domain::{
    browser_selector,
    identity::encode_secret,
    protocol::{ReadKind, ReadPath, ReadQuery},
};
use checklist_store_runtime::identity::BrowserPeer;
use fixtures::{Fixture, Key, PROJECT};
use net::Http;
use reader::{LOGIN, ORIGIN, Reader};
use serde_json::json;
use uuid::Uuid;

#[test]
fn workspace_routes_register_once_for_browser_and_owner_web() {
    let paths = [
        ("/v1/workspace/activity", ReadKind::WorkspaceActivity),
        ("/v1/workspace/overview", ReadKind::WorkspaceOverview),
        (
            "/v1/workspace/overview/summary",
            ReadKind::WorkspaceOverviewSummary,
        ),
    ];
    for (path, expected_kind) in paths {
        let recognized = ReadPath::recognize(path).expect(path);
        assert_eq!(recognized.kind, expected_kind);
        assert!(matches!(
            BrowserRoute::recognize(&Method::GET, path),
            Some(BrowserRoute::Read(kind, _)) if kind == expected_kind
        ));
        assert!(BrowserRoute::recognize(&Method::POST, path).is_none());

        let owner_web = format!("/v1/owner/web{path}");
        assert!(Registry::client_protected_route(&Method::GET, &owner_web));
        assert!(!Registry::browser_route_allowed(&Method::GET, &owner_web));
        assert!(Registry::browser_route_forbidden(&Method::GET, &owner_web));
    }
}

#[test]
fn workspace_queries_enforce_closed_parameters_and_non_cacheable_snapshots() {
    let selector = browser_selector::encode("project-identity").unwrap();
    let valid_cases = [
        (
            ReadKind::WorkspaceActivity,
            format!("project_id={selector}&text=claim&limit=25"),
        ),
        (ReadKind::WorkspaceOverview, "surface=overview".to_owned()),
        (
            ReadKind::WorkspaceOverview,
            format!(
                "surface=completed_since&project_id={selector}&since=2026-12-26T00:00:00Z&limit=20"
            ),
        ),
        (
            ReadKind::WorkspaceOverviewSummary,
            format!("project_id={selector}&text=smoke&limit=25"),
        ),
        (ReadKind::Roster, format!("project_id={selector}&view=work")),
        (ReadKind::Agents, format!("project_id={selector}&view=work")),
        (ReadKind::Project, "view=info".to_owned()),
    ];
    for (kind, raw) in valid_cases {
        let query = ReadQuery::parse(kind, Some(&raw)).expect(&raw);
        if matches!(
            kind,
            ReadKind::WorkspaceActivity
                | ReadKind::WorkspaceOverview
                | ReadKind::WorkspaceOverviewSummary
        ) {
            assert!(
                !kind.cacheable(&query),
                "{kind:?} must remain non-cacheable"
            );
        }
    }
    assert_invalid_queries();
}

fn assert_invalid_queries() {
    let invalid_cases = [
        (ReadKind::WorkspaceOverview, ""),
        (ReadKind::WorkspaceOverview, "surface=overview&limit=5"),
        (ReadKind::WorkspaceOverview, "surface=completed_since"),
        (
            ReadKind::WorkspaceOverview,
            "surface=needs_pickup&since=2026-12-26T00:00:00Z",
        ),
        (ReadKind::Project, "view=info&more=1"),
        (ReadKind::Project, "view=work"),
        (ReadKind::Roster, "view=info"),
        (ReadKind::Agents, "view=other"),
    ];
    for (kind, raw) in invalid_cases {
        assert!(
            ReadQuery::parse(kind, (!raw.is_empty()).then_some(raw)).is_err(),
            "{kind:?} should reject `{raw}`"
        );
    }
}

#[test]
fn workspace_examples_decode_through_wire_and_web_core_boundaries() {
    let multi = json!({"allowed_projects": ["proj-alpha", "proj-beta"]}).to_string();
    let group_scope =
        json!({"allowed_projects": ["proj-alpha"], "surface": "recent_reviews"}).to_string();
    let project_scope =
        json!({"allowed_projects": ["proj-alpha"], "project_id": "proj-alpha"}).to_string();
    let foreign = json!({"allowed_projects": ["proj-other"]}).to_string();

    let roster = include_str!("../fixtures/workspace/agents_roster_work.json");
    let activity = include_str!("../fixtures/workspace/workspace_activity.json");
    let overview = include_str!("../fixtures/workspace/workspace_overview.json");
    let group = include_str!("../fixtures/workspace/workspace_overview_group.json");
    let summary = include_str!("../fixtures/workspace/workspace_overview_summary.json");
    let info = include_str!("../fixtures/workspace/project_info.json");

    assert!(checklist_web_core::decode_agents_roster(roster, &multi).is_ok());
    assert!(checklist_web_core::decode_workspace_activity(activity, &multi).is_ok());
    assert!(checklist_web_core::decode_workspace_overview(overview, &multi).is_ok());
    assert!(checklist_web_core::decode_workspace_overview_group(group, &group_scope).is_ok());
    assert!(checklist_web_core::decode_workspace_summary(summary, &multi).is_ok());
    assert!(checklist_web_core::decode_project_detail(info, &project_scope).is_ok());

    assert!(checklist_web_core::decode_agents_roster(roster, &foreign).is_err());
    assert!(checklist_web_core::decode_workspace_activity(activity, &foreign).is_err());
    assert!(checklist_web_core::decode_workspace_overview(overview, &foreign).is_err());
    assert!(checklist_web_core::decode_project_detail(info, &foreign).is_err());
}

#[tokio::test]
async fn live_workspace_routes_preserve_moved_reads_and_enforce_f_boundaries() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let full = reader::enroll_all(&f).await;
    let projects_only = enroll_projects_only(&f).await;
    let (http, _running) = Http::start(&f).await;
    let sel = browser_selector::encode(PROJECT).unwrap();

    assert_moved_reads_ok(&http, &f, &full, &sel).await;
    assert_shared_reads(&http, &f, &full, &sel).await;
    assert_capability_refusals(&http, &projects_only, &sel).await;
}

async fn enroll_projects_only(f: &Fixture) -> Reader {
    let issuer = Uuid::new_v4().to_string();
    let session = encode_secret(&[9; 16]);
    let peer = BrowserPeer {
        login: LOGIN,
        origin: ORIGIN,
        session: &session,
    };
    let key = Key::new();
    let approved = reader::approve_projects(
        f,
        &issuer,
        &key,
        json!([{"project_id": PROJECT, "capabilities": ["projects_read"]}]),
    )
    .await;
    let credentials = reader::pair(f, &approved, &issuer, &key, peer).await;
    Reader {
        credentials,
        key,
        session,
    }
}

async fn send_browser(http: &Http, path: &str, reader: &Reader) -> reqwest::Response {
    http.browser_request(&http.gateway, reqwest::Method::GET, path, reader)
        .send()
        .await
        .unwrap()
}

async fn send_owner_web(http: &Http, f: &Fixture, path: &str) -> reqwest::Response {
    http.native
        .get(format!("{}/v1/owner/web{path}", http.url))
        .bearer_auth(&f.owner.access_token)
        .send()
        .await
        .unwrap()
}

async fn assert_moved_reads_ok(http: &Http, f: &Fixture, full: &reader::Reader, sel: &str) {
    let scope = json!({"allowed_projects": [PROJECT], "project_id": PROJECT}).to_string();
    let multi = json!({"allowed_projects": [PROJECT]}).to_string();
    for path in [
        format!("/v1/projects/{sel}"),
        format!("/v1/projects/{sel}?more=1"),
    ] {
        let resp = send_browser(http, &path, full).await;
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        let text = resp.text().await.unwrap();
        assert!(checklist_web_core::decode_project_detail(&text, &scope).is_ok());

        let owner = send_owner_web(http, f, &path).await;
        assert_eq!(owner.status(), StatusCode::OK, "owner-web {path}");
        let owner_text = owner.text().await.unwrap();
        assert!(checklist_web_core::decode_project_detail(&owner_text, &scope).is_ok());
    }
    let roster = send_browser(http, "/v1/agents/roster", full).await;
    assert_eq!(roster.status(), StatusCode::OK);
    let roster_text = roster.text().await.unwrap();
    assert!(checklist_web_core::decode_agents_roster(&roster_text, &multi).is_ok());
}

async fn assert_shared_reads(http: &Http, f: &Fixture, full: &reader::Reader, sel: &str) {
    let multi = json!({"allowed_projects": [PROJECT, fixtures::OTHER_PROJECT]}).to_string();
    for (path, decode) in [
        (
            "/v1/workspace/activity",
            checklist_web_core::decode_workspace_activity as fn(&str, &str) -> _,
        ),
        (
            "/v1/agents/roster?view=work",
            checklist_web_core::decode_agents_roster,
        ),
        (
            "/v1/workspace/overview?surface=overview",
            checklist_web_core::decode_workspace_overview,
        ),
        (
            "/v1/workspace/overview/summary",
            checklist_web_core::decode_workspace_summary,
        ),
    ] {
        for reply in [
            send_browser(http, path, full).await,
            send_owner_web(http, f, path).await,
        ] {
            assert_eq!(reply.status(), StatusCode::OK, "{path}");
            assert!(reply.headers().get(header::ETAG).is_none(), "{path}");
            assert!(
                decode(&reply.text().await.unwrap(), &multi).is_ok(),
                "{path}"
            );
        }
    }
    assert_project_info(http, f, full, sel).await;
}

async fn assert_project_info(http: &Http, f: &Fixture, full: &Reader, sel: &str) {
    let path = format!("/v1/projects/{sel}?view=info");
    let scope = json!({"project_id": PROJECT}).to_string();
    for reply in [
        send_browser(http, &path, full).await,
        send_owner_web(http, f, &path).await,
    ] {
        assert_eq!(reply.status(), StatusCode::OK);
        assert!(reply.headers().contains_key(header::ETAG));
        assert!(
            checklist_web_core::decode_project_detail(&reply.text().await.unwrap(), &scope).is_ok()
        );
    }
}

async fn assert_capability_refusals(http: &Http, projects_only: &reader::Reader, sel: &str) {
    for path in [
        format!("/v1/workspace/activity?project_id={sel}"),
        "/v1/workspace/overview/summary".to_owned(),
    ] {
        let resp = send_browser(http, &path, projects_only).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{path}");
    }
}
