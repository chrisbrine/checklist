mod browser_support;
pub use browser_support::{fixtures, net, reader, seed};
#[path = "browser_reader_m2/caching.rs"]
mod caching;
pub(crate) use checklist_difftest_support::browser::caching_fixture as caching_fixture;
#[path = "browser_reader_m2/caching_invalidation.rs"]
mod caching_invalidation;
#[path = "browser_reader_m2/caching_part2.rs"]
mod caching_part2;
#[path = "browser_reader_m2/caching_part2_invalidation.rs"]
mod caching_part2_invalidation;
#[path = "browser_reader_m2/caching_part2_regressions.rs"]
mod caching_part2_regressions;
#[path = "browser_reader_m2/caching_part2_regressions_io.rs"]
mod caching_part2_regressions_io;
#[path = "browser_reader_m2/bounds.rs"]
mod m2_bounds;
#[path = "browser_reader_m2/events.rs"]
mod m2_events;
#[path = "browser_reader_m2/seed.rs"]
mod m2_seed;

#[path = "browser_reader_m2/caddy.rs"]
mod caddy;

use axum::http::{StatusCode, header};
use checklist_domain::{browser_selector, identity::encode_secret};
use fixtures::{Fixture, OTHER_PROJECT, PROJECT};
use net::{Http, body};
use reader::Reader;
use reqwest::{Method, RequestBuilder};
use serde_json::json;
use tokio::sync::OnceCell;

pub(crate) use caching_fixture::shared_ro_runtime as shared_rt;

pub(crate) async fn shared_ro_measured() -> &'static caching_fixture::MeasuredFixture {
    static RO: OnceCell<caching_fixture::MeasuredFixture> = OnceCell::const_new();
    RO.get_or_init(|| caching_fixture::MeasuredFixture::with_connections(4))
        .await
}

pub(crate) async fn shared_ro_http() -> &'static (Fixture, Reader, Http, net::Running) {
    static RO: OnceCell<(Fixture, Reader, Http, net::Running)> = OnceCell::const_new();
    RO.get_or_init(start_m2_http).await
}

pub(crate) async fn start_m2_http() -> (Fixture, Reader, Http, net::Running) {
    let f = crate::browser_support::event_fixture().await;
    seed::seed_tickets(&f).await;
    m2_seed::seed(&f).await;
    let reader = enroll(&f).await;
    let (http, running) = Http::start(&f).await;
    (f, reader, http, running)
}

#[checklist_test_pg::pg_test]
fn m2_read_only_projections_through_the_private_tls_ingress() {
    shared_rt().block_on(async {
        let (f, reader, http, _running) = shared_ro_http().await;
        let target = Target {
            http,
            reader,
            project: browser_selector::encode(PROJECT).unwrap(),
            caddy: caddy::Proxy::start(http).await,
        };
        assert_routes(&target).await;
        assert_native_and_browser_attachments(f, &target).await;
        assert_review_continuation(&target).await;
    });
}

#[checklist_test_pg::pg_test]
async fn m2_projections_through_the_private_tls_ingress() {
    let (f, reader, http, _running) = start_m2_http().await;
    let target = Target {
        http: &http,
        reader: &reader,
        project: browser_selector::encode(PROJECT).unwrap(),
        caddy: caddy::Proxy::start(&http).await,
    };
    m2_seed::cross_ticket_references(&f).await;
    let attachments = body(target.get("/v1/projects/{p}/tickets/ticket-one/attachments")).await;
    let row = &attachments["data"]["rows"][0];
    assert_eq!(row["version"], "2");
    assert_eq!(row["sha256"], "ab".repeat(32));
    assert_eq!(row["preview_available"], false);
    assert!(row.get("preview").is_none());
    m2_events::check(&f, &target).await;
    m2_events::history_without_agents(&f, &target).await;
    m2_bounds::check(&f, &target).await;
    assert_scope_and_validators(&f, &target).await;
}

struct Target<'a> {
    http: &'a Http,
    reader: &'a Reader,
    project: String,
    caddy: Option<caddy::Proxy>,
}

impl Target<'_> {
    fn get(&self, path: &str) -> RequestBuilder {
        let path = path.replace("{p}", &self.project);
        if let Some(proxy) = &self.caddy {
            return proxy.get(&path, self.reader);
        }
        self.http
            .browser_request(&self.http.gateway, Method::GET, &path, self.reader)
    }
}

async fn enroll(f: &Fixture) -> Reader {
    enroll_scope(
        f,
        json!([
            {"project_id":PROJECT,"capabilities":["projects_read","tickets_read","events_read",
                 "epics_read","ticket_detail_read","needs_you_read","agents_read"]},
            {"project_id":OTHER_PROJECT,"capabilities":["projects_read","events_read"]}
        ]),
    )
    .await
}

async fn enroll_scope(f: &Fixture, scope: serde_json::Value) -> Reader {
    crate::browser_support::reader::enroll_projects(f, scope, 22).await
}

const ROUTES: &[(&str, &str)] = &[
    ("/v1/tickets", "tickets_page"),
    ("/v1/projects/{p}/tickets?text=First", "tickets_page"),
    ("/v1/projects/{p}/triages", "rows"),
    ("/v1/projects/{p}/triages?triage_id=triage", "rows"),
    ("/v1/projects/{p}/epics", "rows"),
    ("/v1/projects/{p}", "item"),
    ("/v1/projects/{p}/policy", "item"),
    ("/v1/projects/{p}/taxonomy", "item"),
    ("/v1/projects/{p}/tickets/ID-1", "item"),
    ("/v1/projects/{p}/tickets/ticket-one/attempts", "rows"),
    ("/v1/projects/{p}/tickets/ticket-one/review", "rows"),
    ("/v1/projects/{p}/tickets/ticket-one/attachments", "rows"),
    ("/v1/projects/{p}/history?task_id=ticket-one", "rows"),
    ("/v1/workspace?surface=requests", "rows"),
    ("/v1/projects/{p}/requests/ask?more=1", "item"),
    ("/v1/agents/roster?project_id={p}", "rows"),
    ("/v1/agents?project_id={p}&machine_id=machine-test", "rows"),
    ("/v1/agents/agent/received?project_id={p}", "rows"),
];

async fn assert_routes(target: &Target<'_>) {
    for &(path, field) in ROUTES {
        let value = body(target.get(path)).await;
        assert_envelope(path, field, &value);
    }
    // The fixture approval has no verifiable attachment target. Only the extended view is safe.
    let approval = target
        .get("/v1/projects/{p}/requests/ask")
        .send()
        .await
        .unwrap();
    assert_eq!(approval.status(), StatusCode::NOT_FOUND);
    assert_rich_facets(target).await;
    assert_ticket_content(target).await;
    assert_communication(target).await;
}

async fn assert_rich_facets(target: &Target<'_>) {
    let filter = encode_secret(br#"{"view":{"surface":"tickets","status_filter":"queued","tag_filter":"all","group_by":"status","order_by":"manual","epic_id":"epic"}}"#);
    let response = body(target.get(&format!("/v1/projects/{{p}}/tickets?filter={filter}"))).await;
    let page = &response["data"]["tickets_page"];
    assert_eq!(page["counts"]["matched"], "2");
    assert_eq!(
        page["counts"]["categories"],
        json!([{"category":"queued","count":"2"}])
    );
    assert_eq!(page["units"][0]["kind"], "triage");
}

fn assert_envelope(path: &str, field: &str, value: &serde_json::Value) {
    assert_eq!(value["data"]["schema_version"], 1, "{path}");
    assert!(!value["data"][field].is_null(), "{path}");
    assert!(!value.to_string().contains("PRIVATE_MARKER"), "{path}");
}

async fn assert_ticket_content(target: &Target<'_>) {
    let relation = body(target.get("/v1/projects/{p}/tickets/ticket-one/relations")).await;
    assert_eq!(relation["data"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(relation["data"]["rows"][0]["target_id"], "ticket-two");
    let detail = body(target.get("/v1/projects/{p}/tickets/ticket-one")).await;
    assert_eq!(
        detail["data"]["item"]["evidence"]["sha256"],
        "2b".repeat(32)
    );
    let history = body(target.get("/v1/projects/{p}/history?task_id=ticket-one")).await;
    assert_eq!(history["data"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(
        history["data"]["rows"][0]["text_preview"],
        "Owner-visible note"
    );
}

async fn assert_review_continuation(target: &Target<'_>) {
    let path = "/v1/projects/{p}/tickets/ticket-one/review?limit=1";
    let first = body(target.get(path)).await;
    assert_eq!(first["data"]["rows"][0]["kind"], "gate");
    let cursor = first["data"]["next_cursor"].as_str().unwrap();
    let continued = body(target.get(&format!("{path}&cursor={cursor}"))).await;
    let rows = continued["data"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let finding = &rows[0];
    assert_eq!(finding["kind"], "finding");
    assert_eq!(finding["request_id"], "gate");
    assert_eq!(
        finding["parent_gate"],
        json!({"id":"gate","project_id":PROJECT,"task_id":"ticket-one",
               "gate":"review","manifest_id":"manifest","sha256":"2b".repeat(32)})
    );
}

async fn assert_communication(target: &Target<'_>) {
    let inbox = body(target.get("/v1/workspace?surface=requests&project_id={p}")).await;
    let rows = inbox["data"]["rows"].as_array().unwrap();
    assert_eq!(inbox["data"]["open_count"], rows.len().to_string());
    assert!(rows.iter().any(|row| row["id"] == "ask"));
    assert!(rows.iter().all(|row| row["project_id"] == PROJECT));
    let received = target
        .get("/v1/agents/agent/received?project_id={p}&message_id=private")
        .send()
        .await
        .unwrap();
    assert_eq!(received.status(), StatusCode::OK);
    assert!(received.headers().get(header::ETAG).is_none());
    assert_eq!(received.text().await.unwrap(), "Agent recipient text");
}

async fn assert_native_and_browser_attachments(f: &Fixture, target: &Target<'_>) {
    let native = body(
        target
            .http
            .native
            .get(format!(
                "{}/v1/projects/{PROJECT}/tickets/ticket-one/attachments",
                target.http.url
            ))
            .bearer_auth(&f.owner.access_token),
    )
    .await;
    let attachments = native.get("data").unwrap_or(&native);
    assert_eq!(attachments["attachments"][0]["id"], "image");
    let value = body(target.get("/v1/projects/{p}/tickets/ticket-one/attachments")).await;
    let row = &value["data"]["rows"][0];
    assert_eq!(row["id"], "image");
    assert_eq!(row["version"], "2");
    assert_eq!(row["sha256"], "ab".repeat(32));
    assert_eq!(row["media_type"], "image/png");
    assert_eq!(row["preview_available"], false);
}

async fn assert_scope_and_validators(f: &Fixture, target: &Target<'_>) {
    assert_path_refusals(target).await;
    let path = "/v1/projects/{p}/tickets?text=&limit=1";
    let tag = m2_bounds::unchanged_page(target, path).await;
    f.service
        .revoke_browser_reader(&f.operator, target.reader.revoke())
        .await
        .unwrap();
    let reply = target
        .get(path)
        .header(header::IF_NONE_MATCH, tag)
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
}

async fn assert_path_refusals(target: &Target<'_>) {
    let unknown = browser_selector::encode("unknown-project").unwrap();
    for (path, status) in [
        (format!("/v1/projects/{unknown}/epics"), StatusCode::FORBIDDEN),
        (
            format!("/v1/agents/agent/received?project_id={unknown}"),
            StatusCode::FORBIDDEN,
        ),
        (
            "/v1/projects/project-identity/tickets/ticket-one".into(),
            StatusCode::FORBIDDEN,
        ),
        (
            "/v1/workspace?surface=requests&project_id=not_canonical".into(),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        assert_eq!(
            target.get(&path).send().await.unwrap().status(),
            status,
            "{path}"
        );
    }
}
