//! CL-723: container broker `service_info` set labelling, lazy-host `tool_index`,
//! proof-tool suppression, read-only filtering, and hidden discovery via public `broker::serve`.

pub mod support;

use checklist_cli_container_relay::Tools;
use checklist_client::broker_catalog::CONVERSATION_PROOF_TOOL;
use checklist_client::commands::mcp::channel::stamp_deadline;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use support::{TestHost, run_exchange};
use tokio::time::Instant;
use uuid::Uuid;

const CONV_A: Uuid = Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0723);

fn worker_catalog() -> Tools {
    let entries = [
        ("task_context", "Work: Read ticket.", true),
        ("work_claim", "Work: Claim ticket.", false),
        ("triage_overview", "Coordination: Triage summary.", true),
        ("group_membership", "Coordination: Update triage.", false),
        ("review_context", "Review: Read review context.", true),
        ("policy_get", "Admin: Read policy.", true),
        ("backup_create", "Admin: Create backup.", false),
        (CONVERSATION_PROOF_TOOL, "Work: Legacy challenge.", false),
    ];
    let shared: Vec<Value> = entries
        .into_iter()
        .map(|(name, desc, ro)| {
            json!({"name": name, "description": desc, "annotations": {"readOnlyHint": ro}, "inputSchema": {"type": "object"}})
        })
        .collect();
    Tools {
        shared: Arc::from(shared),
        host: Vec::new(),
        ..Tools::default()
    }
}

fn req(id: u64, method: &str, conv: Option<Uuid>) -> Value {
    let mut params = if method == "tools/call" {
        json!({"name": "service_info", "arguments": {}})
    } else {
        json!({})
    };
    if let Some(id) = conv {
        params["_meta"] = json!({"conversation": id.to_string()});
    }
    let mut frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    stamp_deadline(&mut frame, Instant::now() + Duration::from_secs(30)).unwrap();
    frame
}

fn assert_clean_listed(listed: &Value) {
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools[0]["name"], "service_info");
    let first_desc = tools[0]["description"].as_str().unwrap();
    assert!(first_desc.starts_with("Work: "));
    for tool in tools {
        assert_ne!(tool["name"], CONVERSATION_PROOF_TOOL);
        let desc = tool["description"].as_str().unwrap();
        assert!(!desc.contains("Checklist coordinates project-scoped"));
        assert!(!desc.contains("checklist_conversation_proof"));
    }
}

#[tokio::test]
async fn container_broker_labels_service_info_strips_proof_and_indexes_sets() {
    let mut host = TestHost {
        read_only: false,
        discovery_current: true,
        catalog: worker_catalog(),
        ..TestHost::default()
    };
    let replies = run_exchange(
        &mut host,
        vec![
            req(1, "tools/list", None),
            req(2, "tools/call", Some(CONV_A)),
            req(3, "tools/list", None),
        ],
    )
    .await;

    assert_clean_listed(&replies[0]);
    assert_clean_listed(&replies[2]);

    let index = &replies[1]["result"]["structuredContent"]["tool_index"];
    assert_eq!(index["authoritative"], "tools/list");
    assert_eq!(index["total"], 8);
    assert_eq!(index["read_only_count"], 5);
    assert_eq!(
        index["counts"],
        json!({"Work": 3, "Coordination": 2, "Review": 1, "Admin": 2})
    );
    assert_eq!(
        index["sets"]["Work"],
        json!(["service_info", "task_context", "work_claim"])
    );
    assert_eq!(
        index["sets"]["Admin"],
        json!(["backup_create", "policy_get"])
    );
    assert!(index["sets_guide"]["Review"].is_string());
}

#[tokio::test]
async fn tool_index_respects_read_only_and_hidden_discovery() {
    let mut ro = TestHost {
        read_only: true,
        discovery_current: true,
        catalog: worker_catalog(),
        ..TestHost::default()
    };
    let ro_replies = run_exchange(&mut ro, vec![req(1, "tools/call", Some(CONV_A))]).await;
    let ro_index = &ro_replies[0]["result"]["structuredContent"]["tool_index"];
    assert_eq!(ro_index["total"], 5);
    assert_eq!(ro_index["read_only_count"], 5);
    assert_eq!(ro_index["sets"]["Admin"], json!(["policy_get"]));

    let mut hidden = TestHost {
        read_only: false,
        discovery_current: false,
        catalog: worker_catalog(),
        ..TestHost::default()
    };
    let hidden_replies = run_exchange(&mut hidden, vec![req(1, "tools/call", Some(CONV_A))]).await;
    let hidden_index = &hidden_replies[0]["result"]["structuredContent"]["tool_index"];
    assert_eq!(hidden_index["total"], 1);
    assert_eq!(hidden_index["sets"]["Work"], json!(["service_info"]));
    assert_eq!(hidden_index["sets"]["Admin"], json!([]));
}
