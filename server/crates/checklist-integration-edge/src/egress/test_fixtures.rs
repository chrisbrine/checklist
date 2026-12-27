#![cfg(test)]
//! Shared TLS, DNS, manifest and mock-server fixtures for `egress::tests`.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{
    Router,
    body::Body,
    http::{StatusCode, header},
    response::Response,
};
use axum_server::tls_rustls::RustlsConfig;
use checklist_integration_core::{
    ApiVersionPin, AttachmentSink, CredentialKind, DisplayNoun, HostMode,
    IntegrationProviderManifest, NormalizedExternalState, ProviderCapabilities, ProviderCategory,
    ProviderHostConfig, REGISTRY_VERSION, RateLimitHints, SetupMethodDescriptor, SetupMethodKind,
    SourceError, SourceFuture,
};
use futures_util::stream;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};

use super::{DnsLookup, DnsLookupFuture, EgressConfig, EgressHttpClient};
use crate::config::PinnedGiteaTarget;
use crate::error::EgressError;

pub(crate) struct TestCa {
    issuer: CertifiedIssuer<'static, KeyPair>,
    pub(crate) ca_pem: Vec<u8>,
}

impl TestCa {
    pub(crate) fn new(cn: &str) -> Self {
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, cn);
        let key = KeyPair::generate().expect("generate CA key");
        let issuer = CertifiedIssuer::self_signed(params, key).expect("self-sign CA");
        let ca_pem = issuer.pem().into_bytes();
        Self { issuer, ca_pem }
    }

    pub(crate) async fn server_tls(&self, dns_name: &str) -> RustlsConfig {
        self.server_tls_sans(&[dns_name]).await
    }

    pub(crate) async fn server_tls_sans(&self, dns_names: &[&str]) -> RustlsConfig {
        let leaf_key = KeyPair::generate().expect("generate leaf key");
        let names: Vec<String> = dns_names.iter().map(|s| (*s).to_owned()).collect();
        let params = CertificateParams::new(names).expect("leaf params");
        let cert = params
            .signed_by(&leaf_key, &self.issuer)
            .expect("sign leaf cert");
        RustlsConfig::from_pem(
            cert.pem().into_bytes(),
            leaf_key.serialize_pem().into_bytes(),
        )
        .await
        .expect("build rustls server config")
    }
}

pub(crate) struct StaticDns(pub(crate) HashMap<String, Vec<IpAddr>>);

impl DnsLookup for StaticDns {
    fn lookup<'a>(&'a self, host: &'a str, _port: u16) -> DnsLookupFuture<'a> {
        let ips = self.0.get(&host.to_ascii_lowercase()).cloned();
        Box::pin(async move { ips.ok_or(EgressError::DnsFailed) })
    }
}

pub(super) struct RebindingDns {
    pub(super) host: String,
    pub(super) calls: AtomicUsize,
}

impl DnsLookup for RebindingDns {
    fn lookup<'a>(&'a self, host: &'a str, _port: u16) -> DnsLookupFuture<'a> {
        let matched = host.eq_ignore_ascii_case(&self.host);
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        let result = if !matched {
            Err(EgressError::DnsFailed)
        } else if n == 0 {
            Ok(vec![IpAddr::V4(Ipv4Addr::new(140, 82, 121, 6))])
        } else {
            Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])
        };
        Box::pin(async move { result })
    }
}

pub(super) struct CountingSink {
    pub(super) total: u64,
}

impl AttachmentSink for CountingSink {
    fn write_chunk<'a>(&'a mut self, chunk: &'a [u8]) -> SourceFuture<'a, Result<(), SourceError>> {
        Box::pin(async move {
            self.total = self.total.saturating_add(chunk.len() as u64);
            Ok(())
        })
    }
}

fn token_setup_method() -> SetupMethodDescriptor {
    SetupMethodDescriptor {
        kind: SetupMethodKind::Token,
        label: "Token".into(),
        attribution: "Comments appear under your account.".into(),
        inputs: vec![],
        steps: vec!["Paste token.".into()],
        settings_page: None,
        permissions: vec![],
        expiry_note: None,
    }
}

fn make_noun(singular: &str, plural: &str) -> DisplayNoun {
    DisplayNoun {
        singular: singular.to_owned(),
        plural: plural.to_owned(),
    }
}

pub(crate) fn github_manifest() -> IntegrationProviderManifest {
    let state_labels = NormalizedExternalState::ALL
        .into_iter()
        .map(|s| (s, s.default_label().to_owned()))
        .collect();
    IntegrationProviderManifest {
        id: "github".into(),
        registry_version: REGISTRY_VERSION,
        adapter_version: "0.1.0".into(),
        enabled: true,
        display_name: "GitHub".into(),
        summary: "GitHub issues".into(),
        category: ProviderCategory::CodeHost,
        item_noun: make_noun("issue", "issues"),
        scope_noun: make_noun("repository", "repositories"),
        scope_placeholder: "owner/repo".into(),
        default_triage_name: "GitHub issues".into(),
        host: ProviderHostConfig {
            mode: HostMode::Fixed,
            default_host: Some("api.github.com".into()),
        },
        host_allowlist_templates: vec![
            "api.github.com".into(),
            "objects.githubusercontent.com".into(),
        ],
        api_version_pin: ApiVersionPin {
            header_name: Some("X-GitHub-Api-Version".into()),
            version_value: "2022-11-28".into(),
        },
        credential_kinds: vec![CredentialKind::FineGrainedPat],
        capabilities: ProviderCapabilities {
            intake: true,
            full_fetch: true,
            attachments: true,
            ..ProviderCapabilities::default()
        },
        setup_methods: vec![token_setup_method()],
        actions: vec![],
        state_labels,
        rate_limit_hints: RateLimitHints {
            max_concurrent_requests: 2,
            default_page_size: 25,
            supports_etag: true,
            respects_retry_after: true,
            reset_header: Some("X-RateLimit-Reset".into()),
        },
    }
}

pub(super) fn gitea_manifest() -> IntegrationProviderManifest {
    let mut m = github_manifest();
    m.id = "gitea".to_owned();
    m.display_name = "Gitea".to_owned();
    m.host = ProviderHostConfig {
        mode: HostMode::Configurable,
        default_host: Some("gitea.fleet.test".to_owned()),
    };
    m.host_allowlist_templates = vec!["{host}".to_owned()];
    m
}

pub(crate) async fn spawn_tls(router: Router, tls: RustlsConfig) -> SocketAddr {
    let std_listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = std_listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        let _ = axum_server::from_tcp_rustls(std_listener, tls)
            .expect("tls server")
            .serve(router.into_make_service())
            .await;
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    addr
}

pub(super) fn build_test_egress_client(
    public_ca_pem: Vec<u8>,
    fleet_ca_pem: Option<Vec<u8>>,
    pinned_gitea: Option<PinnedGiteaTarget>,
    dns_entries: HashMap<String, Vec<IpAddr>>,
    remap: HashMap<String, SocketAddr>,
) -> EgressHttpClient {
    EgressHttpClient::new_with_test_dial_remap(
        EgressConfig {
            public_ca_pem: Some(public_ca_pem),
            fleet_ca_pem,
            pinned_gitea,
            dns_lookup: Some(Arc::new(StaticDns(dns_entries))),
        },
        Arc::new(remap),
    )
    .expect("build test egress client")
}

pub(super) fn github_dns_entry() -> (String, Vec<IpAddr>) {
    (
        "api.github.com".to_owned(),
        vec![IpAddr::V4(Ipv4Addr::new(140, 82, 121, 6))],
    )
}

pub(crate) fn build_remapped_client(
    ca_pem: &[u8],
    origin_addr: SocketAddr,
    target_addr: SocketAddr,
) -> EgressHttpClient {
    let dns = HashMap::from([
        github_dns_entry(),
        (
            "objects.githubusercontent.com".to_owned(),
            vec![IpAddr::V4(Ipv4Addr::new(185, 199, 108, 133))],
        ),
    ]);
    let remap = HashMap::from([
        ("api.github.com".to_owned(), origin_addr),
        ("objects.githubusercontent.com".to_owned(), target_addr),
    ]);
    build_test_egress_client(ca_pem.to_vec(), None, None, dns, remap)
}

pub(super) async fn spawn_github_fixture(
    router: Router,
) -> (
    SocketAddr,
    EgressHttpClient,
    IntegrationProviderManifest,
    crate::rate_limit::RateLimitScheduler,
) {
    let ca = TestCa::new("Public Test CA");
    let addr = spawn_tls(router, ca.server_tls("api.github.com").await).await;
    let client = build_remapped_client(&ca.ca_pem, addr, addr);
    (
        addr,
        client,
        github_manifest(),
        crate::rate_limit::RateLimitScheduler::default(),
    )
}

pub(super) fn redirect_response(location: &str) -> Response {
    Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, location)
        .body(Body::empty())
        .unwrap()
}

pub(super) fn streamed_bytes(total: usize) -> Response {
    let chunk_size = 64 * 1024;
    let count = total.div_ceil(chunk_size);
    let body_stream = stream::iter((0..count).map(move |idx| {
        let len = if (idx + 1) * chunk_size > total {
            total - idx * chunk_size
        } else {
            chunk_size
        };
        Ok::<Vec<u8>, std::io::Error>(vec![b'x'; len])
    }));
    Response::builder()
        .status(StatusCode::OK)
        .body(Body::from_stream(body_stream))
        .unwrap()
}

pub(super) async fn rate_limit_test_handler(hits: Arc<AtomicUsize>) -> Response {
    if hits.fetch_add(1, Ordering::SeqCst) == 0 {
        Response::builder()
            .status(StatusCode::TOO_MANY_REQUESTS)
            .header(header::RETRY_AFTER, "1")
            .body(Body::empty())
            .unwrap()
    } else {
        Response::builder()
            .status(StatusCode::OK)
            .body(Body::from("ok"))
            .unwrap()
    }
}
