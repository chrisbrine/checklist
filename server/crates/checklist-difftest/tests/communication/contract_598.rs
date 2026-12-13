use super::*;
use checklist_client::commands::mcp::PROTOCOL;
use checklist_domain::identity::Origin;

#[tokio::test]
async fn mcp_inbox_pages_attempt_subjects_and_rejects_cursor_scope_changes() {
    let c = Case::new().await;
    let messages = send_group_notes(&c).await;
    let registry = c
        .fixture
        .registry(Origin::parse("https://checklist.test").unwrap());
    let routes = registry.routers();
    let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(
        checklist_api::base::limits::TRANSIENT_BYTES,
    ));
    let router = registry
        .protect_mcp(routes.mcp)
        .layer(axum::Extension(permits));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let holder = &c.agents[HOLDER].access_token;
    assert_inbox_pages(&url, holder, &c.agents[OTHER].access_token, &messages).await;
    assert_schema_valid_limits(&url, holder).await;
    server.abort();
}

async fn send_group_notes(c: &Case) -> [Value; 2] {
    let mut messages = Vec::new();
    for (kind, group, key, title) in [
        ("triage", "triage", "ID-T1", "Communication"),
        ("epic", "epic", "ID-E1", "Synthetic"),
    ] {
        let mut args = json!({"task_id":TASK,"body":"Group subject and ticket routing"});
        args[format!("{kind}_id")] = json!(group);
        let note = c.worker(OTHER, "message_send", args).await.unwrap();
        assert_eq!(note["task_id"], TASK);
        assert_eq!(note["subject"]["kind"], kind);
        assert_eq!(note["subject"]["id"], group);
        assert_eq!(note["subject"]["key"], key);
        assert_eq!(note["subject"]["title"], title);
        messages.push(note);
    }
    c.owner_note(
        json!({"body":"Project only","recipient":{"kind":"session","session_id":c.sid(HOLDER)}}),
    )
    .await;
    messages.try_into().unwrap()
}

async fn assert_inbox_pages(url: &str, holder: &str, other: &str, messages: &[Value; 2]) {
    let selector = json!({"project_id":PROJECT,"attempt_id":"attempt","limit":1});
    let first = inbox_call(url, holder, &selector).await;
    assert_page(&first, &messages[0], true);
    let mut next = selector.clone();
    next["cursor"] = first["next_cursor"].clone();
    let second = inbox_call(url, holder, &next).await;
    assert_page(&second, &messages[1], false);
    let refused = inbox_call(url, other, &next).await;
    assert_eq!(refused["error"]["code"], "CURSOR_RESET", "{refused}");
    next["attempt_id"] = json!("another-attempt");
    let refused = inbox_call(url, holder, &next).await;
    assert_eq!(refused["error"]["code"], "CURSOR_RESET", "{refused}");
    let complete = inbox_call(url, holder, &json!({"project_id":PROJECT})).await;
    assert_eq!(complete["deliveries"].as_array().unwrap().len(), 3);
    assert!(complete.get("next_cursor").is_none());
}

/// JSON Schema integers include integer-valued numbers. Each one alone pages
/// like the equal integer; values the schema refuses name their field.
async fn assert_schema_valid_limits(url: &str, holder: &str) {
    for (limit, more) in [(json!(1.0), true), (json!(-0.0), false), (json!(2.0), true)] {
        let page = inbox_call(url, holder, &json!({"project_id":PROJECT,"limit":limit})).await;
        assert_eq!(page["has_more"], more, "{limit}: {page}");
        assert_eq!(page["next_cursor"].is_string(), more, "{limit}: {page}");
    }
    for limit in [json!(1.5), json!(-1)] {
        let refused = inbox_call(url, holder, &json!({"project_id":PROJECT,"limit":limit})).await;
        assert_eq!(refused["error"]["code"], "INVALID_INPUT", "{refused}");
        assert_eq!(refused["error"]["details"]["field"], "limit", "{refused}");
    }
}

fn assert_page(page: &Value, note: &Value, more: bool) {
    assert_eq!(page["has_more"], more, "{page}");
    assert_eq!(page["next_cursor"].is_string(), more);
    assert_eq!(page["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(page["messages"].as_array().unwrap().len(), 1);
    assert_eq!(page["messages"][0]["id"], note["id"]);
    assert_eq!(page["messages"][0]["subject"], note["subject"]);
    assert_eq!(page["deliveries"][0]["subject"], note["subject"]);
    assert_eq!(page["deliveries"][0]["state"], "queued");
}

async fn inbox_call(url: &str, access: &str, arguments: &Value) -> Value {
    let reply = reqwest::Client::new()
        .post(url)
        .bearer_auth(access)
        .header("Mcp-Protocol-Version", PROTOCOL)
        .header("Mcp-Method", "tools/call")
        .header("Mcp-Name", "session_inbox")
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .body(
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
                "name":"session_inbox","arguments":arguments,"_meta":{
                    "io.modelcontextprotocol/protocolVersion":PROTOCOL,
                    "io.modelcontextprotocol/clientInfo":{"name":"inbox fixture","version":"1"},
                    "io.modelcontextprotocol/clientCapabilities":{}
                }
            }})
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    let wire: Value = serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap();
    let result = &wire["result"]["structuredContent"];
    assert!(result.is_object(), "{wire}");
    result.clone()
}

#[tokio::test]
async fn triage_checkpoint_pages_recovery_receipts_and_takeover_notifies_prior_session() {
    let c = Case::with_capabilities(&["triage_orchestrate"]).await;
    seed_checkpoint_messages(&c).await;
    let first = orchestrate(&c, ORCHESTRATOR, "checkpoint", 1).await;
    assert_checkpoint(&first, (50, true), (50, true), c.sid(ORCHESTRATOR));
    let second = orchestrate(&c, ORCHESTRATOR, "checkpoint", 2).await;
    assert_checkpoint(&second, (1, false), (1, false), c.sid(ORCHESTRATOR));
    assert_ne!(
        first["saved_notes_delivered"][0]["id"],
        second["saved_notes_delivered"][0]["id"]
    );
    let takeover = orchestrate(&c, OTHER, "takeover", 3).await;
    assert_takeover(&c, &takeover).await;
}

/// After a verified closure the orchestration keeps its earlier generation
/// until `resume` rebinds it. The same conversation enrolls again, and another
/// session takes over first: the notice reaches its current generation.
#[tokio::test]
async fn takeover_notifies_a_prior_orchestrator_that_enrolled_again_before_resuming() {
    let mut c = Case::with_capabilities(&["triage_orchestrate"]).await;
    let binding = &c.bindings[ORCHESTRATOR];
    c.agents[ORCHESTRATOR] = c.fixture.agent(&c.key, &c.machine, binding).await;
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.triage_orchestrations SET authorization_generation=1
         WHERE project_id=$1 AND id='orchestration' AND authorization_generation>1
         RETURNING (SELECT revision FROM checklist.triages WHERE project_id=$1 AND id='triage')",
    )
    .bind(PROJECT)
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap();
    let takeover = orchestrate(&c, OTHER, "takeover", revision).await;
    assert_takeover(&c, &takeover).await;
    assert_eq!(
        takeover["takeover_notice"]["deliveries"][0]["recipient_authorization_generation"],
        c.agents[ORCHESTRATOR].issuer_generation
    );
}

async fn orchestrate(c: &Case, agent: usize, action: &str, revision: i64) -> Value {
    let access = &c.agents[agent].access_token;
    let admission = c
        .fixture
        .service
        .mint(access, Audience::Agent)
        .await
        .unwrap();
    let args = json!({"triage_id":"triage","expected_revision":revision,
                     "action":action,"reason":"Fixture handover"});
    let receipt = c
        .fixture
        .service
        .write_workflow(
            access,
            PROJECT,
            "triage_orchestrate",
            &args,
            (
                Mutation {
                    command_id: &admission.command_id.to_string(),
                    admission: Some(admission.proof()),
                    signature: None,
                },
                None,
            ),
        )
        .await
        .unwrap();
    unpack(&c.fixture.pool, Ok(receipt)).await.unwrap()
}

async fn seed_checkpoint_messages(c: &Case) {
    let mut db = c.fixture.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.triage_orchestrations(project_id,id,revision,triage_id,session_id,
                 authorization_generation,state,started_at,ended_at)
                 VALUES($1,'prior',1,'triage',$2,1,'resumed',clock_timestamp(),clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(c.sid(ORCHESTRATOR))
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query("UPDATE checklist.triage_orchestrations SET details='{\"resumed_from_orchestration_id\":\"prior\"}'
                  WHERE project_id=$1 AND id='orchestration'")
        .bind(PROJECT).execute(&mut *db).await.unwrap();
    let omission = json!({"delivery_omissions":[{"orchestration_id":"prior","triage_id":"triage",
        "binding_authorization_generation":"1","recipient_session_id":c.sid(ORCHESTRATOR),
        "state":"not_delivered_binding_stale"}]});
    sqlx::query("INSERT INTO checklist.messages(project_id,id,revision,task_id,triage_id,author,
                  author_session_id,author_kind,origin,kind,effective_audience,body,pickup_pending,created_at,details)
                  SELECT $1,'note-'||n,1,CASE WHEN n<=0 THEN $3 END,CASE WHEN n>0 THEN 'triage' END,$2,$2,
                         'worker','agent','note','all','Fixture note',n>0,clock_timestamp(),
                         CASE WHEN n<=0 THEN $4::jsonb ELSE '{}'::jsonb END FROM generate_series(-50,51) n")
        .bind(PROJECT).bind(c.sid(HOLDER)).bind(TASK).bind(omission).execute(&mut *db).await.unwrap();
    db.commit().await.unwrap();
}

fn assert_checkpoint(result: &Value, saved: (usize, bool), missed: (usize, bool), recipient: &str) {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../../contracts/triage-note-recovery.schema.json"
    ))
    .unwrap();
    let definition = &schema["$defs"]["pickupDelivery"];
    for (field, length) in [
        ("saved_notes_delivered", saved.0),
        ("missed_notes_delivered", missed.0),
    ] {
        let receipts = result[field].as_array().unwrap();
        assert_eq!(receipts.len(), length);
        for receipt in receipts {
            assert_receipt(receipt, &definition["required"], recipient);
        }
    }
    assert_eq!(result["saved_note_delivery_has_more"], saved.1);
    assert_eq!(result["missed_note_delivery_has_more"], missed.1);
}

fn assert_receipt(receipt: &Value, required: &Value, recipient: &str) {
    for field in required.as_array().unwrap() {
        assert!(receipt.get(field.as_str().unwrap()).is_some());
    }
    assert_eq!(receipt["recipient_session_id"], recipient);
    assert_eq!(receipt["state"], "queued");
}

async fn assert_takeover(c: &Case, result: &Value) {
    use checklist_store_runtime::identity::{CommunicationProjection, CommunicationRead};
    let notice = &result["takeover_notice"];
    assert_eq!(notice["recipient_session_id"], c.sid(ORCHESTRATOR));
    assert_eq!(notice["delivery_status"], "queued");
    let inbox = c
        .fixture
        .service
        .communication_read(
            &c.agents[ORCHESTRATOR].access_token,
            CommunicationRead::Inbox(Some(PROJECT)),
        )
        .await
        .unwrap();
    let CommunicationProjection::Raw(inbox) = inbox else {
        panic!("Expected inbox")
    };
    let inbox: Value = serde_json::from_str(inbox.get()).unwrap();
    let copy = inbox["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == notice["deliveries"][0]["id"])
        .unwrap();
    assert_eq!(copy["message_id"], notice["message_id"]);
    assert_eq!(copy["recipient_role"], "prior_orchestrator");
    assert_eq!(copy["subject"]["kind"], "triage");
    let body = copy["message"]["body"].as_str().unwrap();
    assert!(body.contains(c.sid(OTHER)) && body.contains("Fixture handover"));
}
