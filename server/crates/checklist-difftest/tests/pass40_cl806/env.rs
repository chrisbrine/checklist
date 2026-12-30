//! Isolated PG 19 + HTTPS MCP + ObjectStack harness for CL-806 live regressions.

use super::setup::{EPIC_ID, enroll_agents, seed_project};
pub(crate) use super::setup::{ReviewClaim, SubmittedTarget};
use crate::{
    suite_pass40_cl806::identity_fixture::{Fixture, PROJECT},
    suite_pass40_cl806::pass36_https, suite_pass40_cl806::s3_stub};
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::Digest;
use checklist_store_identity::Credentials;
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(crate) struct Cl806Env {
    pub(crate) fixture: Fixture,
    pub(crate) implementer: Credentials,
    pub(crate) reviewer: Credentials,
    pub(crate) attachment_reader: Credentials,
    pub(crate) origin: String,
    roots_pem: String,
    http: reqwest::Client,
    _objects: s3_stub::ObjectStack,
    handle: JoinHandle<()>,
}

impl Drop for Cl806Env {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Cl806Env {
    pub(crate) async fn start() -> Option<Self> {
        if std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_none() {
            eprintln!("pass40_cl806 live PG test skipped: CHECKLIST_TEST_DATABASE_URL unset");
            return None;
        }
        let fixture = Fixture::new().await;
        seed_project(&fixture).await;
        let (implementer, reviewer, attachment_reader) = enroll_agents(&fixture).await;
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
            implementer,
            reviewer,
            attachment_reader,
            origin,
            roots_pem,
            http,
            _objects: objects,
            handle,
        })
    }

    fn session(&self, creds: &Credentials) -> checklist_client::commands::Session {
        let trust = checklist_client::transport::Trust::PemRoots(self.roots_pem.as_bytes());
        let server = checklist_client::commands::Server::new(&self.origin, trust).unwrap();
        server.session(&self.origin, &creds.access_token).unwrap()
    }

    pub(crate) fn mcp(&self, creds: &Credentials) -> Mcp {
        Mcp::new(self.session(creds))
    }

    pub(crate) async fn list_tools(&self, mcp: &mut Mcp) -> BTreeSet<String> {
        let req = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});
        let reply = mcp.exchange(req).await;
        assert!(reply.get("error").is_none(), "tools/list error: {reply}");
        reply["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|t| t["name"].as_str().map(str::to_owned))
            .collect()
    }

    async fn exchange_tool(
        &self,
        mcp: &mut Mcp,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, Value> {
        let mut envelope = serde_json::Map::new();
        envelope.insert("jsonrpc".into(), Value::String("2.0".into()));
        envelope.insert("id".into(), Value::String(Uuid::new_v4().to_string()));
        envelope.insert("method".into(), Value::String("tools/call".into()));
        envelope.insert(
            "params".into(),
            json!({"name": tool, "arguments": arguments}),
        );
        let response = mcp.exchange(Value::Object(envelope)).await;
        if let Some(rpc_err) = response.get("error") {
            panic!("MCP JSON-RPC error calling {tool}: {rpc_err}");
        }
        let content = response["result"]["structuredContent"].clone();
        if response["result"]["isError"].as_bool().unwrap_or(false) {
            Err(content)
        } else {
            Ok(content)
        }
    }

    pub(crate) async fn ok(&self, mcp: &mut Mcp, tool: &str, arguments: Value) -> Value {
        let body = self
            .exchange_tool(mcp, tool, arguments)
            .await
            .unwrap_or_else(|e| panic!("{tool} failed unexpectedly: {e}"));
        if body["command_outcome"] != "accepted" {
            return body;
        }
        let op_id = body["operation_id"]
            .as_str()
            .expect("accepted operation_id");
        let waited = self
            .exchange_tool(
                mcp,
                "operation_wait",
                json!({"project_id": PROJECT, "operation_id": op_id, "timeout_seconds": 15.0}),
            )
            .await
            .unwrap_or_else(|e| panic!("operation_wait {op_id} failed: {e}"));
        assert_eq!(waited["command_outcome"], "succeeded", "{waited}");
        waited
    }

    pub(crate) async fn err(&self, mcp: &mut Mcp, tool: &str, arguments: Value) -> Value {
        self.exchange_tool(mcp, tool, arguments)
            .await
            .expect_err(&format!("{tool} expected refusal"))
    }

    pub(crate) async fn http_get(&self, creds: &Credentials, path: &str) -> (StatusCode, Value) {
        let url = format!("{}{path}", self.origin);
        let resp = self
            .http
            .get(url)
            .bearer_auth(&creds.access_token)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let body = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
        (status, body)
    }

    pub(crate) async fn create_ready_ticket(&self, key: &str, title: &str) -> String {
        let tid = Uuid::new_v4().to_string();
        let details = json!({
            "acceptance_revision": 1,
            "acceptance": ["Verify ticket behavior cleanly"]
        });
        sqlx::query(
            "INSERT INTO checklist.tickets \
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details) \
             VALUES($1,$2,$3,1,$4,'queued',$5,$5,'work','high','ready',$6)",
        )
        .bind(PROJECT)
        .bind(&tid)
        .bind(key)
        .bind(EPIC_ID)
        .bind(title)
        .bind(&details)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        tid
    }

    async fn reserve_and_put_upload(
        &self,
        task_id: &str,
        name: &str,
        bytes: &[u8],
        sha: &str,
    ) -> String {
        let admission = self.session(&self.implementer).admit().await.unwrap();
        let reserve_url = format!("{}/v1/projects/{PROJECT}/uploads", self.origin);
        let req_body = json!({
            "task_id": task_id,
            "kind": "attachment",
            "name": name,
            "size": bytes.len(),
            "sha256": sha,
        });
        let resp = self
            .http
            .post(reserve_url)
            .bearer_auth(&self.implementer.access_token)
            .header("checklist-command-id", admission.command_id.to_string())
            .header("checklist-command-admission", admission.proof())
            .header("content-type", "application/json")
            .body(req_body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "upload reserve failed");
        let parsed: Value = serde_json::from_str(&resp.text().await.unwrap()).unwrap();
        let upload_id = parsed["data"]["upload_id"].as_str().unwrap().to_owned();
        let transfer = &parsed["data"]["transfer"];
        let mut put = self.http.put(transfer["url"].as_str().unwrap());
        for (hdr, val) in transfer["headers"].as_object().unwrap() {
            put = put.header(hdr, val.as_str().unwrap());
        }
        let put_status = put.body(bytes.to_vec()).send().await.unwrap().status();
        assert_eq!(put_status, StatusCode::OK, "upload PUT failed");
        pass36_https::wait_transfer_closed(
            &self.fixture.pool,
            Uuid::parse_str(&upload_id).unwrap(),
        )
        .await;
        upload_id
    }

    pub(crate) async fn attach_text(
        &self,
        mcp: &mut Mcp,
        task_id: &str,
        name: &str,
        text: &str,
    ) -> (String, String) {
        let sha = Digest::hash(text.as_bytes()).to_string();
        let staged_upload = self
            .reserve_and_put_upload(task_id, name, text.as_bytes(), &sha)
            .await;
        let out = self
            .ok(
                mcp,
                "attachment_add",
                json!({
                    "project_id": PROJECT,
                    "task_id": task_id,
                    "mode": "managed",
                    "name": name,
                    "description": format!("Fixture {name}"),
                    "expected_sha256": sha,
                    "staged_upload": staged_upload,
                }),
            )
            .await;
        let data = &out["data"];
        let id = data["id"]
            .as_str()
            .or_else(|| data["attachment_id"].as_str())
            .expect("attachment id")
            .to_owned();
        (id, sha)
    }

    async fn claim_implementation(&self, mcp: &mut Mcp, task_id: &str) -> (i64, String, String) {
        let ctx = self
            .ok(
                mcp,
                "task_context",
                json!({"project_id": PROJECT, "task_id": task_id}),
            )
            .await;
        let rev = ctx["task"]["revision"].as_i64().unwrap();
        let claim = self
            .ok(
                mcp,
                "work_claim",
                json!({
                    "project_id": PROJECT,
                    "task_id": task_id,
                    "expected_revision": rev,
                    "phase": "implementation",
                }),
            )
            .await;
        let attempt_id = claim["data"]["id"].as_str().unwrap().to_owned();
        let token = claim["data"]["claim_token"].as_str().unwrap().to_owned();
        (rev + 1, attempt_id, token)
    }

    pub(crate) async fn submit_ticket(
        &self,
        mcp: &mut Mcp,
        task_id: &str,
        artifact_name: &str,
        artifact_text: &str,
    ) -> SubmittedTarget {
        let (expected_rev, attempt_id, token) = self.claim_implementation(mcp, task_id).await;
        let (artifact_id, artifact_sha) = self
            .attach_text(mcp, task_id, artifact_name, artifact_text)
            .await;
        let submitted = self
            .ok(
                mcp,
                "work_submit",
                json!({
                    "project_id": PROJECT,
                    "task_id": task_id,
                    "attempt_id": attempt_id,
                    "claim_token": token,
                    "expected_revision": expected_rev,
                    "acceptance_revision": 1,
                    "summary": format!("Submitted {artifact_name}"),
                    "evidence_manifest": {
                        "kind": "artifact",
                        "artifact_refs": [{"artifact_id": artifact_id, "sha256": artifact_sha}],
                        "checks": [{"name": "unit", "result": "pass", "summary": "Verified"}],
                    },
                    "acceptance_evidence": [{
                        "item": 0,
                        "status": "proven",
                        "summary": "Verified by submitted artifact",
                        "evidence_refs": [{
                            "kind": "attachment",
                            "attachment_id": artifact_id,
                            "sha256": artifact_sha,
                        }],
                    }],
                }),
            )
            .await;
        let data = &submitted["data"];
        SubmittedTarget {
            task_id: task_id.to_owned(),
            manifest_id: data["manifest_id"].as_str().unwrap().to_owned(),
            request_id: data["review_request_ids"][0].as_str().unwrap().to_owned(),
            artifact_id,
            artifact_sha,
        }
    }

    pub(crate) async fn claim_review(
        &self,
        rev_mcp: &mut Mcp,
        target: &SubmittedTarget,
    ) -> ReviewClaim {
        let pre = self
            .ok(rev_mcp, "review_context", target.context_args())
            .await;
        let rev = pre["task"]["revision"].as_i64().unwrap();
        let claim = self
            .ok(
                rev_mcp,
                "work_claim",
                json!({
                    "project_id": PROJECT,
                    "task_id": target.task_id,
                    "expected_revision": rev,
                    "phase": "review",
                    "review_request_id": target.request_id,
                    "target_manifest_id": target.manifest_id,
                    "gate": "review",
                }),
            )
            .await;
        let attempt_id = claim["data"]["id"].as_str().unwrap().to_owned();
        let claim_token = claim["data"]["claim_token"].as_str().unwrap().to_owned();
        let post_ctx = self
            .ok(rev_mcp, "review_context", target.context_args())
            .await;
        ReviewClaim {
            attempt_id,
            claim_token,
            post_ctx,
        }
    }

    pub(crate) async fn add_report(
        &self,
        rev_mcp: &mut Mcp,
        claim: &ReviewClaim,
        title: &str,
        body: &str,
    ) -> (String, String) {
        let report = self
            .ok(
                rev_mcp,
                "review_evidence_add",
                json!({
                    "project_id": PROJECT,
                    "attempt_id": claim.attempt_id,
                    "claim_token": claim.claim_token,
                    "title": title,
                    "body": body,
                }),
            )
            .await;
        let id = report["data"]["artifact_id"].as_str().unwrap().to_owned();
        let sha = report["data"]["sha256"].as_str().unwrap().to_owned();
        (id, sha)
    }
}
