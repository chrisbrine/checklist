use super::identity_fixture::{
    Fixture, Key, MACHINE_ID, PROJECT, machine_approval, native_binding,
};
use super::service::TASK;
use checklist_client::commands::mcp::PROTOCOL;
use checklist_domain::identity::{Audience, BrokerBinding, Origin, Permission};
use checklist_store_admission::Admission;
use checklist_store_identity::Credentials;
use checklist_store_runtime::native_handoff::{ATTACH, START};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::Semaphore, task::JoinHandle};
use uuid::Uuid;

pub(super) const PLAN_TRIAGE: &str = "cl634-plan-triage";

pub(super) struct LiveServer {
    pub(super) fixture: Fixture,
    pub(super) key: Key,
    pub(super) machine: Credentials,
    pub(super) binding: BrokerBinding,
    pub(super) worker: Credentials,
    client: Client,
    base: String,
    server: JoinHandle<()>,
}

impl LiveServer {
    pub(super) async fn start(provider: &str, all_projects: bool) -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        let scope = format!("{provider}_container");
        let binding = BrokerBinding {
            provider: provider.into(),
            binding_scope: scope.clone(),
            conversation: Uuid::new_v4().to_string(),
            roles: ["worker".into()].into(),
            capabilities: ["full".into()].into(),
            ..native_binding()
        };
        let mut approval = machine_approval(Permission::Write);
        approval.all_projects = all_projects;
        approval.providers = [provider.into()].into();
        approval.workspaces[0].binding_scope = scope;
        approval.workspaces[0].capabilities = ["full".into()].into();
        let key = Key::new();
        let machine = fixture
            .enroll_approved_machine(MACHINE_ID, &key, approval)
            .await;
        let worker = fixture.agent(&key, &machine, &binding).await;
        let (base, server) = spawn_server(&fixture).await;
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            fixture,
            key,
            machine,
            binding,
            worker,
            client,
            base,
            server,
        }
    }

    pub(super) async fn enroll_fresh(&self, binding: &BrokerBinding) -> Credentials {
        let mut next = binding.clone();
        next.conversation = Uuid::new_v4().to_string();
        self.fixture.agent(&self.key, &self.machine, &next).await
    }

    pub(super) async fn mcp_call(
        &self,
        agent: &Credentials,
        tool: &str,
        args: &Value,
        meta: Value,
    ) -> Value {
        let mut envelope = meta;
        envelope["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
        envelope["io.modelcontextprotocol/clientInfo"] = json!({"name":"cl634","version":"1"});
        envelope["io.modelcontextprotocol/clientCapabilities"] = json!({});
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": tool, "arguments": args, "_meta": envelope}
        });
        let response = self
            .client
            .post(format!("{}/mcp", self.base))
            .bearer_auth(&agent.access_token)
            .header("Mcp-Protocol-Version", PROTOCOL)
            .header("Mcp-Method", "tools/call")
            .header("Mcp-Name", tool)
            .header("Accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(request.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let reply: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        reply["result"]["structuredContent"].clone()
    }

    pub(super) async fn mcp_write(
        &self,
        agent: &Credentials,
        tool: &str,
        args: &Value,
    ) -> (Admission, Value) {
        assert!(args.get("command_id").is_none(), "fresh write omits id");
        let admission = self
            .fixture
            .service
            .mint(&agent.access_token, Audience::Agent)
            .await
            .unwrap();
        let meta = json!({
            "checklist/command-id": admission.command_id.to_string(),
            "checklist/command-admission": admission.proof(),
        });
        (admission, self.mcp_call(agent, tool, args, meta).await)
    }

    pub(super) async fn assert_client_id_refused(
        &self,
        agent: &Credentials,
        tool: &str,
        args: &Value,
    ) {
        let mut forged = args.clone();
        forged["command_id"] = json!(Uuid::new_v4().to_string());
        let refused = self.mcp_call(agent, tool, &forged, json!({})).await;
        assert_eq!(
            refused["error"]["code"], "COMMAND_ADMISSION_REQUIRED",
            "{tool}: {refused}"
        );
    }

    pub(super) async fn assert_lost_reply_recovery(
        &self,
        agent: &Credentials,
        (tool, status_project): (&str, &str),
        args: &Value,
        admission: &Admission,
        expected: &Value,
    ) {
        let id = admission.command_id.to_string();
        let status = self
            .mcp_call(
                agent,
                "command_status",
                &json!({"project_id": status_project, "command_id": id}),
                json!({}),
            )
            .await;
        assert_eq!(status["command_outcome"], "succeeded", "{status}");
        assert_eq!(status["data"], *expected, "{status}");
        let mut replay = args.clone();
        replay["command_id"] = json!(id);
        let replayed = self.mcp_call(agent, tool, &replay, json!({})).await;
        assert_eq!(replayed["data"], *expected, "{replayed}");
    }

    pub(super) async fn folder_request(&self, body: &Value) -> (StatusCode, Value) {
        let response = self
            .client
            .post(format!("{}/v1/auth/container-workspaces", self.base))
            .bearer_auth(&self.machine.access_token)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let status = response.status();
        let json: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        (status, json)
    }
}

impl Drop for LiveServer {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn spawn_server(fixture: &Fixture) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let registry = fixture.registry(Origin::parse("https://identity.example").unwrap());
    let routes = registry.routers();
    let router = registry
        .protect_mcp(routes.mcp)
        .merge(routes.ordinary)
        .layer(axum::Extension(Arc::new(Semaphore::new(
            checklist_api_registry::registry::BOUNDED_RAW_BYTES,
        ))));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, server)
}

pub(super) async fn seed_work(fixture: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES ($1,'handoff-epic','ID-E1',1,'Handoff')",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES ($1,'handoff-queued',1,'Queued','queued',1)",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
         VALUES ($1,$2,'ID-1',1,'handoff-epic','handoff-queued','Prompt fixture ticket','ready')",
    )
    .bind(PROJECT)
    .bind(TASK)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.triages(project_id,id,key,revision,name)
         VALUES ($1,$2,'ID-T1',1,'Prompt handoff pass')",
    )
    .bind(PROJECT)
    .bind(PLAN_TRIAGE)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

#[checklist_test_pg::pg_test]
async fn generated_triage_prompt_executes_via_live_mcp_without_client_command_id() {
    let live = LiveServer::start("codex", false).await;
    seed_work(&live.fixture).await;
    let args = json!({
        "action": "start", "expected_revision": 1, "progress": "Start handoff pass",
        "project_id": PROJECT, "triage_id": PLAN_TRIAGE,
    });
    live.assert_client_id_refused(&live.worker, "triage_orchestrate", &args)
        .await;
    let (admission, started) = live
        .mcp_write(&live.worker, "triage_orchestrate", &args)
        .await;
    assert_eq!(started["command_outcome"], "succeeded", "{started}");
    live.assert_lost_reply_recovery(
        &live.worker,
        ("triage_orchestrate", PROJECT),
        &args,
        &admission,
        &started["data"],
    )
    .await;
}

#[checklist_test_pg::pg_test]
async fn generated_ticket_prompt_attaches_context_only_and_recovers_via_command_status() {
    let live = LiveServer::start("codex", false).await;
    seed_work(&live.fixture).await;
    let (_, start_reply) = live
        .mcp_write(
            &live.worker,
            START,
            &json!({"project_id": PROJECT, "task_id": TASK, "expected_revision": 1}),
        )
        .await;
    let prompt = start_reply["data"]["fallback"]["instruction"]
        .as_str()
        .unwrap();
    let selectors = json!({"project_id": PROJECT, "task_id": TASK});
    assert!(prompt.contains(&selectors.to_string()), "{prompt}");
    assert!(
        prompt.contains("omit command_id on a fresh MCP write"),
        "{prompt}"
    );
    assert!(prompt.contains("command_status"), "{prompt}");
    assert!(prompt.contains("project_workspace_bind"), "{prompt}");
    assert!(prompt.contains("work_claim"), "{prompt}");

    let helper = live.enroll_fresh(&live.binding).await;
    live.assert_client_id_refused(&helper, ATTACH, &selectors)
        .await;
    let (admission, attached) = live.mcp_write(&helper, ATTACH, &selectors).await;
    assert_eq!(attached["command_outcome"], "succeeded", "{attached}");
    assert_eq!(attached["data"]["current_state"], "linked");
    assert_eq!(attached["data"]["claim_acquired"], false);
    assert_eq!(attached["data"]["assignment_changed"], false);
    live.assert_lost_reply_recovery(
        &helper,
        (ATTACH, PROJECT),
        &selectors,
        &admission,
        &attached["data"],
    )
    .await;
    let claims: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.attempts")
        .fetch_one(&live.fixture.pool)
        .await
        .unwrap();
    assert_eq!(claims, 0);
}

#[checklist_test_pg::pg_test]
async fn resumable_triage_recovery_step_omits_command_id_and_executes_via_live_mcp() {
    let live = LiveServer::start("codex", false).await;
    seed_work(&live.fixture).await;
    let start_args = json!({
        "action": "start", "expected_revision": 1,
        "project_id": PROJECT, "triage_id": PLAN_TRIAGE,
    });
    let (_, started) = live
        .mcp_write(&live.worker, "triage_orchestrate", &start_args)
        .await;
    assert_eq!(started["command_outcome"], "succeeded", "{started}");
    sqlx::query(
        "UPDATE checklist.triage_orchestrations
         SET details = details || jsonb_build_object('binding_generation', authorization_generation)
         WHERE project_id=$1 AND triage_id=$2",
    )
    .bind(PROJECT)
    .bind(PLAN_TRIAGE)
    .execute(&live.fixture.pool)
    .await
    .unwrap();
    let resumed_session = live
        .fixture
        .agent(&live.key, &live.machine, &live.binding)
        .await;
    let info = live
        .mcp_call(
            &resumed_session,
            "service_info",
            &json!({"project_id": PROJECT}),
            json!({}),
        )
        .await;
    let caller_triage = &info["caller"]["orchestrated_triage"];
    let step = caller_triage["recovery_step"].as_str().unwrap();
    assert!(
        step.contains("without command_id on a fresh MCP write"),
        "{step}"
    );
    assert!(step.contains("command_status"), "{step}");
    assert!(step.contains("identical arguments"), "{step}");
    assert!(!step.contains("with a new command ID"), "{step}");
    let resume_args = caller_triage["resume_command"]["arguments"].clone();
    assert!(resume_args.get("command_id").is_none(), "{resume_args}");
    let (_, resumed) = live
        .mcp_write(&resumed_session, "triage_orchestrate", &resume_args)
        .await;
    assert_eq!(resumed["command_outcome"], "succeeded", "{resumed}");
}
