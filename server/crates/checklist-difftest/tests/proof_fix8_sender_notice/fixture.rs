use crate::suite_proof_fix8_sender_notice::fixtures::{Fixture, Key, PROJECT, machine_approval, native_binding};
use checklist_api::communication::{decode_command_args, worker_write_composed};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_admission::{ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_core::AuthError;
use checklist_store_identity::Credentials;
use checklist_store_native_service::desktop_observations::{
    DeliveryResult, DesktopProvider, LeaseAction, RelayResult, Target,
};
use checklist_store_runtime::identity::{CommunicationProjection, CommunicationRead, Mutation};
use serde_json::{Value, json};
use uuid::Uuid;

const TICKET: &str = "notice-ticket";

pub(super) struct Endpoint {
    pub(super) machine: Credentials,
    agent: Credentials,
    pub(super) target: Target,
}

impl Endpoint {
    pub(super) async fn enroll(fixture: &Fixture, id: &str, provider: DesktopProvider) -> Self {
        let mut binding = native_binding();
        binding.provider = provider.name().into();
        binding.binding_scope = provider.desktop_scope().expect("desktop scope").into();
        binding.workspace_id = format!("{id}-workspace");
        binding.conversation = Uuid::new_v4().to_string();
        binding.capabilities = ["message_send".into(), "session_inbox".into()].into();
        let mut approval = machine_approval(Permission::Write);
        approval.providers = [binding.provider.clone()].into();
        approval.workspaces[0].id.clone_from(&binding.workspace_id);
        approval.workspaces[0]
            .binding_scope
            .clone_from(&binding.binding_scope);
        approval.workspaces[0]
            .capabilities
            .clone_from(&binding.capabilities);
        let key = Key::new();
        let machine = fixture.enroll_approved_machine(id, &key, approval).await;
        let agent = fixture.agent(&key, &machine, &binding).await;
        let target = Target {
            project_id: PROJECT.into(),
            session_id: agent.issuer_id.clone(),
            recipient_generation: 1,
            installation: binding.native_installation,
            conversation: binding.conversation.parse().unwrap(),
            provider,
        };
        Self {
            machine,
            agent,
            target,
        }
    }
}

pub(super) struct Case {
    pub(super) fixture: Fixture,
    pub(super) sender: Endpoint,
    pub(super) recipient: Endpoint,
}

impl Case {
    pub(super) async fn new(provider: DesktopProvider, return_route: DesktopProvider) -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        seed_ticket(&fixture).await;
        let recipient = Endpoint::enroll(&fixture, "notice-recipient", provider).await;
        let sender = Endpoint::enroll(&fixture, "notice-sender", return_route).await;
        let case = Self {
            fixture,
            sender,
            recipient,
        };
        // An empty dispatch activates Codex before the first note is stored.
        assert!(case.claim(&case.sender).await.is_null());
        assert!(case.claim(&case.recipient).await.is_null());
        case
    }

    pub(super) async fn claude() -> Self {
        Self::new(DesktopProvider::Claude, DesktopProvider::Claude).await
    }

    pub(super) async fn send(&self, recipient: Option<&Endpoint>) -> Value {
        let mut body = json!({"task_id":TICKET,"body":"Synthetic delivery result fixture"});
        if let Some(recipient) = recipient {
            body["recipient"] = json!({"kind":"session","session_id":recipient.target.session_id});
        }
        self.send_as(&self.sender, &body).await
    }

    /// Send one `message_send` body as the agent session of `from`.
    pub(super) async fn send_as(&self, from: &Endpoint, body: &Value) -> Value {
        let args = decode_command_args("message_send", &serde_json::to_vec(body).unwrap()).unwrap();
        let service = &self.fixture.service;
        let access = &from.agent.access_token;
        let admission = service.mint(access, Audience::Agent).await.unwrap();
        let receipt = worker_write_composed(
            service,
            access,
            PROJECT,
            &args,
            Mutation {
                command_id: &admission.command_id.to_string(),
                admission: Some(admission.proof()),
                signature: None,
            },
            None,
        )
        .await
        .unwrap();
        let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(note))) =
            receipt.outcome
        else {
            panic!("fixture send failed: {:?}", receipt.outcome);
        };
        assert_eq!(note["delivery_status"], "queued");
        assert!(note.get("native_sender").is_none());
        assert!(note["deliveries"][0].get("native_sender").is_none());
        note
    }

    pub(super) async fn claim(&self, endpoint: &Endpoint) -> Value {
        self.lease(endpoint, LeaseAction::Claim).await
    }

    async fn lease(&self, endpoint: &Endpoint, action: LeaseAction) -> Value {
        self.fixture
            .service
            .desktop_lease(&endpoint.machine.access_token, &endpoint.target, action)
            .await
            .unwrap()
    }

    pub(super) async fn admit<'a>(
        &'a self,
        endpoint: &'a Endpoint,
        message: &Value,
    ) -> Admission<'a> {
        let claim = self.claim(endpoint).await;
        assert_eq!(claim["message_id"], *message);
        let delivery = string(&claim["delivery_id"]).parse().unwrap();
        let lease = string(&claim["lease"]).parse().unwrap();
        let admitted = self
            .lease(
                endpoint,
                LeaseAction::Admit {
                    delivery_id: delivery,
                    lease,
                },
            )
            .await;
        let intent = string(&admitted["intent"]).parse().unwrap();
        Admission {
            case: self,
            endpoint,
            delivery,
            lease,
            intent,
        }
    }

    pub(super) async fn exact_notice(&self, message: &Value) -> Value {
        assert_eq!(self.notice_count().await, 1);
        let sender = &self.sender.target.session_id;
        let sender_inbox = self.inbox(&self.sender).await;
        let [copy] = sender_inbox["deliveries"].as_array().unwrap().as_slice() else {
            panic!("expected only the notice in sender inbox")
        };
        let note = &copy["message"];
        let notice = &note["delivery_notice"];
        assert_eq!(note["origin"], "system");
        assert_eq!(note["author_session_id"], "system");
        assert_eq!(notice["message_id"], *message);
        assert_eq!(notice["reason"], "route_refused");
        assert_eq!(notice["delivery_status"], "saved_for_pickup");
        assert_eq!(copy["recipient_session_id"], *sender);
        assert_eq!(copy["recipient_authorization_generation"], "1");
        assert!(copy.get("native_sender").is_none());
        self.assert_original_pickup(message).await;
        self.assert_notice_events(string(&note["id"]), string(&copy["id"]))
            .await;
        let mut result = notice.clone();
        result["id"] = note["id"].clone();
        result
    }

    async fn assert_original_pickup(&self, message: &Value) {
        let recipient_inbox = self.inbox(&self.recipient).await;
        let original = recipient_inbox["messages"].as_array().unwrap();
        assert_eq!(original.len(), 1);
        assert_eq!(original[0]["id"], *message);
        assert!(original[0]["delivery_notice"].is_null());
    }

    async fn inbox(&self, endpoint: &Endpoint) -> Value {
        let view = self
            .fixture
            .service
            .communication_read(
                &endpoint.agent.access_token,
                CommunicationRead::Inbox(Some(PROJECT)),
            )
            .await
            .unwrap();
        let CommunicationProjection::Raw(raw) = view else {
            panic!("expected inbox JSON")
        };
        serde_json::from_str(raw.get()).unwrap()
    }

    async fn assert_notice_events(&self, message: &str, copy: &str) {
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT kind,visibility,visibility_key::text FROM checklist.events
             WHERE project_id=$1 AND entity_id IN ($2,$3) ORDER BY kind",
        )
        .bind(PROJECT)
        .bind(message)
        .bind(copy)
        .fetch_all(&self.fixture.pool)
        .await
        .unwrap();
        let sender = &self.sender.target.session_id;
        assert_eq!(
            rows,
            [
                (
                    "message_delivery_queued".into(),
                    "session".into(),
                    sender.clone()
                ),
                ("message_saved".into(), "session".into(), sender.clone()),
            ]
        );
    }

    pub(super) async fn notice_count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.messages WHERE project_id=$1 AND details ? 'delivery_notice'")
            .bind(PROJECT).fetch_one(&self.fixture.pool).await.unwrap()
    }

    pub(super) async fn rotate_sender(&self, generation: bool) {
        let sender = &self.sender.target.session_id;
        let sql = if generation {
            "WITH updated AS (UPDATE checklist.sessions SET authorization_generation=2 WHERE id=$2 RETURNING id),
                  binding AS (UPDATE checklist.issuer_bindings SET generation=2 WHERE id IN (SELECT id FROM updated))
             UPDATE checklist.session_projects SET generation=2 WHERE project_id=$1 AND session_id IN (SELECT id FROM updated)"
        } else {
            "UPDATE checklist.project_grants SET generation=2 WHERE project_id=$1 AND issuer_id=$2"
        };
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(PROJECT)
            .bind(sender)
            .execute(&self.fixture.pool)
            .await
            .unwrap();
    }

    pub(super) async fn route_to_two(&self, orchestrator: &Endpoint) {
        let mut db = self.fixture.pool.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.attempts (project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation)
             VALUES ($1,'notice-attempt',1,$2,$3,$3,'implementation','active',1)",
        ).bind(PROJECT).bind(TICKET).bind(&self.recipient.target.session_id).execute(&mut *db).await.unwrap();
        sqlx::query("UPDATE checklist.tickets SET active_attempt_id='notice-attempt' WHERE project_id=$1 AND id=$2")
            .bind(PROJECT).bind(TICKET).execute(&mut *db).await.unwrap();
        orchestrate(&mut db, orchestrator).await;
        sqlx::query(
            "INSERT INTO checklist.triage_memberships (project_id,id,revision,triage_id,task_id,joined_at)
             VALUES ($1,'notice-membership',1,'notice-triage',$2,clock_timestamp())",
        ).bind(PROJECT).bind(TICKET).execute(&mut *db).await.unwrap();
        db.commit().await.unwrap();
    }

    /// Make `orchestrator` the active orchestrator of Triage `notice-triage`.
    pub(super) async fn orchestrate_triage(&self, orchestrator: &Endpoint) {
        let mut db = self.fixture.pool.begin().await.unwrap();
        orchestrate(&mut db, orchestrator).await;
        db.commit().await.unwrap();
    }
}

async fn orchestrate(db: &mut sqlx::PgConnection, orchestrator: &Endpoint) {
    sqlx::query("INSERT INTO checklist.triages (project_id,id,key,revision,name) VALUES ($1,'notice-triage','ID-T1',1,'Notice')")
        .bind(PROJECT).execute(&mut *db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.triage_orchestrations (project_id,id,revision,triage_id,session_id,authorization_generation,state,started_at)
         VALUES ($1,'notice-orchestration',1,'notice-triage',$2,1,'active',clock_timestamp())",
    ).bind(PROJECT).bind(&orchestrator.target.session_id).execute(&mut *db).await.unwrap();
}

async fn seed_ticket(fixture: &Fixture) {
    let sql = [
        "INSERT INTO checklist.epics (project_id,id,key,revision,name) VALUES ($1,'notice-epic','ID-E1',1,'Notice')",
        "INSERT INTO checklist.statuses (project_id,id,revision,name,category,sort_order) VALUES ($1,'notice-status',1,'Active','active',1)",
        "INSERT INTO checklist.tickets (project_id,id,key,revision,epic_id,status_id,title,readiness)
         VALUES ($1,'notice-ticket','ID-1',1,'notice-epic','notice-status','Notice fixture','ready')",
    ];
    for statement in sql {
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .bind(PROJECT)
            .execute(&fixture.pool)
            .await
            .unwrap();
    }
}

pub(super) struct Admission<'a> {
    case: &'a Case,
    endpoint: &'a Endpoint,
    pub(super) delivery: Uuid,
    lease: Uuid,
    intent: Uuid,
}

impl Admission<'_> {
    pub(super) async fn record(&self, result: RelayResult) -> Result<Value, AuthError> {
        self.case
            .fixture
            .service
            .desktop_result(
                &self.endpoint.machine.access_token,
                &self.endpoint.target,
                self.delivery,
                &DeliveryResult {
                    lease: self.lease,
                    intent: self.intent,
                    result,
                },
            )
            .await
    }

    pub(super) async fn state(&self) -> ResultState {
        sqlx::query_as(
            "SELECT d.external_outcome,d.push_state,d.state AS pickup_state,d.details ? 'desktop_relay_result' AS saved,
                 d.details->>'native_sender_notice' AS notice,a.outcome AS attempt,j.state AS job_state
             FROM checklist.deliveries d
             JOIN checklist.delivery_effect_attempts a ON a.project_id=d.project_id AND a.delivery_id=d.id
             JOIN checklist.worker_jobs j ON j.id=a.job_id WHERE d.project_id=$1 AND d.id=$2",
        ).bind(PROJECT).bind(self.delivery.to_string()).fetch_one(&self.case.fixture.pool).await.unwrap()
    }
}

#[derive(Debug, PartialEq, sqlx::FromRow)]
pub(super) struct ResultState {
    external_outcome: String,
    push_state: String,
    pickup_state: String,
    saved: bool,
    notice: Option<String>,
    attempt: String,
    job_state: String,
}

impl ResultState {
    pub(super) fn unknown() -> Self {
        Self {
            saved: false,
            job_state: "leased".into(),
            ..Self::recorded("unknown", "unavailable")
        }
    }

    pub(super) fn refused(notice: &str) -> Self {
        Self {
            notice: Some(notice.into()),
            ..Self::recorded("definitively_refused", "unavailable")
        }
    }

    pub(super) fn recorded(outcome: &str, push: &str) -> Self {
        Self {
            external_outcome: outcome.into(),
            push_state: push.into(),
            pickup_state: "queued".into(),
            saved: true,
            notice: None,
            attempt: outcome.into(),
            job_state: "complete".into(),
        }
    }
}

pub(super) fn string(value: &Value) -> &str {
    value.as_str().expect("fixture string")
}
