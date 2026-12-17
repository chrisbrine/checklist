use crate::identity_fixture::{
    Fixture, Key, OTHER_PROJECT, PROJECT, machine_approval, native_binding, sign_command,
};
use checklist_api::communication as api;
use checklist_domain::identity::{Audience, KeyPurpose, Permission};
use checklist_store_admission::queues::{DeliveryDisposition, Job, WorkerLane, enqueue_job};
use checklist_store_admission::{
    Access, Authorize, Caller, IssuerKind, Receipt, ReceiptBody, ReceiptOutcome, Scope, Terminal,
};
use checklist_store_communication_service::communication::ReceivedQuery;
use checklist_store_core::{AuthError, Error};
use checklist_store_identity::Credentials;
use checklist_store_projects::ReadError;
use checklist_store_runtime::communication;
use checklist_store_runtime::identity::{Mutation, Subject};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

const TASK: &str = "communication-ticket";
const FREE: &str = "no-current-handlers";
const HOLDER: usize = 0;
const ORCHESTRATOR: usize = 1;
const OTHER: usize = 2;

struct Case {
    fixture: Fixture,
    key: Key,
    machine: Credentials,
    agents: Vec<Credentials>,
    bindings: Vec<checklist_domain::identity::BrokerBinding>,
}

impl Case {
    async fn new() -> Self {
        Self::with_capabilities(&[]).await
    }

    async fn with_capabilities(extra: &[&str]) -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        let key = Key::new();
        let mut approval = machine_approval(Permission::Write);
        let capabilities = api::WORKER_COMMANDS
            .iter()
            .copied()
            .chain(["session_inbox", "message_delivery_list"])
            .chain(extra.iter().copied())
            .map(str::to_owned)
            .collect();
        approval.workspaces[0].capabilities = capabilities;
        let target = key.target("communication-machine", KeyPurpose::MachineAttestation);
        let machine = fixture
            .enroll_machine_target(&key, target, approval.clone())
            .await;
        let mut agents = Vec::new();
        let mut bindings = Vec::new();
        for n in 0..3 {
            let mut binding = native_binding();
            binding.conversation = format!("communication-{n}");
            binding
                .capabilities
                .clone_from(&approval.workspaces[0].capabilities);
            agents.push(fixture.agent(&key, &machine, &binding).await);
            bindings.push(binding);
        }
        seed_routing(&fixture, &agents).await;
        Self {
            fixture,
            key,
            machine,
            agents,
            bindings,
        }
    }

    fn sid(&self, agent: usize) -> &str {
        &self.agents[agent].issuer_id
    }

    async fn worker_at(
        &self,
        agent: usize,
        project: &str,
        method: &str,
        args: Value,
    ) -> Result<Value, String> {
        let args = api::decode_command_args(method, &serde_json::to_vec(&args).unwrap())
            .map_err(|error| error.code().to_owned())?;
        self.worker_decoded(agent, project, &args).await
    }

    async fn worker_decoded(
        &self,
        agent: usize,
        project: &str,
        args: &api::CommandArgs<'_>,
    ) -> Result<Value, String> {
        unpack(
            &self.fixture.pool,
            self.worker_receipt(agent, project, args).await,
        )
        .await
    }

    async fn worker_receipt(
        &self,
        agent: usize,
        project: &str,
        args: &api::CommandArgs<'_>,
    ) -> Result<Receipt, AuthError> {
        let token = &self.agents[agent].access_token;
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
        api::worker_write_composed(&self.fixture.service, token, project, args, mutation, None)
            .await
    }

    async fn worker(&self, agent: usize, method: &str, args: Value) -> Result<Value, String> {
        self.worker_at(agent, PROJECT, method, args).await
    }

    async fn owner(
        &self,
        project: Option<&str>,
        method: &str,
        args: Value,
    ) -> Result<Value, String> {
        let args = match api::decode_command_args(method, &serde_json::to_vec(&args).unwrap()) {
            Ok(args) => args,
            Err(error) => return Err(error.code().into()),
        };
        let signed = sign_command(&self.fixture, method, project, args.normalized()).await;
        unpack(
            &self.fixture.pool,
            api::owner_write_composed(
                &self.fixture.service,
                &self.fixture.owner.access_token,
                project,
                &args,
                signed.mutation(),
                None,
            )
            .await,
        )
        .await
    }

    async fn owner_note(&self, args: Value) -> Value {
        self.owner(Some(PROJECT), "message_send", args)
            .await
            .unwrap()
    }

    fn copies(&self, value: &Value) -> Vec<&'static str> {
        let mut copies: Vec<_> = value["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|delivery| {
                let session = delivery["recipient_session_id"].as_str().unwrap();
                match self
                    .agents
                    .iter()
                    .position(|s| s.issuer_id == session)
                    .unwrap()
                {
                    HOLDER => "holder",
                    ORCHESTRATOR => "orchestrator",
                    _ => "other",
                }
            })
            .collect();
        copies.sort();
        copies
    }

    async fn new_request(&self, title: &str, prompt: &str) -> Value {
        self.worker(OTHER,"human_request_create",json!({"task_id":TASK,"title":title,"questions":[
            {"id":"owner-choice","prompt":prompt},{"id":"evidence","type":"check","prompt":"Was the demo checked?"}
        ]})).await.unwrap()
    }
}

async fn seed_routing(fixture: &Fixture, agents: &[Credentials]) {
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1),($2)")
        .bind(PROJECT)
        .bind(OTHER_PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Synthetic')")
        .bind(PROJECT).execute(&fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','done','canceled']) WITH ORDINALITY s(name,position)")
        .bind(PROJECT).execute(&fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
        VALUES($1,$2,'ID-1',1,'epic','active','Communication','ready'),($1,$3,'ID-2',1,'epic','queued','Pickup','ready')")
        .bind(PROJECT).bind(TASK).bind(FREE).execute(&fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation)
        VALUES($1,'attempt',1,$2,$3,$3,'implementation','active',1)")
        .bind(PROJECT).bind(TASK).bind(&agents[HOLDER].issuer_id).execute(&fixture.pool).await.unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET active_attempt_id='attempt' WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(TASK)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,'triage','ID-T1',1,'Communication')")
        .bind(PROJECT).execute(&fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
        VALUES($1,'member',1,'triage',$2,clock_timestamp())")
        .bind(PROJECT).bind(TASK).execute(&fixture.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.triage_orchestrations
        (project_id,id,revision,triage_id,session_id,authorization_generation,state,started_at)
        VALUES($1,'orchestration',1,'triage',$2,1,'active',clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(&agents[ORCHESTRATOR].issuer_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

async fn unpack(pool: &PgPool, reply: Result<Receipt, AuthError>) -> Result<Value, String> {
    match reply {
        Ok(receipt) => match receipt.outcome {
            ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) => Ok(value),
            ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(id))) => {
                Ok(serde_json::from_slice(&payload_bytes(pool, id).await).unwrap())
            }
            ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) => Err(code),
            other => panic!("unexpected receipt: {other:?}"),
        },
        Err(AuthError::Store(error)) if error.sqlstate().is_some() => {
            Err(format!("{} ({})", error.code(), error.sqlstate().unwrap()))
        }
        Err(error) => Err(error.code().into()),
    }
}

fn id(object: &Value) -> &str {
    object["id"].as_str().unwrap()
}

async fn payload_bytes(pool: &PgPool, id: Uuid) -> Vec<u8> {
    sqlx::query_scalar::<_, Vec<u8>>(
        "SELECT data FROM checklist.payload_parts WHERE payload_id=$1 ORDER BY ordinal",
    )
    .bind(id)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .flatten()
    .collect()
}

async fn decoded_inbox(
    db: &mut PgConnection,
    caller: &Subject,
    explicit_project: Option<&str>,
    eligible_projects: &[String],
    designated: bool,
    recovery: Vec<Value>,
) -> Result<Value, ReadError> {
    let raw = communication::inbox(
        db,
        caller,
        explicit_project,
        eligible_projects,
        designated,
        recovery,
    )
    .await?;
    Ok(serde_json::from_str(raw.get()).unwrap())
}

#[path = "routing_and_delivery.rs"]
mod routing_and_delivery;
pub(crate) use routing_and_delivery::{receipts, requests, routing};

#[path = "generation_carry.rs"]
mod generation_carry;
pub(crate) use generation_carry::{
    carry_lock_timeout_keeps_the_current_inbox, carry_preserves_grant_fence, generation_carry,
    generation_carry_bound,
};

#[path = "request_answer.rs"]
mod request_answer;
pub(crate) use request_answer::requester_answer;
#[path = "image_answers.rs"]
mod image_answers;
pub(crate) use image_answers::{
    signed_image_answers, signed_text_answer_cannot_record_image_marks,
};

#[path = "inbox_and_designation.rs"]
mod inbox_and_designation;
pub(crate) use inbox_and_designation::{designation, inbox, received};

#[path = "note_and_reply_inputs.rs"]
mod note_and_reply_inputs;
pub(crate) use note_and_reply_inputs::{
    chart_numbers, large_rich_note, note_inputs, paged_earlier_answers, receipt_privacy,
    reply_designation, reply_project_grant,
};

#[path = "contract_598.rs"]
mod contract_598;

#[path = "human_request_answers.rs"]
mod human_request_answers;

async fn start_mcp_server(c: &Case, include_ordinary: bool) -> (String, tokio::task::JoinHandle<()>) {
    let registry = c
        .fixture
        .registry(checklist_domain::identity::Origin::parse("https://checklist.test").unwrap());
    let routes = registry.routers();
    let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(
        checklist_api::base::limits::TRANSIENT_BYTES,
    ));
    let mcp = registry.protect_mcp(routes.mcp);
    let router = if include_ordinary {
        routes.ordinary.merge(mcp)
    } else {
        mcp
    }
    .layer(axum::Extension(permits));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, handle)
}

async fn workflow(c: &Case, access: &str, method: &'static str, args: Value) -> Value {
    let admission = c
        .fixture
        .service
        .mint(access, Audience::Agent)
        .await
        .unwrap();
    let receipt = c
        .fixture
        .service
        .write_workflow(
            access,
            PROJECT,
            method,
            &args,
            (
                Mutation {
                    command_id: &admission.command_id.to_string(),
                    admission: Some(admission.proof()),
                    signature: None,
                },
                None,
            ),
        )
        .await
        .unwrap();
    unpack(&c.fixture.pool, Ok(receipt)).await.unwrap()
}
