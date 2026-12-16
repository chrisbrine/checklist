//! Loopback HTTP and MCP helpers for the targets that drive the registry over a real port.
use super::fixtures::Fixture;
use serde_json::{Value, json};

impl Fixture {
    /// Serve the registry's MCP, ordinary and stream routes, and `extra`, on a loopback
    /// port with the raw-reply budget. Returns the base URL and the server task.
    pub async fn serve_registry(
        &self,
        extra: Option<axum::Router>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let origin = checklist_domain::identity::Origin::parse("https://identity.example");
        let registry = self.registry(origin.unwrap());
        let routes = registry.routers();
        let mut router = registry
            .protect_mcp(routes.mcp)
            .merge(routes.ordinary)
            .merge(routes.streams);
        if let Some(extra) = extra {
            router = router.merge(extra);
        }
        let budget = checklist_api_registry::registry::BOUNDED_RAW_BYTES;
        let budget = std::sync::Arc::new(tokio::sync::Semaphore::new(budget));
        let router = router.layer(axum::Extension(budget));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (base, server)
    }
}

/// The status and JSON body of a fixture HTTP reply.
pub async fn read_json(response: reqwest::Response) -> (reqwest::StatusCode, Value) {
    let status = response.status();
    let body = response.bytes().await.unwrap();
    let json = serde_json::from_slice(&body).unwrap_or_else(|_| panic!("{status} {body:?}"));
    (status, json)
}

/// One MCP JSON-RPC request to `{base}/mcp` with the protocol headers and `_meta` (added to
/// any `_meta` in `params`). Asserts HTTP 200 and returns the JSON-RPC reply.
pub async fn mcp_rpc(
    client: &reqwest::Client,
    base: &str,
    token: &str,
    method: &str,
    name: Option<&str>,
    mut params: Value,
) -> Value {
    const PROTOCOL: &str = checklist_client::commands::mcp::PROTOCOL;
    let meta = &mut params["_meta"];
    meta["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
    meta["io.modelcontextprotocol/clientInfo"] = json!({"name":"container","version":"1"});
    meta["io.modelcontextprotocol/clientCapabilities"] = json!({});
    let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    let mut request = client
        .post(format!("{base}/mcp"))
        .bearer_auth(token)
        .header("Mcp-Protocol-Version", PROTOCOL)
        .header("Mcp-Method", method);
    if let Some(name) = name {
        request = request.header("Mcp-Name", name);
    }
    let request = request
        .header("Accept", "application/json, text/event-stream")
        .header("content-type", "application/json");
    let (status, reply) = read_json(request.body(body.to_string()).send().await.unwrap()).await;
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "{method} {name:?}: {reply}"
    );
    reply
}

/// POST `args` to `url` as an admitted command of `token`.
pub async fn post_command(
    client: &reqwest::Client,
    url: String,
    token: &str,
    args: &Value,
    admission: &checklist_store_admission::Admission,
) -> (reqwest::StatusCode, Value) {
    let response = client
        .post(url)
        .bearer_auth(token)
        .header("checklist-command-id", admission.command_id.to_string())
        .header("checklist-command-admission", admission.proof())
        .header("content-type", "application/json")
        .body(args.to_string())
        .send()
        .await
        .unwrap();
    read_json(response).await
}
