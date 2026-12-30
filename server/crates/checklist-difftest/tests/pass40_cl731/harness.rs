//! Isolated PostgreSQL 19 + HTTPS MCP + ObjectStack fixture for CL-731 live tests.

use super::seed;
use crate::{suite_pass40_cl731::identity_fixture, suite_pass40_cl731::pass36_https, suite_pass40_cl731::s3_stub};
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::{Audience, Digest};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(crate) const EPIC_ID: &str = "cl731-epic-1";
pub(crate) const TRIAGE_ID: &str = "cl731-triage-1";
pub(crate) const TASK_WRITER: &str = "cl731-task-writer";
pub(crate) const TASK_TAKEOVER: &str = "cl731-task-takeover";
pub(crate) const TASK_TOKEN: &str = "cl731-task-token";
pub(crate) const TASK_MSGS: &str = "cl731-task-msgs";
pub(crate) const TASK_PASS: &str = "cl731-task-pass";
pub(crate) const TASK_PARTIAL: &str = "cl731-task-partial";
pub(crate) const TASK_RETURN: &str = "cl731-task-return";

pub(crate) const ALL_CAPS: &[&str] = &[
    "service_info",
    "project_list",
    "project_resolve",
    "task_list",
    "task_get",
    "task_context",
    "task_create",
    "task_edit",
    "epic_list",
    "triage_list",
    "triage_overview",
    "triage_outcome",
    "triage_orchestrate",
    "group_membership",
    "work_claim",
    "work_checkpoint",
    "work_release",
    "work_takeover",
    "work_recover",
    "work_handoff_prepare",
    "work_handoff_offer",
    "work_handoff_accept",
    "work_handoff",
    "work_health_get",
    "work_health_respond",
    "work_submit",
    "work_resume",
    "my_work",
    "message_send",
    "message_ack",
    "message_delivery_list",
    "session_inbox",
    "session_list",
    "human_request_create",
    "human_request_get",
    "attachment_add",
    "attachment_list",
    "review_context",
    "review_prepare_assessment",
    "review_evidence_add",
    "review_record",
    "review_request",
    "command_status",
    "operation_get",
    "operation_wait",
];

pub(crate) struct RecoveryEnv {
    pub(crate) fixture: identity_fixture::Fixture,
    pub(crate) worker_a: Credentials,
    pub(crate) worker_b: Credentials,
    pub(crate) coordinator: Credentials,
    pub(crate) reviewer: Credentials,
    pub(crate) ambiguous_worker: Credentials,
    pub(crate) unregistered_worker: Credentials,
    pub(crate) origin: String,
    roots_pem: String,
    http: reqwest::Client,
    _objects: s3_stub::ObjectStack,
    handle: JoinHandle<()>,
}

impl Drop for RecoveryEnv {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl RecoveryEnv {
    pub(crate) async fn try_start() -> Option<Self> {
        if std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_none() {
            eprintln!("pass40_cl731 live PG test skipped: CHECKLIST_TEST_DATABASE_URL unset");
            return None;
        }
        let fixture = identity_fixture::Fixture::new().await;
        seed::seed_board(&fixture).await;
        let (worker_a, worker_b, coordinator, reviewer) = seed::enroll_primary_team(&fixture).await;
        let ambiguous_worker = seed::enroll_container_worker(
            &fixture,
            (
                "cl731-ambig-machine",
                "cl731-ambig-ws",
                "cl731-ambig-root",
                "cl731-ambig",
            ),
            true,
            false,
        )
        .await;
        let unregistered_worker = seed::enroll_container_worker(
            &fixture,
            (
                "cl731-unreg-machine",
                "cl731-unreg-ws",
                "cl731-unreg-root",
                "cl731-unreg",
            ),
            false,
            true,
        )
        .await;
        let (roots_pem, tls) = pass36_https::make_tls().await;
        let objects =
            s3_stub::ObjectStack::start(&fixture.pool, fixture.store.identity(), &tls).await;
        let (origin, handle) = pass36_https::spawn_https(&fixture, &objects, tls).await;
        let cert = reqwest::Certificate::from_pem(roots_pem.as_bytes()).unwrap();
        let http = reqwest::Client::builder()
            .no_proxy()
            .add_root_certificate(cert)
            .build()
            .unwrap();
        Some(Self {
            fixture,
            worker_a,
            worker_b,
            coordinator,
            reviewer,
            ambiguous_worker,
            unregistered_worker,
            origin,
            roots_pem,
            http,
            _objects: objects,
            handle,
        })
    }

    async fn exchange(&self, creds: &Credentials, method: &str, params: Value) -> Value {
        let trust = checklist_client::transport::Trust::PemRoots(self.roots_pem.as_bytes());
        let client = checklist_client::commands::Server::new(&self.origin, trust).unwrap();
        let session = client.session(&self.origin, &creds.access_token).unwrap();
        let envelope = json!({
            "jsonrpc": "2.0",
            "id": 731,
            "method": method,
            "params": params,
        });
        let reply = Mcp::new(session).exchange(envelope).await;
        assert!(reply.get("error").is_none(), "{method} rpc error: {reply}");
        reply["result"].clone()
    }

    pub(crate) async fn list_tools(&self, creds: &Credentials) -> Vec<Value> {
        self.exchange(creds, "tools/list", json!({})).await["tools"]
            .as_array()
            .expect("tools array")
            .clone()
    }

    pub(crate) async fn ok(&self, creds: &Credentials, tool: &str, args: Value) -> Value {
        self.expect_tool(creds, tool, args, false).await
    }

    pub(crate) async fn err(&self, creds: &Credentials, tool: &str, args: Value) -> Value {
        self.expect_tool(creds, tool, args, true).await
    }

    async fn expect_tool(
        &self,
        creds: &Credentials,
        tool: &str,
        args: Value,
        expect_error: bool,
    ) -> Value {
        let params = json!({"name": tool, "arguments": args});
        let result = self.exchange(creds, "tools/call", params).await;
        let is_err = result["isError"].as_bool().unwrap_or(false);
        assert_eq!(
            is_err, expect_error,
            "{tool} unexpected isError={is_err}: {result}"
        );
        result["structuredContent"].clone()
    }

    pub(crate) async fn raw_mcp(
        &self,
        creds: &Credentials,
        tool: &str,
        args: Value,
        mut meta: Value,
    ) -> Value {
        let proto = checklist_client_transport::mcp::PROTOCOL;
        meta["io.modelcontextprotocol/protocolVersion"] = json!(proto);
        let payload = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 731,
            "method": "tools/call",
            "params": {"name": tool, "arguments": args, "_meta": meta}
        }))
        .unwrap();
        let headers = [
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
            ("mcp-protocol-version", proto),
            ("mcp-method", "tools/call"),
            ("mcp-name", tool),
        ];
        let mut req = self
            .http
            .post(format!("{}/mcp", self.origin))
            .bearer_auth(&creds.access_token);
        for (name, val) in headers {
            req = req.header(name, val);
        }
        let resp = req.body(payload).send().await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let parsed: Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        assert!(parsed.get("error").is_none(), "raw mcp error: {parsed}");
        parsed["result"].clone()
    }

    pub(crate) async fn mint_agent(&self, creds: &Credentials) -> (String, String) {
        let adm = self
            .fixture
            .service
            .mint(&creds.access_token, Audience::Agent)
            .await
            .unwrap();
        (adm.command_id.to_string(), adm.proof().to_owned())
    }

    pub(crate) async fn claim_impl(
        &self,
        creds: &Credentials,
        task_id: &str,
    ) -> (String, String, Value) {
        let rev = self.task_revision(creds, task_id).await;
        let project = identity_fixture::PROJECT;
        let data = self
            .ok(
                creds,
                "work_claim",
                json!({"project_id": project, "task_id": task_id, "expected_revision": rev}),
            )
            .await["data"]
            .clone();
        (
            data["id"].as_str().unwrap().to_owned(),
            data["claim_token"].as_str().unwrap().to_owned(),
            data,
        )
    }

    pub(crate) async fn task_revision(&self, creds: &Credentials, task_id: &str) -> i64 {
        let project = identity_fixture::PROJECT;
        self.ok(
            creds,
            "task_get",
            json!({"project_id": project, "task_id": task_id}),
        )
        .await["revision"]
            .as_i64()
            .unwrap()
    }

    pub(crate) async fn upload_attachment(
        &self,
        creds: &Credentials,
        task_id: &str,
        name: &str,
        bytes: &[u8],
    ) -> (String, String) {
        let project = identity_fixture::PROJECT;
        let sha = Digest::hash(bytes).to_string();
        let (cmd_id, proof) = self.mint_agent(creds).await;
        let payload = serde_json::to_vec(&json!({
            "task_id": task_id, "kind": "attachment", "name": name,
            "size": bytes.len(), "sha256": sha
        }))
        .unwrap();
        let reserved = self
            .http
            .post(format!("{}/v1/projects/{project}/uploads", self.origin))
            .bearer_auth(&creds.access_token)
            .header("checklist-command-id", &cmd_id)
            .header("checklist-command-admission", &proof)
            .header("content-type", "application/json")
            .body(payload)
            .send()
            .await
            .unwrap();
        assert_eq!(reserved.status(), reqwest::StatusCode::OK);
        let up: Value = serde_json::from_slice(&reserved.bytes().await.unwrap()).unwrap();
        let data = &up["data"];
        let mut put = self.http.request(
            reqwest::Method::PUT,
            data["transfer"]["url"].as_str().unwrap(),
        );
        for (k, v) in data["transfer"]["headers"].as_object().unwrap() {
            put = put.header(k, v.as_str().unwrap());
        }
        assert_eq!(
            put.body(bytes.to_vec()).send().await.unwrap().status(),
            reqwest::StatusCode::OK
        );
        let uid = data["upload_id"].as_str().unwrap();
        pass36_https::wait_transfer_closed(&self.fixture.pool, Uuid::parse_str(uid).unwrap()).await;
        let added = self
            .ok(
                creds,
                "attachment_add",
                json!({
                    "project_id": project, "task_id": task_id,
                    "name": name, "expected_sha256": sha, "staged_upload": uid
                }),
            )
            .await;
        (added["data"]["id"].as_str().unwrap().to_owned(), sha)
    }

    pub(crate) async fn ticket_count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.tickets WHERE project_id=$1")
            .bind(identity_fixture::PROJECT)
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }
}

pub(crate) fn assert_no_secret_exposure(val: &Value, secrets: &[&str]) {
    let raw = val.to_string();
    for secret in secrets {
        assert!(!secret.is_empty());
        assert!(!raw.contains(secret), "secret leaked in response: {val}");
    }
    assert_no_token_key(val);
}

fn assert_no_token_key(val: &Value) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                assert_ne!(k, "claim_token", "claim_token key leaked: {val}");
                assert_no_token_key(v);
            }
        }
        Value::Array(arr) => arr.iter().for_each(assert_no_token_key),
        _ => {}
    }
}
