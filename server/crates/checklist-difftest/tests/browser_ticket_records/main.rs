//! Starter integration suite for `checklist-store-ticket-records` (CL-864 T0 / CL-913; T8 expands).

use axum::http::{StatusCode, header};
use checklist_domain::{browser_selector, identity::encode_secret};
use checklist_store_runtime::identity::BrowserPeer;
use reqwest::Method;
use serde_json::{Value, json};

#[path = "../identity_support/agent.rs"]
pub mod fixtures;
#[path = "../browser_reader/net.rs"]
pub mod net;
#[path = "../browser_reader/reader.rs"]
pub mod reader;
#[path = "../browser_reader/seed.rs"]
pub mod seed;

use fixtures::{Fixture, Key, OTHER_PROJECT, PROJECT};
use net::Http;
use reader::{LOGIN, ORIGIN, Reader, approve_projects, pair};

#[tokio::test]
async fn eleven_new_routes_enforce_capabilities_scope_ticket_visibility_and_t0_dispatch() {
    let sel = browser_selector::encode(PROJECT).unwrap();
    let other = browser_selector::encode(OTHER_PROJECT).unwrap();
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed::seed_tickets(&f).await;
    seed_records_fixture(&f).await;
    let (http, _running) = Http::start(&f).await;
    let full = reader::enroll_all(&f).await;

    assert_t0_invalid_input_on_browser_and_owner_web(&http, &f, &full, &sel).await;
    assert_trashed_and_missing_tickets_return_404(&http, &full, &sel).await;
    let project_only = enroll_caps(
        &f,
        json!(["projects_read", "tickets_read", "ticket_detail_read", "needs_you_read"]),
    )
    .await;
    assert_foreign_project_refused(&http, &project_only, &other).await;
    assert_capability_gates(&f, &http, &sel).await;
}

async fn seed_records_fixture(f: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name,details)
             VALUES ('project-identity','triage','ID-T1',1,'Triage','{\"purpose\":\"Work\"}');
         INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,trashed)
             VALUES ('project-identity','hidden','ID-9',1,'epic','ready','PRIVATE_MARKER','ready',true);
         INSERT INTO checklist.conversations(project_id,id,revision,owner_participant,created_at)
             VALUES ('project-identity','owner-chat',1,true,now());
         INSERT INTO checklist.messages(project_id,id,revision,task_id,conversation_id,author,author_kind,origin,kind,effective_audience,body,created_at)
             VALUES ('project-identity','owner-note',1,'ticket-one','owner-chat','system','system','service','note','all','Visible note',now());",
    )
    .execute(&f.pool)
    .await
    .unwrap();
}

fn all_eleven_paths(sel: &str, ticket: &str) -> [String; 11] {
    [
        format!("/v1/projects/{sel}/triages/triage/stays"),
        format!("/v1/projects/{sel}/triages/triage/batches"),
        format!("/v1/projects/{sel}/batches/batch-1"),
        format!("/v1/projects/{sel}/tickets/{ticket}/requests"),
        format!("/v1/projects/{sel}/tickets/{ticket}/health"),
        format!("/v1/projects/{sel}/tickets/{ticket}/earlier-files"),
        format!("/v1/projects/{sel}/tickets/{ticket}/sources"),
        format!("/v1/projects/{sel}/tickets/{ticket}/submissions"),
        format!("/v1/projects/{sel}/tickets/{ticket}/submissions/manifest"),
        format!("/v1/projects/{sel}/messages/owner-note"),
        format!("/v1/projects/{sel}/messages/owner-note/deliveries"),
    ]
}

async fn assert_t0_invalid_input_on_browser_and_owner_web(
    http: &Http,
    f: &Fixture,
    reader: &Reader,
    sel: &str,
) {
    for path in all_eleven_paths(sel, "ticket-one") {
        let browser = http
            .browser_request(&http.gateway, Method::GET, &path, reader)
            .send()
            .await
            .unwrap();
        assert_eq!(browser.status(), StatusCode::BAD_REQUEST, "browser {path}");
        assert!(browser.headers().get(header::ETAG).is_none(), "{path}");

        let owner = http
            .native
            .get(format!("{}/v1/owner/web{path}", http.url))
            .bearer_auth(&f.owner.access_token)
            .send()
            .await
            .unwrap();
        assert_eq!(owner.status(), StatusCode::BAD_REQUEST, "owner {path}");
        assert!(owner.headers().get(header::ETAG).is_none(), "{path}");
    }
}

async fn assert_trashed_and_missing_tickets_return_404(http: &Http, reader: &Reader, sel: &str) {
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
            let reply = http
                .browser_request(&http.gateway, Method::GET, &path, reader)
                .send()
                .await
                .unwrap();
            assert_eq!(reply.status(), StatusCode::NOT_FOUND, "{path}");
            let body = reply.text().await.unwrap();
            assert!(!body.contains("PRIVATE_MARKER"), "{path}");
        }
    }
}

async fn assert_foreign_project_refused(http: &Http, reader: &Reader, other: &str) {
    for path in all_eleven_paths(other, "outside") {
        let reply = http
            .browser_request(&http.gateway, Method::GET, &path, reader)
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::FORBIDDEN, "foreign {path}");
    }
}

async fn assert_capability_gates(f: &Fixture, http: &Http, sel: &str) {
    let tickets_only = enroll_caps(f, json!(["projects_read", "tickets_read"])).await;
    for (idx, path) in all_eleven_paths(sel, "ticket-one").iter().enumerate() {
        let status = http
            .browser_request(&http.gateway, Method::GET, path, &tickets_only)
            .send()
            .await
            .unwrap()
            .status();
        let expected = if idx == 0 {
            StatusCode::BAD_REQUEST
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
        let status = http
            .browser_request(&http.gateway, Method::GET, path, &no_needs_you)
            .send()
            .await
            .unwrap()
            .status();
        let expected = if idx == 3 {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::BAD_REQUEST
        };
        assert_eq!(status, expected, "no_needs_you {path}");
    }
}

async fn enroll_caps(f: &Fixture, capabilities: Value) -> Reader {
    let issuer = uuid::Uuid::new_v4().to_string();
    let key = Key::new();
    let session = encode_secret(&[44; 16]);
    let scope = json!([{"project_id": PROJECT, "capabilities": capabilities}]);
    let approved = approve_projects(f, &issuer, &key, scope).await;
    let peer = BrowserPeer {
        login: LOGIN,
        origin: ORIGIN,
        session: &session,
    };
    let credentials = pair(f, &approved, &issuer, &key, peer).await;
    Reader {
        credentials,
        key,
        session,
    }
}
