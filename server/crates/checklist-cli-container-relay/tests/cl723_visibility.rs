//! CL-723: container broker `service_info` set labelling, lazy-host `tool_index`,
//! proof-tool suppression, read-only filtering, and hidden discovery via public `broker::serve`.

use checklist_cli_container_relay::{
    ConversationTarget, Refusal, Tools,
    broker::{self, Enrollment, Host},
};
use checklist_client::broker_catalog::CONVERSATION_PROOF_TOOL;
use checklist_client::commands::mcp::channel::{
    BeforeDispatch, BrokerIo, BrokerReply, Disposition, decode_frame, read_frame_into,
    stamp_deadline, write_frame,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncWrite, AsyncWriteExt, BufReader, duplex},
    time::Instant,
};
use uuid::Uuid;

const ORIGIN: &str = "https://checklist.example.test";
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
    }
}

struct VisibilityHost {
    read_only: bool,
    discovery_current: bool,
    catalog: Tools,
}

impl Host for VisibilityHost {
    type Session = ();

    fn conversation(&self, request: &Value) -> Result<ConversationTarget, Refusal> {
        let id = request["params"]["_meta"]["conversation"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or(Refusal::NoSessionId)?;
        Ok(ConversationTarget::root(id))
    }

    async fn recheck(&self) -> Result<(), Refusal> {
        Ok(())
    }

    fn close(&self) {}

    fn discovery_current(&self) -> bool {
        self.discovery_current
    }

    fn stored_catalog(&self) -> Tools {
        self.catalog.clone()
    }

    fn git_capture_available(&self) -> bool {
        false
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn held_conversations(&self, _: Instant) -> Option<BTreeSet<Uuid>> {
        None
    }

    fn can_release_checkout(&self, _: &mut ()) -> bool {
        true
    }

    async fn enroll(
        &mut self,
        _: &ConversationTarget,
        _: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        _: (&Value, Instant),
    ) -> io::Result<Enrollment<()>> {
        Ok(BeforeDispatch::Finished(Ok(((), self.catalog.clone()))))
    }

    async fn exchange(
        &mut self,
        _: &mut (),
        _: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        _: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        let result = json!({"isError": false, "content": [{"type": "text", "text": "{}"}], "structuredContent": {}});
        Ok(Some((
            json!({"jsonrpc": "2.0", "id": request["id"], "result": result}),
            Disposition::Continue,
        )))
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

async fn drive_client(client: tokio::io::DuplexStream, requests: Vec<Value>) -> Vec<Value> {
    let (client_r, mut client_w) = tokio::io::split(client);
    let mut client_r = BufReader::new(client_r);
    write_frame(&mut client_w, &json!({"origin": ORIGIN}))
        .await
        .unwrap();
    let mut buf = Vec::new();
    let ready = read_frame_into(&mut client_r, 64 * 1024, &mut buf)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(decode_frame(&ready).unwrap(), json!({"ready": true}));
    let mut replies = Vec::new();
    for request in requests {
        write_frame(&mut client_w, &request).await.unwrap();
        let raw = read_frame_into(&mut client_r, 1024 * 1024, &mut buf)
            .await
            .unwrap()
            .unwrap();
        replies.push(decode_frame(&raw).unwrap());
    }
    client_w.shutdown().await.unwrap();
    drop((client_r, client_w));
    replies
}

async fn run_exchange(host: &mut VisibilityHost, requests: Vec<Value>) -> Vec<Value> {
    let (client, server) = duplex(256 * 1024);
    let (server_r, mut server_w) = tokio::io::split(server);
    let mut server_r = BufReader::new(server_r);
    let (served, replies) = tokio::join!(
        broker::serve(host, ORIGIN, &mut server_r, &mut server_w),
        drive_client(client, requests)
    );
    served.unwrap();
    replies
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
    let mut host = VisibilityHost {
        read_only: false,
        discovery_current: true,
        catalog: worker_catalog(),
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
    let mut ro = VisibilityHost {
        read_only: true,
        discovery_current: true,
        catalog: worker_catalog(),
    };
    let ro_replies = run_exchange(&mut ro, vec![req(1, "tools/call", Some(CONV_A))]).await;
    let ro_index = &ro_replies[0]["result"]["structuredContent"]["tool_index"];
    assert_eq!(ro_index["total"], 5);
    assert_eq!(ro_index["read_only_count"], 5);
    assert_eq!(ro_index["sets"]["Admin"], json!(["policy_get"]));

    let mut hidden = VisibilityHost {
        read_only: false,
        discovery_current: false,
        catalog: worker_catalog(),
    };
    let hidden_replies = run_exchange(&mut hidden, vec![req(1, "tools/call", Some(CONV_A))]).await;
    let hidden_index = &hidden_replies[0]["result"]["structuredContent"]["tool_index"];
    assert_eq!(hidden_index["total"], 1);
    assert_eq!(hidden_index["sets"]["Work"], json!(["service_info"]));
    assert_eq!(hidden_index["sets"]["Admin"], json!([]));
}
