#[path = "ingress/credentials.rs"]
mod credentials;
#[path = "ingress/events.rs"]
mod events;

use credentials::assert_http_pair_and_refresh;
use events::{assert_quiet_scope_wake, assert_stream_limit};

use super::{Fixture, Key, LOGIN, ORIGIN, PROJECT, Reader, approve, enroll};
use axum::http::StatusCode;
use checklist_api_registry::registry::{Access, deployment_routes};
use checklist_domain::browser_selector;
use checklist_store_activity_service::events::{Wake, WakeListener};
use reqwest::{Client, Method, RequestBuilder};
use serde_json::{Value, json};
use std::{net::IpAddr, time::Duration};
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};

const API_HOST: &str = "checklist.nalgrove.home.arpa";
const SERVER: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 77));
const GATEWAY: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 78));

#[tokio::test]
async fn browser_tls_ingress_denies_native_dispatch_and_projects_only_its_scope() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = enroll(&f).await;
    let (http, _running) = Http::start(&f).await;
    assert_denials(&f, &http, &reader).await;
    seed_tickets(&f).await;
    assert_reader(&http, &reader).await;
    super::partial::assert_partial_grants(&f, &http).await;
    assert_http_pair_and_refresh(&f, &http).await;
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
        json!([{"id":PROJECT,"selector":project_sel,"name":PROJECT,"tickets_readable":true}])
    );
    let bootstrap = body(request("/v1/workspace/bootstrap")).await;
    assert_eq!(bootstrap["data"], projects["data"]);
    assert_eq!(bootstrap["events_covered"], true);
    let cursor = bootstrap["event_cursor"].as_str().unwrap();
    assert!(!cursor.is_empty());
    assert_ticket_page(http, reader, &project_sel).await;
    for (path, status) in [
        (
            format!("/v1/projects/{other_sel}/tickets"),
            StatusCode::FORBIDDEN,
        ),
        (
            format!("/v1/projects/{unknown_sel}/tickets"),
            StatusCode::FORBIDDEN,
        ),
        (
            format!("/v1/events?project_id={other_sel}"),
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

async fn seed_tickets(f: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.statuses (project_id,id,revision,name,category,sort_order)
            SELECT id,'ready',1,'Ready','queued',1 FROM checklist.projects;
         INSERT INTO checklist.epics (project_id,id,key,revision,name)
            SELECT id,'epic','ID-E1',1,'Fixture Epic' FROM checklist.projects;
         INSERT INTO checklist.tickets (project_id,id,key,revision,epic_id,status_id,title,readiness)
          VALUES ('project-identity','ticket-one','ID-1',1,'epic','ready','First','ready'),
                 ('other-project','outside','ID-1',1,'epic','ready','Private','ready'),
                 ('project-identity','ticket-two','ID-2',1,'epic','ready','Second','ready');",
    ).execute(&f.pool).await.unwrap();
}

pub(super) async fn body(request: RequestBuilder) -> Value {
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}

pub(super) struct Http {
    pub(super) gateway: Client,
    native: Client,
    url: String,
}

struct Running {
    server: JoinHandle<()>,
    wake: JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.server.abort();
        self.wake.abort();
    }
}

impl Http {
    async fn start(f: &Fixture) -> (Self, Running) {
        let socket = TcpListener::bind((SERVER, 8443)).await.unwrap();
        let address = socket.local_addr().unwrap();
        let certificate = rcgen::generate_simple_self_signed(vec![API_HOST.to_owned()]).unwrap();
        let pem = certificate.cert.pem();
        let key = certificate.signing_key.serialize_pem();
        let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
            pem.as_bytes().to_vec(),
            key.into_bytes(),
        )
        .await
        .unwrap();
        let (notify, wakes) = watch::channel(Some(1));
        let listener = WakeListener::connect_browser_pool(&f.pool).await.unwrap();
        let wake = tokio::spawn(forward_wakes(listener, notify));
        let registry = fixture_registry(f);
        let server = tokio::spawn(async move {
            checklist_server::base::serve_browser_ingress_fixture(
                socket, tls, registry, GATEWAY, wakes,
            )
            .await
            .unwrap();
        });
        (
            Self {
                gateway: client(GATEWAY, address, &pem),
                native: client(SERVER, address, &pem),
                url: format!("https://{API_HOST}:8443"),
            },
            Running { server, wake },
        )
    }

    pub(super) fn browser_request(
        &self,
        client: &Client,
        method: Method,
        path: &str,
        reader: &Reader,
    ) -> RequestBuilder {
        client
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(&reader.credentials.access_token)
            .header("X-Checklist-Web-User", LOGIN)
            .header("X-Checklist-Web-Origin", ORIGIN)
            .header("X-Checklist-Web-Session", &reader.session)
            .header("X-Forwarded-For", GATEWAY.to_string())
    }
}

fn client(ip: IpAddr, address: std::net::SocketAddr, pem: &str) -> Client {
    Client::builder()
        .no_proxy()
        .http1_only()
        .local_address(ip)
        .resolve(API_HOST, address)
        .add_root_certificate(reqwest::Certificate::from_pem(pem.as_bytes()).unwrap())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

async fn forward_wakes(mut listener: WakeListener, notify: watch::Sender<Option<u64>>) {
    while matches!(listener.next().await, Ok(Wake::BrowserAuthority)) {
        notify.send_modify(|_| {});
    }
    notify.send_replace(None);
}

fn fixture_registry(f: &Fixture) -> checklist_api_registry::registry::Registry {
    use axum::{Json, response::IntoResponse};
    use checklist_api_registry::registry::{Config, Registry};

    let config = Config {
        pool: f.pool.clone(),
        store: f.store.clone(),
        identity: f.service.clone(),
        verifier: *super::fixtures::RECOVERY_TEST_KEY,
        cursor_key: [73; 32],
        key_version: 1,
        origin: checklist_domain::identity::Origin::parse("https://identity.example").unwrap(),
        transfer_origin: None,
        objects: None,
    };
    let (_, wakes) = watch::channel(());
    Registry::new(
        config,
        wakes,
        |_, value| {
            let mut response = Json(value).into_response();
            response
                .extensions_mut()
                .insert(checklist_api::base::BoundedRawOutput);
            response
        },
        |_, _| StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        |_, _| None,
    )
}
