use super::{
    metrics::{StepCounts, StepSample, TrafficTally},
    server::{MetricsSink, json_bytes},
};
use checklist_client::commands::{Session, mcp::Mcp};
use checklist_domain::identity::Digest;
use checklist_store_identity::Credentials;
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) struct AgentClient {
    pub(super) role: &'static str,
    pub(super) session_id: String,
    access_token: String,
    origin: String,
    session: Session,
    mcp: Mcp,
    sink: MetricsSink,
    edge_client: Client,
    pool: PgPool,
    next_id: u64,
}

impl AgentClient {
    pub(super) fn new(
        role: &'static str,
        creds: &Credentials,
        origin: String,
        session: Session,
        sink: MetricsSink,
        (edge_client, pool): (Client, PgPool),
    ) -> Self {
        Self {
            role,
            session_id: creds.issuer_id.clone(),
            access_token: creds.access_token.clone(),
            origin,
            mcp: Mcp::new(session.clone()),
            session,
            sink,
            edge_client,
            pool,
            next_id: 1,
        }
    }

    pub(super) fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub(super) async fn raw_exchange(&mut self, request: Value) -> Value {
        self.mcp.exchange(request).await
    }

    pub(super) async fn prime_catalog_unmeasured(&mut self) {
        let mut cursor = Some(Value::Null);
        let mut pages = 0;
        while let Some(cur) = cursor
            && pages < 8
        {
            cursor = self.prime_catalog_page(&cur).await;
            pages += 1;
        }
        self.sink.reset();
    }

    async fn prime_catalog_page(&mut self, cursor: &Value) -> Option<Value> {
        let params = cursor_params(cursor);
        let id = self.alloc_id();
        let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/list","params":params});
        let reply = self.mcp.exchange(req).await;
        assert!(
            reply.get("error").is_none(),
            "prime catalog failed: {reply}"
        );
        let next = reply["result"]["nextCursor"].clone();
        (!next.is_null()).then_some(next)
    }

    pub(super) async fn call_tool(
        &mut self,
        step: &str,
        tool: &str,
        args: Value,
    ) -> (Value, StepSample) {
        self.sink.reset();
        let started = Instant::now();
        let project = args["project_id"].as_str().map(str::to_owned);
        let reply = self.send_tool_call(tool, args).await;
        assert_ne!(
            reply["result"]["isError"], true,
            "{tool} tool error: {reply}"
        );
        let mut structured = reply["result"]["structuredContent"].clone();
        let mut structured_bytes = json_bytes(&structured);
        let (waits, extra_bytes) = self
            .wait_if_accepted(&mut structured, project.as_deref(), tool)
            .await;
        structured_bytes += extra_bytes;
        let sample = self.finish_step(
            step,
            tool,
            (1 + waits, waits, 0),
            structured_bytes,
            started.elapsed().as_micros() as u64,
        );
        (structured, sample)
    }

    pub(super) async fn call_tool_expect_error(
        &mut self,
        step: &str,
        tool: &str,
        args: Value,
        expected_code: &str,
    ) -> (Value, StepSample) {
        self.sink.reset();
        let started = Instant::now();
        let reply = self.send_tool_call(tool, args).await;
        assert_eq!(
            reply["result"]["isError"], true,
            "{tool} expected error: {reply}"
        );
        let structured = reply["result"]["structuredContent"].clone();
        assert_eq!(
            structured["error"]["code"], expected_code,
            "{tool} unexpected code: {structured}"
        );
        let sample = self.finish_step(
            step,
            tool,
            (1, 0, 1),
            json_bytes(&structured),
            started.elapsed().as_micros() as u64,
        );
        (structured, sample)
    }

    async fn send_tool_call(&mut self, tool: &str, args: Value) -> Value {
        let id = self.alloc_id();
        let req = json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": tool, "arguments": args }
        });
        let reply = self.mcp.exchange(req).await;
        assert!(reply.get("error").is_none(), "{tool} RPC error: {reply}");
        reply
    }

    async fn wait_if_accepted(
        &mut self,
        structured: &mut Value,
        project: Option<&str>,
        tool: &str,
    ) -> (u64, u64) {
        let mut waits = 0u64;
        let mut extra_bytes = 0u64;
        while structured["command_outcome"] == "accepted" {
            let op_id = structured["operation_id"]
                .as_str()
                .expect("accepted operation_id");
            let wait_reply = self
                .send_tool_call("operation_wait", operation_wait_args(op_id, project))
                .await;
            assert_ne!(
                wait_reply["result"]["isError"], true,
                "operation_wait failed for {tool}: {wait_reply}"
            );
            *structured = wait_reply["result"]["structuredContent"].clone();
            extra_bytes += json_bytes(structured);
            waits += 1;
        }
        (waits, extra_bytes)
    }

    fn finish_step(
        &self,
        step: &str,
        tool: &str,
        (mcp_calls, operation_waits, retries): (u64, u64, u64),
        structured_content_bytes: u64,
        client_us: u64,
    ) -> StepSample {
        let window = self.sink.snapshot();
        assert_eq!(
            window.tools_list_calls, 0,
            "step {step} ({tool}) mixed tools/list into workflow call"
        );
        StepSample {
            counts: StepCounts {
                role: self.role.to_owned(),
                step: step.to_owned(),
                tool: tool.to_owned(),
                tally: TrafficTally {
                    mcp_calls,
                    http_requests: window.classes.total(),
                    http_classes: window.classes,
                    operation_waits,
                    retries,
                    request_bytes: window.request_bytes,
                    response_wire_bytes: window.response_wire_bytes,
                    structured_content_bytes,
                },
            },
            client_us,
            service_us: window.service_us,
            driver_us: client_us.saturating_sub(window.service_us),
        }
    }

    pub(super) async fn stage_upload(
        &mut self,
        step: &str,
        project: &str,
        task_id: &str,
        name: &str,
        bytes: &[u8],
    ) -> (String, String, StepSample) {
        self.sink.reset();
        let started = Instant::now();
        let digest = Digest::hash(bytes).to_string();
        let reserved = self
            .reserve_upload(project, task_id, name, bytes.len(), &digest)
            .await;
        let upload_id = reserved["data"]["upload_id"]
            .as_str()
            .expect("upload_id")
            .to_owned();
        let put_resp_bytes = self.put_to_edge(&reserved["data"]["transfer"], bytes).await;
        wait_transfer_finished(&self.pool, Uuid::parse_str(&upload_id).expect("uuid")).await;

        let client_us = started.elapsed().as_micros() as u64;
        let mut window = self.sink.snapshot();
        window.classes.transfer_put += 1;
        let sample = StepSample {
            counts: StepCounts {
                role: self.role.to_owned(),
                step: step.to_owned(),
                tool: "upload_reserve+transfer_put".to_owned(),
                tally: TrafficTally {
                    mcp_calls: 0,
                    http_requests: window.classes.total(),
                    http_classes: window.classes,
                    operation_waits: 0,
                    retries: 0,
                    request_bytes: window.request_bytes + bytes.len() as u64,
                    response_wire_bytes: window.response_wire_bytes + put_resp_bytes,
                    structured_content_bytes: json_bytes(&reserved["data"]),
                },
            },
            client_us,
            service_us: window.service_us,
            driver_us: client_us.saturating_sub(window.service_us),
        };
        (upload_id, digest, sample)
    }

    async fn reserve_upload(
        &self,
        project: &str,
        task_id: &str,
        name: &str,
        size: usize,
        digest: &str,
    ) -> Value {
        let admission = self.session.admit().await.expect("upload reserve admit");
        let body = json!({
            "task_id": task_id, "kind": "attachment", "name": name,
            "size": size, "sha256": digest,
        });
        let url = format!("{}/v1/projects/{project}/uploads", self.origin);
        let resp = self
            .edge_client
            .post(&url)
            .bearer_auth(&self.access_token)
            .header("checklist-command-id", admission.command_id.to_string())
            .header("checklist-command-admission", admission.proof())
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .expect("upload reserve HTTP");
        assert_eq!(resp.status(), StatusCode::OK, "upload reserve status");
        let raw = resp.bytes().await.expect("upload reserve body");
        serde_json::from_slice(&raw).expect("upload reserve json")
    }

    async fn put_to_edge(&self, transfer: &Value, bytes: &[u8]) -> u64 {
        let put_url = transfer["url"].as_str().expect("transfer url");
        let mut req = self.edge_client.request(Method::PUT, put_url);
        for (k, v) in transfer["headers"].as_object().expect("transfer headers") {
            req = req.header(k, v.as_str().expect("header str"));
        }
        let resp = req
            .body(bytes.to_vec())
            .send()
            .await
            .expect("edge transfer PUT");
        assert_eq!(resp.status(), StatusCode::OK, "edge transfer status");
        resp.bytes().await.expect("put resp body").len() as u64
    }

    pub(super) fn sink(&self) -> &MetricsSink {
        &self.sink
    }
}

async fn wait_transfer_finished(pool: &PgPool, upload_id: Uuid) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM checklist.transfer_admissions a
             JOIN checklist.transfer_grants g ON g.id=a.grant_id
             WHERE g.upload_id=$1 AND a.finished_at IS NULL AND a.deadline > clock_timestamp())",
        )
        .bind(upload_id)
        .fetch_one(pool)
        .await
        .expect("poll transfer admission");
        if !active {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "edge transfer admission timed out"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn cursor_params(cursor: &Value) -> Value {
    if cursor.is_null() {
        json!({})
    } else {
        json!({"cursor": cursor})
    }
}

fn operation_wait_args(op_id: &str, project: Option<&str>) -> Value {
    let mut args = json!({"operation_id": op_id, "timeout_seconds": 30});
    if let Some(pid) = project {
        args["project_id"] = json!(pid);
    }
    args
}
