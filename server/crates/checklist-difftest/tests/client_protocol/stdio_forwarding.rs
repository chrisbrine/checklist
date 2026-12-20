use super::{Shim, Tls};
use axum::{Json, Router, http::HeaderMap, routing::post};
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};

pub(super) async fn forwarding_fixture() -> Tls {
    Tls::spawn(|_| Router::new().route("/mcp", post(forwarding_mcp))).await
}

async fn forwarding_mcp(headers: HeaderMap, Json(request): Json<Value>) -> Json<Value> {
    assert!(
        headers["authorization"]
            .to_str()
            .unwrap()
            .starts_with("Bearer agent.access.")
    );
    assert_eq!(headers["mcp-method"], request["method"].as_str().unwrap());
    let result = if request["method"] == "tools/list" {
        json!({"tools":[
            {"name":"service_info","annotations":{"readOnlyHint":true}},
            {"name":"project_list","annotations":{"readOnlyHint":true}}
        ]})
    } else {
        let data = match headers["mcp-name"].to_str().unwrap() {
            "service_info" => json!({"connected":true}),
            "project_list" => json!({"projects":[]}),
            other => panic!("unexpected forwarded tool {other}"),
        };
        json!({"structuredContent":data,"content":[{"type":"text","text":data.to_string()}]})
    };
    Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
}

/// The stdio shim enriches `service_info` with local `worker_skill` diagnostics, so paired
/// round-trip timings in `stdio.rs` are measured on unenriched `project_list` calls instead.
pub(super) async fn verify_service_info_enrichment(shim: &mut Shim, direct: &mut Mcp) {
    let call = json!({"jsonrpc":"2.0","id":"info","method":"tools/call","params":{
        "name":"service_info","arguments":{}
    }});
    let remote = direct.exchange(call.clone()).await;
    let local = shim.exchange(&call);
    assert_eq!(
        remote["result"]["structuredContent"],
        json!({"connected":true})
    );
    let structured = &local["result"]["structuredContent"];
    assert_eq!(structured["connected"], true);
    let expected_inspection = if std::env::var_os("HOME").is_some() {
        "local_home"
    } else {
        "unavailable_from_host_context"
    };
    assert_eq!(structured["worker_skill"]["skill"], "checklist");
    assert_eq!(
        structured["worker_skill"]["inspection"],
        expected_inspection
    );
    let text: Value =
        serde_json::from_str(local["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(&text, structured);

    // Stripping only `worker_skill` from the shim reply must match the direct reply exactly.
    let mut without_skill = local.clone();
    assert!(
        without_skill["result"]["structuredContent"]
            .as_object_mut()
            .unwrap()
            .remove("worker_skill")
            .is_some()
    );
    let plain = without_skill["result"]["structuredContent"].to_string();
    without_skill["result"]["content"][0]["text"] = json!(plain);
    assert_eq!(without_skill, remote);
}
