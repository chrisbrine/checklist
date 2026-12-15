//! One enrolled worker with workspace grants on both fixture projects, the real registry
//! router on loopback, and plain MCP and HTTP calls.
use super::fixtures::{Fixture, Key, MACHINE_ID, OTHER_PROJECT, machine_approval, native_binding};
use checklist_domain::identity::{Audience, Digest, Origin, Permission};
use checklist_store_identity::Credentials;
use reqwest::{Client, Response, StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::{net::TcpListener, sync::Semaphore, task::JoinHandle};

const PROTOCOL: &str = checklist_client::commands::mcp::PROTOCOL;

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
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let registry = fixture.registry(Origin::parse("https://identity.example").unwrap());
        let routes = registry.routers();
        let bound = checklist_api_registry::registry::BOUNDED_RAW_BYTES;
        let router = registry
            .protect_mcp(routes.mcp)
            .merge(routes.ordinary)
            .layer(axum::Extension(Arc::new(Semaphore::new(bound))));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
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

    async fn rpc(&self, method: &str, name: Option<&str>, mut params: Value) -> Value {
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":PROTOCOL,
            "io.modelcontextprotocol/clientInfo":{"name":"cl639","version":"1"},
            "io.modelcontextprotocol/clientCapabilities":{}});
        let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        let mut request = self
            .client
            .post(format!("{}/mcp", self.base))
            .bearer_auth(&self.root.access_token)
            .header("Mcp-Protocol-Version", PROTOCOL)
            .header("Mcp-Method", method);
        if let Some(name) = name {
            request = request.header("Mcp-Name", name);
        }
        let response = request
            .header("Accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let (status, reply) = read(response).await;
        assert_eq!(status, StatusCode::OK, "{method} {name:?}: {reply}");
        reply
    }

    pub(crate) async fn get(&self, caller: &Credentials, path: &str) -> (StatusCode, Value) {
        let request = self.client.get(format!("{}{path}", self.base));
        read(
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
        let response = self
            .client
            .post(format!("{}/v1/commands/{method}", self.base))
            .bearer_auth(token)
            .header("checklist-command-id", admission.command_id.to_string())
            .header("checklist-command-admission", admission.proof())
            .header("content-type", "application/json")
            .body(args.to_string())
            .send()
            .await
            .unwrap();
        read(response).await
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
    let mut secondary = approval.workspaces[0].clone();
    secondary.project_id = OTHER_PROJECT.into();
    secondary.id = "second-workspace".into();
    secondary.root_ref = "second-root".into();
    secondary.root_fingerprint = Digest::hash(b"secondary fixture root");
    approval.workspaces.push(secondary);
    let machine = fixture
        .enroll_approved_machine(MACHINE_ID, &key, approval)
        .await;
    fixture.agent(&key, &machine, &binding).await
}

async fn read(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let body = response.bytes().await.unwrap();
    let json = serde_json::from_slice(&body).unwrap_or_else(|_| panic!("{status} {body:?}"));
    (status, json)
}
