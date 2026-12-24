//! Acceptance [2]: measure actual internal wire bytes, public wire bytes, host-visible
//! result bytes, peak live heap allocations, total allocations, and latency for small
//! and large replies under concurrent agents (CL-724).

use super::harness::{
    BuiltReply, EXPECTED_ORIGIN, LoopbackServer, ServerMode, VALID_BEARER, realistic_ticket_context,
};
use super::{AllocScope, AllocStats, bench_gate};
use checklist_api::base::mcp::wire_format::{McpResultFormat, encode_mcp_output};
use checklist_api_registry::registry::BOUNDED_RAW_BYTES;
use checklist_client_transport::{frames::write_frame, mcp::post};
use serde_json::{Value, json};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

struct ScenarioReport {
    label: &'static str,
    calls: usize,
    internal_wire_bytes: usize,
    public_wire_bytes: usize,
    host_visible_bytes: usize,
    server_encode_legacy: AllocStats,
    server_encode_compact: AllocStats,
    e2e_legacy_alloc: AllocStats,
    e2e_compact_alloc: AllocStats,
    legacy_p50_us: u128,
    legacy_p95_us: u128,
    compact_p50_us: u128,
    compact_p95_us: u128,
}

fn measure_server_encode(
    payload: &Value,
    format: McpResultFormat,
    sse: bool,
    iters: usize,
) -> (usize, AllocStats) {
    let inputs: Vec<Value> = (0..iters).map(|_| payload.clone()).collect();
    let scope = AllocScope::start();
    let mut bytes = 0usize;
    for (i, item) in inputs.into_iter().enumerate() {
        let mut built = BuiltReply::structured(false, item, format);
        let wire = encode_mcp_output(
            &json!(i),
            (sse, format),
            true,
            &mut built.result,
            built.raw,
            BOUNDED_RAW_BYTES,
        )
        .unwrap();
        bytes = wire.len();
        std::hint::black_box(wire);
    }
    (bytes, scope.finish())
}

async fn run_agent_calls(
    client: reqwest::Client,
    url: String,
    agent: usize,
    calls_per_agent: usize,
) -> (Vec<u128>, usize) {
    let mut latencies = Vec::with_capacity(calls_per_agent);
    let mut host_bytes = 0usize;
    for step in 0..calls_per_agent {
        let id = json!(agent * 1000 + step);
        let start = Instant::now();
        let req = client
            .post(&url)
            .bearer_auth(VALID_BEARER)
            .header("origin", EXPECTED_ORIGIN);
        let reply = post(
            req,
            &id,
            "tools/call",
            &json!({"name": "task_context", "arguments": {}}),
            Duration::from_secs(15),
            None,
        )
        .await
        .unwrap();
        latencies.push(start.elapsed().as_micros());
        let mut stdio_frame = Vec::new();
        write_frame(&mut stdio_frame, &reply).await.unwrap();
        host_bytes += stdio_frame.len();
    }
    (latencies, host_bytes)
}

async fn run_concurrent_http(
    mode: ServerMode,
    sse: bool,
    payload: Value,
    agents: usize,
    calls_per_agent: usize,
) -> (usize, usize, AllocStats, Vec<u128>) {
    let server = LoopbackServer::start(mode, sse, false, move |_, _, fmt| {
        BuiltReply::structured(false, payload.clone(), fmt)
    })
    .await;
    let client = server.client();
    let scope = AllocScope::start();
    let mut tasks = Vec::with_capacity(agents);
    for agent in 0..agents {
        tasks.push(tokio::spawn(run_agent_calls(
            client.clone(),
            server.url.clone(),
            agent,
            calls_per_agent,
        )));
    }
    let mut all_latencies = Vec::with_capacity(agents * calls_per_agent);
    let mut total_host = 0usize;
    for task in tasks {
        let (lat, host) = task.await.unwrap();
        all_latencies.extend(lat);
        total_host += host;
    }
    let alloc = scope.finish();
    let wire = server.state.wire_bytes.load(Ordering::Relaxed);
    drop(client);
    server.stop().await;
    tokio::task::yield_now().await;
    all_latencies.sort_unstable();
    (wire, total_host, alloc, all_latencies)
}

fn percentile(sorted: &[u128], pct: usize) -> u128 {
    let idx = ((sorted.len() * pct) / 100).min(sorted.len().saturating_sub(1));
    sorted[idx]
}

async fn run_scenario(
    label: &'static str,
    payload: Value,
    sse: bool,
    agents: usize,
    calls_per_agent: usize,
) -> ScenarioReport {
    let calls = agents * calls_per_agent;
    let (_, server_encode_legacy) =
        measure_server_encode(&payload, McpResultFormat::LegacyDual, sse, 20);
    let (_, server_encode_compact) =
        measure_server_encode(&payload, McpResultFormat::StructuredV1, sse, 20);

    let (public_wire, legacy_host, e2e_legacy_alloc, legacy_lat) = run_concurrent_http(
        ServerMode::OldServerLegacyOnly,
        sse,
        payload.clone(),
        agents,
        calls_per_agent,
    )
    .await;
    let (internal_wire, compact_host, e2e_compact_alloc, compact_lat) =
        run_concurrent_http(ServerMode::NewServer, sse, payload, agents, calls_per_agent).await;

    // Host-visible stdio MCP frame size must stay identical between legacy and compact!
    assert_eq!(
        compact_host, legacy_host,
        "{label}: host-visible bytes diverged"
    );
    ScenarioReport {
        label,
        calls,
        internal_wire_bytes: internal_wire / calls,
        public_wire_bytes: public_wire / calls,
        host_visible_bytes: compact_host / calls,
        server_encode_legacy,
        server_encode_compact,
        e2e_legacy_alloc,
        e2e_compact_alloc,
        legacy_p50_us: percentile(&legacy_lat, 50),
        legacy_p95_us: percentile(&legacy_lat, 95),
        compact_p50_us: percentile(&compact_lat, 50),
        compact_p95_us: percentile(&compact_lat, 95),
    }
}

fn print_report(r: &ScenarioReport) {
    let wire_pct = 100.0 * (1.0 - (r.internal_wire_bytes as f64 / r.public_wire_bytes as f64));
    let enc_pct = 100.0
        * (1.0
            - (r.server_encode_compact.total_alloc_bytes as f64
                / r.server_encode_legacy.total_alloc_bytes as f64));
    eprintln!(
        "CL724_BENCH scenario={} calls={} internal_wire_B={} public_wire_B={} wire_saved_pct={:.1} host_visible_B={} srv_enc_legacy_peak_B={} srv_enc_compact_peak_B={} srv_enc_legacy_allocs={} srv_enc_compact_allocs={} srv_enc_alloc_saved_pct={:.1} e2e_legacy_peak_B={} e2e_compact_peak_B={} e2e_legacy_total_B={} e2e_compact_total_B={} legacy_p50_us={} legacy_p95_us={} compact_p50_us={} compact_p95_us={}",
        r.label,
        r.calls,
        r.internal_wire_bytes,
        r.public_wire_bytes,
        wire_pct,
        r.host_visible_bytes,
        r.server_encode_legacy.peak_delta_bytes,
        r.server_encode_compact.peak_delta_bytes,
        r.server_encode_legacy.alloc_count,
        r.server_encode_compact.alloc_count,
        enc_pct,
        r.e2e_legacy_alloc.peak_delta_bytes,
        r.e2e_compact_alloc.peak_delta_bytes,
        r.e2e_legacy_alloc.total_alloc_bytes,
        r.e2e_compact_alloc.total_alloc_bytes,
        r.legacy_p50_us,
        r.legacy_p95_us,
        r.compact_p50_us,
        r.compact_p95_us,
    );
}

#[tokio::test]
async fn benchmark_wire_allocations_and_latency_under_concurrent_agents() {
    let _exclusive = bench_gate().write().await;
    let small = json!({
        "project_id": "a3854aea-b62c-4fbc-b86b-40ce4a4f0cd6",
        "task": {"id": "2410234c-a1b1-4bf3-95c1-4e042ef8fd68", "key": "CL-724", "revision": 2, "status": "In progress", "title": "Compact internal MCP wire"}
    });
    let medium_30k = realistic_ticket_context(30);
    let large_512k = realistic_ticket_context(512);

    let r_small = run_scenario("small_1kb_json_16x10", small, false, 16, 10).await;
    let r_30k = run_scenario("context_30kb_json_16x10", medium_30k.clone(), false, 16, 10).await;
    let r_30k_sse = run_scenario("context_30kb_sse_16x10", medium_30k, true, 16, 10).await;
    let r_512k = run_scenario("large_512kb_json_8x4", large_512k, false, 8, 4).await;

    for r in [&r_small, &r_30k, &r_30k_sse, &r_512k] {
        print_report(r);
        assert!(r.internal_wire_bytes < r.public_wire_bytes, "{}", r.label);
        assert!(
            r.server_encode_compact.total_alloc_bytes < r.server_encode_legacy.total_alloc_bytes,
            "{}",
            r.label
        );
    }
    // The 30 KB ticket context and 512 KB large reply must cut internal wire by >48%.
    assert!(r_30k.internal_wire_bytes * 100 <= r_30k.public_wire_bytes * 52);
    assert!(r_30k_sse.internal_wire_bytes * 100 <= r_30k_sse.public_wire_bytes * 52);
    assert!(r_512k.internal_wire_bytes * 100 <= r_512k.public_wire_bytes * 52);
}
