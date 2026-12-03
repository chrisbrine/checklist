use super::*;
use crate::assembly::Admission;
use checklist_store::identity::Credentials;
use reqwest::RequestBuilder;

pub(super) async fn check_admission_replay() {
    let baseline = crate::assembly::reference::fixture(
        "3E",
        include_str!("../../../fixtures/3E/scenarios.json"),
    );
    let server = Assembly::start().await;
    seed_project(&server).await;
    let machine = server.machine(CAPS).await;
    let sender = enroll_worker(&server, &machine, "message-sender", CAPS).await;
    let recipient = enroll_worker(&server, &machine, "message-recipient", CAPS).await;
    let task = queued_ticket(&server, "Attached message").await;
    let recipient_resource = format!("/v1/agents/{}/received", recipient.issuer_id);
    let mut recipient_mcp = Mcp::new(server.session(&recipient));
    let case = WorkerReplay {
        server: &server,
        sender: &sender,
        recipient: &recipient,
        baseline: &baseline,
        recipient_resource: &recipient_resource,
    };
    for ticket in [Some(task.as_str()), None] {
        let (message, delivery) = case.replay(ticket).await;
        case.check_received_page(&mut recipient_mcp, &message, &delivery)
            .await;
        case.check_saved_message(ticket, &message).await;
    }
    case.check_pickup(&task).await;
}

struct WorkerReplay<'a> {
    server: &'a Assembly,
    sender: &'a Credentials,
    recipient: &'a Credentials,
    baseline: &'a Value,
    recipient_resource: &'a str,
}

impl WorkerReplay<'_> {
    async fn replay(&self, ticket: Option<&str>) -> (String, String) {
        let admission = self.server.mint(self.sender).await;
        let mut args = json!({
            "project_id":PROJECT,"command_id":admission.id,
            "body":"Synthetic exact message",
            "recipient":{"kind":"session","session_id":self.recipient.issuer_id},
        });
        if let Some(task) = ticket {
            args["task_id"] = json!(task);
        }
        let request = |arguments: &Value| {
            let wire = call(
                1,
                "message_send",
                arguments.clone(),
                mcp_metadata(&admission),
            )
            .to_string();
            mcp_message_request(self.server, self.sender, wire)
        };
        self.check_lost_receipt(request(&args), &admission).await;
        let (_, result) = json_response(request(&args), StatusCode::OK).await;
        let returned = tool_data(&result);
        assert_eq!(returned["command_id"], admission.id.to_string());
        let message = &returned["data"];
        assert_eq!(message["task_id"].as_str(), ticket);
        let message_id = message["id"].as_str().expect("message ID");
        let [delivery] = message["deliveries"].as_array().unwrap().as_slice() else {
            panic!("explicit message must return exactly one delivery");
        };
        let delivery_id = delivery["id"].as_str().expect("exact delivery ID");
        assert_eq!(delivery["recipient_session_id"], self.recipient.issuer_id);
        assert_eq!(
            message["delivery_status"],
            self.baseline["receipts"]["queued"]
        );
        super::super::delivery::assert_deliveries(
            self.server,
            message_id,
            "queued",
            &[(self.recipient, "recipient")],
        )
        .await;

        self.check_rejected_replays(request, &args, &admission)
            .await;
        (message_id.to_owned(), delivery_id.to_owned())
    }

    async fn check_lost_receipt(&self, request: RequestBuilder, admission: &Admission) {
        let lost = send(request).await;
        assert_eq!(lost.status(), StatusCode::OK);
        drop(lost);
        let sender_session = self.server.session(self.sender);
        let receipt = sender_session
            .command_status(&admission.id.to_string())
            .await
            .expect("reconcile the same admitted command after a lost reply");
        assert_eq!(receipt["command_id"], admission.id.to_string());
        if let Some(operation) = receipt["operation_id"].as_str() {
            let result = sender_session
                .operation(operation, Some(PROJECT), Some(Duration::from_secs(2)))
                .await
                .expect("wait on the single original operation");
            assert_eq!(result["operation_id"], operation);
        }
    }

    async fn check_rejected_replays(
        &self,
        request: impl Fn(&Value) -> RequestBuilder,
        args: &Value,
        admission: &Admission,
    ) {
        let changed = {
            let mut args = args.clone();
            args["body"] = json!("Changed request body");
            args
        };
        let (_, error) = json_response(request(&changed), StatusCode::OK).await;
        tool_error(&error, "IDEMPOTENCY_CONFLICT");
        let mut invalid = args.clone();
        invalid["recipient"]["generation"] = json!("fabricated");
        let (_, error) = json_response(request(&invalid), StatusCode::OK).await;
        tool_error(&error, "INVALID_INPUT");

        let sender_receipt = self
            .server
            .session(self.recipient)
            .command_status(&admission.id.to_string())
            .await;
        match sender_receipt {
            Ok(refusal) => assert!(matches!(
                refusal["error"]["code"].as_str(),
                Some("FORBIDDEN" | "NOT_FOUND")
            )),
            Err(error) => assert!(matches!(
                error,
                Error::Http(StatusCode::FORBIDDEN | StatusCode::NOT_FOUND)
            )),
        }
    }

    async fn check_received_page(
        &self,
        recipient_mcp: &mut Mcp,
        message_id: &str,
        delivery_id: &str,
    ) {
        let page_request = || {
            self.server.get_query(
                self.recipient_resource,
                &self.server.db.owner,
                &[("project_id", PROJECT)],
            )
        };
        let (page_headers, before) = json_response(page_request(), StatusCode::OK).await;
        let row = received_row(&before, message_id);
        assert_eq!(row["receipt"]["delivery_id"], delivery_id);
        assert_eq!(row["received"], false);

        let body = send(self.server.get_query(
            self.recipient_resource,
            &self.server.db.owner,
            &[("project_id", PROJECT), ("message_id", message_id)],
        ))
        .await;
        assert_eq!(body.status(), StatusCode::OK);
        assert_eq!(
            body.headers()[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        assert_eq!(body.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(body.text().await.unwrap(), "Synthetic exact message");

        self.acknowledge(recipient_mcp, delivery_id).await;
        let (next_headers, after) = json_response(
            page_request().header(header::IF_NONE_MATCH, page_headers[header::ETAG].clone()),
            StatusCode::OK,
        )
        .await;
        assert_ne!(next_headers[header::ETAG], page_headers[header::ETAG]);
        assert_eq!(received_row(&after, message_id)["received"], true);
    }

    async fn acknowledge(&self, recipient_mcp: &mut Mcp, delivery_id: &str) {
        let mut stream = OwnerEvents::connect(self.server, Start::Current)
            .await
            .unwrap();
        let frontier = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("receipt invalidation frontier")
            .unwrap();
        assert!(matches!(frontier, Some(Event::Ready { .. })));
        let revision = project_revision(self.server).await;
        let ack = recipient_mcp
            .exchange(call(
                9,
                "message_ack",
                json!({"project_id":PROJECT,"delivery_id":delivery_id}),
                json!({}),
            ))
            .await;
        tool_data(&ack);
        let invalidation = tokio::time::timeout(Duration::from_secs(20), stream.next())
            .await
            .expect("receipt-only invalidation deadline")
            .unwrap();
        match invalidation {
            Some(Event::Change { data, .. }) => {
                assert_eq!(data["project_id"], PROJECT);
                assert_eq!(data["entity_id"], delivery_id);
                assert_eq!(data["kind"], "message_acknowledged");
                assert!(data.get("body").is_none() && data.get("payload").is_none());
            }
            _ => panic!("acknowledgment did not invalidate the exact receipt"),
        }
        assert_eq!(project_revision(self.server).await, revision);
    }

    async fn check_saved_message(&self, ticket: Option<&str>, message_id: &str) {
        let rows: Vec<(String, bool)> = sqlx::query_as(
            "SELECT id,pickup_pending FROM checklist.messages
             WHERE project_id=$1 AND task_id IS NOT DISTINCT FROM $2 AND author_session_id=$3
               AND body='Synthetic exact message'",
        )
        .bind(PROJECT)
        .bind(ticket)
        .bind(&self.sender.issuer_id)
        .fetch_all(&self.server.db.pool)
        .await
        .unwrap();
        assert_eq!(rows, [(message_id.to_owned(), false)]);
        super::super::delivery::assert_deliveries(
            self.server,
            message_id,
            self.baseline["receipts"]["acknowledged"]
                .as_str()
                .expect("Swift acknowledgment state"),
            &[(self.recipient, "recipient")],
        )
        .await;
    }

    async fn check_pickup(&self, task: &str) {
        let pickup = owner_project_json(
            self.server,
            "message_send",
            &json!({
                "task_id":task,"body":"Synthetic pickup-only note"
            }),
            StatusCode::OK,
        )
        .await;
        let pickup = &pickup["data"];
        assert_eq!(
            pickup["delivery_status"],
            self.baseline["routing"]["pickup_state"]
        );
        assert_eq!(pickup["deliveries"], json!([]));
        let message_id = pickup["id"].as_str().unwrap();
        let saved: Vec<(String, bool)> = sqlx::query_as(
            "SELECT id,pickup_pending FROM checklist.messages
         WHERE project_id=$1 AND task_id=$2 AND body='Synthetic pickup-only note'",
        )
        .bind(PROJECT)
        .bind(task)
        .fetch_all(&self.server.db.pool)
        .await
        .unwrap();
        assert_eq!(saved, [(message_id.to_owned(), true)]);
        super::super::delivery::assert_deliveries(self.server, message_id, "queued", &[]).await;
        let forbidden = send(self.server.get(self.recipient_resource, self.sender)).await;
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    }
}

pub(super) async fn check_chart_numbers() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let task = queued_ticket(&server, "Exact chart").await;
    let machine = server.machine(CAPS).await;
    let sender = enroll_worker(&server, &machine, "chart-sender", CAPS).await;
    let target = enroll_worker(&server, &machine, "chart-recipient", CAPS).await;
    let fixture: Value =
        serde_json::from_str(include_str!("../../../fixtures/3E/chart-numbers.json")).unwrap();
    let swift = crate::assembly::reference::paired("3E");
    for name in ["unsigned_overflow", "signed_underflow", "long_fraction"] {
        let number = fixture["numbers"][name]
            .as_str()
            .expect("existing exact chart number");
        let original = fixture["wire"]
            .as_str()
            .unwrap()
            .replace("$NUMBER", number)
            .replace("$TICKET", &task);
        let body = send_http_chart(&server, &sender, &target, &original).await;
        assert!(
            body.contains(&format!("\"y\":{number}")),
            "rich number {name} changed"
        );
        if let Some(swift) = &swift {
            assert_chart_reference(&body, &swift["chart_numbers"][name]);
        }
        let body = send_mcp_chart(&server, &sender, &target, &original).await;
        assert!(
            body.contains(&format!("\"y\":{number}")),
            "MCP rich number {name} changed"
        );
        if let Some(swift) = &swift {
            assert_chart_reference(&body, &swift["chart_numbers"][name]);
        }
    }
}

fn assert_chart_reference(wire: &str, expected: &Value) {
    let content = expected["content"].as_str().expect("Swift chart bytes");
    let digest = expected["content_digest"]
        .as_str()
        .expect("Swift chart digest");
    assert!(
        wire.contains(&format!("\"content\":{content}")),
        "canonical chart bytes differ from Swift"
    );
    assert!(
        wire.contains(&format!("\"content_digest\":\"{digest}\"")),
        "chart digest differs from Swift"
    );
}

async fn send_http_chart(
    server: &Assembly,
    sender: &Credentials,
    target: &Credentials,
    original: &str,
) -> String {
    let admission = server.mint(sender).await;
    let wire = chart_arguments(&admission, target, original);
    let response = send(
        server
            .request(Method::POST, "/v1/commands/message_send")
            .bearer_auth(&sender.access_token)
            .header("Checklist-Command-Admission", admission.proof)
            .header(header::CONTENT_TYPE, "application/json")
            .body(wire),
    )
    .await;
    exact_reply(response).await
}

async fn send_mcp_chart(
    server: &Assembly,
    sender: &Credentials,
    target: &Credentials,
    original: &str,
) -> String {
    let admission = server.mint(sender).await;
    let arguments = chart_arguments(&admission, target, original);
    let metadata = mcp_metadata(&admission);
    let wire = format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"message_send","arguments":{arguments},"_meta":{metadata}}}}}"#
    );
    exact_reply(send(mcp_message_request(server, sender, wire)).await).await
}

fn mcp_message_request(server: &Assembly, sender: &Credentials, wire: String) -> RequestBuilder {
    server
        .request(Method::POST, "/mcp")
        .bearer_auth(&sender.access_token)
        .header("Mcp-Protocol-Version", PROTOCOL)
        .header("Mcp-Method", "tools/call")
        .header("Mcp-Name", "message_send")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header(header::CONTENT_TYPE, "application/json")
        .body(wire)
}

fn mcp_metadata(admission: &Admission) -> Value {
    json!({
        "checklist/command-admission":admission.proof,
        "io.modelcontextprotocol/protocolVersion":PROTOCOL,
        "io.modelcontextprotocol/clientInfo":{"name":"checklist-3i","version":"1"},
        "io.modelcontextprotocol/clientCapabilities":{},
    })
}

fn chart_arguments(admission: &Admission, target: &Credentials, original: &str) -> String {
    let scope = json!({"project_id":PROJECT,"command_id":admission.id,
        "recipient":{"kind":"session","session_id":target.issuer_id}})
    .to_string();
    format!(
        "{},{}",
        scope.strip_suffix('}').unwrap(),
        original.trim_start_matches('{')
    )
}
