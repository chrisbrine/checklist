//! Shared PostgreSQL 19, HTTPS MCP, HTTP command, and ObjectStack harness for Pass 35.

#[path = "harness/setup.rs"]
mod setup;

pub(crate) use crate::identity_fixture::{OTHER_PROJECT, PROJECT};
use crate::identity_fixture::{Fixture, Key, RECOVERY_TEST_KEY};
use crate::s3_stub::ObjectStack;
pub(crate) use checklist_client::commands::mcp::Mcp;
use checklist_client::{
    commands::{Admission, Server},
    transport::Trust,
};
pub(crate) use checklist_domain::identity::Digest;
pub(crate) use checklist_store_identity::Credentials;
use reqwest::{Client, Method, RequestBuilder, StatusCode, header::HeaderMap};
pub(crate) use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

pub(crate) const EPIC_PRIMARY: &str = "p35-epic-a";
pub(crate) const EPIC_SECONDARY: &str = "p35-epic-b";
pub(crate) const TASK_A1: &str = "p35-task-a1";
pub(crate) const TASK_B1: &str = "p35-task-b1";

pub(crate) struct StagedUpload {
    pub(crate) upload_id: Uuid,
    pub(crate) object_id: Uuid,
    pub(crate) sha: String,
    pub(crate) transfer: Value,
}

pub(crate) struct Pass35Env {
    pub(crate) fixture: Fixture,
    pub(crate) worker_a: Credentials,
    pub(crate) worker_b: Credentials,
    pub(crate) worker_beta: Credentials,
    machine_key: Key,
    machine_creds: Credentials,
    origin: String,
    roots_pem: String,
    http: Client,
    _objects: ObjectStack,
    server_task: JoinHandle<()>,
}

impl Drop for Pass35Env {
    fn drop(&mut self) {
        self.server_task.abort();
    }
}

impl Pass35Env {
    pub(crate) async fn start() -> Self {
        let fixture = Fixture::new().await;
        setup::bootstrap_projects(&fixture).await;
        let (machine_key, machine_creds, worker_a, worker_b) =
            setup::enroll_workers(&fixture).await;
        let worker_beta = setup::enroll_isolated(&fixture).await;
        let (roots_pem, tls) = setup::build_tls().await;
        let objects = ObjectStack::start(&fixture.pool, fixture.store.identity(), &tls).await;
        let (origin, server_task) = setup::serve_https(&fixture, &objects, tls).await;
        let http = setup::https_client(&roots_pem);
        Self {
            fixture, worker_a, worker_b, worker_beta, machine_key, machine_creds,
            origin, roots_pem, http, _objects: objects, server_task,
        }
    }

    pub(crate) fn mcp(&self, creds: &Credentials) -> Mcp {
        let srv = Server::new(&self.origin, Trust::PemRoots(self.roots_pem.as_bytes())).expect("client server");
        Mcp::new(srv.session(&self.origin, &creds.access_token).expect("client session"))
    }

    pub(crate) async fn mint_admission(&self, creds: &Credentials) -> Admission {
        let srv = Server::new(&self.origin, Trust::PemRoots(self.roots_pem.as_bytes())).expect("client server");
        srv.session(&self.origin, &creds.access_token).expect("client session").admit().await.expect("admission")
    }

    pub(crate) async fn reenroll_conversation(&self, conv: &str) -> Credentials {
        let binding = setup::codex_binding(conv);
        self.fixture
            .agent(&self.machine_key, &self.machine_creds, &binding)
            .await
    }

    pub(crate) async fn call_raw(&self, mcp: &mut Mcp, tool: &str, args: Value) -> Value {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": tool, "arguments": args}
        });
        let resp = mcp.exchange(payload).await;
        assert_eq!(resp["jsonrpc"], "2.0", "bad jsonrpc envelope: {resp}");
        assert!(resp.get("error").is_none(), "rpc error on {tool}: {resp}");
        resp["result"].clone()
    }

    pub(crate) async fn call_ok(&self, mcp: &mut Mcp, tool: &str, args: Value) -> Value {
        let result = self.call_raw(mcp, tool, args).await;
        assert_ne!(result["isError"], true, "{tool} unexpected error: {result}");
        result["structuredContent"].clone()
    }

    pub(crate) async fn call_err(&self, mcp: &mut Mcp, tool: &str, args: Value) -> Value {
        let result = self.call_raw(mcp, tool, args).await;
        assert_eq!(result["isError"], true, "{tool} expected error: {result}");
        result["structuredContent"].clone()
    }

    pub(crate) async fn http_command(
        &self,
        creds: &Credentials,
        method: &str,
        body: &Value,
        cmd: (&str, Option<&str>),
    ) -> (StatusCode, HeaderMap, Value) {
        let url = format!("{}/v1/commands/{method}", self.origin);
        let mut req = self
            .http
            .post(url)
            .bearer_auth(&creds.access_token)
            .header("content-type", "application/json")
            .header("checklist-command-id", cmd.0);
        if let Some(proof) = cmd.1 {
            req = req.header("checklist-command-admission", proof);
        }
        let resp = req.body(body.to_string()).send().await.expect("http command");
        let status = resp.status();
        let headers = resp.headers().clone();
        let raw = resp.bytes().await.expect("http command bytes");
        let parsed = serde_json::from_slice(&raw).unwrap_or_else(|_| json!({}));
        (status, headers, parsed)
    }

    pub(crate) async fn http_mcp(
        &self,
        creds: &Credentials,
        tool: &str,
        args: Value,
        extra_meta: Option<(&str, Option<&str>)>,
    ) -> (StatusCode, Value) {
        let meta = mcp_meta(extra_meta);
        let body = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {"name": tool, "arguments": args, "_meta": meta}
        });
        let resp = self
            .http
            .post(format!("{}/mcp", self.origin))
            .bearer_auth(&creds.access_token)
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", "tools/call")
            .header("mcp-name", tool)
            .body(body.to_string())
            .send()
            .await
            .expect("http mcp");
        let status = resp.status();
        let raw = resp.bytes().await.expect("http mcp bytes");
        let parsed: Value = serde_json::from_slice(&raw).expect("mcp json");
        (status, parsed["result"].clone())
    }

    pub(crate) async fn http_get(&self, creds: &Credentials, path: &str) -> (StatusCode, Value) {
        let resp = self
            .http
            .get(format!("{}{path}", self.origin))
            .bearer_auth(&creds.access_token)
            .send()
            .await
            .expect("http get");
        let status = resp.status();
        let raw = resp.bytes().await.expect("http get bytes");
        let parsed = serde_json::from_slice(&raw).unwrap_or_else(|_| json!({}));
        (status, parsed)
    }

    pub(crate) async fn reserve_upload(
        &self,
        creds: &Credentials,
        project: &str,
        task_id: &str,
        name: &str,
        bytes: &[u8],
    ) -> StagedUpload {
        let sha = Digest::hash(bytes).to_string();
        let adm = self.mint_admission(creds).await;
        let payload = json!({
            "task_id": task_id,
            "kind": "attachment",
            "name": name,
            "size": bytes.len(),
            "sha256": sha,
        });
        let resp = self
            .http
            .post(format!("{}/v1/projects/{project}/uploads", self.origin))
            .bearer_auth(&creds.access_token)
            .header("checklist-command-id", adm.command_id.to_string())
            .header("checklist-command-admission", adm.proof())
            .header("content-type", "application/json")
            .body(payload.to_string())
            .send()
            .await
            .expect("reserve upload");
        assert_eq!(resp.status(), StatusCode::OK, "upload reserve failed");
        let body: Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        let upload_id = Uuid::parse_str(body["data"]["upload_id"].as_str().unwrap()).unwrap();
        let object_id: Uuid = sqlx::query_scalar(
            "SELECT object_id FROM checklist.uploads WHERE id=$1",
        )
        .bind(upload_id)
        .fetch_one(&self.fixture.pool)
        .await
        .expect("upload object_id");
        StagedUpload {
            upload_id,
            object_id,
            sha,
            transfer: body["data"]["transfer"].clone(),
        }
    }

    pub(crate) async fn put_staged(&self, transfer: &Value, bytes: &[u8]) {
        let url = transfer["url"].as_str().expect("transfer url");
        let req = apply_transfer_headers(self.http.request(Method::PUT, url), transfer);
        let resp = req.body(bytes.to_vec()).send().await.expect("edge put");
        assert_eq!(resp.status(), StatusCode::OK, "edge PUT failed");
    }

    pub(crate) async fn await_transfer_done(&self, upload_id: Uuid) {
        setup::poll_transfer_closed(&self.fixture.pool, upload_id).await;
    }

    pub(crate) async fn run_operation_turn(&self) {
        use checklist_store_runtime::{
            media_decisions::MediaDecisions, media_intake::MediaIntake,
            production::OperationServices, project_transfer::ProjectTransfer,
            retention_records::Retention,
        };
        let store = self.fixture.store.clone();
        let id = self.fixture.service.clone();
        let services = OperationServices {
            intake: MediaIntake::new(id.clone(), store.clone(), RECOVERY_TEST_KEY, 1, None),
            decisions: MediaDecisions::new(store.clone(), id.clone(), RECOVERY_TEST_KEY, 1),
            retention: Retention::new(store.clone(), id.clone(), RECOVERY_TEST_KEY),
            transfer: ProjectTransfer::new(store, id),
            stages: None,
            backup_schedule: None,
        };
        self.fixture
            .service
            .production_operation_turn(Uuid::new_v4(), &services)
            .await
            .expect("operation turn");
    }

    pub(crate) async fn claim_impl(
        &self,
        mcp: &mut Mcp,
        project: &str,
        task_id: &str,
    ) -> (String, String, i64) {
        let t = self
            .call_ok(mcp, "task_get", json!({"project_id": project, "task_id": task_id}))
            .await;
        let rev = t["revision"].as_i64().expect("task revision");
        let reply = self
            .call_ok(
                mcp,
                "work_claim",
                json!({
                    "project_id": project,
                    "task_id": task_id,
                    "phase": "implementation",
                    "expected_revision": rev
                }),
            )
            .await;
        let after = self
            .call_ok(mcp, "task_get", json!({"project_id": project, "task_id": task_id}))
            .await;
        (
            reply["data"]["id"].as_str().unwrap().to_owned(),
            reply["data"]["claim_token"].as_str().unwrap().to_owned(),
            after["revision"].as_i64().unwrap(),
        )
    }

    pub(crate) async fn seed_task(
        &self,
        project: &str,
        id: &str,
        key: &str,
        status: &str,
        details: Value,
    ) {
        let epic = if project == PROJECT {
            EPIC_PRIMARY
        } else {
            EPIC_SECONDARY
        };
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
             VALUES($1,$2,$3,1,$4,$5,$6,'Pass 35 fixture brief','work','normal','ready',$7)",
        )
        .bind(project)
        .bind(id)
        .bind(key)
        .bind(epic)
        .bind(status)
        .bind(format!("Task {key}"))
        .bind(details)
        .execute(&self.fixture.pool)
        .await
        .expect("seed task");
    }
}

fn mcp_meta(extra_meta: Option<(&str, Option<&str>)>) -> Value {
    let mut meta = json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28"});
    let Some((cmd_id, proof)) = extra_meta else {
        return meta;
    };
    meta["checklist/command-id"] = json!(cmd_id);
    if let Some(p) = proof {
        meta["checklist/command-admission"] = json!(p);
    }
    meta
}

fn apply_transfer_headers(mut req: RequestBuilder, transfer: &Value) -> RequestBuilder {
    let Some(hdrs) = transfer["headers"].as_object() else {
        return req;
    };
    for (k, v) in hdrs {
        req = req.header(k, v.as_str().expect("header value"));
    }
    req
}
