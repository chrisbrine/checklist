//! CL-685: byte-for-byte multi-catalog + host-tail equality, zero-clone verification,
//! and release-mode 143-tool catalog measurement for relay `tools/list`.

#[path = "tools_list/harness.rs"]
mod harness;

use checklist_cli_container_relay::{Tools, workspace_bind};
use checklist_client::commands::mcp::{channel::CONVERSATION_PROOF_TOOL, listing};
use harness::{
    AllocStats, StubHost, active_host, build_session_requests, current_thread_rt, measure_allocs,
    run_serve_capture_last_frame, run_serve_sink,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, hint::black_box, sync::Arc, time::Instant};
use uuid::Uuid;

/// Previous cloning `tools/list` builder + `write_frame` encoding for exact byte-for-byte
/// verification and before/after measurement.
fn legacy_listed<'a>(
    host: &StubHost,
    enrolled: &'a [Tools],
    stored: &'a Tools,
) -> BTreeMap<&'a str, &'a Value> {
    if !host.discovery_current {
        return BTreeMap::new();
    }
    let mut seen = Vec::new();
    let mut catalogs: Vec<&[Value]> = Vec::new();
    for tools in enrolled.iter().rev() {
        let ptr = Arc::as_ptr(&tools.shared);
        if !seen.contains(&ptr) {
            seen.push(ptr);
            catalogs.push(tools.shared.as_ref());
        }
        catalogs.push(tools.host.as_slice());
    }
    if enrolled.is_empty() {
        catalogs.push(stored.shared.as_ref());
        catalogs.push(stored.host.as_slice());
    }
    listing::current(catalogs)
        .into_iter()
        .filter(|(name, tool)| {
            !matches!(*name, "service_info" | CONVERSATION_PROOF_TOOL)
                && (host.git || *name != "work_source_capture")
                && (!host.read_only
                    || (tool["annotations"]["readOnlyHint"].as_bool() == Some(true)
                        && tool["name"].as_str() != Some("work_source_capture")))
        })
        .collect()
}

fn legacy_list_frame(
    announced: &mut listing::Announced,
    host: &StubHost,
    id: &Value,
    enrolled: &[Tools],
    only: Option<Uuid>,
) -> Vec<u8> {
    let empty = Tools::default();
    let stored = if enrolled.is_empty() && host.discovery_current {
        host.stored.clone()
    } else {
        empty
    };
    let tools = legacy_listed(host, enrolled, &stored);
    announced.listed(id, &[None, only], &listing::listing(&tools));
    let _ = announced.declared_snapshot();
    let mut list = vec![json!({
        "name": "service_info",
        "description": "Work: Read Checklist status, session resolution, skill diagnostics and live tool-set index for this container conversation.",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        "annotations": {"readOnlyHint": true, "openWorldHint": false}
    })];
    list.extend(tools.into_values().cloned());
    let reply = json!({"jsonrpc": "2.0", "id": id, "result": {"tools": list}});
    let mut frame = serde_json::to_vec(&reply).unwrap();
    frame.push(b'\n');
    frame
}

fn sample_tool(name: &str, read_only: bool, tag: &str) -> Value {
    json!({
        "name": name,
        "description": format!("Tool {name} ({tag})."),
        "annotations": {"idempotentHint": true, "openWorldHint": false, "readOnlyHint": read_only},
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "required": ["project_id"],
            "properties": {
                "project_id": {"type": "string", "maxLength": 4000},
                "tag": {"type": "string", "enum": [tag, "fallback"]}
            }
        }
    })
}

fn multi_catalog_tools(supersede_older: bool) -> Vec<Tools> {
    let older_tag = if supersede_older { "v1" } else { "shared" };
    let older = Tools {
        shared: Arc::from([
            sample_tool("shared_tool", true, older_tag),
            sample_tool("older_only_read", true, "v1"),
            sample_tool("older_only_write", false, "v1"),
            sample_tool("service_info", true, "ignored"),
            sample_tool(CONVERSATION_PROOF_TOOL, true, "ignored"),
            sample_tool("work_source_capture", true, "v1"),
        ]),
        host: vec![
            sample_tool("host_overlap", false, "host-loses"),
            workspace_bind::schema(),
        ],
        ..Tools::default()
    };
    let newer = Tools {
        shared: Arc::from([
            sample_tool("shared_tool", true, "shared"),
            sample_tool("newer_only_write", false, "v2"),
            sample_tool("host_overlap", false, "shared-wins"),
        ]),
        host: vec![workspace_bind::schema()],
        ..Tools::default()
    };
    vec![older, newer]
}

#[test]
fn multi_catalog_tools_list_matches_legacy_bytes_for_all_channel_modes() {
    for supersede in [false, true] {
        let enrolled = multi_catalog_tools(supersede);
        assert_modes_match_legacy(&enrolled, Tools::default());
    }
    let stored = Tools {
        shared: Arc::from([
            sample_tool("task_get", true, "stored"),
            sample_tool("task_create", false, "stored"),
            sample_tool("work_source_capture", true, "stored"),
        ]),
        host: vec![workspace_bind::schema()],
        ..Tools::default()
    };
    assert_modes_match_legacy(&[], stored);
}

fn assert_modes_match_legacy(enrolled: &[Tools], stored: Tools) {
    let modes = [
        (true, false, false),
        (true, false, true),
        (true, true, false),
        (true, true, true),
        (false, false, false),
        (false, true, true),
    ];
    for (discovery_current, git, read_only) in modes {
        for id in [json!(7), json!("list-\"quoted\"-id")] {
            let mut host = StubHost {
                discovery_current,
                git,
                read_only,
                stored: stored.clone(),
                enroll_tools: enrolled.to_vec(),
                enroll_index: 0,
            };
            let requests = build_session_requests(enrolled.len(), std::slice::from_ref(&id));
            let wire_bytes = run_serve_capture_last_frame(&mut host, &requests);
            let only = (enrolled.len() == 1).then_some(Uuid::from_u128(1));
            let mut legacy_state = listing::Announced::default();
            let legacy_bytes = legacy_list_frame(&mut legacy_state, &host, &id, enrolled, only);
            assert_eq!(wire_bytes, legacy_bytes);
        }
    }
}

/// Build a realistic 143-tool (~206 KB JSON) catalog shaped like the Checklist MCP
/// registry (142 shared tools + host `project_workspace_bind` tail).
fn realistic_143_tool_catalog() -> Tools {
    let shared: Vec<Value> = (0..142).map(realistic_tool).collect();
    Tools {
        shared: Arc::from(shared),
        host: vec![workspace_bind::schema()],
        ..Tools::default()
    }
}

fn realistic_tool(index: usize) -> Value {
    let read_only = index.is_multiple_of(3);
    let name = format!("tool_{index:03}_operation");
    let description = format!(
        "Execute Checklist MCP operation {index:03} with scoped authority checks, optimistic revision validation, and bounded pagination over the active project workspace."
    );
    json!({
        "name": name,
        "description": description,
        "annotations": {
            "idempotentHint": true,
            "openWorldHint": false,
            "readOnlyHint": read_only
        },
        "inputSchema": realistic_input_schema()
    })
}

fn realistic_input_schema() -> Value {
    json!({
        "additionalProperties": false,
        "type": "object",
        "required": ["project_id", "target_id"],
        "properties": {
            "command_id": {
                "description": "Omit for a new command; reuse the original ID only to retry identical input.",
                "format": "uuid",
                "maxLength": 4000,
                "type": "string"
            },
            "expected_revision": {"minimum": 0, "type": "integer"},
            "project_id": {"maxLength": 4000, "type": "string"},
            "target_id": {"maxLength": 4000, "type": "string"},
            "reason": {
                "description": "Concise nonblank explanation recorded in ticket history.",
                "maxLength": 4000,
                "type": "string"
            },
            "limit": {"maximum": 500, "minimum": 1, "type": "integer"},
            "cursor": {"maxLength": 4000, "type": "string"},
            "mode": {"default": "summary", "enum": ["summary", "full", "compact"], "type": "string"},
            "labels": {"items": {"maxLength": 200, "type": "string"}, "maxItems": 100, "type": "array"},
            "evidence_refs": {
                "description": "Immutable evidence references attached to this operation.",
                "items": {
                    "additionalProperties": false,
                    "properties": {
                        "artifact_id": {"maxLength": 4000, "type": "string"},
                        "sha256": {"pattern": "^[a-f0-9]{64}$", "type": "string"}
                    },
                    "required": ["artifact_id", "sha256"],
                    "type": "object"
                },
                "maxItems": 50,
                "type": "array"
            },
            "include_archived": {"type": "boolean"}
        }
    })
}

#[test]
fn tools_list_serves_143_tool_catalog_without_cloning_tool_values() {
    let catalog = realistic_143_tool_catalog();
    let id = json!(42);
    let mut host = active_host(&catalog);
    let single_requests = build_session_requests(1, std::slice::from_ref(&id));
    let wire_bytes = run_serve_capture_last_frame(&mut host, &single_requests);

    let enrolled = std::slice::from_ref(&catalog);
    let only = Some(Uuid::from_u128(1));
    let mut legacy_state = listing::Announced::default();
    let (legacy_bytes, legacy_alloc) =
        measure_allocs(|| legacy_list_frame(&mut legacy_state, &host, &id, enrolled, only));

    assert_eq!(wire_bytes, legacy_bytes);
    assert!(
        (195_000..=225_000).contains(&wire_bytes.len()),
        "expected ~208 KB catalog frame, got {} bytes",
        wire_bytes.len()
    );

    let batch = 5;
    let ids = vec![id.clone(); 1 + batch];
    let batch_requests = build_session_requests(1, &ids);
    let rt = current_thread_rt();
    let (_, base_alloc) = measure_allocs(|| run_serve_sink(&rt, &catalog, &single_requests));
    let (_, batch_alloc) = measure_allocs(|| run_serve_sink(&rt, &catalog, &batch_requests));
    let new_bytes_per_call = (batch_alloc.alloc_bytes - base_alloc.alloc_bytes) / batch;
    let new_allocs_per_call = (batch_alloc.alloc_count - base_alloc.alloc_count) / batch;

    assert!(
        legacy_alloc.alloc_count > 30_000,
        "legacy cloning should allocate >30k objects, got {}",
        legacy_alloc.alloc_count
    );
    assert!(
        new_allocs_per_call < legacy_alloc.alloc_count / 10,
        "zero-clone tools/list should eliminate >90% of allocations ({new_allocs_per_call} vs {})",
        legacy_alloc.alloc_count
    );
    assert!(
        new_bytes_per_call * 4 < legacy_alloc.alloc_bytes,
        "zero-clone tools/list should eliminate >75% of allocated bytes ({new_bytes_per_call} vs {})",
        legacy_alloc.alloc_bytes
    );
}

#[test]
fn measure_143_tool_catalog_before_and_after() {
    let catalog = realistic_143_tool_catalog();
    let id = json!(99);
    let iterations = if cfg!(debug_assertions) { 2 } else { 200 };
    let (frame_len, legacy_us, legacy_alloc) = bench_legacy(&catalog, &id, iterations);
    let (new_us, new_bytes, new_allocs, new_peak) = bench_serve(&catalog, &id, iterations);

    eprintln!("CL-685 143-tool catalog ({frame_len} bytes, {iterations} iters):");
    eprintln!(
        "  before (legacy cloning): {legacy_us:.1} us/call, {} bytes/call, {} allocs/call, peak {} bytes",
        legacy_alloc.alloc_bytes, legacy_alloc.alloc_count, legacy_alloc.peak_live_bytes
    );
    eprintln!(
        "  after  (broker::serve):  {new_us:.1} us/call, {new_bytes} bytes/call, {new_allocs} allocs/call, peak {new_peak} bytes"
    );

    assert!(new_bytes < legacy_alloc.alloc_bytes);
    assert!(new_allocs < legacy_alloc.alloc_count);
}

fn bench_legacy(catalog: &Tools, id: &Value, iterations: usize) -> (usize, f64, AllocStats) {
    let host = active_host(catalog);
    let enrolled = std::slice::from_ref(catalog);
    let only = Some(Uuid::from_u128(1));
    let mut state = listing::Announced::default();
    let sample = legacy_list_frame(&mut state, &host, id, enrolled, only);
    let (_, alloc) =
        measure_allocs(|| black_box(legacy_list_frame(&mut state, &host, id, enrolled, only)));
    let start = Instant::now();
    for _ in 0..iterations {
        drop(black_box(legacy_list_frame(
            &mut state, &host, id, enrolled, only,
        )));
    }
    let us = start.elapsed().as_secs_f64() * 1_000_000.0 / iterations as f64;
    (sample.len(), us, alloc)
}

fn bench_serve(catalog: &Tools, id: &Value, iterations: usize) -> (f64, usize, usize, usize) {
    let rt = current_thread_rt();
    let base_requests = build_session_requests(1, std::slice::from_ref(id));
    let many_ids = vec![id.clone(); 1 + iterations];
    let many_requests = build_session_requests(1, &many_ids);

    let _ = black_box(run_serve_sink(&rt, catalog, &base_requests));
    let (_, base_alloc) = measure_allocs(|| run_serve_sink(&rt, catalog, &base_requests));
    let (_, many_alloc) = measure_allocs(|| run_serve_sink(&rt, catalog, &many_requests));
    let bytes_per_call = (many_alloc.alloc_bytes - base_alloc.alloc_bytes) / iterations;
    let allocs_per_call = (many_alloc.alloc_count - base_alloc.alloc_count) / iterations;

    let base_start = Instant::now();
    black_box(run_serve_sink(&rt, catalog, &base_requests));
    let base_elapsed = base_start.elapsed();
    let many_start = Instant::now();
    black_box(run_serve_sink(&rt, catalog, &many_requests));
    let many_elapsed = many_start.elapsed();
    let us =
        many_elapsed.saturating_sub(base_elapsed).as_secs_f64() * 1_000_000.0 / iterations as f64;
    (
        us,
        bytes_per_call,
        allocs_per_call,
        many_alloc.peak_live_bytes,
    )
}
