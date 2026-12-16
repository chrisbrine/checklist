//! One enrolled worker with workspace grants on both fixture projects, the real registry
//! router on loopback, and plain MCP and HTTP calls.
use super::fixtures::{
    Fixture, Key, MACHINE_ID, add_other_project_workspace, machine_approval, native_binding,
};
use super::loopback::{mcp_rpc, post_command, read_json};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_identity::Credentials;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

pub(crate) struct Case {
    pub(crate) fixture: Fixture,
    pub(crate) root: Credentials,
    client: Client,
    base: String,
    server: JoinHandle<()>,
}

impl Drop for Case {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Case {
    pub(crate) async fn new() -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        let root = worker(&fixture).await;
        let (base, server) = fixture.serve_registry(None).await;
        let client = Client::builder().no_proxy().build().unwrap();
        Self {
            fixture,
            root,
            client,
            base,
            server,
        }
    }

    /// Call one MCP tool as the worker and return its structured content.
    pub(crate) async fn mcp(&self, tool: &str, args: &Value) -> Value {
        let params = json!({"name":tool,"arguments":args});
        let reply = self.rpc("tools/call", Some(tool), params).await;
        reply["result"]["structuredContent"].to_owned()
    }

    /// The worker's MCP tool definitions, by name.
    pub(crate) async fn tools(&self) -> Value {
        let reply = self.rpc("tools/list", None, json!({})).await;
        let tools = reply["result"]["tools"].as_array().expect("tools");
        let named = tools
            .iter()
            .map(|tool| (tool["name"].as_str().unwrap().to_owned(), tool.clone()));
        Value::Object(named.collect())
    }

    async fn rpc(&self, method: &str, name: Option<&str>, params: Value) -> Value {
        let token = &self.root.access_token;
        mcp_rpc(&self.client, &self.base, token, method, name, params).await
    }

    pub(crate) async fn get(&self, caller: &Credentials, path: &str) -> (StatusCode, Value) {
        let request = self.client.get(format!("{}{path}", self.base));
        read_json(
            request
                .bearer_auth(&caller.access_token)
                .send()
                .await
                .unwrap(),
        )
        .await
    }

    /// An admitted worker command over HTTP.
    pub(crate) async fn command(&self, method: &str, args: &Value) -> (StatusCode, Value) {
        let token = &self.root.access_token;
        let admission = self
            .fixture
            .service
            .mint(token, Audience::Agent)
            .await
            .unwrap();
        let url = format!("{}/v1/commands/{method}", self.base);
        post_command(&self.client, url, token, args, &admission).await
    }
}

/// A container worker whose machine has its own workspace grant on each fixture project.
async fn worker(fixture: &Fixture) -> Credentials {
    let key = Key::new();
    let mut binding = native_binding();
    binding.provider = "claude".into();
    binding.binding_scope = "claude_container".into();
    binding.conversation = uuid::Uuid::new_v4().to_string();
    binding.roles = ["worker".into()].into();
    binding.capabilities = ["full".into()].into();
    let mut approval = machine_approval(Permission::Write);
    approval.providers = [binding.provider.clone()].into();
    let primary = &mut approval.workspaces[0];
    primary.binding_scope.clone_from(&binding.binding_scope);
    primary.capabilities.clone_from(&binding.capabilities);
    add_other_project_workspace(&mut approval);
    let machine = fixture
        .enroll_approved_machine(MACHINE_ID, &key, approval)
        .await;
    fixture.agent(&key, &machine, &binding).await
}
