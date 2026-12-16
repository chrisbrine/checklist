#[path = "../identity_support/agent.rs"]
mod agent;
pub use self::agent::*;

use checklist_store_admission::{
    CommandOutcome, ReceiptBody, RemovalScope, Terminal, TransactionWork,
};
use checklist_store_core::Error;
use checklist_store_identity::owner::OwnerCommand;
use serde_json::{Value, json};

impl Fixture {
    pub fn registry(
        &self,
        origin: checklist_domain::identity::Origin,
    ) -> checklist_api_registry::registry::Registry {
        self.registry_with_identity(origin, self.service.clone())
    }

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

    pub fn registry_with_identity(
        &self,
        origin: checklist_domain::identity::Origin,
        identity: std::sync::Arc<checklist_store_runtime::identity::IdentityService>,
    ) -> checklist_api_registry::registry::Registry {
        use axum::{Json, response::IntoResponse};
        use checklist_api_registry::registry::{Config, Registry};

        let config = Config {
            pool: self.pool.clone(),
            store: self.store.clone(),
            identity,
            verifier: *RECOVERY_TEST_KEY,
            cursor_key: [73; 32],
            key_version: 1,
            origin,
            transfer_origin: None,
            objects: None,
        };
        let wakes = tokio::sync::watch::channel(()).1;
        Registry::new(
            config,
            wakes,
            |_, value| Json(value).into_response(),
            |_, bytes| bytes.to_owned().into_response(),
            |extensions, bytes| {
                extensions
                    .get::<std::sync::Arc<tokio::sync::Semaphore>>()?
                    .clone()
                    .try_acquire_many_owned(bytes.try_into().ok()?)
                    .ok()
            },
        )
    }

    pub async fn count_owner_proofs(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.owner_proofs")
            .fetch_one(&self.pool)
            .await
            .expect("proof count")
    }

    pub async fn count_responses(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM checklist.request_responses WHERE origin='owner_verified'",
        )
        .fetch_one(&self.pool)
        .await
        .expect("response count")
    }
}

impl Signed {
    pub fn command<'a>(
        &'a self,
        method: &'a str,
        project: Option<&'a str>,
        args: &'a Value,
    ) -> OwnerCommand<'a> {
        let mutation = self.mutation();
        OwnerCommand {
            method,
            project,
            command_id: mutation.command_id,
            admission: mutation.admission,
            signature: mutation.signature,
            args,
            legacy_digest: None,
            removes_content: false,
            removal_scope: if project.is_some() {
                RemovalScope::Project
            } else {
                RemovalScope::Store
            },
        }
    }
}

pub fn terminal() -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(json!({"ok":true})),
    )))
}

pub fn error_code<T>(result: Result<T, impl Into<Error>>, expected: &str) {
    match result {
        Ok(_) => panic!("expected {expected}"),
        Err(error) => {
            let error = error.into();
            assert_eq!(error.code(), expected, "SQLSTATE {:?}", error.sqlstate());
        }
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
