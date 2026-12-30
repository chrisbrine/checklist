use super::{
    client::AgentClient,
    metrics::{DiscoveryCounts, DiscoverySample},
    server::json_bytes,
};
use checklist_domain::catalog_rules::ToolSet;
use serde_json::{Value, json};
use std::time::Instant;

pub(super) async fn measure_role_discovery(
    client: &mut AgentClient,
    granted_roles: &[&str],
) -> DiscoverySample {
    client.sink().reset();
    let started = Instant::now();
    let mut tools = Vec::new();
    let mut cursor = Value::Null;
    let mut pages = 0u64;
    for _ in 0..16 {
        let mut params = json!({});
        if !cursor.is_null() {
            params["cursor"] = cursor.clone();
        }
        let id = client.alloc_id();
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/list",
            "params": params,
        });
        let reply = client.raw_exchange(req).await;
        assert!(reply.get("error").is_none(), "tools/list error: {reply}");
        let page = reply["result"]["tools"]
            .as_array()
            .expect("tools/list tools array");
        tools.extend(page.iter().cloned());
        pages += 1;
        let next = reply["result"]["nextCursor"].clone();
        if next.is_null() {
            break;
        }
        cursor = next;
    }
    let client_us = started.elapsed().as_micros() as u64;
    let window = client.sink().snapshot();
    assert_eq!(window.tools_list_calls, pages, "expected tools/list count");
    let stats = inspect_catalog(&tools);

    DiscoverySample {
        counts: DiscoveryCounts {
            role: client.role.to_owned(),
            granted_roles: granted_roles.iter().map(|r| (*r).to_owned()).collect(),
            pages,
            tool_count: tools.len() as u64,
            deprecated_field_tools: stats.deprecated_field_tools,
            deprecated_fields: stats.deprecated_fields,
            mcp_calls: pages,
            http_requests: window.classes.total(),
            request_bytes: window.request_bytes,
            response_wire_bytes: window.response_wire_bytes,
            tools_array_bytes: json_bytes(&Value::Array(tools)),
            description_prose_bytes: stats.description_prose_bytes,
            input_schema_bytes: stats.input_schema_bytes,
            set_counts: stats.set_counts,
        },
        client_us,
        service_us: window.service_us,
        driver_us: client_us.saturating_sub(window.service_us),
    }
}

struct CatalogStats {
    deprecated_field_tools: u64,
    deprecated_fields: u64,
    description_prose_bytes: u64,
    input_schema_bytes: u64,
    set_counts: [u64; 5],
}

/// The tool sets whose labels start a description (CL-638); the last slot counts the rest.
const SETS: [ToolSet; 4] = ToolSet::ALL;

fn inspect_catalog(tools: &[Value]) -> CatalogStats {
    let mut stats = CatalogStats {
        deprecated_field_tools: 0,
        deprecated_fields: 0,
        description_prose_bytes: 0,
        input_schema_bytes: 0,
        set_counts: [0; 5],
    };
    for tool in tools {
        check_declaration(tool);
        let description = tool["description"].as_str().unwrap_or_default();
        let set = SETS
            .iter()
            .position(|set| description.starts_with(&format!("{}: ", set.label())))
            .unwrap_or(SETS.len());
        stats.set_counts[set] += 1;
        let dep = count_deprecated_props(&tool["inputSchema"]);
        if dep > 0 {
            stats.deprecated_field_tools += 1;
            stats.deprecated_fields += dep;
        }
        stats.description_prose_bytes += sum_description_bytes(tool);
        stats.input_schema_bytes += json_bytes(&tool["inputSchema"]);
    }
    stats
}

/// CL-568: the client's fresh declarations carry the live schema of the source capture
/// digest and of the review evidence-reference variants.
fn check_declaration(tool: &Value) {
    let schema = &tool["inputSchema"]["properties"];
    match tool["name"].as_str() {
        Some("work_submit") => {
            let manifest = &schema["evidence_manifest"]["properties"];
            let capture = &manifest["source_capture"]["properties"];
            assert!(capture["capture_id"].is_object(), "capture_id: {capture}");
            assert_eq!(
                capture["sha256"]["pattern"], "^[a-f0-9]{64}$",
                "sha256: {capture}"
            );
        }
        Some("review_record") => {
            let row = &schema["review_assessment"]["properties"]["acceptance"]["items"];
            let variants = row["properties"]["evidence_refs"]["items"]["oneOf"]
                .as_array()
                .expect("review evidence-reference variants");
            for key in ["artifact_id", "source_capture_id", "decision_sha256"] {
                let found = variants.iter().any(|v| v["properties"].get(key).is_some());
                assert!(found, "review_record evidence_refs lacks {key}");
            }
        }
        _ => {}
    }
}

fn count_deprecated_props(schema: &Value) -> u64 {
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return 0;
    };
    props
        .values()
        .filter(|prop| prop.get("deprecated").and_then(Value::as_bool) == Some(true))
        .count() as u64
}

fn sum_description_bytes(value: &Value) -> u64 {
    match value {
        Value::Object(map) => map.iter().map(|(k, v)| description_entry_bytes(k, v)).sum(),
        Value::Array(items) => items.iter().map(sum_description_bytes).sum(),
        _ => 0,
    }
}

fn description_entry_bytes(key: &str, value: &Value) -> u64 {
    if key == "description" {
        return value.as_str().map_or(0, |text| text.len() as u64);
    }
    sum_description_bytes(value)
}
