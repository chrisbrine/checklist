//! Real-TLS unit tests for egress SSRF, redirects, header stripping, streaming caps and dual CA split.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

use axum::{
    Router,
    http::{HeaderMap, HeaderValue},
    routing::get,
};
use checklist_integration_core::SourceError;
use reqwest::header::{AUTHORIZATION, COOKIE, HeaderName};

use super::test_fixtures::{
    CountingSink, RebindingDns, TestCa, build_remapped_client, build_test_egress_client,
    gitea_manifest, github_dns_entry, github_manifest, rate_limit_test_handler, redirect_response,
    spawn_github_fixture, spawn_tls, streamed_bytes,
};
use super::*;
use crate::config::PinnedGiteaTarget;

async fn spawn_redirect_fixture(ca: &TestCa) -> (SocketAddr, SocketAddr) {
    let target_router = Router::new().route(
        "/asset",
        get(|headers: HeaderMap| async move {
            let auth = headers.contains_key(AUTHORIZATION);
            let cookie = headers.contains_key(COOKIE);
            let keep = headers.contains_key("x-keep");
            format!("{{\"auth\":{auth},\"cookie\":{cookie},\"keep\":{keep}}}")
        }),
    );
    let target_addr = spawn_tls(
        target_router,
        ca.server_tls("objects.githubusercontent.com").await,
    )
    .await;
    let target_url = format!(
        "https://objects.githubusercontent.com:{}/asset",
        target_addr.port()
    );
    let origin_router = Router::new()
        .route(
            "/redir",
            get(move || async move { redirect_response(&target_url) }),
        )
        .route("/loop", get(|| async { redirect_response("/loop") }))
        .route(
            "/to-private",
            get(|| async { redirect_response("https://169.254.169.254/latest/meta-data") }),
        )
        .route(
            "/to-http",
            get(|| async { redirect_response("http://objects.githubusercontent.com/asset") }),
        )
        .route(
            "/to-evil",
            get(|| async { redirect_response("https://evil.example.net/steal") }),
        );
    let origin_addr = spawn_tls(origin_router, ca.server_tls("api.github.com").await).await;
    (origin_addr, target_addr)
}

#[tokio::test]
async fn cross_host_redirect_strips_credentials_and_enforces_hops_and_ssrf() {
    let ca = TestCa::new("Public Test CA");
    let (origin_addr, target_addr) = spawn_redirect_fixture(&ca).await;
    let client = build_remapped_client(&ca.ca_pem, origin_addr, target_addr);
    let manifest = github_manifest();
    let rl = RateLimitScheduler::default();

    let mut req = EgressRequest::get(
        format!("https://api.github.com:{}/redir", origin_addr.port()),
        "corr-redir-1",
    );
    req.headers
        .insert(AUTHORIZATION, HeaderValue::from_static("Bearer ghp_secret"));
    req.headers
        .insert(COOKIE, HeaderValue::from_static("sid=secret"));
    req.headers.insert(
        HeaderName::from_static("x-keep"),
        HeaderValue::from_static("yes"),
    );
    let resp = client.execute(&manifest, req, &rl).await.expect("redirect");
    assert_eq!(resp.redirects_followed, 1);
    assert_eq!(resp.final_host, "objects.githubusercontent.com");
    assert_eq!(resp.body, br#"{"auth":false,"cookie":false,"keep":true}"#);

    let cases = [
        ("/loop", EgressError::TooManyRedirects),
        ("/to-private", EgressError::SsrfBlocked),
        ("/to-http", EgressError::NonHttpsScheme),
        ("/to-evil", EgressError::HostDisallowed),
    ];
    for (path, expected) in cases {
        let r = EgressRequest::get(
            format!("https://api.github.com:{}{path}", origin_addr.port()),
            "corr-refuse",
        );
        assert_eq!(
            client.execute(&manifest, r, &rl).await.unwrap_err(),
            expected
        );
    }
}

fn build_dual_ca_client(
    public_ca: Vec<u8>,
    fleet_ca: Vec<u8>,
    fleet_github: SocketAddr,
    fleet_gitea: SocketAddr,
) -> EgressHttpClient {
    let dns = HashMap::from([
        github_dns_entry(),
        (
            "gitea.fleet.test".to_owned(),
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        ),
    ]);
    build_test_egress_client(
        public_ca,
        Some(fleet_ca),
        Some(PinnedGiteaTarget {
            host: "gitea.fleet.test".to_owned(),
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: fleet_gitea.port(),
        }),
        dns,
        HashMap::from([("api.github.com".to_owned(), fleet_github)]),
    )
}

async fn dual_ca_ping(
    client: &EgressHttpClient,
    manifest: &IntegrationProviderManifest,
    host: &str,
    port: u16,
    cid: &str,
) -> Result<Vec<u8>, EgressError> {
    let rl = RateLimitScheduler::default();
    let req = EgressRequest::get(format!("https://{host}:{port}/ping"), cid);
    client.execute(manifest, req, &rl).await.map(|r| r.body)
}

#[tokio::test]
async fn dual_ca_trust_split_isolates_public_and_fleet_gitea() {
    let public_ca = TestCa::new("Public Test CA");
    let fleet_ca = TestCa::new("Fleet Private CA");
    let ok = Router::new().route("/ping", get(|| async { "ok" }));
    let fleet_gh = spawn_tls(ok.clone(), fleet_ca.server_tls("api.github.com").await).await;
    let fleet_gt = spawn_tls(ok.clone(), fleet_ca.server_tls("gitea.fleet.test").await).await;
    let pub_gt = spawn_tls(ok, public_ca.server_tls("gitea.fleet.test").await).await;
    let client = build_dual_ca_client(
        public_ca.ca_pem.clone(),
        fleet_ca.ca_pem.clone(),
        fleet_gh,
        fleet_gt,
    );
    let (gh, gt) = (github_manifest(), gitea_manifest());
    assert_eq!(
        dual_ca_ping(&client, &gh, "api.github.com", fleet_gh.port(), "ca-1")
            .await
            .unwrap_err(),
        EgressError::TransportFailed
    );
    assert_eq!(
        dual_ca_ping(&client, &gt, "gitea.fleet.test", fleet_gt.port(), "ca-2")
            .await
            .expect("fleet CA"),
        b"ok"
    );
    assert_eq!(
        dual_ca_ping(&client, &gt, "gitea.fleet.test", pub_gt.port(), "ca-3")
            .await
            .unwrap_err(),
        EgressError::HostDisallowed
    );
    let symmetric = build_dual_ca_client(public_ca.ca_pem, fleet_ca.ca_pem, fleet_gh, pub_gt);
    assert_eq!(
        dual_ca_ping(&symmetric, &gt, "gitea.fleet.test", pub_gt.port(), "ca-4")
            .await
            .unwrap_err(),
        EgressError::TransportFailed
    );
}

async fn rebound_redirect_handler(port: Arc<AtomicUsize>) -> axum::response::Response {
    let next = port.load(std::sync::atomic::Ordering::SeqCst);
    redirect_response(&format!("https://api.github.com:{next}/rebound"))
}

#[tokio::test]
async fn dns_rebinding_to_loopback_is_blocked_before_connect() {
    let ca = TestCa::new("Public Test CA");
    let rebound_port = Arc::new(AtomicUsize::new(0));
    let rebound_port_ref = Arc::clone(&rebound_port);
    let router = Router::new().route(
        "/start",
        get(move || rebound_redirect_handler(Arc::clone(&rebound_port_ref))),
    );
    let addr = spawn_tls(router, ca.server_tls("api.github.com").await).await;
    let next_port = if addr.port() == u16::MAX {
        addr.port() - 1
    } else {
        addr.port() + 1
    };
    rebound_port.store(usize::from(next_port), std::sync::atomic::Ordering::SeqCst);
    let dns = Arc::new(RebindingDns {
        host: "api.github.com".to_owned(),
        calls: AtomicUsize::new(0),
    });
    let rebind_client = EgressHttpClient::new_with_test_dial_remap(
        EgressConfig {
            public_ca_pem: Some(ca.ca_pem),
            fleet_ca_pem: None,
            pinned_gitea: None,
            dns_lookup: Some(Arc::clone(&dns) as Arc<dyn DnsLookup>),
        },
        Arc::new(HashMap::from([("api.github.com".to_owned(), addr)])),
    )
    .expect("build rebind client");
    let rl = RateLimitScheduler::default();
    let req = EgressRequest::get(
        format!("https://api.github.com:{}/start", addr.port()),
        "corr-rebind",
    );
    assert_eq!(
        rebind_client
            .execute(&github_manifest(), req, &rl)
            .await
            .unwrap_err(),
        EgressError::SsrfBlocked
    );
    assert_eq!(dns.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn streaming_response_and_attachment_caps_abort_without_buffering() {
    let router = Router::new()
        .route(
            "/big-json",
            get(|| async { streamed_bytes(9 * 1024 * 1024) }),
        )
        .route(
            "/big-att",
            get(|| async { streamed_bytes(26 * 1024 * 1024) }),
        );
    let (addr, client, manifest, rl) = spawn_github_fixture(router).await;

    let big_json = EgressRequest::get(
        format!("https://api.github.com:{}/big-json", addr.port()),
        "corr-json-cap",
    );
    assert!(matches!(
        client.execute(&manifest, big_json, &rl).await,
        Err(EgressError::ResponseTooLarge { .. })
    ));

    let mut big_att = EgressRequest::get(
        format!("https://api.github.com:{}/big-att", addr.port()),
        "corr-att-cap",
    );
    big_att.max_response_bytes = checklist_integration_core::ATTACHMENT_MAX_BYTES;
    let mut sink = CountingSink { total: 0 };
    let att_err = client
        .stream_attachment(&manifest, big_att, "huge.bin", &mut sink, &rl)
        .await
        .unwrap_err();
    assert!(matches!(att_err, SourceError::AttachmentTooLarge { .. }));
    assert!(sink.total <= checklist_integration_core::ATTACHMENT_MAX_BYTES);
}

#[tokio::test]
async fn retry_after_header_delays_subsequent_egress_request() {
    let hits = Arc::new(AtomicUsize::new(0));
    let router = Router::new().route(
        "/rl",
        get(move || rate_limit_test_handler(Arc::clone(&hits))),
    );
    let (addr, client, manifest, rl) = spawn_github_fixture(router).await;

    let first = EgressRequest::get(format!("https://api.github.com:{}/rl", addr.port()), "rl-1");
    assert!(matches!(
        client.execute(&manifest, first, &rl).await,
        Err(EgressError::RateLimited {
            retry_after_at: Some(_)
        })
    ));
    let before = Instant::now();
    let second = EgressRequest::get(format!("https://api.github.com:{}/rl", addr.port()), "rl-2");
    let reply = client
        .execute(&manifest, second, &rl)
        .await
        .expect("second call succeeds after Retry-After delay");
    assert_eq!(reply.body, b"ok");
    assert!(before.elapsed() >= Duration::from_millis(800));
}
