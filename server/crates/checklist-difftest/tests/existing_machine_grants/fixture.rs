use crate::suite_existing_machine_grants::identity_fixture::{
    self, Key, PROJECT, RECOVERY_TEST_KEY, Signed, machine_approval, native_binding, sign_command,
};
use axum::{Json, response::IntoResponse};
use checklist_api_registry::registry::{Config, Registry};
use checklist_domain::identity::{Audience, BrokerBinding, Origin, Permission, encode_secret};
use checklist_store_identity::{Credentials, RefreshFinish};
use reqwest::{Client, StatusCode, Url};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};
use uuid::Uuid;

pub(super) const PRIMARY: &str = "grant-replace-primary";
pub(super) const SECONDARY: &str = "grant-replace-secondary";
const REPLACE: &str = "POST /v1/auth/issuers/{issuer_id}/grants";

pub(super) struct Fixture {
    identity: identity_fixture::Fixture,
    client: Client,
    base: Url,
    server: JoinHandle<()>,
    key: Key,
    binding: BrokerBinding,
    machine: Credentials,
    pub(super) worker: Credentials,
}

impl Fixture {
    pub(super) async fn new() -> Self {
        Self::with_extra_capabilities(&[]).await
    }

    pub(super) async fn with_extra_capabilities(extra: &[&str]) -> Self {
        let identity = identity_fixture::Fixture::new().await;
        identity.store.prepare_event_window().await.unwrap();
        let (key, binding, machine, worker) = enroll(&identity, extra).await;
        let (base, server) = serve(&identity).await;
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
            key,
            binding,
            machine,
            worker,
        }
    }

    pub(super) async fn enroll_child(&self) -> Credentials {
        let mut binding = self.binding.clone();
        binding.parent_session = Some(self.worker.issuer_id.clone());
        binding.subagent = Some("synthetic-child".to_owned());
        binding.roles = ["worker".to_owned()].into();
        binding.capabilities = ["epic_list".to_owned()].into();
        self.identity
            .agent(&self.key, &self.machine, &binding)
            .await
    }

    pub(super) async fn assert_authenticated(&self, credentials: &Credentials) {
        let subject = self
            .identity
            .service
            .authenticate(&credentials.access_token, Audience::Agent)
            .await
            .expect("the original agent token remains live");
        assert_eq!(subject.issuer_id(), credentials.issuer_id);
    }

    pub(super) fn owner(&self) -> &str {
        &self.identity.owner.access_token
    }

    pub(super) fn pool(&self) -> &sqlx::PgPool {
        &self.identity.pool
    }

    pub(super) async fn approve(&self, capabilities: &[&str]) -> Signed {
        self.approve_replacement(PRIMARY, capabilities).await
    }

    async fn approve_replacement(&self, issuer: &str, capabilities: &[&str]) -> Signed {
        let mut sorted = capabilities.to_vec();
        sorted.sort_unstable();
        sign_command(
            &self.identity,
            REPLACE,
            None,
            &json!({"issuer_id":issuer,"capabilities":sorted}),
        )
        .await
    }

    pub(super) async fn replace_fresh(&self, issuer: &str, capabilities: &[&str]) -> Reply {
        let signed = self.approve_replacement(issuer, capabilities).await;
        self.replace(issuer, capabilities, &signed, self.owner())
            .await
    }

    pub(super) async fn replace(
        &self,
        issuer: &str,
        capabilities: &[&str],
        signed: &Signed,
        token: &str,
    ) -> Reply {
        let path = format!("/v1/auth/issuers/{issuer}/grants");
        self.command(&path, json!({"capabilities":capabilities}), signed, token)
            .await
    }

    pub(super) async fn revoke_secondary(&self) {
        let proof = sign_command(
            &self.identity,
            "POST /v1/auth/issuers/{id}/revoke",
            None,
            &json!({"issuer_id":SECONDARY}),
        )
        .await;
        self.command(
            &format!("/v1/auth/issuers/{SECONDARY}/revoke"),
            json!({}),
            &proof,
            self.owner(),
        )
        .await
        .ok();
    }

    async fn command(&self, path: &str, args: Value, signed: &Signed, token: &str) -> Reply {
        let mutation = signed.mutation();
        let response = self
            .client
            .post(self.base.join(path).unwrap())
            .bearer_auth(token)
            .header("Content-Type", "application/json")
            .header("Checklist-Device-Id", &signed.headers.device_id)
            .header(
                "Checklist-Challenge-Id",
                signed.headers.challenge_id.to_string(),
            )
            .header(
                "Checklist-Signature",
                encode_secret(signed.headers.signature.as_bytes()),
            )
            .header("Checklist-Command-Id", mutation.command_id)
            .header("Checklist-Command-Admission", mutation.admission.unwrap())
            .body(args.to_string())
            .send()
            .await
            .unwrap();
        Reply::read(response).await
    }

    pub(super) async fn assert_tickets(&self, access: &str, project: &str, expected: StatusCode) {
        self.assert_project_read(access, project, "tickets", expected)
            .await;
    }

    pub(super) async fn assert_epics(&self, access: &str, project: &str, expected: StatusCode) {
        self.assert_project_read(access, project, "epics", expected)
            .await;
    }

    async fn assert_project_read(
        &self,
        access: &str,
        project: &str,
        resource: &str,
        expected: StatusCode,
    ) {
        let path = format!("/v1/projects/{project}/{resource}");
        let response = self
            .client
            .get(self.base.join(&path).unwrap())
            .bearer_auth(access)
            .send()
            .await
            .unwrap();
        Reply::read(response).await.refused_status(expected);
    }

    pub(super) async fn snapshot(&self) -> Value {
        self.session_snapshot(&self.worker.issuer_id).await
    }

    pub(super) async fn session_snapshot(&self, session: &str) -> Value {
        sqlx::query_scalar(include_str!("snapshot.sql"))
            .bind(session)
            .bind(PRIMARY)
            .bind(PROJECT)
            .fetch_one(&self.identity.pool)
            .await
            .unwrap()
    }

    pub(super) async fn assert_object_authority(
        &self,
        session: &str,
        action: &str,
        expected: bool,
    ) {
        let permitted: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.object_authority($1,$2,false,'worker',$3,true))",
        )
        .bind(session)
        .bind(PROJECT)
        .bind(action)
        .fetch_one(&self.identity.pool)
        .await
        .unwrap();
        assert_eq!(permitted, expected, "worker action {action}");
    }

    pub(super) async fn history(&self) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT to_jsonb(h) FROM checklist.machine_capability_history h WHERE issuer_id = $1",
        )
        .bind(PRIMARY)
        .fetch_all(&self.identity.pool)
        .await
        .unwrap()
    }

    pub(super) async fn refresh_worker(&self) -> Credentials {
        let mut envelope = self
            .identity
            .service
            .refresh_challenge(&self.worker.refresh_token)
            .await
            .expect("unchanged machine proof permits a refresh challenge")
            .envelope;
        envelope.command_id = Uuid::new_v4();
        let request = RefreshFinish {
            challenge_id: envelope.challenge_id,
            command_id: envelope.command_id,
            signature: self.key.sign(&envelope),
            binding: Some(self.binding.clone()),
        };
        self.identity
            .service
            .finish_refresh(&self.worker.refresh_token, request)
            .await
            .expect("original attestation remains usable after grant edits")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn enroll(
    identity: &identity_fixture::Fixture,
    extra: &[&str],
) -> (Key, BrokerBinding, Credentials, Credentials) {
    let key = Key::new();
    let mut binding = native_binding();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0]
        .capabilities
        .extend(extra.iter().map(|capability| (*capability).to_owned()));
    binding
        .capabilities
        .clone_from(&approval.workspaces[0].capabilities);
    let machine = identity
        .enroll_approved_machine(PRIMARY, &key, approval.clone())
        .await;
    let mut secondary = approval;
    secondary.workspaces[0].id = "grant-replace-secondary-root".to_owned();
    identity
        .enroll_approved_machine(SECONDARY, &Key::new(), secondary)
        .await;
    let worker = identity.agent(&key, &machine, &binding).await;
    (key, binding, machine, worker)
}

async fn serve(identity: &identity_fixture::Fixture) -> (Url, JoinHandle<()>) {
    let (_signal, wakes) = watch::channel(());
    let registry = Registry::new(
        Config {
            pool: identity.pool.clone(),
            store: identity.store.clone(),
            identity: identity.service.clone(),
            verifier: *RECOVERY_TEST_KEY,
            cursor_key: [64; 32],
            key_version: 1,
            origin: Origin::parse("https://identity.example").unwrap(),
            transfer_origin: None,
            objects: None,
        },
        wakes,
        |_, value| Json(value.clone()).into_response(),
        |_, value| value.to_owned().into_response(),
        |_, _| None,
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, registry.routers().ordinary)
            .await
            .unwrap();
    });
    (url, server)
}

pub(super) struct Reply(StatusCode, Value);

impl Reply {
    async fn read(response: reqwest::Response) -> Self {
        let status = response.status();
        let body = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        Self(status, body)
    }

    pub(super) fn ok(self) -> Value {
        self.refused_status(StatusCode::OK);
        self.1["data"].clone()
    }

    pub(super) fn refused(&self, expected: StatusCode, code: &str) {
        self.refused_status(expected);
        assert_eq!(self.1["error"]["code"], code);
    }

    pub(super) fn refused_status(&self, expected: StatusCode) {
        assert_eq!(self.0, expected, "response error: {}", self.1["error"]);
    }
}
