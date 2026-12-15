use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding,
};
use checklist_domain::identity::{BrokerBinding, Digest, Origin, Permission};
use checklist_store_identity::Credentials;
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

const ORIGIN: &str = "https://identity.example";
const PROTOCOL: &str = checklist_client::commands::mcp::PROTOCOL;

pub(super) struct McpHarness {
    pub(super) fixture: Fixture,
    endpoint: String,
    server: tokio::task::JoinHandle<()>,
    client: reqwest::Client,
    pub(super) machine_key: Key,
    machine: Credentials,
}

async fn seed_projects(pool: &sqlx::PgPool) {
    for project in [PROJECT, OTHER_PROJECT] {
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
             VALUES($1,'queued',1,'Queued','queued',1) ON CONFLICT DO NOTHING",
        )
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.epics(project_id,id,key,revision,name)
             VALUES($1,'epic','E-1',1,'Fixture') ON CONFLICT DO NOTHING",
        )
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    }
}

impl McpHarness {
    pub(super) async fn start() -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        seed_projects(&fixture.pool).await;
        let mut approval = machine_approval(Permission::Write);
        approval.workspaces[0].binding_scope = "codex_container".into();
        approval.workspaces[0].capabilities = ["full".into()].into();
        let mut secondary = approval.workspaces[0].clone();
        secondary.project_id = OTHER_PROJECT.into();
        secondary.id = "secondary-root".into();
        secondary.root_ref = "secondary-root-ref".into();
        secondary.root_fingerprint = Digest::hash(b"secondary fixture root");
        approval.workspaces.push(secondary);
        let machine_key = Key::new();
        let machine = fixture
            .enroll_approved_machine("cl667-machine", &machine_key, approval)
            .await;

        let registry = fixture.registry(Origin::parse(ORIGIN).unwrap());
        let routers = registry.routers();
        let permits = Arc::new(tokio::sync::Semaphore::new(
            checklist_api::base::limits::TRANSIENT_BYTES,
        ));
        let router = registry
            .protect_mcp(routers.mcp)
            .merge(routers.ordinary)
            .layer(axum::Extension(permits));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::builder()
            .no_proxy()
            .http1_only()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            fixture,
            endpoint,
            server,
            client,
            machine_key,
            machine,
        }
    }

    pub(super) async fn enroll(&self, name: &str) -> (Credentials, BrokerBinding) {
        let mut binding: BrokerBinding = native_binding();
        binding.conversation = format!("cl667-{name}");
        binding.binding_scope = "codex_container".into();
        binding.capabilities = ["full".into()].into();
        let creds = self
            .fixture
            .agent(&self.machine_key, &self.machine, &binding)
            .await;
        (creds, binding)
    }

    pub(super) async fn post_rpc(
        &self,
        access: &str,
        rpc_method: &str,
        mut params: Value,
    ) -> (StatusCode, Value) {
        params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
        params["_meta"]["io.modelcontextprotocol/clientInfo"] =
            json!({"name": "cl667", "version": "1"});
        params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
        let body = json!({"jsonrpc":"2.0","id":1,"method":rpc_method,"params":params});
        let mut req = self
            .client
            .post(format!("{}/mcp", self.endpoint))
            .bearer_auth(access)
            .header("Mcp-Protocol-Version", PROTOCOL)
            .header("Mcp-Method", rpc_method)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json");
        if let Some(name) = params.get("name").and_then(Value::as_str) {
            req = req.header("Mcp-Name", name);
        }
        let reply = req.body(body.to_string()).send().await.unwrap();
        let status = reply.status();
        let bytes = reply.bytes().await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    pub(super) async fn call_tool(
        &self,
        access: &str,
        name: &str,
        args: Value,
    ) -> (StatusCode, Value) {
        self.post_rpc(
            access,
            "tools/call",
            json!({"name": name, "arguments": args}),
        )
        .await
    }

    pub(super) async fn call_mutation(
        &self,
        access: &str,
        name: &str,
        mut args: Value,
    ) -> (StatusCode, Value, usize) {
        let admission = self
            .fixture
            .service
            .mint_for_file_scopes(access, None)
            .await
            .unwrap()
            .0;
        args["command_id"] = json!(admission.command_id.to_string());
        let params = json!({
            "name": name,
            "arguments": args,
            "_meta": {"checklist/command-admission": admission.proof()},
        });
        let before = self.fixture.checkouts();
        let (status, reply) = self.post_rpc(access, "tools/call", params).await;
        (status, reply, self.fixture.checkouts() - before)
    }

    pub(super) async fn list_status(&self, access: &str) -> StatusCode {
        self.post_rpc(access, "tools/list", json!({})).await.0
    }

    pub(super) async fn narrow_to_task_list(&self, issuer: &str) {
        sqlx::query(
            "UPDATE checklist.project_grants SET capabilities='[\"task_list\"]'
             WHERE project_id=$1 AND issuer_id=$2",
        )
        .bind(PROJECT)
        .bind(issuer)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
    }

    pub(super) async fn revoke_project(&self, project: &str) {
        sqlx::query(
            "DELETE FROM checklist.identity_workspace_capabilities
             WHERE workspace_id IN (SELECT id FROM checklist.workspace_grants WHERE project_id=$1)",
        )
        .bind(project)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        for table in ["session_projects", "project_grants", "workspace_grants"] {
            let sql = format!("DELETE FROM checklist.{table} WHERE project_id=$1");
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(project)
                .execute(&self.fixture.pool)
                .await
                .unwrap();
        }
    }

    pub(super) async fn stop(self) {
        self.server.abort();
        let _ = self.server.await;
    }
}
