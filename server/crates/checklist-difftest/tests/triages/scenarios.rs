use crate::identity_fixture::{
    Fixture, Key, Signed, machine_approval, native_binding, sign_command,
};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_domain::{
    identity::{Audience, BrokerBinding, KeyPurpose, Permission, encode_secret},
    triages::WorkEvent,
};
use checklist_store_admission::{
    Admission, CommandOutcome, Receipt, ReceiptBody, ReceiptOutcome, Terminal, TransactionWork,
};
use checklist_store_core::Error;
use checklist_store_identity::Credentials;
use checklist_store_identity_service::assembly::AgentAction;
use checklist_store_project_service::triages;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{AgentCommand, Mutation};
use checklist_store_triage::{
    SessionAuthorityChange, WorkAttribution, lock_session_work, reconcile_session_authority,
    reconcile_work,
};
use reqwest::Client;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{sync::Arc, time::Duration};

struct Server {
    fixture: Fixture,
    client: Client,
    projects: String,
    project: String,
    app: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.app.abort();
    }
}

impl Server {
    async fn start() -> Arc<Self> {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        fn response(_: &Extensions, value: &Value) -> Response {
            Json(value).into_response()
        }
        async fn listen(router: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
            let socket = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let url = format!("http://{}", socket.local_addr().unwrap());
            let app = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
            (url, app)
        }
        let (projects, project_app) = listen(checklist_api::projects::router(
            fixture.service.clone(),
            response,
        ))
        .await;
        let mut server = Self {
            fixture,
            projects,
            project: String::new(),
            app: project_app,
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap(),
        };
        let project = server
            .owner(
                "project_create",
                json!({"name":"Triage fixture","key_prefix":"TF"}),
            )
            .await;
        server.project = id(&project).into();
        Arc::new(server)
    }

    async fn project_response(&self, method: &str, args: &Value) -> Value {
        let project = (method != "project_create").then_some(self.project.as_str());
        let mut wire = args.clone();
        if let Some(project) = project {
            wire["project_id"] = json!(project);
        }
        let signed = sign_command(&self.fixture, method, project, args).await;
        let mutation = signed.mutation();
        send(
            self.client
                .post(format!("{}/v1/commands/{method}", self.projects))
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
                .body(serde_json::to_vec(&wire).unwrap()),
        )
        .await
    }

    fn binding(&self, caller: &Credentials) -> Value {
        // The component gate supplies a fixed binding. 3I owns HTTP read authorization
        // and the scoped binding used in the assembled validators.
        json!([
            self.fixture.store.identity().incarnation,
            self.project,
            caller.issuer_id,
            caller.issuer_generation
        ])
    }

    async fn admission(&self, caller: &Credentials) -> Admission {
        self.fixture
            .service
            .mint(&caller.access_token, Audience::Agent)
            .await
            .unwrap()
    }

    async fn agent_command(
        &self,
        method: &'static str,
        args: &Value,
        caller: &Credentials,
        admission: &Admission,
        fixture_lock_timeout: Option<&str>,
    ) -> Value {
        let action = AgentAction {
            method,
            capability: method,
            role: if method == "triage_orchestrate" {
                "orchestrator"
            } else {
                "worker"
            },
            permission: Permission::Write,
        };
        let binding = self.binding(caller);
        let command_id = admission.command_id.to_string();
        let receipt = self
            .fixture
            .service
            .submit_agent(
                &caller.access_token,
                AgentCommand {
                    project: &self.project,
                    action,
                    mutation: Mutation {
                        command_id: &command_id,
                        admission: Some(admission.proof()),
                        signature: None,
                    },
                    args,
                },
                async |db| {
                    set_fixture_lock_timeout(db, fixture_lock_timeout).await?;
                    let attribution = WorkAttribution {
                        principal: &caller.issuer_id,
                        session: Some((
                            &caller.issuer_id,
                            caller.issuer_generation.parse().unwrap(),
                        )),
                        owner_proof: None,
                    };
                    component_receipt(
                        triages::fixture::command(
                            db,
                            method,
                            &self.project,
                            args,
                            &binding,
                            (attribution, &command_id),
                        )
                        .await,
                    )
                },
            )
            .await
            .unwrap();
        terminal_wire(receipt)
    }

    async fn signed_triage(&self, method: &str, args: &Value, signed: &Signed) -> Value {
        let project = &self.project;
        let binding = self.binding(&self.fixture.owner);
        let command_id = signed.mutation().command_id;
        let receipt = self
            .fixture
            .service
            .submit_owner(
                &self.fixture.owner.access_token,
                signed.command(method, Some(project), args),
                |db, proof| {
                    let (method, project, args, binding, command_id) = (
                        method.to_owned(),
                        project.clone(),
                        args.clone(),
                        binding.clone(),
                        command_id.to_owned(),
                    );
                    Box::pin(async move {
                        let attribution = WorkAttribution {
                            principal: proof.principal(),
                            session: None,
                            owner_proof: Some(proof.proof_id()),
                        };
                        component_receipt(
                            triages::fixture::command(
                                db,
                                &method,
                                &project,
                                &args,
                                &binding,
                                (attribution, &command_id),
                            )
                            .await,
                        )
                    })
                },
            )
            .await
            .unwrap();
        terminal_wire(receipt)
    }

    async fn response(
        &self,
        method: &'static str,
        args: Value,
        caller: Option<&Credentials>,
    ) -> Value {
        if !checklist_api::triages::COMMANDS.contains(&method) && method != "group_membership" {
            assert!(caller.is_none());
            return self.project_response(method, &args).await;
        }
        if let Some(caller) = caller {
            let admission = self.admission(caller).await;
            self.agent_command(method, &args, caller, &admission, None)
                .await
        } else {
            let signed = sign_command(&self.fixture, method, Some(&self.project), &args).await;
            self.signed_triage(method, &args, &signed).await
        }
    }

    async fn owner(&self, method: &'static str, args: Value) -> Value {
        data(self.response(method, args, None).await)
    }

    async fn list(&self, group: &Value) -> Value {
        let mut db = self.fixture.pool.acquire().await.unwrap();
        triages::list(
            &mut db,
            &self.project,
            &json!({"triage_id":id(group)}),
            &self.binding(&self.fixture.owner),
        )
        .await
        .unwrap()
        .data["groups"][0]
            .clone()
    }

    async fn task(&self, title: &str, epic: &Value) -> Value {
        self.owner(
            "task_create",
            json!({"title":title,"brief":"Synthetic","epic_id":id(epic)}),
        )
        .await
    }

    async fn task_now(&self, task: &Value) -> Value {
        data(
            send(
                self.client
                    .get(format!(
                        "{}/v1/projects/{}/tickets/{}",
                        self.projects,
                        self.project,
                        id(task)
                    ))
                    .bearer_auth(&self.fixture.owner.access_token),
            )
            .await,
        )
    }

    async fn epic(&self, name: &str) -> Value {
        self.owner("epic_create", json!({"name":name})).await
    }

    async fn plan(&self, name: &str) -> Value {
        self.owner(
            "triage_create",
            json!({"name":name,"purpose":"Fixture","phase":"review"}),
        )
        .await
    }

    async fn change(
        &self,
        group: &Value,
        task: &Value,
        action: &str,
        agent: Option<&Credentials>,
    ) -> Value {
        let group = self.list(group).await;
        self.response("group_membership", member_args(&group, task, action), agent)
            .await
    }

    async fn work(
        &self,
        task: &Value,
        event: WorkEvent<'_>,
        caller: Option<&Credentials>,
        status: Option<&str>,
    ) -> Option<String> {
        let mut txn = self.fixture.pool.begin().await.unwrap();
        let actor = caller.map(|actor| {
            (
                actor.issuer_id.as_str(),
                actor.issuer_generation.parse().unwrap(),
            )
        });
        checklist_store_core::lock_project_work(&mut txn, &self.project)
            .await
            .unwrap();
        if let Some(category) = status {
            sqlx::query("UPDATE checklist.tickets t SET status_id=s.id,revision=t.revision+1 FROM checklist.statuses s
                WHERE t.project_id=$1 AND t.id=$2 AND s.project_id=t.project_id AND s.category=$3")
                .bind(&self.project).bind(id(task)).bind(category).execute(&mut *txn).await.unwrap();
        }
        let (pin, events) = reconcile_work(
            &mut txn,
            &self.project,
            id(task),
            event,
            WorkAttribution {
                principal: actor.map(|(id, _)| id).unwrap_or("fixture-work"),
                session: actor,
                owner_proof: None,
            },
        )
        .await
        .unwrap();
        assert!(
            pin.is_none()
                || events
                    .iter()
                    .any(|event| event.kind == "triage_return_recorded")
        );
        txn.commit().await.unwrap();
        pin
    }

    async fn machine(&self) -> (Key, Credentials, BrokerBinding) {
        let key = Key::new();
        let target = key.target("fixture-3b-machine", KeyPurpose::MachineAttestation);
        let mut approval = machine_approval(Permission::Write);
        let mut binding = native_binding();
        binding.capabilities = checklist_api::triages::COMMANDS
            .iter()
            .copied()
            .chain(["triage_list", "group_membership"])
            .map(str::to_owned)
            .collect();
        approval.workspaces[0].project_id = self.project.clone();
        approval.workspaces[0].capabilities = binding.capabilities.clone();
        let machine = self
            .fixture
            .enroll_machine_target(&key, target, approval)
            .await;
        (key, machine, binding)
    }

    async fn enroll(
        &self,
        key: &Key,
        machine: &Credentials,
        binding: &BrokerBinding,
        conversation: &str,
    ) -> Credentials {
        let mut binding = binding.clone();
        binding.conversation = conversation.into();
        self.fixture.agent(key, machine, &binding).await
    }

    async fn start_triage(&self, agent: &Credentials, name: &str) -> Value {
        data(
            self.response(
                "triage_orchestrate",
                json!({"name":name,"action":"start"}),
                Some(agent),
            )
            .await,
        )
    }
}

fn id(value: &Value) -> &str {
    value["id"].as_str().expect("entity ID")
}

fn member_args(group: &Value, task: &Value, action: &str) -> Value {
    json!({"group_id":id(group),"task_id":id(task),"expected_revision":group["revision"],"action":action})
}

fn orchestration_args(group: &Value, action: &str) -> Value {
    json!({"triage_id":id(group),"expected_revision":group["revision"],"action":action,"reason":"Fixture coordination"})
}

fn transition_args(group: &Value, tasks: &[&Value], action: &str) -> Value {
    let revisions: serde_json::Map<_, _> = tasks
        .iter()
        .map(|task| (id(task).to_owned(), task["revision"].clone()))
        .collect();
    json!({"triage_id":id(group),"expected_revision":group["revision"],"expected_member_revisions":revisions,"action":action})
}

async fn set_fixture_lock_timeout(
    db: &mut PgConnection,
    duration: Option<&str>,
) -> Result<(), Error> {
    if let Some(duration) = duration {
        sqlx::query("SELECT set_config('lock_timeout', $1, true)")
            .bind(duration)
            .execute(db)
            .await?;
    }
    Ok(())
}

async fn send(request: reqwest::RequestBuilder) -> Value {
    let response = request.send().await.unwrap();
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}

fn component_receipt(
    result: Result<TransactionWork<Value>, ReadError>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    match result {
        Ok(result) => Ok(TransactionWork {
            outcome: CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(
                result.outcome,
            ))),
            events: result.events,
            wake_jobs: result.wake_jobs,
            protected_refcount: result.protected_refcount,
        }),
        Err(ReadError::Rule(code, details)) => Ok(TransactionWork::new(CommandOutcome::Complete(
            Terminal::Failure {
                code: code.into(),
                body: Some(ReceiptBody::Inline(details)),
            },
        ))),
        Err(ReadError::Auth(error)) => Err(error.into()),
    }
}

fn terminal_wire(receipt: Receipt) -> Value {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) => {
            json!({"data":value,"command_id":receipt.command_id})
        }
        ReceiptOutcome::Terminal(Terminal::Failure {
            code,
            body: Some(ReceiptBody::Inline(details)),
        }) => {
            json!({"command_id":receipt.command_id,"error":{"code":code,"details":details}})
        }
        _ => panic!("expected an inline fixture result"),
    }
}

fn data(wire: Value) -> Value {
    assert!(
        wire.get("data").is_some(),
        "expected a successful response: {wire}"
    );
    wire["data"].clone()
}

fn code(wire: &Value) -> Value {
    wire["error"]["code"].clone()
}

async fn wait_for_project_waiters(server: &Server, count: i64) {
    tokio::time::timeout(Duration::from_secs(8),async {
        loop {
            let waiting:i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid()
                 AND wait_event_type='Lock' AND query LIKE '%project_work_fences%FOR UPDATE%'",
            ).fetch_one(&server.fixture.pool).await.unwrap();
            if waiting >= count { break; }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }).await.expect("transaction reached the project fence after optimistic discovery");
}

#[path = "membership_and_transition.rs"]
mod membership_and_transition;
pub(crate) use membership_and_transition::{membership, orchestration, transition};

#[path = "authority_and_restart.rs"]
mod authority_and_restart;
pub(crate) use authority_and_restart::{
    exit_timestamp, issuer_revocation, last_member_exit_and_revocation, membership_replacement,
    plan_restart, projection_and_membership_batch, reenrollment_authority,
    wrong_completion_cursor_keys,
};

#[path = "native_orchestration.rs"]
mod native_orchestration;
pub(crate) use native_orchestration::{atomic_direction, native_scope};
