#[path = "browser_reader_m3/archive.rs"]
mod archive;
#[path = "browser_reader_m3/drafts.rs"]
mod drafts;
#[path = "identity_support/core.rs"]
pub mod fixtures;
#[path = "browser_reader/net.rs"]
pub mod net;
#[path = "browser_reader_m3/objects.rs"]
mod objects;
#[path = "browser_reader/reader.rs"]
pub mod reader;
#[path = "browser_reader_m3/review.rs"]
mod review;
#[path = "browser_reader_m3/roles.rs"]
mod roles;
#[path = "browser_reader/seed.rs"]
pub mod seed;
#[path = "browser_reader_m3/watch.rs"]
mod watch;

use axum::http::{StatusCode, header};
use checklist_domain::{browser_media as wire, browser_selector, identity::Digest};
use fixtures::{Fixture, PROJECT};
use net::Http;
use objects::{Assets, BytesFixture};
use reader::{LOGIN, ORIGIN, Reader};
use reqwest::{Method, RequestBuilder};
use serde_json::{Value, json};

async fn setup() -> (Fixture, Assets, BytesFixture, Reader, Http, net::Running, roles::Profile, objects::EdgeFixture) {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed::seed_tickets(&f).await;
    let assets = Assets::seed(&f).await;
    let origin = BytesFixture::start().await;
    let reader = media_reader(&f).await;
    let (http, running) = Http::with_objects(&f, Some(origin.services(&f))).await;
    let profile = roles::Profile::create(&f).await;
    let edge = origin.edge(&f, &profile).await;
    (f, assets, origin, reader, http, running, profile, edge)
}

#[tokio::test]
async fn exact_browser_sources_and_revocation_through_private_tls() {
    let (f, assets, origin, reader, http, _running, profile, edge) = setup().await;
    let browser = Browser {
        http: &http,
        reader: &reader,
    };
    let project = browser_selector::encode(PROJECT).unwrap();
    let attachment = assets.attachment(&project);
    let lease = verify_attachment(&f, &browser, &attachment).await;
    roles::assert_authority(&f, &profile, &lease, true).await;
    verify_edge(&edge, &lease).await;
    roles::tamper_grant(&f, &edge, &lease).await;
    verify_other_endpoints(&browser, &assets, &project).await;
    drafts::check(&f, &browser, &assets.original(&project)).await;
    review::check(&f, &browser).await;
    verify_refusals(&f, &browser, &attachment).await;
    watch::check(&f, &browser, &attachment, &lease).await;
    roles::assert_authority(&f, &profile, &lease, false).await;
    archive::check(&f, &http, &origin, &edge, &attachment).await;
}

struct Browser<'a> {
    http: &'a Http,
    reader: &'a Reader,
}

impl Browser<'_> {
    fn request(&self, method: Method, route: &str) -> RequestBuilder {
        self.http
            .browser_request(&self.http.gateway, method, route, self.reader)
    }

    fn post(&self, route: &str, value: &Value) -> RequestBuilder {
        self.request(Method::POST, route)
            .header(header::CONTENT_TYPE, "application/json")
            .body(value.to_string())
    }

    async fn lease(&self, route: &str, mut selector: Value) -> Value {
        selector.as_object_mut().unwrap().remove("kind");
        net::body(self.post(route, &selector)).await["data"].clone()
    }
}

async fn media_reader(f: &Fixture) -> Reader {
    let mut reader = reader::enroll(f).await;
    let id = reader.credentials.issuer_id.clone();
    let mut scope = reader.set_scope(1);
    scope.projects[0].capabilities = serde_json::from_value(json!([
        "projects_read",
        "ticket_detail_read",
        "needs_you_read",
        "media_read"
    ]))
    .unwrap();
    f.service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
    reader.session = checklist_domain::identity::encode_secret(
        Digest::hash(id.as_bytes()).as_bytes().get(..16).unwrap(),
    );
    reader
}

async fn verify_attachment(f: &Fixture, browser: &Browser<'_>, selector: &Value) -> Value {
    let before: i64 = command_count(f).await;
    let resolved = net::body(browser.post(wire::RESOLVE, selector)).await;
    assert_eq!(
        resolved["data"],
        json!({
            "size": objects::BODY.len(), "content_type": "video/mp4",
            "representation": "original", "filename": "demo.mp4"
        })
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.identity_browser_read_holds")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(count, 0);
    let mut input = selector.clone();
    input["offset"] = json!(5);
    input["length"] = json!(8);
    let lease = browser.lease(wire::ATTACHMENT, input).await;
    assert_eq!(lease["selector"], *selector);
    assert_eq!(
        lease["grant_id"],
        lease["transfer"]["headers"]["x-checklist-grant"]
    );
    assert_eq!(lease["sha256"], selector["sha256"]);
    assert_eq!(lease["offset"], 5);
    assert_eq!(lease["length"], 8);
    assert_eq!(
        lease["chunk_sha256"],
        Digest::hash(&objects::BODY[5..13]).to_string()
    );
    assert_eq!(command_count(f).await, before);
    lease
}

async fn command_count(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM checklist.commands")
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

async fn verify_needs_you_excludes_media(browser: &Browser<'_>) {
    let inbox = net::body(browser.request(Method::GET, "/v1/workspace?surface=requests")).await;
    let rows = inbox["data"]["rows"].as_array().unwrap();
    assert!(rows.iter().all(|row| row["kind"] != "media"));
}

async fn verify_other_endpoints(browser: &Browser<'_>, assets: &Assets, project: &str) {
    let media = assets.original(project);
    let inbox = net::body(browser.request(
        Method::GET,
        "/v1/workspace?surface=requests&owner_inbox_kind=media",
    ))
    .await;
    let rows = inbox["data"]["rows"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|row| row["id"] == media["item_id"])
        .unwrap();
    assert_eq!(row["originals"][0]["reference_id"], media["reference_id"]);
    assert_eq!(inbox["data"]["open_count"], rows.len().to_string());
    verify_needs_you_excludes_media(browser).await;
    let resolved = net::body(browser.post(wire::RESOLVE, &media)).await;
    assert_eq!(resolved["data"]["representation"], "original");
    let mut input = media.clone();
    input["representation"] = json!("lease");
    input["offset"] = json!(8);
    input["length"] = json!(4);
    let original = browser.lease(wire::ORIGINAL, input).await;
    assert_eq!(
        original["chunk_sha256"],
        Digest::hash(&objects::BODY[8..12]).to_string()
    );
    let icon = assets.icon(project);
    let resolved = net::body(browser.post(wire::RESOLVE, &icon)).await;
    assert_eq!(resolved["data"]["content_type"], "image/png");
    let uri = format!(
        "/v1/projects/{project}/icon/lease?object_id={}&object_version=1&sha256={}",
        icon["object_id"].as_str().unwrap(),
        icon["sha256"].as_str().unwrap(),
    );
    let lease = net::body(browser.request(Method::GET, &uri)).await;
    assert_eq!(lease["data"]["object_id"], icon["object_id"]);
    assert_eq!(lease["data"]["representation"], "icon");
    assert!(lease["data"]["release_secret"].is_string());
}

async fn verify_refusals(f: &Fixture, browser: &Browser<'_>, selector: &Value) {
    let mut wrong = selector.clone();
    wrong["sha256"] = json!("0".repeat(64));
    assert_status(browser.post(wire::RESOLVE, &wrong), StatusCode::NOT_FOUND).await;
    let mut partial = selector.clone();
    partial.as_object_mut().unwrap().remove("kind");
    partial["offset"] = json!(0);
    assert_status(
        browser.post(wire::ATTACHMENT, &partial),
        StatusCode::BAD_REQUEST,
    )
    .await;
    partial["length"] = json!(objects::BODY.len() + 1);
    assert_status(
        browser.post(wire::ATTACHMENT, &partial),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let m1 = reader::enroll(f).await;
    let m1 = Browser {
        http: browser.http,
        reader: &m1,
    };
    assert_status(m1.post(wire::RESOLVE, selector), StatusCode::FORBIDDEN).await;
    let native = browser.http.browser_request(
        &browser.http.native,
        Method::POST,
        wire::ATTACHMENT,
        browser.reader,
    );
    assert_status(native, StatusCode::FORBIDDEN).await;
}

async fn verify_edge(edge: &objects::EdgeFixture, lease: &Value) {
    let request = edge.read(lease);
    for (name, value) in [
        ("origin", "https://unrelated.example"),
        ("sec-fetch-site", "cross-site"),
        ("sec-fetch-site", "same-origin"),
        ("sec-fetch-dest", "video"),
    ] {
        let refused = request
            .try_clone()
            .unwrap()
            .header(name, value)
            .send()
            .await
            .unwrap();
        assert!(!refused.status().is_success());
        assert!(
            !refused
                .headers()
                .contains_key("access-control-allow-origin")
        );
    }
    assert_status(
        edge.request(Method::OPTIONS, lease),
        StatusCode::METHOD_NOT_ALLOWED,
    )
    .await;
    let reply = request.send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(reply.bytes().await.unwrap().as_ref(), &objects::BODY[5..13]);
}

async fn assert_status(request: RequestBuilder, status: StatusCode) {
    let response = request.send().await.unwrap();
    let actual = response.status();
    assert_eq!(actual, status, "{}", response.text().await.unwrap());
}

#[tokio::test]
async fn earlier_request_original_survives_replacement() {
    let (f, assets, _origin, reader, http, _running, _profile, edge) = setup().await;
    let browser = Browser { http: &http, reader: &reader };
    let project = browser_selector::encode(PROJECT).unwrap();
    let first = assets.attachment(&project);
    sqlx::raw_sql("UPDATE checklist.object_references SET active=false WHERE ref_id='media-attachment';
         UPDATE checklist.attachments SET revision=2,sha256=decode(repeat('ab',32),'hex') WHERE id='media-attachment';
         WITH replacement AS (
           INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
             object_key,display_name,size,sha256,state,created_at,updated_at)
           SELECT gen_random_uuid(),object_series_id,project_id,ticket_id,kind,1,2,bucket,object_key||'.new',
             'updated.mp4',size,decode(repeat('ab',32),'hex'),'available',now(),now()
           FROM checklist.objects WHERE display_name='demo.mp4'
           RETURNING id,project_id,ticket_id)
         INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
           SELECT id,'attachment','media-attachment','original',project_id,ticket_id,true FROM replacement")
        .execute(&f.pool).await.unwrap();
    let lease = verify_attachment(&f, &browser, &first).await;
    verify_edge(&edge, &lease).await;
}
