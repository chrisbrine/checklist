use super::super::fixtures::{Fixture, sign_command};
use axum::{Json, response::IntoResponse};
use checklist_domain::identity::{Audience, Origin, encode_secret};
use checklist_object_operations::{backend::Maintenance, versions::Objects};
use checklist_store_identity::Credentials;
use reqwest::{Client, Response, StatusCode};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::{net::TcpListener, sync::Semaphore, task::JoinHandle};

const REPLACE: &str = "POST /v1/auth/issuers/{issuer_id}/grants";

pub(super) struct Http {
    client: Client,
    base: String,
    server: JoinHandle<()>,
}

impl Http {
    pub(super) async fn start(fixture: &Fixture) -> Self {
        Self::start_with_objects(fixture, None).await
    }

    pub(super) async fn start_with_objects(
        fixture: &Fixture,
        objects: Option<(Arc<Objects>, Arc<Maintenance>)>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let registry = fixture.registry(Origin::parse("https://identity.example").unwrap());
        let routes = registry.routers();
        let mut router = registry
            .protect_mcp(routes.mcp)
            .merge(routes.ordinary)
            .merge(routes.streams);
        if let Some(objects) = objects {
            router = router.merge(upload_routes(fixture, objects));
        }
        let router = router.layer(axum::Extension(Arc::new(Semaphore::new(
            checklist_api_registry::registry::BOUNDED_RAW_BYTES,
        ))));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = Client::builder().no_proxy().build().unwrap();
        Self {
            client,
            base,
            server,
        }
    }

    pub(super) async fn create_project(&self, fixture: &Fixture) -> String {
        let args = json!({"name":"Additional fixture project","key_prefix":"AF"});
        let (status, result) = self
            .signed(
                fixture,
                "/v1/commands/project_create",
                "project_create",
                &args,
                &args,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        result["data"]["id"].as_str().unwrap().into()
    }

    pub(super) async fn replace_scope(
        &self,
        fixture: &Fixture,
        issuer: &str,
        caps: &[&str],
        scope: Option<bool>,
    ) {
        let mut args = json!({"capabilities":caps});
        if let Some(value) = scope {
            args["all_projects"] = json!(value);
        }
        let mut signed = args.clone();
        signed["issuer_id"] = json!(issuer);
        let path = format!("/v1/auth/issuers/{issuer}/grants");
        let (status, reply) = self.signed(fixture, &path, REPLACE, &signed, &args).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["data"]["changed"], true, "{reply}");
        assert_eq!(reply["data"]["all_projects"].as_bool(), scope);
    }

    pub(super) async fn signed(
        &self,
        fixture: &Fixture,
        path: &str,
        method: &str,
        logical: &Value,
        wire: &Value,
    ) -> (StatusCode, Value) {
        let project = logical["project_id"].as_str();
        self.signed_in(fixture, path, (method, project), logical, wire)
            .await
    }

    /// Sign `logical` for `project` separately, as project-scoped commands bind it.
    pub(super) async fn signed_in(
        &self,
        fixture: &Fixture,
        path: &str,
        (method, project): (&str, Option<&str>),
        logical: &Value,
        wire: &Value,
    ) -> (StatusCode, Value) {
        let signed = sign_command(fixture, method, project, logical).await;
        let admission = signed.mutation();
        let response = self
            .client
            .post(format!("{}{path}", self.base))
            .bearer_auth(&fixture.owner.access_token)
            .headers(
                [
                    ("checklist-device-id", signed.headers.device_id.clone()),
                    (
                        "checklist-challenge-id",
                        signed.headers.challenge_id.to_string(),
                    ),
                    (
                        "checklist-signature",
                        encode_secret(signed.headers.signature.as_bytes()),
                    ),
                    ("checklist-command-id", admission.command_id.to_string()),
                    (
                        "checklist-command-admission",
                        admission.admission.unwrap().into(),
                    ),
                    ("content-type", "application/json".into()),
                ]
                .into_iter()
                .map(|(name, value)| {
                    (
                        reqwest::header::HeaderName::from_static(name),
                        value.parse().unwrap(),
                    )
                })
                .collect(),
            )
            .body(wire.to_string())
            .send()
            .await
            .unwrap();
        read(response).await
    }

    pub(super) async fn command(
        &self,
        fixture: &Fixture,
        agent: &Credentials,
        method: &str,
        args: &Value,
    ) -> (StatusCode, Value) {
        let admission = fixture
            .service
            .mint(&agent.access_token, Audience::Agent)
            .await
            .unwrap();
        self.admitted_post(agent, &format!("/v1/commands/{method}"), args, &admission)
            .await
    }

    pub(super) async fn admitted_post(
        &self,
        agent: &Credentials,
        path: &str,
        args: &Value,
        admission: &checklist_store_admission::Admission,
    ) -> (StatusCode, Value) {
        let response = self
            .client
            .post(format!("{}{path}", self.base))
            .bearer_auth(&agent.access_token)
            .header("checklist-command-id", admission.command_id.to_string())
            .header("checklist-command-admission", admission.proof())
            .header("content-type", "application/json")
            .body(args.to_string())
            .send()
            .await
            .unwrap();
        read(response).await
    }

    pub(super) async fn call(
        &self,
        fixture: &Fixture,
        agent: &Credentials,
        method: &str,
        args: Value,
    ) -> Value {
        let (status, reply) = self.command(fixture, agent, method, &args).await;
        assert_eq!(status, StatusCode::OK, "{method} {args}: {reply}");
        reply["data"].to_owned()
    }

    pub(super) async fn review_prepare(&self, agent: &Credentials, args: &Value) -> Value {
        let (status, reply) = read(
            self.client
                .post(format!("{}/v1/commands/review_prepare", self.base))
                .bearer_auth(&agent.access_token)
                .header("content-type", "application/json")
                .body(args.to_string())
                .send()
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{args}: {reply}");
        reply["data"].to_owned()
    }

    /// Call one MCP tool and return its structured content.
    pub(super) async fn mcp(
        &self,
        agent: &Credentials,
        tool: &str,
        args: &Value,
        mut meta: Value,
    ) -> Value {
        const PROTOCOL: &str = checklist_client::commands::mcp::PROTOCOL;
        meta["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
        meta["io.modelcontextprotocol/clientInfo"] = json!({"name":"container","version":"1"});
        meta["io.modelcontextprotocol/clientCapabilities"] = json!({});
        let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":tool,"arguments":args,"_meta":meta}});
        let response = self
            .client
            .post(format!("{}/mcp", self.base))
            .bearer_auth(&agent.access_token)
            .header("Mcp-Protocol-Version", PROTOCOL)
            .header("Mcp-Method", "tools/call")
            .header("Mcp-Name", tool)
            .header("Accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let (status, reply) = read(response).await;
        assert_eq!(status, StatusCode::OK, "{tool}: {reply}");
        reply["result"]["structuredContent"].to_owned()
    }

    pub(super) async fn get(&self, agent: &Credentials, path: &str) -> (StatusCode, Value) {
        let response = self
            .client
            .get(format!("{}{path}", self.base))
            .bearer_auth(&agent.access_token)
            .send()
            .await
            .unwrap();
        read(response).await
    }

    pub(super) async fn folder(&self, machine: &Credentials, body: &Value) -> (StatusCode, Value) {
        self.machine_post(machine, "/v1/auth/container-workspaces", body)
            .await
    }

    pub(super) async fn machine_post(
        &self,
        machine: &Credentials,
        path: &str,
        body: &Value,
    ) -> (StatusCode, Value) {
        let response = self
            .client
            .post(format!("{}{path}", self.base))
            .bearer_auth(&machine.access_token)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        read(response).await
    }
}

impl Drop for Http {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn upload_routes(fixture: &Fixture, objects: (Arc<Objects>, Arc<Maintenance>)) -> axum::Router {
    checklist_api::object_routes::router(
        fixture.service.clone(),
        fixture.pool.clone(),
        objects,
        |_, body| Json(body).into_response(),
        &[0; 32],
        |extensions, bytes| {
            extensions
                .get::<Arc<Semaphore>>()?
                .clone()
                .try_acquire_many_owned(bytes.try_into().ok()?)
                .ok()
        },
    )
}

async fn read(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let body = response.bytes().await.unwrap();
    let json = serde_json::from_slice(&body).unwrap_or_else(|_| panic!("{status} {body:?}"));
    (status, json)
}
