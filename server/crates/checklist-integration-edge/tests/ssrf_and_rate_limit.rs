//! Integration tests for SSRF IP/DNS refusal, host allowlist enforcement,
//! pinned Gitea exception, and rate-limit/concurrency scheduling.

mod support;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use checklist_integration_core::HostMode;
use checklist_integration_edge::{
    DnsLookup, DnsLookupFuture, EgressConfig, EgressError, EgressHttpClient, EgressRequest,
    PinnedGiteaTarget, RateLimitScheduler, ResponseRateHeaders, is_disallowed_ip,
    parse_reset_timestamp, parse_retry_after, validate_resolved_ip, validate_target_url,
};
use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use time::OffsetDateTime;

use support::{EdgeHarnessOpts, build_fake_registry, sample_manifest, sample_scope, spawn_edge};

struct FixedIpsDns(Vec<IpAddr>);

impl DnsLookup for FixedIpsDns {
    fn lookup<'a>(&'a self, _host: &'a str, _port: u16) -> DnsLookupFuture<'a> {
        let ips = self.0.clone();
        Box::pin(async move { Ok(ips) })
    }
}

#[test]
fn ssrf_ip_guard_blocks_all_private_local_mapped_and_special_ranges() {
    let blocked: [&str; 22] = [
        "0.0.0.0",
        "127.0.0.1",
        "127.255.255.254",
        "10.0.0.1",
        "172.16.0.1",
        "172.31.255.254",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "100.127.255.254",
        "192.0.2.1",
        "198.18.0.1",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "fc00::1",
        "fd00::1",
        "fe80::1",
        "ff02::1",
    ];
    for raw in blocked {
        let ip: IpAddr = raw.parse().unwrap();
        assert!(is_disallowed_ip(ip), "expected SSRF block for {raw}");
    }
    for mapped in [
        Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x7f00, 0x0001),
        Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xa9fe, 0xa9fe),
        Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x0a00, 0x0001),
        Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x5db8, 0xd822),
    ] {
        assert!(is_disallowed_ip(IpAddr::V6(mapped)), "mapped IPv6 {mapped}");
    }
    let public_v4 = IpAddr::V4(Ipv4Addr::new(140, 82, 121, 6));
    let public_v6: IpAddr = "2606:4700:4700::1111".parse().unwrap();
    assert!(!is_disallowed_ip(public_v4));
    assert!(!is_disallowed_ip(public_v6));
}

#[test]
fn pinned_gitea_exception_is_strictly_scoped_to_gitea_host_ip_and_port() {
    let pinned = PinnedGiteaTarget {
        host: "gitea.fleet.internal".to_owned(),
        ip: IpAddr::V4(Ipv4Addr::new(10, 20, 30, 40)),
        port: 443,
    };
    assert!(
        validate_resolved_ip(
            "gitea",
            "gitea.fleet.internal",
            443,
            pinned.ip,
            Some(&pinned)
        )
        .is_ok()
    );
    assert_eq!(
        validate_resolved_ip(
            "github",
            "gitea.fleet.internal",
            443,
            pinned.ip,
            Some(&pinned)
        ),
        Err(EgressError::SsrfBlocked)
    );
    assert_eq!(
        validate_resolved_ip(
            "gitea",
            "gitea.fleet.internal",
            8443,
            pinned.ip,
            Some(&pinned)
        ),
        Err(EgressError::SsrfBlocked)
    );
    assert_eq!(
        validate_resolved_ip(
            "gitea",
            "gitea.fleet.internal",
            443,
            IpAddr::V4(Ipv4Addr::new(10, 20, 30, 41)),
            Some(&pinned),
        ),
        Err(EgressError::SsrfBlocked)
    );
}

#[tokio::test]
async fn egress_blocks_dns_private_ips_ip_literals_non_https_and_unlisted_hosts() {
    let manifest = sample_manifest("github", "api.github.com", HostMode::Fixed);
    let rl = RateLimitScheduler::default();

    let url_cases = [
        ("http://api.github.com/issues", EgressError::NonHttpsScheme),
        ("https://127.0.0.1/admin", EgressError::SsrfBlocked),
        ("https://[::1]/admin", EgressError::SsrfBlocked),
        ("https://169.254.169.254/latest", EgressError::SsrfBlocked),
        (
            "https://evil.example.net/issues",
            EgressError::HostDisallowed,
        ),
    ];
    for (raw, expected) in url_cases {
        let parsed = Url::parse(raw).unwrap();
        assert_eq!(
            validate_target_url(&parsed, &manifest, None, None).unwrap_err(),
            expected
        );
    }

    let dns_cases: Vec<Vec<IpAddr>> = vec![
        vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))],
        vec![IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))],
        vec![IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x7f00, 1))],
        vec![
            IpAddr::V4(Ipv4Addr::new(140, 82, 121, 6)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
        ],
    ];
    for ips in dns_cases {
        let client = EgressHttpClient::new(EgressConfig {
            dns_lookup: Some(Arc::new(FixedIpsDns(ips))),
            ..EgressConfig::default()
        })
        .unwrap();
        let req = EgressRequest::get("https://api.github.com/repos/a/b", "corr-dns-ssrf");
        assert_eq!(
            client.execute(&manifest, req, &rl).await.unwrap_err(),
            EgressError::SsrfBlocked
        );
    }
}

#[tokio::test]
async fn rate_limit_scheduler_parses_headers_delays_requests_and_caps_concurrency() {
    let now = OffsetDateTime::from_unix_timestamp(1_798_200_000).unwrap();
    assert_eq!(
        parse_retry_after("5", now),
        Some(OffsetDateTime::from_unix_timestamp(1_798_200_005).unwrap())
    );
    let http_date = parse_retry_after("Sat, 26 Dec 2026 18:05:00 GMT", now);
    assert!(http_date.is_some());
    assert_eq!(
        parse_reset_timestamp("1798200010", now),
        Some(OffsetDateTime::from_unix_timestamp(1_798_200_010).unwrap())
    );

    let registry = build_fake_registry("fakegit", "fake.example.test", "tok", vec![]);
    let scheduler = Arc::new(RateLimitScheduler::from_registry(&registry));
    assert_eq!(scheduler.concurrency_limit("fakegit"), 2);

    let mut headers = HeaderMap::new();
    headers.insert(RETRY_AFTER, HeaderValue::from_static("1"));
    headers.insert(
        HeaderName::from_static("x-sentry-rate-limit-reset"),
        HeaderValue::from_str(&(OffsetDateTime::now_utc().unix_timestamp() + 1).to_string())
            .unwrap(),
    );
    let real_now = OffsetDateTime::now_utc();
    let recorded = scheduler.record_response_headers(
        "fakegit",
        Some("acme/sudoku"),
        &ResponseRateHeaders {
            status: 429,
            headers: &headers,
            reset_header_hint: Some("x-ratelimit-reset"),
        },
        real_now,
    );
    assert!(recorded.is_some());
    let t0 = Instant::now();
    let _permit = scheduler
        .acquire("fakegit", Some("acme/sudoku"))
        .await
        .unwrap();
    assert!(t0.elapsed() >= Duration::from_millis(800));
    drop(_permit);

    verify_concurrency_cap(scheduler).await;
    verify_edge_ready(registry).await;
}

async fn verify_edge_ready(registry: Arc<checklist_integration_core::IntegrationProviderRegistry>) {
    let edge = spawn_edge(EdgeHarnessOpts {
        registry,
        vault: None,
        app_flow_exchangers: Default::default(),
        tls: None,
    })
    .await;
    assert_eq!(
        sample_scope("fake.example.test").canonical_id,
        "acme/sudoku"
    );
    assert!(edge.base_url.starts_with("http://127.0.0.1:"));
    let health = edge.client.health().await.unwrap();
    assert!(health.ready);
    assert_eq!(health.server_id, edge.server_id);
    assert_eq!(health.store_incarnation, edge.store_incarnation);
}

async fn verify_concurrency_cap(scheduler: Arc<RateLimitScheduler>) {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for _ in 0..5 {
        let sched = Arc::clone(&scheduler);
        let act = Arc::clone(&active);
        let pk = Arc::clone(&peak);
        tasks.push(tokio::spawn(async move {
            let _guard = sched.acquire("fakegit", None).await.unwrap();
            let now_active = act.fetch_add(1, Ordering::SeqCst) + 1;
            pk.fetch_max(now_active, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(30)).await;
            act.fetch_sub(1, Ordering::SeqCst);
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert!(peak.load(Ordering::SeqCst) <= 2);
}
