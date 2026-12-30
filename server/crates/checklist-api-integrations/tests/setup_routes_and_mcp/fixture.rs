//! Disposable PG 19 + loopback EdgeService + Axum HTTP test harness (`LEFTOVER_PG=0`).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum_server::Handle;
use checklist_api_integrations::IntegrationApiService;
use checklist_api_integrations::app_flow::APP_FLOW_START_METHOD;
use checklist_api_integrations::http::{ROUTE_APP_FLOW_START, ROUTE_STAGE_CREDENTIAL};
use checklist_api_integrations::staging::STAGE_CREDENTIAL_METHOD;
use checklist_domain::identity::{Audience, Digest, Origin, encode_secret};
use checklist_store_admission::CommandDigest;
use checklist_store_runtime::{Store, admission::AdmissionKey, identity::IdentityService};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use ring::rand::SystemRandom;
use ring::signature::EcdsaKeyPair;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::fixture_edge::{
    build_fake_registry, command_admissions_router, spawn_api_router, spawn_fake_edge,
};
use super::fixture_seed::{
    VERIFIER_KEY, all_integration_caps, designate_orchestrator, seed_agent, seed_owner_with_key,
    seed_project,
};
use super::mcp_helper::open_disposable_db;
use checklist_test_pg::IntegrationTempDb;

pub(crate) struct TestHarness {
    pub service: IntegrationApiService,
    pub pool: PgPool,
    pub base_url: String,
    pub http: reqwest::Client,
    pub owner_device: String,
    pub owner_token: String,
    pub owner_key: EcdsaKeyPair,
    pub agent_a_token: String,
    pub orch_token: String,
    pub browser_token: String,
    temp_db: IntegrationTempDb,
    edge_handle: Handle<SocketAddr>,
    api_task: JoinHandle<()>,
}

impl TestHarness {
    pub(crate) async fn open() -> Self {
        Self::open_with_edge(None).await
    }

    pub(crate) async fn open_with_edge(
        edge_override: Option<Arc<checklist_integration_edge::IntegrationEdgeClient>>,
    ) -> Self {
        let temp_db = open_disposable_db().await;
        let pool = temp_db.pool.clone();
        let identity = temp_db.identity;
        seed_project(&pool, "proj-a", "Alpha", "ALP", "allowed").await;
        seed_project(&pool, "proj-b", "Beta", "BET", "owner_only").await;

        let store = Arc::new(Store::for_verified_primary(
            pool.clone(),
            identity,
            AdmissionKey::new(&[99u8; 32]),
        ));
        store.prepare_event_window().await.unwrap();
        let origin = Origin::parse("https://checklist.test").unwrap();
        let (id_svc, _op) = IdentityService::new(store.clone(), origin, &VERIFIER_KEY, 1).unwrap();
        let id_svc = Arc::new(id_svc);

        let registry = build_fake_registry();
        let (edge_client, edge_handle) = match edge_override {
            Some(client) => (client, Handle::<SocketAddr>::new()),
            None => spawn_fake_edge(identity, registry.clone()).await,
        };
        let service = IntegrationApiService::new(store, id_svc, edge_client, registry);

        let (owner_token, owner_key) = seed_owner_with_key(
            &pool,
            identity,
            "owner-dev-1",
            "owner:chris",
            &["proj-a", "proj-b"],
        )
        .await;
        let caps = all_integration_caps();
        let agent_a_token = seed_agent(&pool, identity, "agent-a", "proj-a", &caps).await;
        let orch_token = seed_agent(&pool, identity, "agent-orch", "proj-a", &caps).await;
        designate_orchestrator(&pool, identity, "owner-dev-1", "agent-orch", "proj-a").await;
        let browser_token = format!("browser.access.{}.testsecret", Uuid::new_v4());

        let router = service
            .router()
            .merge(command_admissions_router(service.identity.clone()));
        let (base_url, api_task) = spawn_api_router(router).await;
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();

        Self {
            service,
            pool,
            base_url,
            http,
            owner_device: "owner-dev-1".into(),
            owner_token,
            owner_key,
            agent_a_token,
            orch_token,
            browser_token,
            temp_db,
            edge_handle,
            api_task,
        }
    }

    pub(crate) async fn set_project_rule_changes(&self, project_id: &str, mode: &str) {
        sqlx::query("UPDATE checklist.projects SET agent_rule_changes = $2 WHERE id = $1")
            .bind(project_id)
            .bind(mode)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    pub(crate) async fn call_mcp(
        &self,
        access: &str,
        tool_name: &str,
        arguments: Value,
        command_id: Option<&str>,
        admission: Option<&str>,
    ) -> Result<(axum::http::StatusCode, Value), checklist_api_integrations::error::ApiError> {
        super::mcp_helper::call_mcp_tool(
            &self.service,
            access,
            tool_name,
            arguments,
            command_id,
            admission,
        )
        .await
    }

    pub(crate) async fn connect_github_vault(&self) -> String {
        let (st, conn) = self
            .call_mcp(
                &self.orch_token,
                "integration_connect",
                json!({
                    "provider_id": "github",
                    "setup_method": "vault_reference",
                    "vault_secret_name": "CHECKLIST_GITHUB_PAT",
                }),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(st.as_u16(), 200, "vault connect failed: {conn}");
        conn["data"]["connection"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    pub(crate) async fn create_github_link(&self, token: &str, conn_id: &str) -> (u16, Value) {
        let (st, val) = self
            .call_mcp(
                token,
                "integration_link_create",
                json!({
                    "project_id": "proj-a",
                    "connection_id": conn_id,
                    "external_scope": "acme/checklist",
                    "per_run_cap": 10,
                }),
                None,
                None,
            )
            .await
            .unwrap();
        (st.as_u16(), val)
    }

    pub(crate) async fn owner_stage(&self, payload: &Value) -> (u16, String, Value) {
        self.owner_ephemeral_post(ROUTE_STAGE_CREDENTIAL, STAGE_CREDENTIAL_METHOD, payload)
            .await
    }

    pub(crate) async fn owner_app_flow_start(&self, payload: &Value) -> (u16, String, Value) {
        self.owner_ephemeral_post(ROUTE_APP_FLOW_START, APP_FLOW_START_METHOD, payload)
            .await
    }

    async fn owner_ephemeral_post(
        &self,
        route: &str,
        method: &str,
        payload: &Value,
    ) -> (u16, String, Value) {
        let cmd_id = Uuid::new_v4();
        let mut headers = self
            .owner_signed_headers(method, None, cmd_id, None, payload)
            .await;
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let url = format!("{}{route}", self.base_url);
        let resp = self
            .http
            .post(&url)
            .headers(headers)
            .body(serde_json::to_vec(payload).unwrap())
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let cache = resp
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let body: Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        (status, cache, body)
    }

    pub(crate) async fn owner_command(
        &self,
        method: &str,
        project_id: Option<&str>,
        args: &Value,
    ) -> (u16, Value) {
        let minted = self
            .service
            .identity
            .mint(&self.owner_token, Audience::Owner)
            .await
            .unwrap();
        self.owner_command_with_id(
            method,
            project_id,
            minted.command_id.as_uuid(),
            Some(minted.proof()),
            args,
        )
        .await
    }

    pub(crate) async fn owner_command_with_id(
        &self,
        method: &str,
        project_id: Option<&str>,
        cmd_id: Uuid,
        admission: Option<&str>,
        args: &Value,
    ) -> (u16, Value) {
        let mut body_obj = args.as_object().cloned().unwrap_or_default();
        if let Some(pid) = project_id {
            body_obj.insert("project_id".into(), json!(pid));
        }
        let headers = self
            .owner_signed_headers(method, project_id, cmd_id, admission, args)
            .await;
        let url = format!("{}/v1/commands/{method}", self.base_url);
        self.send_post(&url, headers, &Value::Object(body_obj))
            .await
    }

    pub(crate) async fn http_get(&self, path: &str, token: &str) -> (u16, Value) {
        let url = format!("{}{path}", self.base_url);
        let resp = self
            .http
            .get(&url)
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let body: Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        (status, body)
    }

    pub(crate) async fn http_post_bearer(
        &self,
        path: &str,
        token: &str,
        body: &Value,
    ) -> (u16, Value) {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        let url = format!("{}{path}", self.base_url);
        self.send_post(&url, headers, body).await
    }

    async fn send_post(&self, url: &str, headers: HeaderMap, body: &Value) -> (u16, Value) {
        let resp = self
            .http
            .post(url)
            .headers(headers)
            .body(serde_json::to_vec(body).unwrap())
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let parsed: Value = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        (status, parsed)
    }

    pub(crate) async fn owner_signed_headers(
        &self,
        method: &str,
        project_id: Option<&str>,
        cmd_id: Uuid,
        admission: Option<&str>,
        logical_args: &Value,
    ) -> HeaderMap {
        let cmd_digest = CommandDigest::from_normalized(method, project_id, logical_args).unwrap();
        let digest = Digest::from_slice(cmd_digest.bytes()).unwrap();
        let challenge = self
            .service
            .identity
            .owner_challenge(&self.owner_token, method, project_id, cmd_id, digest)
            .await
            .unwrap();
        let msg = challenge.envelope.message().unwrap();
        let rng = SystemRandom::new();
        let sig = self.owner_key.sign(&rng, &msg).unwrap();
        let sig_b64 = encode_secret(sig.as_ref());

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", self.owner_token)).unwrap(),
        );
        headers.insert(
            HeaderName::from_static("checklist-command-id"),
            HeaderValue::from_str(&cmd_id.to_string()).unwrap(),
        );
        headers.insert(
            HeaderName::from_static("checklist-device-id"),
            HeaderValue::from_str(&self.owner_device).unwrap(),
        );
        headers.insert(
            HeaderName::from_static("checklist-challenge-id"),
            HeaderValue::from_str(&challenge.envelope.challenge_id.to_string()).unwrap(),
        );
        headers.insert(
            HeaderName::from_static("checklist-signature"),
            HeaderValue::from_str(&sig_b64).unwrap(),
        );
        if let Some(adm) = admission {
            headers.insert(
                HeaderName::from_static("checklist-command-admission"),
                HeaderValue::from_str(adm).unwrap(),
            );
        }
        headers
    }

    pub(crate) fn shutdown_edge(&self) {
        self.edge_handle.shutdown();
    }

    pub(crate) async fn teardown(self) {
        self.api_task.abort();
        self.edge_handle.shutdown();
        self.service.store.integrations().pool().close().await;
        self.pool.close().await;
        self.temp_db.teardown().await;
    }
}
