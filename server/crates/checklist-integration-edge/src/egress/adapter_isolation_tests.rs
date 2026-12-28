//! Security tests proving CA trust-split and post-DNS SSRF isolation across all three
//! production adapters (`GiteaIssueSource`, `GitHubIssueSource`, `SentryIssueSource`) wired
//! with `EgressHttpClient::public_adapter_client()` (`f-1`, `a-1`).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::{
    Router,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
    routing::get,
};
use axum_server::tls_rustls::RustlsConfig;
use checklist_integration_core::{
    CredentialKind, DEFAULT_MAX_RESPONSE_BYTES, EdgeRequestContext, IssueSource,
    ResolvedCredential, SourceError,
};
use checklist_integration_gitea::{GiteaClientConfig, GiteaIssueSource};
use checklist_integration_github::{GitHubClientConfig, GitHubIssueSource};
use checklist_integration_sentry::{SentryConfig, SentryIssueSource};
use time::OffsetDateTime;

use super::test_fixtures::{StaticDns, TestCa, spawn_tls};
use super::{EgressConfig, EgressHttpClient};

async fn spawn_multi_provider_tls(tls: RustlsConfig) -> (SocketAddr, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let (h1, h2, h3, h4) = (
        Arc::clone(&hits),
        Arc::clone(&hits),
        Arc::clone(&hits),
        Arc::clone(&hits),
    );
    let gitea_user = move || {
        h1.fetch_add(1, Ordering::SeqCst);
        async move {
            let mut hdrs = HeaderMap::new();
            hdrs.insert(
                "x-oauth-scopes",
                HeaderValue::from_static("read:repository, write:issue"),
            );
            let body = r#"{"id":1,"login":"pub-bot","full_name":"Bot","email":"b@pub.test"}"#;
            (StatusCode::OK, hdrs, body).into_response()
        }
    };
    let gh_user = move || {
        h2.fetch_add(1, Ordering::SeqCst);
        async move { (StatusCode::OK, r#"{"login":"octo","name":"Octo"}"#) }
    };
    let sentry_idx = move || {
        h3.fetch_add(1, Ordering::SeqCst);
        async move {
            (
                StatusCode::OK,
                r#"{"auth":{"scopes":["event:write","org:read","project:read"]}}"#,
            )
        }
    };
    let sentry_orgs = move || {
        h4.fetch_add(1, Ordering::SeqCst);
        async move {
            (
                StatusCode::OK,
                r#"[{"slug":"acme","name":"Acme","links":{"regionUrl":"https://sentry.io"}}]"#,
            )
        }
    };
    let app = Router::new()
        .route("/api/v1/user", get(gitea_user))
        .route(
            "/api/v1/user/repos",
            get(|| async { (StatusCode::OK, "[]") }),
        )
        .route("/user", get(gh_user))
        .route("/user/repos", get(|| async { (StatusCode::OK, "[]") }))
        .route("/api/0/", get(sentry_idx))
        .route("/api/0/organizations/", get(sentry_orgs));
    let addr = spawn_tls(app, tls).await;
    (addr, hits)
}

fn req_ctx(host: &str) -> EdgeRequestContext {
    EdgeRequestContext {
        correlation_id: "corr-iso".to_owned(),
        host: host.to_owned(),
        observed_at: OffsetDateTime::now_utc(),
        max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
    }
}

fn build_remapped_egress(
    pub_ca: &[u8],
    fleet_ca: &[u8],
    dns_entries: HashMap<String, Vec<IpAddr>>,
    target: SocketAddr,
) -> EgressHttpClient {
    let remap = HashMap::from([
        ("gitea.public.test".to_owned(), target),
        ("api.github.com".to_owned(), target),
        ("sentry.io".to_owned(), target),
    ]);
    EgressHttpClient::new_with_test_dial_remap(
        EgressConfig {
            public_ca_pem: Some(pub_ca.to_vec()),
            fleet_ca_pem: Some(fleet_ca.to_vec()),
            pinned_gitea: None,
            dns_lookup: Some(Arc::new(StaticDns(dns_entries))),
        },
        Arc::new(remap),
    )
    .expect("build test egress")
}

async fn run_all_three_validations(
    egress: &EgressHttpClient,
) -> (
    Result<String, SourceError>,
    Result<String, SourceError>,
    Result<String, SourceError>,
) {
    let client = egress.public_adapter_client();
    let gt = GiteaIssueSource::with_client(GiteaClientConfig::default(), client.clone());
    let gh = GitHubIssueSource::with_client(GitHubClientConfig::default(), client.clone());
    let sn = SentryIssueSource::with_client(SentryConfig::default(), client);

    let gt_cred = ResolvedCredential::new(CredentialKind::BotToken, "gt_tok", "gitea.public.test");
    let gh_cred =
        ResolvedCredential::new(CredentialKind::FineGrainedPat, "gh_tok", "api.github.com");
    let sn_cred = ResolvedCredential::new(
        CredentialKind::InternalIntegrationToken,
        "sn_tok",
        "sentry.io",
    );

    let r_gt = gt
        .validate_credential(&req_ctx("gitea.public.test"), &gt_cred)
        .await
        .map(|a| a.account_display);
    let r_gh = gh
        .validate_credential(&req_ctx("api.github.com"), &gh_cred)
        .await
        .map(|a| a.account_display);
    let r_sn = sn
        .validate_credential(&req_ctx("sentry.io"), &sn_cred)
        .await
        .map(|a| a.account_display);
    (r_gt, r_gh, r_sn)
}

#[tokio::test]
async fn public_adapter_client_rejects_fleet_ca_and_trusts_only_public_ca() {
    let sans = ["gitea.public.test", "api.github.com", "sentry.io"];
    let pub_ca = TestCa::new("Public Root CA");
    let fleet_ca = TestCa::new("Fleet Private CA");
    let (fleet_addr, fleet_hits) =
        spawn_multi_provider_tls(fleet_ca.server_tls_sans(&sans).await).await;
    let (pub_addr, pub_hits) = spawn_multi_provider_tls(pub_ca.server_tls_sans(&sans).await).await;
    let public_ip = vec![IpAddr::V4(Ipv4Addr::new(140, 82, 121, 6))];
    let dns = HashMap::from([
        ("gitea.public.test".to_owned(), public_ip.clone()),
        ("api.github.com".to_owned(), public_ip.clone()),
        ("sentry.io".to_owned(), public_ip),
    ]);

    // All three adapters (unpinned Gitea, GitHub, Sentry) MUST reject Fleet-CA-signed servers.
    let fleet_egress =
        build_remapped_egress(&pub_ca.ca_pem, &fleet_ca.ca_pem, dns.clone(), fleet_addr);
    let (r_gt, r_gh, r_sn) = run_all_three_validations(&fleet_egress).await;
    assert!(matches!(r_gt, Err(SourceError::ProviderUnreachable { .. })));
    assert!(matches!(r_gh, Err(SourceError::ProviderUnreachable { .. })));
    assert!(matches!(r_sn, Err(SourceError::ProviderUnreachable { .. })));
    assert_eq!(fleet_hits.load(Ordering::SeqCst), 0);

    // The exact same adapters MUST succeed against a public-CA-signed server.
    let pub_egress = build_remapped_egress(&pub_ca.ca_pem, &fleet_ca.ca_pem, dns, pub_addr);
    let (ok_gt, ok_gh, ok_sn) = run_all_three_validations(&pub_egress).await;
    assert_eq!(ok_gt.expect("unpinned gitea pub ca"), "@pub-bot");
    assert_eq!(ok_gh.expect("github pub ca"), "@octo");
    assert_eq!(ok_sn.expect("sentry pub ca"), "Sentry account");
    assert!(pub_hits.load(Ordering::SeqCst) >= 3);
}

#[tokio::test]
async fn public_adapter_client_blocks_post_dns_ssrf_for_all_three_adapters() {
    let sans = ["gitea.public.test", "api.github.com", "sentry.io"];
    let pub_ca = TestCa::new("Public Root CA");
    let fleet_ca = TestCa::new("Fleet Private CA");
    let (pub_addr, hits) = spawn_multi_provider_tls(pub_ca.server_tls_sans(&sans).await).await;
    let ssrf_dns = HashMap::from([
        (
            "gitea.public.test".to_owned(),
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        ),
        (
            "api.github.com".to_owned(),
            vec![IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3))],
        ),
        (
            "sentry.io".to_owned(),
            vec![IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))],
        ),
    ]);
    let egress = build_remapped_egress(&pub_ca.ca_pem, &fleet_ca.ca_pem, ssrf_dns, pub_addr);
    let (r_gt, r_gh, r_sn) = run_all_three_validations(&egress).await;
    assert!(matches!(r_gt, Err(SourceError::ProviderUnreachable { .. })));
    assert!(matches!(r_gh, Err(SourceError::ProviderUnreachable { .. })));
    assert!(matches!(r_sn, Err(SourceError::ProviderUnreachable { .. })));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}
