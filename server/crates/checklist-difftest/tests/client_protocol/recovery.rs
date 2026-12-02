use super::fixture::Tls;
use axum::{
    Json, Router,
    body::Body,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use checklist_client::commands::{Error, mcp::Mcp};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use uuid::Uuid;

#[derive(Default)]
struct Ledger {
    mints: AtomicUsize,
    requests: AtomicUsize,
    lost: AtomicUsize,
    refuse_replay: Option<StatusCode>,
    last_wire_id: Mutex<Option<Value>>,
    legacy_meta_allowed: bool,
    refuse_catalog: AtomicUsize,
    receipts: Mutex<HashMap<Uuid, (Value, Value)>>,
}

impl Ledger {
    fn mint(&self) -> Value {
        self.mints.fetch_add(1, Ordering::Relaxed);
        let command_id = Uuid::new_v4();
        json!({"command_id":command_id,"command_admission":proof(command_id)})
    }

    fn commit(&self, id: Uuid, args: &Value) -> Value {
        self.requests.fetch_add(1, Ordering::Relaxed);
        let mut receipts = self.receipts.lock().unwrap();
        let entry = receipts.entry(id).or_insert_with(|| {
            (
                args.clone(),
                json!({
                    "data":{"origin":"agent","deliveries":[{
                        "recipient_session_id":args["recipient"]["session_id"],
                        "state":"queued"
                    }]},
                    "command_id":id,"command_outcome":"committed"
                }),
            )
        });
        assert_eq!(entry.0, *args);
        entry.1.clone()
    }

    fn drop_reply(&self) -> bool {
        self.lost
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
            .is_ok()
    }
}

fn proof(id: Uuid) -> String {
    format!("synthetic-proof-for-{id}")
}

fn lost_reply() -> Response {
    let body = Body::from_stream(futures_util::stream::once(async {
        Err::<String, _>(std::io::Error::other(
            "fixture drops the reply after committing",
        ))
    }));
    Response::builder()
        .header("content-type", "application/json")
        .body(body)
        .unwrap()
}

fn tool_reply(id: &Value, data: Value, failed: bool) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":{
        "structuredContent":data,"isError":failed,
        "content":[{"type":"text","text":data.to_string()}]
    }})
}

fn send_message(id: u64, args: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
        "name":"message_send","arguments":args, "_meta":{"threadId":"untrusted-provider-hint"}
    }})
}

fn args(ticket: bool) -> Value {
    let mut args = json!({"project_id":"project-1","kind":"note","body":"synthetic message",
        "recipient":{"kind":"session","session_id":"intended-recipient"}});
    if ticket {
        args["task_id"] = json!("ticket-1");
    }
    args
}

async fn mcp_fixture(ledger: Arc<Ledger>, expected: Value) -> Tls {
    Tls::spawn(|_| {
        Router::new()
            .route(
                "/v1/command-admissions",
                post({
                    let ledger = ledger.clone();
                    move || async move { Json(ledger.mint()) }
                }),
            )
            .route(
                "/mcp",
                post(
                    move |headers: HeaderMap, Json(request): Json<Value>| async move {
                        if request["method"] == "tools/list" {
                            if ledger.refuse_catalog.load(Ordering::Relaxed) > 0 {
                                return StatusCode::FORBIDDEN.into_response();
                            }
                            return Json(
                                json!({"jsonrpc":"2.0","id":request["id"],"result":{"tools":[
                                    {"name":"message_send", "annotations":{"readOnlyHint":false},
                                        "inputSchema":{"type":"object","additionalProperties":false,
                                            "required":["command_id","project_id","body"],
                                            "properties":{
                                                "command_id":{"type":"string","format":"uuid"},
                                                "project_id":{"type":"string"},"task_id":{"type":"string"},
                                                "kind":{"type":"string","enum":["note"]},"body":{"type":"string"},
                                                "recipient":{"type":"object","additionalProperties":false,
                                                    "required":["kind","session_id"],"properties":{
                                                        "kind":{"const":"session"},"session_id":{"type":"string"}
                                                    }}
                                            }}},
                                    {"name":"command_status", "annotations":{"readOnlyHint":true}}
                                ]}}),
                            )
                            .into_response();
                        }
                        let params = &request["params"];
                        let meta = &params["_meta"];
                        assert!(meta.get("threadId").is_none());
                        let id = &request["id"];
                        if params["name"] == "command_status" {
                            assert!(meta.get("checklist/command-admission").is_none());
                            let command = params["arguments"]["command_id"]
                                .as_str()
                                .unwrap()
                                .parse()
                                .unwrap();
                            let data = ledger.receipts.lock().unwrap()[&command].1.clone();
                            return Json(tool_reply(id, data, false)).into_response();
                        }
                        assert_eq!(headers["mcp-method"], "tools/call");
                        assert_eq!(headers["mcp-name"], "message_send");
                        let mut args = params["arguments"].clone();
                        let field_id = args.as_object_mut().unwrap().remove("command_id");
                        assert_eq!(args, expected);
                        if !ledger.legacy_meta_allowed && (field_id.is_none() || meta.get("checklist/command-id").is_some()) {
                            return Json(tool_reply(id, json!({"error":{"code":"BAD_WIRE_ID"}}), true)).into_response();
                        }
                        *ledger.last_wire_id.lock().unwrap() = field_id.clone();
                        let command: Uuid = field_id.as_ref().unwrap_or(&meta["checklist/command-id"])
                            .as_str().unwrap().parse().unwrap();
                        if meta.get("checklist/command-admission").is_none() {
                            let receipts = ledger.receipts.lock().unwrap();
                            return match receipts.get(&command) {
                                Some((_, receipt)) => Json(tool_reply(id, receipt.clone(), false)).into_response(),
                                None => Json(tool_reply(id, json!({
                                    "error":{"code":"COMMAND_ADMISSION_REQUIRED"},
                                    "command_id":command,"command_outcome":"unknown"
                                }), true)).into_response(),
                            };
                        }
                        assert!(meta["checklist/command-admission"] == proof(command));
                        if let Some(status) = ledger.refuse_replay
                            && ledger.receipts.lock().unwrap().contains_key(&command)
                        {
                            return status.into_response();
                        }
                        let receipt = ledger.commit(command, &args);
                        if ledger.drop_reply() {
                            return lost_reply();
                        }
                        Json(tool_reply(id, receipt, false)).into_response()
                    },
                ),
            )
    })
    .await
}

#[tokio::test]
async fn worker_message_with_or_without_a_ticket_keeps_exact_recipient_and_admission() {
    for ticket in [true, false] {
        let ledger = Arc::new(Ledger::default());
        ledger.lost.store(1, Ordering::Relaxed);
        let args = args(ticket);
        let fixture = mcp_fixture(ledger.clone(), args.clone()).await;
        let mut client = Mcp::new(fixture.session());

        let reply = client.exchange(send_message(1, &args)).await;
        let result = &reply["result"];
        assert_eq!(result["isError"], false);
        assert_eq!(result["structuredContent"]["data"]["origin"], "agent");
        assert_eq!(
            result["structuredContent"]["data"]["deliveries"][0],
            json!({
                "recipient_session_id":"intended-recipient","state":"queued"
            })
        );
        assert_eq!(ledger.mints.load(Ordering::Relaxed), 1);
        assert_eq!(ledger.requests.load(Ordering::Relaxed), 2);
        assert_eq!(ledger.receipts.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn unresolved_reply_requires_the_same_intent_even_after_the_second_connection_fails() {
    let ledger = Arc::new(Ledger::default());
    ledger.lost.store(2, Ordering::Relaxed);
    let args = args(true);
    let fixture = mcp_fixture(ledger.clone(), args.clone()).await;
    let mut client = Mcp::new(fixture.session());

    let reply = client.exchange(send_message(1, &args)).await;
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["error"]["code"], "COMMAND_OUTCOME_UNKNOWN");
    assert_eq!(data["command_outcome"], "unknown");
    let command = &data["command_id"];
    let same_intent_without_id = client.exchange(send_message(2, &args)).await;
    assert_eq!(
        same_intent_without_id["result"]["structuredContent"]["command_id"],
        *command
    );
    let status = client
        .exchange(
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
                "name":"command_status","arguments":{"command_id":command}
            }}),
        )
        .await;
    assert_eq!(
        status["result"]["structuredContent"]["command_outcome"],
        "committed"
    );

    let mut retry = args;
    retry["command_id"] = json!(command.as_str().unwrap().to_ascii_uppercase());
    let mut wrong = retry.clone();
    wrong["recipient"]["session_id"] = json!("different-session");
    let refusal = client.exchange(send_message(4, &wrong)).await;
    assert_eq!(
        refusal["result"]["structuredContent"]["error"]["code"],
        "INVALID_INPUT"
    );

    let result = client.exchange(send_message(5, &retry)).await;
    assert_eq!(
        result["result"]["structuredContent"]["command_id"],
        *command
    );
    assert_eq!(result["result"]["isError"], false);
    assert_eq!(
        *ledger.last_wire_id.lock().unwrap(),
        Some(retry["command_id"].clone())
    );
    assert_eq!(ledger.mints.load(Ordering::Relaxed), 1);
    assert_eq!(ledger.requests.load(Ordering::Relaxed), 3);
    assert_eq!(ledger.receipts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn lost_reply_followed_by_auth_refusal_keeps_the_original_command_unknown() {
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        let ledger = Arc::new(Ledger {
            refuse_replay: Some(status),
            legacy_meta_allowed: true,
            ..Default::default()
        });
        ledger.lost.store(1, Ordering::Relaxed);
        let args = args(true);
        let fixture = mcp_fixture(ledger.clone(), args.clone()).await;
        let mut client = Mcp::new(fixture.session());

        let reply = client.exchange(send_message(1, &args)).await;
        let command = *ledger.receipts.lock().unwrap().keys().next().unwrap();
        let assert_unknown = |reply: Value| {
            let data = &reply["result"]["structuredContent"];
            assert_eq!(data["error"]["code"], "COMMAND_OUTCOME_UNKNOWN");
            assert_eq!(data["command_id"], json!(command));
            assert_eq!(data["command_outcome"], "unknown");
        };
        assert_unknown(reply);

        let mut retry = args;
        retry["command_id"] = json!(command);
        assert_unknown(client.exchange(send_message(2, &retry)).await);

        ledger.refuse_catalog.store(1, Ordering::Relaxed);
        let mut reconnected = Mcp::new(fixture.session());
        assert_unknown(reconnected.exchange(send_message(3, &retry)).await);
        assert_eq!(ledger.mints.load(Ordering::Relaxed), 1);
        assert_eq!(ledger.requests.load(Ordering::Relaxed), 1);
    }
}

#[tokio::test]
async fn message_send_uses_the_schema_id_for_first_send_and_exact_caller_id_for_replay() {
    for ticket in [true, false] {
        let ledger = Arc::new(Ledger::default());
        let mut args = args(ticket);
        let fixture = mcp_fixture(ledger.clone(), args.clone()).await;
        let mut client = Mcp::new(fixture.session());
        let list = client
            .exchange(json!({"jsonrpc":"2.0","id":0,"method":"tools/list"}))
            .await;
        let schema = &list["result"]["tools"][0]["inputSchema"];
        let reply = client.exchange(send_message(1, &args)).await;
        assert_eq!(reply["result"]["isError"], false);
        assert!(schema["properties"]["command_id"].is_object());
        assert!(
            !schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("command_id"))
        );

        let command = reply["result"]["structuredContent"]["command_id"]
            .as_str()
            .unwrap();
        args["command_id"] = json!(command.to_ascii_uppercase());
        let mut reconnected = Mcp::new(fixture.session());
        let replay = reconnected.exchange(send_message(2, &args)).await;
        assert_eq!(replay["result"]["structuredContent"]["command_id"], command);
        assert_eq!(replay["result"]["isError"], false);
        assert_eq!(
            *ledger.last_wire_id.lock().unwrap(),
            Some(args["command_id"].clone())
        );

        let unrecognized = Uuid::new_v4();
        args["command_id"] = json!(unrecognized);
        let refusal = reconnected.exchange(send_message(3, &args)).await;
        let unknown = &refusal["result"]["structuredContent"];
        assert_eq!(unknown["command_id"], json!(unrecognized));
        assert_eq!(unknown["command_outcome"], "unknown");
        assert_eq!(ledger.mints.load(Ordering::Relaxed), 1);
        assert_eq!(ledger.receipts.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn direct_http_recovers_with_status_and_reuses_the_original_admission_if_sent_again() {
    let ledger = Arc::new(Ledger::default());
    ledger.lost.store(1, Ordering::Relaxed);
    let submissions = Arc::new(AtomicUsize::new(0));
    let fixture = Tls::spawn(|_| {
        Router::new()
            .route(
                "/v1/command-admissions",
                post({
                    let ledger = ledger.clone();
                    move || async move { Json(ledger.mint()) }
                }),
            )
            .route(
                "/v1/commands/message_send",
                post({
                    let ledger = ledger.clone();
                    let submissions = submissions.clone();
                    move |headers: HeaderMap, Json(args): Json<Value>| async move {
                        assert!(headers.get("checklist-command-id").is_none());
                        let id: Uuid = args["command_id"].as_str().unwrap().parse().unwrap();
                        if submissions.fetch_add(1, Ordering::Relaxed) == 1 {
                            return (
                                StatusCode::FORBIDDEN,
                                Json(json!({"error":{"code":"FORBIDDEN"}})),
                            )
                                .into_response();
                        }
                        assert!(headers["checklist-command-admission"] == proof(id).as_str());
                        assert_eq!(
                            args["recipient"],
                            json!({"kind":"session","session_id":"intended-recipient"})
                        );
                        assert!(args.get("task_id").is_none());
                        let receipt = ledger.commit(id, &args);
                        if ledger.drop_reply() {
                            lost_reply()
                        } else {
                            Json(receipt).into_response()
                        }
                    }
                }),
            )
            .route(
                "/v1/commands/{id}",
                get({
                    let ledger = ledger.clone();
                    move |axum::extract::Path(id): axum::extract::Path<Uuid>| async move {
                        ledger
                            .receipts
                            .lock()
                            .unwrap()
                            .get(&id)
                            .cloned()
                            .map_or_else(
                                || StatusCode::NOT_FOUND.into_response(),
                                |(_, value)| Json(value).into_response(),
                            )
                    }
                }),
            )
    })
    .await;
    let session = fixture.session();
    let pending = session.prepare("message_send", args(false)).await.unwrap();
    assert_eq!(pending.send().await, Err(Error::Unknown(pending.id())));
    let receipt = session
        .command_status(&pending.id().to_string())
        .await
        .unwrap();
    assert_eq!(receipt["command_id"], json!(pending.id()));
    assert_eq!(pending.send().await, Err(Error::Unknown(pending.id())));
    assert_eq!(pending.send().await.unwrap(), receipt);
    assert_eq!(ledger.mints.load(Ordering::Relaxed), 1);
    assert_eq!(ledger.requests.load(Ordering::Relaxed), 2);
    assert_eq!(ledger.receipts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn direct_http_supports_the_existing_typed_field_and_header_only_routes() {
    let ledger = Arc::new(Ledger::default());
    let fixture = Tls::spawn(|_| {
        Router::new()
            .route(
                "/v1/command-admissions",
                post({
                    let ledger = ledger.clone();
                    move || async move { Json(ledger.mint()) }
                }),
            )
            .route(
                "/v1/commands/{name}",
                post(
                    |axum::extract::Path(name): axum::extract::Path<String>,
                     headers: HeaderMap,
                     Json(args): Json<Value>| async move {
                        let id = if name == "typed_fixture_write" {
                            assert!(headers.get("checklist-command-id").is_none());
                            args["command_id"].as_str().unwrap()
                        } else {
                            assert!(args.get("command_id").is_none());
                            headers["checklist-command-id"].to_str().unwrap()
                        };
                        let id = Uuid::parse_str(id).unwrap();
                        assert!(headers["checklist-command-admission"] == proof(id).as_str());
                        Json(json!({"data":{},"command_id":id,"command_outcome":"succeeded"}))
                    },
                ),
            )
    })
    .await;
    let session = fixture.session();
    let typed = session
        .prepare_with_body_id("typed_fixture_write", json!({}))
        .await
        .unwrap();
    let header = session
        .prepare("header_fixture_write", json!({}))
        .await
        .unwrap();
    assert_eq!(typed.send().await.unwrap()["command_id"], json!(typed.id()));
    assert_eq!(
        header.send().await.unwrap()["command_id"],
        json!(header.id())
    );
    assert_eq!(ledger.mints.load(Ordering::Relaxed), 2);
}
