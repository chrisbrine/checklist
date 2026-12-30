use std::time::Duration;

use checklist_domain::metrics::HttpMethod;
use checklist_object_operations::backend::metrics::{S3Op, record_s3_op};

use super::*;

fn assert_monotonic_histogram(text: &str, metric: &str, filter: &str) {
    let bucket_prefix = format!("{metric}_bucket{{");
    let count_prefix = format!("{metric}_count{{");
    let mut prev = 0_u64;
    let mut saw_inf = None;
    let mut saw_count = None;
    for line in text.lines() {
        if !line.contains(filter) {
            continue;
        }
        if line.starts_with(&bucket_prefix) {
            let value: u64 = line.rsplit_once(' ').unwrap().1.parse().unwrap();
            assert!(value >= prev, "non-monotonic bucket in {line}");
            prev = value;
            saw_inf = saw_inf.or_else(|| line.contains(r#"le="+Inf""#).then_some(value));
        } else if line.starts_with(&count_prefix) {
            saw_count = Some(line.rsplit_once(' ').unwrap().1.parse::<u64>().unwrap());
        }
    }
    assert!(
        saw_inf.is_some(),
        "missing +Inf bucket for {metric} {filter}"
    );
    assert_eq!(saw_inf, saw_count, "+Inf bucket must match _count");
}

#[test]
fn route_classifier_maps_all_families_without_echoing_raw_paths() {
    let cases = [
        ("/health/live", ServerRoute::Health),
        ("/healthz", ServerRoute::Health),
        ("/readyz", ServerRoute::Health),
        ("/metrics", ServerRoute::Metrics),
        ("/profiling/jemalloc/dump", ServerRoute::Metrics),
        ("/mcp", ServerRoute::Mcp),
        ("/v1/events", ServerRoute::Events),
        ("/v1/host/delivery-hints", ServerRoute::Events),
        ("/v1/commands/task_create", ServerRoute::Command),
        ("/v1/operations/op-secret-123", ServerRoute::Command),
        ("/v1/auth/owner/enrollments", ServerRoute::Auth),
        ("/v1/host/lease", ServerRoute::Auth),
        ("/v1/web/session", ServerRoute::Browser),
        ("/v1/browser/ready", ServerRoute::Browser),
        ("/v1/objects/proj-secret/blob", ServerRoute::Objects),
        ("/v1/backups/generations", ServerRoute::Objects),
        (
            "/v1/projects/p1/tickets/t1/attachments",
            ServerRoute::Objects,
        ),
        ("/v1/projects/p1/tickets/t1", ServerRoute::Read),
        ("/v1/workspace/bootstrap", ServerRoute::Read),
        ("/v1/queries/my_work", ServerRoute::Read),
        ("/unknown/SECRET_SEGMENT_42", ServerRoute::Other),
    ];
    for (path, expected) in cases {
        assert_eq!(classify_server_route(path), expected, "path={path}");
    }
}

fn seed_sample_server_metrics(metrics: &ServerMetrics) {
    metrics.record_http(
        ServerRoute::Read,
        HttpMethod::Get,
        200,
        Duration::from_millis(4),
    );
    metrics.record_http(
        ServerRoute::Read,
        HttpMethod::Get,
        200,
        Duration::from_millis(120),
    );
    metrics.record_http(
        ServerRoute::Mcp,
        HttpMethod::Post,
        409,
        Duration::from_millis(15),
    );
    metrics.record_refusal(RefusalSurface::Mcp, "CLAIM_CONFLICT");
    metrics.record_refusal(RefusalSurface::Command, "INVALID_INPUT");
    metrics.record_sse_event_sent();
    metrics.record_sse_lag();
    record_s3_op(S3Op::Put, true, Duration::from_millis(18));
    record_s3_op(S3Op::Get, false, Duration::from_millis(90));
}

#[test]
fn prometheus_rendering_emits_monotonic_histograms_refusals_sse_s3_and_jemalloc() {
    let metrics = ServerMetrics::new();
    seed_sample_server_metrics(&metrics);
    let jem = JemallocStats {
        allocated_bytes: 1024,
        active_bytes: 2048,
        resident_bytes: 4096,
        mapped_bytes: 8192,
        profiling_active: false,
    };
    let rendered = metrics.render_prometheus((3, 2, 1), Some((9, 900, 150)), Some(jem), "");
    for needle in [
        "# HELP checklist_health_requests_total ",
        "# TYPE checklist_health_requests_total counter",
        r#"checklist_health_requests_total{probe="live",outcome="ok"} 3"#,
        "# TYPE checklist_server_http_requests_total counter",
        r#"checklist_server_http_requests_total{route="read",method="GET",status_class="2xx"} 2"#,
        "# TYPE checklist_server_http_request_duration_seconds histogram",
        r#"checklist_refusals_total{surface="mcp",code="CLAIM_CONFLICT"} 1"#,
        r#"checklist_refusals_total{surface="command",code="INVALID_INPUT"} 1"#,
        "checklist_sse_active_streams 0",
        "checklist_sse_events_sent_total 1",
        "checklist_sse_lag_total 1",
        r#"checklist_s3_operations_total{op="put",outcome="ok"}"#,
        r#"checklist_s3_operations_total{op="get",outcome="error"}"#,
        "checklist_jemalloc_allocated_bytes 1024",
        "checklist_jemalloc_profiling_active 0",
    ] {
        assert!(
            rendered.contains(needle),
            "missing {needle} in:\n{rendered}"
        );
    }
    assert_monotonic_histogram(
        &rendered,
        "checklist_server_http_request_duration_seconds",
        r#"route="read""#,
    );
    assert_monotonic_histogram(
        &rendered,
        "checklist_s3_operation_duration_seconds",
        r#"op="put""#,
    );
    let without_jem = metrics.render_prometheus((0, 0, 0), None, None, "");
    assert!(!without_jem.contains("checklist_jemalloc_allocated_bytes"));
}

#[test]
fn unknown_codes_methods_and_paths_collapse_to_bounded_other_labels() {
    let metrics = ServerMetrics::new();
    let route = classify_server_route("/v1/secret/BEARER_TOKEN_XYZ/KEY-999");
    let method = HttpMethod::from_name("SECRET_VERB_999");
    metrics.record_http(route, method, 418, Duration::from_millis(7));
    metrics.record_refusal(RefusalSurface::Mcp, "SECRET_UNLISTED_REFUSAL_ABC");
    metrics.record_refusal(RefusalSurface::Command, "token=\"escaped\\quote\nline\"");

    let rendered = metrics.render_prometheus((0, 0, 0), None, None, "");
    assert!(rendered.contains(
        r#"checklist_server_http_requests_total{route="other",method="OTHER",status_class="4xx"} 1"#
    ));
    assert!(rendered.contains(r#"checklist_refusals_total{surface="mcp",code="OTHER"} 1"#));
    assert!(rendered.contains(r#"checklist_refusals_total{surface="command",code="OTHER"} 1"#));
    for forbidden in [
        "BEARER_TOKEN_XYZ",
        "KEY-999",
        "SECRET_VERB_999",
        "SECRET_UNLISTED_REFUSAL_ABC",
        "escaped",
    ] {
        assert!(
            !rendered.contains(forbidden),
            "leaked forbidden marker {forbidden} in:\n{rendered}"
        );
    }
}

#[test]
fn sse_stream_guard_tracks_active_count_across_drop() {
    let base = server_metrics().sse_active.load(Ordering::Relaxed);
    {
        let _g1 = server_metrics().enter_sse_stream();
        let _g2 = server_metrics().enter_sse_stream();
        assert_eq!(
            server_metrics().sse_active.load(Ordering::Relaxed),
            base + 2
        );
    }
    assert_eq!(server_metrics().sse_active.load(Ordering::Relaxed), base);
}
