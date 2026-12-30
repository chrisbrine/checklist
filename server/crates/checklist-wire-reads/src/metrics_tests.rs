use super::*;

#[test]
fn histogram_buckets_are_monotonic_and_match_total_count() {
    let hist = AtomicHistogram::new();
    for ms in [1_u64, 5, 12, 100, 1_500, 25_000] {
        hist.observe(Duration::from_millis(ms));
    }
    let mut out = String::new();
    hist.write_series(&mut out, "test_latency_seconds", &[("route", "read")]);
    let mut prev = 0_u64;
    let mut inf_count = None;
    let mut total_count = None;
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("test_latency_seconds_bucket{") {
            let value: u64 = rest.rsplit(' ').next().unwrap().parse().unwrap();
            assert!(value >= prev, "bucket decreased: {out}");
            prev = value;
            inf_count = inf_count.or_else(|| rest.contains("le=\"+Inf\"").then_some(value));
        } else if let Some(rest) = line.strip_prefix("test_latency_seconds_count{") {
            total_count = Some(rest.rsplit(' ').next().unwrap().parse::<u64>().unwrap());
        }
    }
    assert_eq!(inf_count, Some(6));
    assert_eq!(total_count, Some(6));
    assert!(out.contains("test_latency_seconds_sum{route=\"read\"} 26.618000\n"));
}

#[test]
fn prometheus_label_escaping_and_bounded_classifiers_prevent_injection() {
    let mut out = String::new();
    write_sample(&mut out, "test_metric", &[("k", "a\\b\"c\nd")], 42);
    assert_eq!(out, "test_metric{k=\"a\\\\b\\\"c\\nd\"} 42\n");
    assert_eq!(HttpMethod::from_name("GET"), HttpMethod::Get);
    assert_eq!(HttpMethod::from_name("TRACE"), HttpMethod::Other);
    assert_eq!(HttpMethod::from_name("SECRET_VERB"), HttpMethod::Other);
    assert_eq!(StatusClass::from_status(204), StatusClass::S2xx);
    assert_eq!(StatusClass::from_status(429), StatusClass::S4xx);
    assert_eq!(StatusClass::from_status(503), StatusClass::S5xx);
    assert_eq!(StatusClass::from_status(101), StatusClass::Other);
    assert_eq!(ProviderLabel::from_id("github"), ProviderLabel::Github);
    assert_eq!(
        ProviderLabel::from_id("secret-custom"),
        ProviderLabel::Other
    );
}

#[test]
fn http_metrics_and_bounded_counter_table_cap_cardinality() {
    const ROUTES: [&str; 2] = ["read", "other"];
    let http = HttpMetrics::<2>::new();
    http.record(
        0,
        HttpMethod::Get,
        StatusClass::S2xx,
        Duration::from_millis(8),
    );
    http.record(
        99,
        HttpMethod::Other,
        StatusClass::S4xx,
        Duration::from_millis(50),
    );
    let mut out = String::new();
    http.write_prometheus(&mut out, "svc", &ROUTES);
    assert!(out.contains("# HELP svc_http_requests_total "));
    assert!(out.contains("# TYPE svc_http_requests_total counter"));
    assert!(out.contains("# TYPE svc_http_request_duration_seconds histogram"));
    assert!(out.contains(
        "svc_http_requests_total{route=\"read\",method=\"GET\",status_class=\"2xx\"} 1\n"
    ));
    assert!(out.contains(
        "svc_http_requests_total{route=\"other\",method=\"OTHER\",status_class=\"4xx\"} 1\n"
    ));
    assert!(!out.contains("99"));

    let table = BoundedCounterTable::<2>::new();
    table.inc(0);
    table.inc(500);
    assert_eq!(table.get(0), 1);
    assert_eq!(table.get(1), 1);
    let mut c = String::new();
    table.write_nonzero(
        &mut c,
        "refusals_total",
        &[("surface", "mcp")],
        "code",
        &["FORBIDDEN", "OTHER"],
    );
    assert!(c.contains("refusals_total{surface=\"mcp\",code=\"FORBIDDEN\"} 1\n"));
    assert!(c.contains("refusals_total{surface=\"mcp\",code=\"OTHER\"} 1\n"));
}
