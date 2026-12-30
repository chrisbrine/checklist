//! CL-709 regression tests: ME-132 reproduction, answer delivery content across all
//! answer shapes, and post-takeover / new-session reads via `human_request_get`.

use super::*;
use checklist_client::commands::mcp::PROTOCOL;

#[path = "human_request_answers_me132.rs"]
mod me132;
#[path = "human_request_answers_scope.rs"]
mod scope;

const FULL_CAPS: &[&str] = &[
    "human_request_get",
    "session_inbox",
    "task_context",
    "work_takeover",
    "work_claim",
    "triage_orchestrate",
];

struct TestServer {
    base: String,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl TestServer {
    async fn start(c: &Case) -> Self {
        let (base, handle) = start_mcp_server(c, true).await;
        Self { base, handle }
    }

    async fn mcp_post(
        &self,
        access: &str,
        method: &str,
        tool: Option<&str>,
        mut params: Value,
    ) -> reqwest::Response {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": PROTOCOL,
            "io.modelcontextprotocol/clientInfo": {"name": "cl-709 fixture", "version": "1"},
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let mut req = reqwest::Client::new()
            .post(format!("{}/mcp", self.base))
            .bearer_auth(access)
            .header("Mcp-Protocol-Version", PROTOCOL)
            .header("Mcp-Method", method)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json");
        if let Some(name) = tool {
            req = req.header("Mcp-Name", name);
        }
        req.body(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string())
            .send()
            .await
            .unwrap()
    }

    async fn mcp_list(&self, access: &str) -> Vec<Value> {
        let reply = self.mcp_post(access, "tools/list", None, json!({})).await;
        let status = reply.status();
        let bytes = reply.bytes().await.unwrap();
        assert_eq!(status, reqwest::StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
        let wire: Value = serde_json::from_slice(&bytes).unwrap();
        wire["result"]["tools"].as_array().cloned().unwrap()
    }

    async fn mcp_call(&self, access: &str, name: &str, arguments: Value) -> (bool, Value) {
        let params = json!({"name": name, "arguments": arguments});
        let reply = self
            .mcp_post(access, "tools/call", Some(name), params)
            .await;
        let status = reply.status();
        let bytes = reply.bytes().await.unwrap();
        assert_eq!(status, reqwest::StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
        let wire: Value = serde_json::from_slice(&bytes).unwrap();
        let is_err = wire["result"]["isError"].as_bool().unwrap_or(false);
        (is_err, wire["result"]["structuredContent"].clone())
    }

    async fn mcp_status(&self, access: &str, name: &str, arguments: Value) -> u16 {
        let params = json!({"name": name, "arguments": arguments});
        self.mcp_post(access, "tools/call", Some(name), params)
            .await
            .status()
            .as_u16()
    }

    async fn http_get_request(&self, access: &str, project: &str, request: &str) -> (u16, Value) {
        let url = format!("{}/v1/projects/{project}/requests/{request}", self.base);
        let reply = reqwest::Client::new()
            .get(url)
            .bearer_auth(access)
            .send()
            .await
            .unwrap();
        let status = reply.status().as_u16();
        let bytes = reply.bytes().await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

async fn enroll_agent(
    c: &Case,
    conversation: &str,
    roles: &[&str],
    capabilities: &[&str],
) -> Credentials {
    let mut binding = native_binding();
    binding.conversation = conversation.to_owned();
    binding.roles = roles.iter().map(|role| (*role).to_owned()).collect();
    binding.capabilities = capabilities.iter().map(|cap| (*cap).to_owned()).collect();
    c.fixture.agent(&c.key, &c.machine, &binding).await
}

async fn seed_ticket(c: &Case, task_id: &str, key: &str, in_triage: bool) {
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
         VALUES($1,$2,$3,1,'epic','queued',$3,'ready')",
    )
    .bind(PROJECT)
    .bind(task_id)
    .bind(key)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
    if in_triage {
        sqlx::query(
            "INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
             VALUES($1,$2,1,'triage',$3,clock_timestamp())",
        )
        .bind(PROJECT)
        .bind(format!("member-{task_id}"))
        .bind(task_id)
        .execute(&c.fixture.pool)
        .await
        .unwrap();
    }
}

async fn ticket_rev(c: &Case, task_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(task_id)
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap()
}

async fn triage_rev(c: &Case, triage_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(triage_id)
    .fetch_one(&c.fixture.pool)
    .await
    .unwrap()
}

async fn revoke_project_grant(c: &Case, session_id: &str) {
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at=clock_timestamp()
         WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(session_id)
    .execute(&c.fixture.pool)
    .await
    .unwrap();
}

fn inbox_message_for_request<'a>(inbox: &'a Value, request_id: &str) -> &'a Value {
    inbox["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["message"]["human_request_id"] == request_id)
        .map(|row| &row["message"])
        .unwrap_or_else(|| panic!("no delivery for request {request_id} in {inbox}"))
}

#[checklist_test_pg::pg_test]
async fn choice_multi_custom_free_text_and_revised_form_history_preserve_exact_answers() {
    let c = Case::with_capabilities(FULL_CAPS).await;
    let server = TestServer::start(&c).await;
    assert_multi_custom_and_text_answer(&c).await;
    let req_id = create_and_revise_choice_request(&c).await;
    let (is_err, read) = server
        .mcp_call(
            &c.agents[HOLDER].access_token,
            "human_request_get",
            json!({"project_id": PROJECT, "request_id": req_id}),
        )
        .await;
    assert!(!is_err, "{read}");
    assert_eq!(
        read["responses"][0]["answers"][0]["selected_options"],
        json!([{"id": "v1_a", "label": "First Alpha"}])
    );
    assert_eq!(
        read["responses"][1]["answers"][0]["selected_options"],
        json!([{"id": "v2_b", "label": "Second Beta"}])
    );
}

async fn assert_multi_custom_and_text_answer(c: &Case) {
    let multi = c
        .worker(
            OTHER,
            "human_request_create",
            json!({
                "task_id": TASK,
                "blocking": false,
                "title": "Multi + custom + text",
                "questions": [
                    {
                        "id": "tags",
                        "type": "choice",
                        "multiple": true,
                        "allow_custom": true,
                        "prompt": "Pick styles",
                        "options": [
                            {"id": "noir", "label": "Noir shadows"},
                            {"id": "warm", "label": "Warm glow"},
                        ],
                    },
                    {"id": "note", "type": "text", "prompt": "Verbatim note"},
                ],
            }),
        )
        .await
        .unwrap();
    let answered = c
        .owner(
            Some(PROJECT),
            "human_request_answer",
            json!({
                "request_id": id(&multi),
                "expected_revision": multi["revision"],
                "response": "answered",
                "answers": [
                    {"question_id": "tags", "option_ids": ["noir", "warm"], "custom_text": "  sepia-edge  "},
                    {"question_id": "note", "text": "Line 1\n  Line 2"},
                ],
            }),
        )
        .await
        .unwrap();
    let body = answered["message"]["body"].as_str().unwrap();
    assert!(
        body.contains("Selected: Noir shadows (noir), Warm glow (warm)"),
        "{body}"
    );
    assert!(body.contains("Custom answer:   sepia-edge  "), "{body}");
    assert!(body.contains("Answer: Line 1\n  Line 2"), "{body}");
}

async fn create_and_revise_choice_request(c: &Case) -> String {
    let req = c
        .worker(
            OTHER,
            "human_request_create",
            json!({
                "task_id": TASK,
                "blocking": false,
                "title": "Form history",
                "questions": [
                    {"id": "pick", "type": "choice", "prompt": "Original choice",
                     "options": [{"id": "v1_a", "label": "First Alpha"}]},
                    {"id": "extra", "type": "text", "prompt": "Extra"},
                ],
            }),
        )
        .await
        .unwrap();
    let partial = answer_choice(c, id(&req), &req["revision"], true, "v1_a").await;
    let revised = c
        .worker(
            OTHER,
            "human_request_revise",
            json!({
                "request_id": id(&req),
                "expected_revision": partial["revision"],
                "reason": "Update choice options",
                "patch": {"questions": [{"id": "pick", "type": "choice", "prompt": "Revised choice",
                    "options": [{"id": "v2_b", "label": "Second Beta"}]}]},
            }),
        )
        .await
        .unwrap();
    answer_choice(c, id(&req), &revised["revision"], false, "v2_b").await;
    id(&req).to_owned()
}

async fn answer_choice(
    c: &Case,
    request_id: &str,
    revision: &Value,
    partial: bool,
    option_id: &str,
) -> Value {
    c.owner(
        Some(PROJECT),
        "human_request_answer",
        json!({
            "request_id": request_id,
            "expected_revision": revision,
            "response": "answered",
            "partial": partial,
            "answers": [{"question_id": "pick", "option_ids": [option_id]}],
        }),
    )
    .await
    .unwrap()
}
