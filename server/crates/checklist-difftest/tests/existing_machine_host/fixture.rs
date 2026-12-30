use crate::suite_existing_machine_host::identity_fixture::{
    self, Key, PROJECT, Signed, machine_approval, native_binding, sign_command,
};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_domain::identity::{Permission, encode_secret};
use checklist_store_identity::Credentials;
use reqwest::{Client, StatusCode, Url};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

pub(super) const CASE_A: &str = "roster-change-a";
pub(super) const CASE_B: &str = "roster-change-b";

pub(super) struct Fixture {
    pub(super) identity: identity_fixture::Fixture,
    client: Client,
    base: Url,
    task: JoinHandle<()>,
    a: Credentials,
    b: Credentials,
}

impl Fixture {
    pub(super) async fn new() -> Self {
        let identity = identity_fixture::Fixture::new().await;
        identity.store.prepare_event_window().await.unwrap();
        let a = agent(&identity, CASE_A).await;
        let b = agent(&identity, CASE_B).await;
        seed_work(&identity, &a.issuer_id).await;
        let router =
            checklist_api_identity::identity::router(identity.service.clone(), project, |_| true)
            .merge(checklist_api::agents::router(
                identity.service.clone(),
                [54; 32],
                project,
                |_, _| None,
            ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            identity,
            client,
            base,
            task,
            a,
            b,
        }
    }

    pub(super) fn owner(&self) -> &str {
        &self.identity.owner.access_token
    }

    pub(super) fn worker(&self) -> &str {
        &self.a.access_token
    }

    pub(super) async fn owner_edit(&self, edit: &HostEdit) -> Reply {
        let signed = sign_command(&self.identity, edit.method, None, &edit.args).await;
        self.signed(edit, &signed, self.owner()).await
    }

    pub(super) async fn signed(&self, edit: &HostEdit, signed: &Signed, token: &str) -> Reply {
        let mutation = signed.mutation();
        let response = self
            .client
            .post(self.base.join(&edit.path).unwrap())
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
            .body(edit.body.to_string())
            .send()
            .await
            .unwrap();
        Reply::read(response).await
    }

    pub(super) async fn overview(&self, session: &str) -> Value {
        let session = match session {
            "a" => &self.a.issuer_id,
            "b" => &self.b.issuer_id,
            _ => panic!("unknown synthetic session"),
        };
        self.get(&format!("/v1/agents/{session}/overview")).await
    }

    pub(super) async fn host_count(&self) -> usize {
        let roster = self.get("/v1/agents/roster").await;
        let primary = roster["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|project| project["project_id"] == PROJECT)
            .unwrap();
        primary["computers"].as_array().unwrap().len()
    }

    async fn get(&self, path: &str) -> Value {
        let mut url = self.base.join(path).unwrap();
        url.query_pairs_mut().append_pair("project_id", PROJECT);
        let response = self
            .client
            .get(url)
            .bearer_auth(self.owner())
            .send()
            .await
            .unwrap();
        Reply::read(response).await.success()["data"].clone()
    }

    pub(super) async fn authority_digest(&self) -> String {
        sqlx::query_scalar(include_str!("authority.sql"))
            .fetch_one(&self.identity.pool)
            .await
            .unwrap()
    }

    pub(super) async fn history(&self) -> Vec<Value> {
        sqlx::query_scalar("SELECT to_jsonb(history) FROM checklist.roster_host_history AS history")
            .fetch_all(&self.identity.pool)
            .await
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn agent(fixture: &identity_fixture::Fixture, issuer: &str) -> Credentials {
    let key = Key::new();
    let mut binding = native_binding();
    binding.workspace_id = format!("{issuer}-root");
    binding.conversation = format!("{issuer}-session");
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].id.clone_from(&binding.workspace_id);
    binding
        .capabilities
        .clone_from(&approval.workspaces[0].capabilities);
    let machine = fixture
        .enroll_approved_machine(issuer, &key, approval)
        .await;
    fixture.agent(&key, &machine, &binding).await
}

async fn seed_work(fixture: &identity_fixture::Fixture, session: &str) {
    let mut tx = fixture.pool.begin().await.unwrap();
    sqlx::raw_sql(include_str!("work.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.attempts (project_id,id,revision,task_id,session_id,principal,phase,state,
             authorization_generation,started_at,authority_incarnation,authority_epoch)
         SELECT $1,'host-check-claim',1,'host-check-ticket',s.id,s.principal,'implementation','active',
             s.authorization_generation,statement_timestamp(),i.incarnation,i.authority_epoch
         FROM checklist.sessions s CROSS JOIN checklist.installation i WHERE s.id=$2",
    ).bind(PROJECT).bind(session).execute(&mut *tx).await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET active_attempt_id='host-check-claim' WHERE project_id=$1 AND id='host-check-ticket'")
        .bind(PROJECT).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

fn project(_: &Extensions, value: &Value) -> Response {
    Json(value).into_response()
}

pub(super) struct HostEdit {
    pub(super) method: &'static str,
    path: String,
    pub(super) args: Value,
    pub(super) body: Value,
}

impl HostEdit {
    pub(super) fn associate(issuer: &str, computer: Uuid, name: &str) -> Self {
        let host = json!({"computer_id":computer,"name":name,"platform":"linux"});
        Self {
            method: "POST /v1/auth/issuers/{issuer_id}/host",
            path: format!("/v1/auth/issuers/{issuer}/host"),
            body: json!({"host":host}),
            args: json!({"issuer_id":issuer,"host":host}),
        }
    }

    pub(super) fn rename(computer: Uuid, name: &str) -> Self {
        Self {
            method: "POST /v1/auth/computers/{computer_id}/rename",
            path: format!("/v1/auth/computers/{computer}/rename"),
            body: json!({"name":name}),
            args: json!({"computer_id":computer,"name":name}),
        }
    }

    pub(super) fn revoke(issuer: &str) -> Self {
        Self {
            method: "POST /v1/auth/issuers/{id}/revoke",
            path: format!("/v1/auth/issuers/{issuer}/revoke"),
            body: json!({}),
            args: json!({"issuer_id":issuer}),
        }
    }
}

pub(super) struct Reply(StatusCode, Value);

impl Reply {
    async fn read(response: reqwest::Response) -> Self {
        let status = response.status();
        let payload = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        Self(status, payload)
    }

    pub(super) fn success(self) -> Value {
        assert_eq!(
            self.0,
            StatusCode::OK,
            "response error: {}",
            self.1["error"]
        );
        self.1
    }

    pub(super) fn refused(&self, status: StatusCode, code: &str) {
        self.refused_status(status);
        assert_eq!(self.1["error"]["code"], code);
    }

    pub(super) fn refused_status(&self, status: StatusCode) {
        assert_eq!(self.0, status, "response error: {}", self.1["error"]);
    }
}
