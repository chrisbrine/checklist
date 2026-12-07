use axum::{Json, response::IntoResponse};
use checklist_api_registry::registry::{Config, Registry};
use checklist_domain::identity::{Audience, BrokerBinding, Origin, Permission, encode_secret};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_identity::Credentials;
use checklist_store_runtime::identity::{AgentEnroll, AuthError};
use reqwest::{Client, StatusCode, Url};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};
use uuid::Uuid;

use crate::identity_fixture::{
    Fixture, Key, MACHINE_ID, OTHER_PROJECT, PROJECT, RECOVERY_TEST_KEY, Signed, machine_approval,
    native_binding, sign_command,
};

pub(crate) const TASK: &str = "ticket";

pub(crate) struct Scenario {
    pub fixture: Fixture,
    pub worker: Credentials,
    pub machine: Credentials,
    pub machine_key: Key,
    pub binding: BrokerBinding,
    endpoint: Url,
    server: JoinHandle<()>,
    client: Client,
}

impl Drop for Scenario {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Scenario {
    pub(crate) async fn new() -> Self {
        Self::with_scope("codex_cli").await
    }

    pub(crate) async fn with_scope(scope: &str) -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        seed_tickets(&fixture).await;
        let mut binding = native_binding();
        binding.binding_scope = scope.into();
        if scope == "codex_desktop" {
            binding.conversation = Uuid::new_v4().to_string();
        }
        binding.roles = ["worker".to_owned()].into();
        binding.capabilities = [
            "session_inbox".to_owned(),
            "settings_read".to_owned(),
            "project_list".to_owned(),
        ]
        .into();
        let mut approval = machine_approval(Permission::Write);
        approval.workspaces[0].binding_scope = binding.binding_scope.clone();
        approval.workspaces[0].capabilities = binding.capabilities.clone();
        let machine_key = Key::new();
        let machine = fixture
            .enroll_approved_machine(MACHINE_ID, &machine_key, approval)
            .await;
        let worker = fixture.agent(&machine_key, &machine, &binding).await;
        sqlx::query(
            "INSERT INTO checklist.workflow_records(project_id,id,family,task_id,parent_id,state,actor,revision,created_at,details)
             VALUES($1,'task-session','task_session',$2,$3,'linked',$3,1,now(),'{\"session_authorization_generation\":1}')",
        ).bind(PROJECT).bind(TASK).bind(&worker.issuer_id).execute(&fixture.pool).await.unwrap();
        let (endpoint, server) = serve(&fixture).await;
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self {
            fixture,
            worker,
            machine,
            machine_key,
            binding,
            endpoint,
            server,
            client,
        }
    }

    pub(crate) fn address(&self, generation: i64, revision: i64) -> Value {
        json!({"task_id":TASK,"session_id":self.worker.issuer_id,
            "installation":self.binding.native_installation,
            "authorization_generation":generation.to_string(),"expected_revision":revision})
    }

    pub(crate) async fn host_status(
        &self,
        project: &str,
        address: &Value,
        caller: &str,
    ) -> (StatusCode, Value) {
        let mut url = self
            .endpoint
            .join("/v1/queries/delivery_host_status")
            .unwrap();
        url.query_pairs_mut().append_pair("project_id", project);
        for (name, field) in address.as_object().unwrap() {
            let value = field
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| field.to_string());
            url.query_pairs_mut().append_pair(name, &value);
        }
        response(self.client.get(url).bearer_auth(caller)).await
    }

    pub(crate) async fn owner_call(
        &self,
        project: &str,
        method: &str,
        address: &Value,
    ) -> (StatusCode, Value) {
        let signed = sign_command(&self.fixture, method, Some(project), address).await;
        self.signed(project, method, address, &signed).await
    }

    pub(crate) async fn signed(
        &self,
        project: &str,
        method: &str,
        address: &Value,
        signed: &Signed,
    ) -> (StatusCode, Value) {
        let url = self
            .endpoint
            .join(&format!("/v1/commands/{method}"))
            .unwrap();
        let mutation = signed.mutation();
        let mut args = address.clone();
        args["project_id"] = json!(project);
        response(
            self.client
                .post(url)
                .bearer_auth(&self.fixture.owner.access_token)
                .header("checklist-command-id", mutation.command_id)
                .header("checklist-command-admission", mutation.admission.unwrap())
                .header("checklist-device-id", &signed.headers.device_id)
                .header(
                    "checklist-challenge-id",
                    signed.headers.challenge_id.to_string(),
                )
                .header(
                    "checklist-signature",
                    encode_secret(signed.headers.signature.as_bytes()),
                )
                .header("content-type", "application/json")
                .body(args.to_string()),
        )
        .await
    }

    pub(crate) async fn session_rows(&self, caller: &str) -> Vec<Value> {
        let path = format!("/v1/projects/{PROJECT}/sessions?task_id={TASK}");
        let (status, body) = response(
            self.client
                .get(self.endpoint.join(&path).unwrap())
                .bearer_auth(caller),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["data"]["sessions"].as_array().unwrap().clone()
    }

    pub(crate) async fn assert_old_token_fenced(&self) {
        assert!(
            self.fixture
                .service
                .authenticate(&self.worker.access_token, Audience::Agent)
                .await
                .is_err()
        );
    }

    pub(crate) async fn reenroll(&self) -> Result<Credentials, AuthError> {
        let challenge = self
            .fixture
            .service
            .agent_challenge(&self.machine.access_token, &self.binding)
            .await?;
        let mut proof = challenge.envelope;
        proof.command_id = Uuid::new_v4();
        self.fixture
            .service
            .enroll_agent(
                &self.machine.access_token,
                AgentEnroll {
                    challenge_id: proof.challenge_id,
                    command_id: proof.command_id,
                    binding: self.binding.clone(),
                    signature: self.machine_key.sign(&proof),
                },
            )
            .await
    }

    pub(crate) async fn seed_attempt(&self, running_source: bool) {
        let mut db = self.fixture.pool.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,
               state,authorization_generation,token_verifier,token_epoch,authority_incarnation,authority_epoch,details)
             VALUES($1,'attempt',1,$2,$3,$3,'implementation','active',1,sha256('fixture'::bytea),1,$4,1,$5)",
        ).bind(PROJECT).bind(TASK).bind(&self.worker.issuer_id)
         .bind(self.fixture.store.identity().incarnation)
         .bind(json!({"installation":self.binding.native_installation,"execution_domain":self.binding.binding_scope}))
         .execute(&mut *db).await.unwrap();
        sqlx::query("UPDATE checklist.tickets SET active_attempt_id='attempt',status_id='active' WHERE project_id=$1 AND id=$2")
            .bind(PROJECT).bind(TASK).execute(&mut *db).await.unwrap();
        if running_source {
            sqlx::query(
                "INSERT INTO checklist.workflow_records(project_id,id,family,task_id,parent_id,state,actor,revision,created_at,details)
                 VALUES($1,'source','source_execution',$2,'attempt','running',$3,1,now(),'{}')",
            ).bind(PROJECT).bind(TASK).bind(&self.worker.issuer_id).execute(&mut *db).await.unwrap();
        }
        db.commit().await.unwrap();
    }

    pub(crate) async fn seed_delivery(&self) {
        let mut db = self.fixture.pool.begin().await.unwrap();
        for project in [PROJECT, OTHER_PROJECT] {
            sqlx::query(
                "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_kind,
                   origin,kind,effective_audience,body,created_at)
                 VALUES($1,'note',1,$2,'system','system','system','note','all','private-fixture-note',now())",
            ).bind(project).bind(TASK).execute(&mut *db).await.unwrap();
            sqlx::query(
                "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
                  recipient_generation,state,push_state,created_at,updated_at,external_outcome,details)
                 VALUES($1,'delivery',1,'note',$2,1,'queued','provider_accepted',now(),now(),'delivered',$3)",
            ).bind(project).bind(&self.worker.issuer_id)
             .bind(json!({"desktop_relay_result":{"kind":"provider_accepted","item_id":"private-fixture-effect"},
                 "desktop_relay_recorded_at":"2026-12-07T09:00:00Z", "other_secret":"private-fixture-extra"}))
             .execute(&mut *db).await.unwrap();
        }
        let job = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,machine_id,state,available_at)
             VALUES($1,'desktop_delivery','delivery',$2,$3,$4,'complete',now())",
        ).bind(job).bind(PROJECT).bind(&self.worker.issuer_id).bind(&self.machine.issuer_id)
         .execute(&mut *db).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.delivery_effect_attempts(project_id,delivery_id,ordinal,intent_id,job_id,
                lease_epoch,recipient_generation,admitted_at,outcome)
             VALUES($1,'delivery',0,$2,$3,1,1,now(),'delivered')",
        ).bind(PROJECT).bind(Uuid::new_v4()).bind(job).execute(&mut *db).await.unwrap();
        db.commit().await.unwrap();
    }

    pub(crate) async fn publish_delivery_issue(&self) {
        let mut tx = self.fixture.pool.begin().await.unwrap();
        sqlx::query(
            "UPDATE checklist.deliveries SET external_outcome='definitively_refused',
             push_state='unavailable',revision=revision+1,details=jsonb_set(
               details,'{desktop_relay_result}',jsonb_build_object('kind','refused'))
             WHERE id='delivery'",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        let events = [PROJECT, OTHER_PROJECT].map(|project| EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(project.into()),
            entity_id: Some("delivery".into()),
            actor: "checklist-native-relay".into(),
            kind: "native_delivery_observed".into(),
            entity_kind: Some("delivery".into()),
            entity_revision: Some(2),
            visibility: "project".into(),
            visibility_key: None,
            owner_proof_id: None,
            payload: json!({}),
        });
        finish_transaction(tx, events.into(), false).await.unwrap();
    }
}

async fn response(request: reqwest::RequestBuilder) -> (StatusCode, Value) {
    let result = request.send().await.unwrap();
    (
        result.status(),
        serde_json::from_slice(&result.bytes().await.unwrap()).unwrap(),
    )
}

async fn serve(fixture: &Fixture) -> (Url, JoinHandle<()>) {
    let (_signal, wakes) = watch::channel(());
    let registry = Registry::new(
        Config {
            pool: fixture.pool.clone(),
            store: fixture.store.clone(),
            identity: fixture.service.clone(),
            verifier: *RECOVERY_TEST_KEY,
            cursor_key: [49; 32],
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
    let task = tokio::spawn(async move {
        axum::serve(listener, registry.routers().ordinary)
            .await
            .unwrap();
    });
    (url, task)
}

async fn seed_tickets(fixture: &Fixture) {
    let mut tx = fixture.pool.begin().await.unwrap();
    for project in [PROJECT, OTHER_PROJECT] {
        sqlx::query(
            "INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','E-1',1,'Fixture')",
        ).bind(project).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
             VALUES($1,'active',1,'Active','active',1),($1,'queue',1,'Queue','queued',2)",
        )
        .bind(project)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
             VALUES($1,$2,'ID-1',1,'epic','queue','Fixture','work','ready')",
        ).bind(project).bind(TASK).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
}
