use crate::suite_automatic_machine_host::identity_fixture::{self, Key, PROJECT, machine_approval, native_binding};
use axum::{Json, http::Extensions, response::IntoResponse};
use checklist_domain::identity::{
    BrokerBinding, Envelope, FULL_AGENT_CAPABILITY, Permission, encode_secret,
};
use checklist_store_identity::Credentials;
use reqwest::{Client, Response, Url};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

pub(super) struct Fixture {
    pub(super) identity: identity_fixture::Fixture,
    client: Client,
    base: Url,
    server: JoinHandle<()>,
}

pub(super) struct Machine {
    pub(super) key: Key,
    pub(super) credentials: Credentials,
    pub(super) binding: BrokerBinding,
}

impl Fixture {
    pub(super) async fn new() -> Self {
        let identity = identity_fixture::Fixture::new().await;
        identity.store.prepare_event_window().await.unwrap();
        let project = |_: &Extensions, value: &Value| Json(value).into_response();
        let router =
            checklist_api_identity::identity::router(identity.service.clone(), project, |_| true)
            .merge(checklist_api::agents::router(
                identity.service.clone(),
                [76; 32],
                project,
                |_, _| None,
            ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            identity,
            client,
            base,
            server,
        }
    }

    pub(super) async fn machine(&self, issuer: &str) -> Machine {
        self.enroll_machine(issuer, None).await
    }

    pub(super) async fn full_machine(&self, issuer: &str, provider: &str) -> Machine {
        self.enroll_machine(issuer, Some(provider)).await
    }

    async fn enroll_machine(&self, issuer: &str, full_provider: Option<&str>) -> Machine {
        let key = Key::new();
        let mut binding = native_binding();
        binding.workspace_id = format!("{issuer}-root");
        binding.conversation = format!("{issuer}-session");
        let mut approval = machine_approval(Permission::Write);
        let workspace = &mut approval.workspaces[0];
        workspace.id.clone_from(&binding.workspace_id);
        if let Some(provider) = full_provider {
            approval.providers = [provider.to_owned()].into();
            binding.provider = provider.to_owned();
            binding.binding_scope = format!("{provider}_cli");
            binding.conversation = Uuid::new_v4().to_string();
            workspace.binding_scope.clone_from(&binding.binding_scope);
            workspace.capabilities = [FULL_AGENT_CAPABILITY.to_owned()].into();
        }
        binding.capabilities.clone_from(&workspace.capabilities);
        let credentials = self
            .identity
            .enroll_approved_machine(issuer, &key, approval)
            .await;
        Machine {
            key,
            credentials,
            binding,
        }
    }

    pub(super) async fn refresh_challenge(&self, token: &str) -> Envelope {
        self.identity
            .service
            .refresh_challenge(token)
            .await
            .unwrap()
            .envelope
    }

    pub(super) async fn refresh(&self, token: &str, key: &Key, host: &Value) -> Value {
        let envelope = self.refresh_challenge(token).await;
        successful(self.finish_refresh(token, key, envelope, host).await).await
    }

    pub(super) async fn finish_refresh(
        &self,
        token: &str,
        key: &Key,
        envelope: Envelope,
        host: &Value,
    ) -> Response {
        self.post("/v1/auth/token/refresh", token, host, proof(key, envelope))
            .await
    }

    pub(super) async fn enroll(&self, machine: &Machine, host: &Value) -> Value {
        let access = &machine.credentials.access_token;
        let binding = &machine.binding;
        let challenge = self
            .identity
            .service
            .agent_challenge(access, binding)
            .await
            .unwrap();
        let mut body = proof(&machine.key, challenge.envelope);
        body["binding"] = json!(binding);
        successful(
            self.post("/v1/auth/agents/enroll", access, host, body)
                .await,
        )
        .await
    }

    async fn post(&self, path: &str, token: &str, host: &Value, body: Value) -> Response {
        self.client
            .post(self.base.join(path).unwrap())
            .bearer_auth(token)
            .header("Checklist-Host", encode_secret(host.to_string().as_bytes()))
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap()
    }

    pub(super) async fn roster_computers(&self) -> Vec<Value> {
        let mut url = self.base.join("/v1/agents/roster").unwrap();
        url.query_pairs_mut().append_pair("project_id", PROJECT);
        let response = self
            .client
            .get(url)
            .bearer_auth(&self.identity.owner.access_token)
            .send()
            .await
            .unwrap();
        let roster = successful(response).await;
        let project = roster["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|project| project["project_id"] == PROJECT)
            .unwrap();
        project["computers"].as_array().unwrap().to_vec()
    }

    pub(super) async fn history(&self) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT jsonb_build_object('issuer_id',issuer_id,'generation',machine_generation::text,
               'computer_id',computer_id,'first_association',first_association,
               'previous_name',previous_name,'name',name)
             FROM checklist.roster_machine_host_history ORDER BY id",
        )
        .fetch_all(&self.identity.pool)
        .await
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn proof(key: &Key, mut envelope: Envelope) -> Value {
    envelope.command_id = Uuid::new_v4();
    json!({
        "challenge_id": envelope.challenge_id,
        "command_id": envelope.command_id,
        "signature": key.wire_signature(&envelope),
    })
}

async fn successful(response: Response) -> Value {
    let status = response.status();
    let payload: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(status, 200, "response error: {}", payload["error"]);
    payload["data"].clone()
}
