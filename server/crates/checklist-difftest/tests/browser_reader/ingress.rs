#[path = "ingress/credentials.rs"]
mod credentials;
#[path = "ingress/events.rs"]
mod events;

use credentials::assert_http_pair_and_refresh;
use events::{assert_quiet_creation_wake, assert_quiet_scope_wake, assert_stream_limit};

use super::{Fixture, Key, LOGIN, ORIGIN, PROJECT, Reader, approve, enroll};
use axum::http::StatusCode;
use checklist_api_registry::registry::{Access, deployment_routes};
use checklist_domain::browser_selector;
use reqwest::Method;
use serde_json::{Value, json};

pub(super) use super::net::{Http, body};

#[checklist_test_pg::pg_test]
async fn browser_tls_ingress_denies_native_dispatch_and_projects_only_its_scope() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = enroll(&f).await;
    let (http, _running) = Http::start(&f).await;
    assert_denials(&f, &http, &reader).await;
    seed_tickets(&f).await;
    assert_reader(&http, &reader).await;
    super::partial::assert_dotted_project_parity(&f, &http).await;
    assert_http_pair_and_refresh(&f, &http).await;
    assert_quiet_creation_wake(&f, &http, &reader).await;
    assert_quiet_scope_wake(&f, &http, &reader).await;
    assert_stream_limit(&f, &http).await;
}

async fn assert_denials(f: &Fixture, http: &Http, reader: &Reader) {
    let before = native_mutation_counts(f).await;
    for route in deployment_routes().unwrap() {
        assert_route_denied(http, reader, &route).await;
    }
    assert_eq!(native_mutation_counts(f).await, before);
    for client in [&http.native, &http.gateway] {
        let unknown = http
            .browser_request(client, Method::GET, "/v1/unknown", reader)
            .send()
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    }
    let native = http
        .gateway
        .get(format!("{}/v1/projects", http.url))
        .bearer_auth(&f.owner.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(native.status(), StatusCode::FORBIDDEN);
    let refresh = http
        .gateway
        .post(format!("{}/v1/auth/browser/token/challenge", http.url))
        .bearer_auth(&f.owner.refresh_token)
        .send()
        .await
        .unwrap();
    assert_eq!(refresh.status(), StatusCode::FORBIDDEN);
}

async fn assert_route_denied(
    http: &Http,
    reader: &Reader,
    route: &checklist_api_registry::registry::Route,
) {
    if route.access != Access::Client || matches!(route.path.as_str(), "/health/live" | "/healthz")
    {
        return;
    }
    let segments = route.path.split('/').map(sample_segment);
    let path = segments.collect::<Vec<_>>().join("/");
    let method = Method::from_bytes(route.method.as_bytes()).unwrap();
    let response = http
        .browser_request(&http.native, method.clone(), &path, reader)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "published {method} {path}"
    );
    if !checklist_api_registry::registry::Registry::browser_route_allowed(&method, &path) {
        let response = http
            .browser_request(&http.gateway, method.clone(), &path, reader)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "private {method} {path}"
        );
    }
}

fn sample_segment(part: &str) -> &str {
    if part.starts_with('{') { PROJECT } else { part }
}

async fn native_mutation_counts(f: &Fixture) -> (i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.commands), (SELECT count(*) FROM checklist.owner_proofs),
          (SELECT count(*) FROM checklist.project_grants), (SELECT count(*) FROM checklist.auth_enrollments)",
    ).fetch_one(&f.pool).await.unwrap()
}

async fn assert_reader(http: &Http, reader: &Reader) {
    let request = |path: &str| http.browser_request(&http.gateway, Method::GET, path, reader);
    let project_sel = browser_selector::encode(PROJECT).unwrap();
    let other_sel = browser_selector::encode(super::fixtures::OTHER_PROJECT).unwrap();
    let unknown_sel = browser_selector::encode("unknown").unwrap();
    let projects = body(request("/v1/projects")).await;
    assert_eq!(
        projects["data"]["projects"],
        json!([
            {"id":super::fixtures::OTHER_PROJECT,"selector":other_sel,"name":super::fixtures::OTHER_PROJECT,"tickets_readable":true,"writable_actions":[]},
            {"id":PROJECT,"selector":project_sel,"name":PROJECT,"tickets_readable":true,"writable_actions":[]}
        ])
    );
    let bootstrap = body(request("/v1/workspace/bootstrap")).await;
    assert_eq!(bootstrap["data"], projects["data"]);
    assert_eq!(bootstrap["events_covered"], true);
    let cursor = bootstrap["event_cursor"].as_str().unwrap();
    assert!(!cursor.is_empty());
    assert_ticket_page(http, reader, &project_sel).await;
    for (path, status) in [
        (
            format!("/v1/projects/{unknown_sel}/tickets"),
            StatusCode::FORBIDDEN,
        ),
        (
            format!("/v1/events?project_id={unknown_sel}"),
            StatusCode::FORBIDDEN,
        ),
        (
            "/v1/projects/project-identity/tickets".to_owned(),
            StatusCode::FORBIDDEN,
        ),
        (
            format!("/v1/projects/{}/tickets", "a".repeat(512)),
            StatusCode::FORBIDDEN,
        ),
        (
            "/v1/events?project_id=project-identity".to_owned(),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        assert_eq!(
            request(&path).send().await.unwrap().status(),
            status,
            "{path}"
        );
    }
    let wrong_login = http
        .gateway
        .get(format!("{}/v1/projects", http.url))
        .bearer_auth(&reader.credentials.access_token)
        .header("X-Checklist-Web-User", "SomeoneElse")
        .header("X-Checklist-Web-Origin", ORIGIN)
        .header("X-Checklist-Web-Session", &reader.session)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_login.status(), StatusCode::UNAUTHORIZED);
}

async fn assert_ticket_page(http: &Http, reader: &Reader, project_sel: &str) {
    let path = format!("/v1/projects/{project_sel}/tickets");
    let request = |target: &str| http.browser_request(&http.gateway, Method::GET, target, reader);
    let first = body(request(&format!("{path}?limit=1"))).await;
    assert_eq!(
        first["data"]["tasks"],
        json!([{
            "id":"ticket-one","project_id":PROJECT,"key":"ID-1","title":"First","status_name":"Ready"
        }])
    );
    assert_eq!(first["data"]["has_more"], true);
    let cursor = first["data"]["next_cursor"].as_str().unwrap();
    let next = body(request(&format!("{path}?limit=1&cursor={cursor}"))).await;
    assert_eq!(next["data"]["tasks"][0]["id"], "ticket-two");
    assert_eq!(next["data"]["has_more"], false);
}

use super::seed::seed_tickets;
