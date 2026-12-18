//! Shared PostgreSQL 19 + HTTPS MCP + ObjectStack fixture for Pass 34 integration tests.

#[path = "harness/setup.rs"]
mod setup;

use crate::identity_fixture::{Fixture, Key, RECOVERY_TEST_KEY};
pub(crate) use crate::identity_fixture::PROJECT;
use crate::s3_stub::ObjectStack;
pub(crate) use checklist_client::commands::mcp::Mcp;
use checklist_client::{commands::Server, transport::Trust};
pub(crate) use checklist_domain::identity::Digest;
use checklist_store_identity::Credentials;
use reqwest::{Client, Method, StatusCode};
pub(crate) use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(crate) const EPIC_A: &str = "p34-epic-a";
pub(crate) const TRIAGE_A: &str = "p34-triage-a";
pub(crate) const TASK_1: &str = "p34-task-1";
pub(crate) const TASK_2: &str = "p34-task-2";
pub(crate) const TASK_3: &str = "p34-task-3";
pub(crate) const TASK_4: &str = "p34-task-4";
pub(crate) const TASK_5: &str = "p34-task-5";
pub(crate) const WS_ID: &str = "approved-root";

pub(crate) struct Pass34Env {
    pub(crate) fixture: Fixture,
    pub(crate) worker_a: Credentials,
    pub(crate) worker_b: Credentials,
    pub(crate) checker_c: Credentials,
    pub(crate) worker_beta: Credentials,
    codex_key: Key,
    codex_machine: Credentials,
    origin: String,
    roots: String,
    edge_client: Client,
    _objects: ObjectStack,
    handle: JoinHandle<()>,
}

impl Drop for Pass34Env {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Pass34Env {
    async fn new() -> Self {
        let fixture = Fixture::new().await;
        setup::seed_all(&fixture).await;
        let (codex_key, codex_machine, worker_a, worker_b, checker_c) = setup::enroll_team(&fixture).await;
        let worker_beta = setup::enroll_beta_worker(&fixture).await;
        let (roots, tls) = setup::generate_tls().await;
        let objects = ObjectStack::start(&fixture.pool, fixture.store.identity(), &tls).await;
        let (origin, handle) = setup::start_https(&fixture, &objects, tls).await;
        let edge_client = setup::build_edge_client(&roots);
        Self {
            fixture, worker_a, worker_b, checker_c, worker_beta,
            codex_key, codex_machine, origin, roots, edge_client, _objects: objects, handle,
        }
    }

    pub(crate) async fn new_pair() -> (Self, Mcp, Mcp) {
        let env = Self::new().await;
        let mcp_a = env.mcp(&env.worker_a);
        let mcp_b = env.mcp(&env.worker_b);
        (env, mcp_a, mcp_b)
    }

    pub(crate) fn mcp(&self, caller: &Credentials) -> Mcp {
        let server = Server::new(&self.origin, Trust::PemRoots(self.roots.as_bytes())).unwrap();
        let session = server.session(&self.origin, &caller.access_token).unwrap();
        Mcp::new(session)
    }

    pub(crate) async fn raw_call(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        let req = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": args}
        });
        let reply = mcp.exchange(req).await;
        assert_eq!(reply["jsonrpc"], "2.0", "{reply}");
        assert!(reply.get("error").is_none(), "protocol error on {name}: {reply}");
        reply["result"].clone()
    }

    pub(crate) async fn ok(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        let res = self.raw_call(mcp, name, args).await;
        assert_ne!(res["isError"], true, "{name} failed: {res}");
        res["structuredContent"].clone()
    }

    pub(crate) async fn err(&self, mcp: &mut Mcp, name: &str, args: Value) -> Value {
        let res = self.raw_call(mcp, name, args).await;
        assert_eq!(res["isError"], true, "{name} expected error: {res}");
        res["structuredContent"].clone()
    }

    pub(crate) async fn enroll_extra(&self, conversation: &str) -> Credentials {
        self.fixture.agent(&self.codex_key, &self.codex_machine, &setup::worker_binding(conversation)).await
    }

    pub(crate) async fn upload_attachment(
        &self, caller: &Credentials, mcp: &mut Mcp, task_id: &str,
        (name, bytes, desc): (&str, &[u8], Option<&str>),
    ) -> (String, String, String) {
        let sha = Digest::hash(bytes).to_string();
        let server = Server::new(&self.origin, Trust::PemRoots(self.roots.as_bytes())).unwrap();
        let sess = server.session(&self.origin, &caller.access_token).unwrap();
        let adm = sess.admit().await.unwrap();
        let body = json!({"task_id": task_id, "kind": "attachment", "name": name, "size": bytes.len(), "sha256": sha});
        let resp = self.edge_client
            .post(format!("{}/v1/projects/{PROJECT}/uploads", self.origin))
            .bearer_auth(&caller.access_token)
            .header("checklist-command-id", adm.command_id.to_string())
            .header("checklist-command-admission", adm.proof())
            .header("content-type", "application/json")
            .body(body.to_string()).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "upload reserve failed");
        let reserved: Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        let upload_id = reserved["data"]["upload_id"].as_str().unwrap().to_owned();
        self.put_transfer(&reserved["data"]["transfer"], bytes).await;
        setup::wait_transfer_finished(&self.fixture.pool, Uuid::parse_str(&upload_id).unwrap()).await;
        let mut args = json!({
            "project_id": PROJECT, "task_id": task_id, "staged_upload": upload_id,
            "name": name, "mode": "managed", "expected_sha256": sha,
        });
        if let Some(d) = desc {
            args["description"] = json!(d);
        }
        let added = self.ok(mcp, "attachment_add", args).await;
        (added["data"]["id"].as_str().unwrap().to_owned(), sha, upload_id)
    }

    async fn put_transfer(&self, transfer: &Value, bytes: &[u8]) {
        let mut req = self.edge_client.request(Method::PUT, transfer["url"].as_str().unwrap());
        for (k, v) in transfer["headers"].as_object().unwrap() {
            req = req.header(k, v.as_str().unwrap());
        }
        let resp = req.body(bytes.to_vec()).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "edge PUT failed");
    }

    pub(crate) async fn download_transfer(&self, transfer: &Value) -> Vec<u8> {
        let mut req = self.edge_client.request(Method::GET, transfer["url"].as_str().unwrap());
        for (k, v) in transfer["headers"].as_object().unwrap() {
            req = req.header(k, v.as_str().unwrap());
        }
        let resp = req.send().await.unwrap();
        assert!(resp.status().is_success(), "edge GET failed: {}", resp.status());
        resp.bytes().await.unwrap().to_vec()
    }

    pub(crate) async fn claim_ticket(&self, mcp: &mut Mcp, task_id: &str) -> (String, String, i64) {
        let task = self.ok(mcp, "task_get", json!({"project_id": PROJECT, "task_id": task_id})).await;
        let rev = task["revision"].as_i64().unwrap();
        let reply = self.ok(mcp, "work_claim", json!({
            "project_id": PROJECT, "task_id": task_id, "phase": "implementation", "expected_revision": rev
        })).await;
        let updated = self.ok(mcp, "task_get", json!({"project_id": PROJECT, "task_id": task_id})).await;
        (
            reply["data"]["id"].as_str().unwrap().to_owned(),
            reply["data"]["claim_token"].as_str().unwrap().to_owned(),
            updated["revision"].as_i64().unwrap(),
        )
    }

    pub(crate) async fn claim_review(
        &self, mcp: &mut Mcp, task_id: &str, rr_id: &str, manifest_id: &str,
    ) -> (String, String) {
        let task = self.ok(mcp, "task_get", json!({"project_id": PROJECT, "task_id": task_id})).await;
        let rev = task["revision"].as_i64().unwrap();
        let claim = self.ok(mcp, "work_claim", json!({
            "project_id": PROJECT, "task_id": task_id, "phase": "review", "expected_revision": rev,
            "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review"
        })).await["data"].clone();
        (claim["id"].as_str().unwrap().to_owned(), claim["claim_token"].as_str().unwrap().to_owned())
    }

    pub(crate) async fn submit_manifest(
        &self, mcp: &mut Mcp, task_id: &str, (att_id, tok): (&str, &str),
        evidence_manifest: Value, acceptance_evidence: Value,
    ) -> Value {
        let ctx = self.ok(mcp, "task_context", json!({"project_id": PROJECT, "task_id": task_id})).await;
        self.ok(mcp, "work_submit", json!({
            "project_id": PROJECT, "attempt_id": att_id, "claim_token": tok,
            "expected_revision": ctx["task"]["revision"],
            "acceptance_revision": ctx["task"]["acceptance_revision"],
            "direction_cursor": ctx["direction_cursor"],
            "evidence_manifest": evidence_manifest,
            "acceptance_evidence": acceptance_evidence,
        })).await["data"].clone()
    }

    pub(crate) async fn submit_artifact(
        &self, caller: &Credentials, mcp: &mut Mcp, task_id: &str,
        claim: (&str, &str), (name, body): (&str, &[u8]),
    ) -> (String, String, String, String) {
        let (art_id, sha, _) = self.upload_attachment(caller, mcp, task_id, (name, body, None)).await;
        let sub = self.submit_manifest(
            mcp, task_id, claim,
            json!({"kind": "artifact", "artifact_refs": [{"artifact_id": art_id, "sha256": sha}], "checks": [{"name": "pass34_check", "result": "passed"}]}),
            json!([{"item": 0, "evidence_refs": [{"kind": "attachment", "attachment_id": art_id, "sha256": sha}]}]),
        ).await;
        (sub["manifest_id"].as_str().unwrap().to_owned(), sub["review_request_ids"][0].as_str().unwrap().to_owned(), art_id, sha)
    }

    pub(crate) async fn record_pass(
        &self, mcp: &mut Mcp, (task_id, rr_id, manifest_id): (&str, &str, &str),
        (claim_id, tok): (&str, &str), release_set: Option<&str>,
    ) -> Value {
        let rev_ev = self.ok(mcp, "review_evidence_add", json!({
            "project_id": PROJECT, "attempt_id": claim_id, "claim_token": tok,
            "title": "Independent review report", "body": "Verified all requirements in PG 19."
        })).await["data"].clone();
        let ev = json!([{"artifact_id": rev_ev["id"], "sha256": rev_ev["sha256"]}]);
        let rctx = self.ok(mcp, "review_context", json!({
            "project_id": PROJECT, "task_id": task_id, "review_request_id": rr_id,
            "target_manifest_id": manifest_id, "gate": "review"
        })).await;
        let contract = &rctx["review_contract"];
        let mut args = json!({
            "project_id": PROJECT, "attempt_id": claim_id, "claim_token": tok,
            "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review",
            "verdict": "pass", "final_report": "Verified pass verdict",
            "direction_cursor": rctx["direction_cursor"],
            "checks": [{"name": "independent_review", "result": "passed", "evidence_refs": ev}],
            "review_assessment": {
                "target_manifest_id": manifest_id, "contract_sha256": contract["sha256"],
                "acceptance": fill_contract_rows(&contract["acceptance"], "pass", &ev),
                "project_requirements": fill_contract_rows(&contract["project_requirements"], "pass", &ev),
                "evidence_refs": ev, "instruction_coverage": contract["project_instruction_refs"],
                "all_applicable_project_requirements_assessed": true, "additional_requirements": []
            }
        });
        if let Some(rs) = release_set {
            args["release_set"] = json!(rs);
            args["hold_reason"] = json!("Held for coordinated release");
        }
        self.ok(mcp, "review_record", args).await["data"].clone()
    }

    pub(crate) async fn add_to_triage(&self, mcp: &mut Mcp, triage_id: &str, task_id: &str) {
        let list = self.ok(mcp, "triage_list", json!({"project_id": PROJECT, "triage_id": triage_id})).await;
        let rev = list["groups"][0]["revision"].as_i64().unwrap();
        let task = self.ok(mcp, "task_get", json!({"project_id": PROJECT, "task_id": task_id})).await;
        self.ok(mcp, "group_membership", json!({
            "project_id": PROJECT, "group_id": triage_id, "task_id": task_id,
            "action": "add", "expected_revision": rev, "expected_task_revision": task["revision"]
        })).await;
    }

    pub(crate) async fn finish_operation(&self, mcp: &mut Mcp, admitted: &Value) -> Value {
        use checklist_store_runtime::{
            media_decisions::MediaDecisions, media_intake::MediaIntake,
            production::OperationServices, project_transfer::ProjectTransfer,
            retention_records::Retention,
        };
        let (store, id) = (self.fixture.store.clone(), self.fixture.service.clone());
        let services = OperationServices {
            intake: MediaIntake::new(id.clone(), store.clone(), RECOVERY_TEST_KEY, 1, None),
            decisions: MediaDecisions::new(store.clone(), id.clone(), RECOVERY_TEST_KEY, 1),
            retention: Retention::new(store.clone(), id.clone(), RECOVERY_TEST_KEY),
            transfer: ProjectTransfer::new(store, id),
            stages: None,
            backup_schedule: None,
        };
        self.fixture.service.production_operation_turn(Uuid::new_v4(), &services).await.unwrap();
        let op_id = admitted["operation_id"].as_str().or_else(|| admitted["data"]["id"].as_str()).unwrap();
        self.ok(mcp, "operation_get", json!({"project_id": PROJECT, "operation_id": op_id})).await
    }
}

pub(crate) fn fill_contract_rows(rows: &Value, result: &str, ev: &Value) -> Vec<Value> {
    rows.as_array().unwrap().iter().map(|row| json!({
        "requirement_id": row["id"], "result": result,
        "rationale": "Checked in Pass 34 PG 19 integration suite", "evidence_refs": ev
    })).collect()
}
