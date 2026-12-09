use crate::identity_fixture::{Fixture, Key, PROJECT, native_binding, sign_command};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_api::{
    communication,
    desktop_observations::{self as api, DesktopProvider, Target},
};
use checklist_domain::identity::{
    Audience, BrokerBinding, MachineApproval, Permission, WorkspaceApproval,
};
use checklist_store_admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_identity::Credentials;
use checklist_store_runtime::identity::{CommunicationProjection, CommunicationRead, Mutation};
use serde_json::{Value, json};
use uuid::Uuid;

use super::TASK;

pub(super) struct Case {
    pub(super) fixture: Fixture,
    server: tokio::task::JoinHandle<()>,
    endpoint: String,
    pub(super) machine: Credentials,
    pub(super) agent: Credentials,
    pub(super) target: Target,
    #[cfg(all(target_os = "linux", debug_assertions))]
    pub(super) binding: checklist_domain::identity::BrokerBinding,
}

impl Drop for Case {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Case {
    pub(super) async fn new(provider: DesktopProvider, desktop: bool) -> Self {
        Self::with_send(provider, desktop, true).await
    }

    pub(super) async fn with_send(
        provider: DesktopProvider,
        desktop: bool,
        can_send: bool,
    ) -> Self {
        Self::with_binding(provider, desktop, can_send, Key::new(), |_| {}).await
    }

    pub(super) async fn with_binding(
        provider: DesktopProvider,
        desktop: bool,
        can_send: bool,
        key: Key,
        customize: impl FnOnce(&mut checklist_domain::identity::BrokerBinding),
    ) -> Self {
        let fixture = Fixture::new().await;
        seed_ticket(&fixture).await;
        let name = match provider {
            DesktopProvider::Codex => "codex",
            DesktopProvider::Claude => "claude",
        };
        let mut binding = native_binding();
        binding.provider = name.to_owned();
        binding.binding_scope = if desktop {
            format!("{name}_desktop")
        } else {
            format!("{name}_cli")
        };
        binding.conversation = Uuid::new_v4().to_string();
        binding.capabilities = [
            "session_inbox",
            "message_send",
            "message_ack",
            "message_delivery_list",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        if !can_send {
            binding.capabilities.remove("message_send");
        }
        customize(&mut binding);
        let machine = approve_machine(&fixture, "synthetic-mac", &key, &binding).await;
        let agent = fixture.agent(&key, &machine, &binding).await;
        let target = Target {
            project_id: PROJECT.into(),
            session_id: agent.issuer_id.clone(),
            recipient_generation: 1,
            installation: binding.native_installation.clone(),
            conversation: binding.conversation.parse().unwrap(),
            provider,
        };
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let router = api::router(fixture.service.clone(), projection);
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            fixture,
            server,
            endpoint,
            machine,
            agent,
            target,
            #[cfg(all(target_os = "linux", debug_assertions))]
            binding,
        }
    }

    pub(super) async fn post(&self, route: &str, token: &str, body: &Value) -> (u16, Value) {
        let reply = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{}/v1/host/{route}", self.endpoint))
            .bearer_auth(token)
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(reply.headers()["cache-control"], "no-store");
        let status = reply.status().as_u16();
        (
            status,
            serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap(),
        )
    }

    pub(super) async fn request(&self, route: &str, body: Value) -> (u16, Value) {
        self.post(route, &self.machine.access_token, &body).await
    }

    pub(super) async fn lease(&self, data: Value) -> Value {
        let (status, response) = self
            .request(
                "deliveries/lease",
                json!({"target":self.target,"lease":data}),
            )
            .await;
        assert_eq!(status, 200, "{response}");
        response["data"].clone()
    }

    pub(super) async fn observe(&self, data: Value) -> (u16, Value) {
        self.request(
            "observations",
            json!({"target":self.target,"observation":data}),
        )
        .await
    }

    pub(super) async fn note(&self, expects_reply: bool) -> Value {
        self.note_on(Some(TASK), expects_reply).await
    }

    pub(super) async fn note_on(&self, task: Option<&str>, expects_reply: bool) -> Value {
        let mut args = json!({"body":"Synthetic ordinary note","kind":"note",
            "recipient":{"kind":"session","session_id":self.target.session_id},
            "expected_recipient_generation":"1","expects_reply":expects_reply});
        if let Some(task) = task {
            args["task_id"] = json!(task);
        }
        let args =
            communication::decode_command_args("message_send", &serde_json::to_vec(&args).unwrap())
                .unwrap();
        let signed = sign_command(
            &self.fixture,
            "message_send",
            Some(PROJECT),
            args.normalized(),
        )
        .await;
        receipt(
            communication::owner_write_composed(
                &self.fixture.service,
                &self.fixture.owner.access_token,
                Some(PROJECT),
                &args,
                signed.mutation(),
                None,
            )
            .await
            .unwrap(),
        )
    }

    pub(super) async fn command(&self, method: &str, arguments: Value) -> Value {
        match self.try_command(method, arguments).await.unwrap().outcome {
            ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) => value,
            other => panic!("expected inline success from {method}, got {other:?}"),
        }
    }

    pub(super) async fn try_command(
        &self,
        method: &str,
        arguments: Value,
    ) -> Result<Receipt, checklist_store_core::AuthError> {
        let args =
            communication::decode_command_args(method, &serde_json::to_vec(&arguments).unwrap())
                .unwrap();
        let token = &self.agent.access_token;
        let admission = self
            .fixture
            .service
            .mint(token, Audience::Agent)
            .await
            .unwrap();
        let mutation = Mutation {
            command_id: &admission.command_id.to_string(),
            admission: Some(admission.proof()),
            signature: None,
        };
        communication::worker_write_composed(
            &self.fixture.service,
            token,
            PROJECT,
            &args,
            mutation,
            None,
        )
        .await
    }

    pub(super) async fn inbox(&self) -> Value {
        let inbox = self
            .fixture
            .service
            .communication_read(
                &self.agent.access_token,
                CommunicationRead::Inbox(Some(PROJECT)),
            )
            .await
            .unwrap();
        let CommunicationProjection::Raw(value) = inbox else {
            panic!("expected inbox JSON")
        };
        serde_json::from_str(value.get()).unwrap()
    }

    pub(super) async fn delivery_state(&self, delivery: &Value) -> (String, Option<String>, bool) {
        sqlx::query_as(
            "SELECT state,push_state,acknowledged_at IS NOT NULL FROM checklist.deliveries
             WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(delivery.as_str().unwrap())
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap()
    }

    pub(super) async fn record(&self, job: &Value, intent: &Value, result: Value) -> (u16, Value) {
        self.request(&format!("deliveries/{}/result", job["delivery_id"].as_str().unwrap()),
            json!({"target":self.target,"effect":{"lease":job["lease"],"intent":intent,"result":result}})).await
    }

    pub(super) async fn admit(&self, job: &Value) -> Value {
        let admitted = self
            .lease(json!({"action":"admit","delivery_id":job["delivery_id"],"lease":job["lease"]}))
            .await;
        admitted["intent"].clone()
    }
}

pub(super) fn projection(_: &Extensions, value: &Value) -> Response {
    Json(value.clone()).into_response()
}

pub(super) fn receipt(receipt: Receipt) -> Value {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) => value,
        other => panic!("expected inline success, got {other:?}"),
    }
}

async fn seed_ticket(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences (project_id) VALUES ($1)")
        .bind(PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES ($1,'epic','D-E1',1,'Fixture')")
        .bind(PROJECT).execute(&fixture.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES ($1,'queued',1,'Queued','queued',1),($1,'active',1,'Active','active',2)",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
        VALUES ($1,$2,'D-1',1,'epic','active','Fixture ticket','ready')")
        .bind(PROJECT).bind(TASK).execute(&fixture.pool).await.unwrap();
}

pub(super) async fn approve_machine(
    fixture: &Fixture,
    id: &str,
    key: &Key,
    binding: &BrokerBinding,
) -> Credentials {
    let approval = MachineApproval {
        host: None,
        providers: [binding.provider.clone()].into(),
        workspaces: vec![WorkspaceApproval {
            id: binding.workspace_id.clone(),
            project_id: PROJECT.to_owned(),
            root_ref: binding.root_ref.clone(),
            root_fingerprint: binding.root_fingerprint,
            binding_scope: binding.binding_scope.clone(),
            permission: Permission::Write,
            capabilities: binding.capabilities.clone(),
        }],
    };
    fixture.enroll_approved_machine(id, key, approval).await
}
